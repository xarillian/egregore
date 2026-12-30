//! Hands each new forge comment to the agent working on the pull request or issue it was left on.
//!
//! A comment goes to the agent carrying the fingerprint of the work it was left on: the one the ledger stores for a pull
//! request or names through the marker in its body, or the one it stores for an issue. Comments by authors without write access, comments carrying
//! the receiving agent's own [`AgentMarker`], and comments on work without a fingerprint are skipped and logged once.
//! The rest reach the agent as one message per fingerprint.

use std::collections::BTreeMap;
use std::fmt;

use crate::config::TrackerKind;
use crate::daemon::QueuedIssue;
use crate::daemon::effect::{EffectKey, EffectKind, Intent, MessagePurpose};
use crate::daemon::reconciler::Reconciler;
use crate::daemon::slots::{BranchHandover, MissingCheckout, Slots};
use crate::daemon::world::{MODEL_LABEL, ProjectWorld, WorldView};
use crate::fingerprint::Fingerprint;
use crate::ports::{Checkout, CommentTarget, ForgeComment, IssueId, OpenPullRequest, RepoId, WatchedTargets};
use crate::template::fill;
use crate::text::fence_for;
use crate::triage::lints::is_lint_report;

/// Returns the ledger key recording that `comment` on `repo` was handed over or skipped.
///
/// The key names the comment's kind because GitHub numbers each kind of comment in its own ID space.
#[must_use]
pub fn comment_key(repo: &RepoId, comment: &ForgeComment) -> EffectKey {
    EffectKey {
        kind: EffectKind::Comment,
        subject: format!("{repo} {}", comment.kind.as_str()),
        event: comment.id.to_string(),
    }
}

/// The name every [`AgentMarker`] starts with.
pub const AGENT_TAG: &str = "egregore:agent";

/// Hidden HTML comment an agent ends each of its forge comments with.
///
/// Agents post from the maintainer's account, so only the marker tells an agent's comment from the maintainer's. It
/// names the agent's issue or pull request, so one agent's comment still reaches another agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentMarker(String);

impl AgentMarker {
    /// Returns the marker of the agent working on `issue`.
    #[must_use]
    pub fn for_issue(issue: &IssueId) -> Self {
        match issue {
            IssueId::GitHub(number) | IssueId::GitLab(number) | IssueId::Forgejo(number) => {
                Self(format!("issue-{number}"))
            }
            IssueId::Linear(identifier) => Self(format!("issue-{identifier}")),
        }
    }

    /// Returns the marker of the agent working on pull request `number` for no issue.
    #[must_use]
    pub fn for_pull_request(number: u64) -> Self {
        Self(format!("pr-{number}"))
    }

    /// Returns the agent's work as the marker names it, such as `issue-12`. The operator mentions the agent by it.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.0
    }

    /// Returns whether `body` carries this marker. Another issue's marker never matches.
    #[must_use]
    pub fn marks(&self, body: &str) -> bool {
        body.contains(&self.to_string())
    }
}

impl fmt::Display for AgentMarker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<!-- {AGENT_TAG} {} -->", self.0)
    }
}

/// Text an agent ends each of its forge comments with: the visible signature, then its [`AgentMarker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentSignature {
    /// Empty when the comment carries the marker alone.
    visible: String,
    marker: AgentMarker,
}

impl CommentSignature {
    /// Fills in the `comment-signature` template `template` for the agent that `marker` names, running `model`. An empty
    /// template or an unknown model leaves the marker alone.
    #[must_use]
    pub fn new(template: &str, model: Option<&str>, marker: AgentMarker) -> Self {
        let visible = model.map_or_else(String::new, |model| fill(template, &[("model", model), ("work", &marker.0)]));
        Self { visible: visible.trim().to_owned(), marker }
    }

    /// Returns the signature in a code block, as a prompt shows it to the agent.
    #[must_use]
    pub fn in_code_block(&self) -> String {
        let text = self.to_string();
        let fence = fence_for(&text);
        format!("{fence}\n{text}\n{fence}")
    }
}

impl fmt::Display for CommentSignature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.visible.is_empty() {
            write!(f, "{}\n\n", self.visible)?;
        }
        self.marker.fmt(f)
    }
}

/// What the agent on a branch works for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchWork {
    /// An issue, with the number of the open pull request on its branch when there is one.
    Issue { issue: IssueId, pull_request: Option<u64> },
    /// A pull request whose branch belongs to no issue.
    PullRequest(u64),
}

impl BranchWork {
    /// Returns the work of the agent on `branch`, the head of open pull request `pull_request`: the issue the branch
    /// belongs to, else the pull request itself.
    #[must_use]
    pub fn on_branch(branch: &str, issues: &[QueuedIssue], tracker: TrackerKind, pull_request: u64) -> Self {
        branch_issue(branch, issues, tracker)
            .map_or(Self::PullRequest(pull_request), |issue| Self::Issue { issue, pull_request: Some(pull_request) })
    }

    /// Returns the marker of the agent doing this work.
    #[must_use]
    pub fn marker(&self) -> AgentMarker {
        match self {
            Self::Issue { issue, .. } => AgentMarker::for_issue(issue),
            Self::PullRequest(number) => AgentMarker::for_pull_request(*number),
        }
    }

    /// Returns the open pull request this work covers, if there is one.
    #[must_use]
    pub const fn pull_request(&self) -> Option<u64> {
        match self {
            Self::Issue { pull_request, .. } => *pull_request,
            Self::PullRequest(number) => Some(*number),
        }
    }

    /// Returns the pull request and issue this work covers, such as `pull request #12 and issue #86`.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Issue { issue, pull_request: Some(number) } => format!("pull request #{number} and issue {issue}"),
            Self::Issue { issue, pull_request: None } => format!("issue {issue}"),
            Self::PullRequest(number) => format!("pull request #{number}"),
        }
    }
}

/// New comments bound for the agent on one branch, oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentBatch {
    pub repo: RepoId,
    pub branch: String,
    pub work: BranchWork,
    /// Title of the issue or pull request, which names an agent launched for the batch. Empty when neither is known.
    pub title: String,
    pub comments: Vec<ForgeComment>,
    pub fingerprint: Fingerprint,
}

impl CommentBatch {
    /// Returns the ledger key of each comment in the batch.
    pub fn keys(&self) -> impl Iterator<Item = EffectKey> + '_ {
        self.comments.iter().map(|comment| comment_key(&self.repo, comment))
    }
}

/// Why a comment starts nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// The author cannot write to the repository, so the comment must not become instructions to an agent.
    NoWriteAccess,
    /// The receiving agent posted the comment itself.
    OwnComment,
    /// The pull request or issue carries no fingerprint, so it is not the factory's work.
    NotFactoryWork,
    /// The comment is the report the `Lints` job keeps on the pull request, which CI repair hands over.
    LintReport,
}

/// Returns the pull requests and issues whose comments the daemon reads.
///
/// These are the open pull requests whose head branch is checked out and, on a GitHub or GitLab tracker, the issues of
/// checked-out `egregore/issue-<n>` branches. Labels and triage verdicts play no part.
#[must_use]
pub fn watched_targets(open_prs: &[OpenPullRequest], checkouts: &[Checkout], tracker: TrackerKind) -> WatchedTargets {
    let checked_out = |branch: &str| checkouts.iter().any(|checkout| checkout.branch == branch);
    let pull_requests = open_prs.iter().filter(|pr| checked_out(&pr.head_ref)).map(|pr| pr.number).collect();
    let issues = checkouts
        .iter()
        .filter_map(|checkout| IssueId::from_issue_branch(&checkout.branch, tracker)?.number())
        .collect();
    WatchedTargets { pull_requests, issues }
}

/// Formats the message handing `batch` to its agent: what to do, the `signature` to end each comment with, then one
/// entry per comment.
#[must_use]
pub fn format_comment_message(batch: &CommentBatch, signature: &CommentSignature) -> String {
    fill(
        COMMENT_MESSAGE,
        &[
            ("repo", &batch.repo.to_string()),
            ("work", &batch.work.describe()),
            ("agent_marker", &signature.in_code_block()),
            ("comments", &format_comment_entries(&batch.comments)),
        ],
    )
}

const COMMENT_MESSAGE: &str = include_str!("prompts/comment_message.md").trim_ascii_end();

/// Formats one numbered entry per comment: author, kind, link, file and line for an inline comment, then the text as a
/// quote.
#[must_use]
pub fn format_comment_entries(comments: &[ForgeComment]) -> String {
    let entries: Vec<String> =
        comments.iter().zip(1..).map(|(comment, number)| format_comment_entry(number, comment)).collect();
    entries.join("\n\n")
}

fn format_comment_entry(number: u32, comment: &ForgeComment) -> String {
    let location = comment.location.as_ref().map_or_else(String::new, |location| match location.line {
        Some(line) => format!(", {} line {line}", location.path),
        None => format!(", {}", location.path),
    });
    let quote: Vec<String> = comment
        .body
        .lines()
        .map(|line| if line.trim().is_empty() { "   >".to_owned() } else { format!("   > {line}") })
        .collect();
    format!(
        "{number}. {}, {}, {}{location}\n{}",
        comment.author,
        comment.kind.describe(),
        comment.url,
        quote.join("\n")
    )
}

/// Hands each project's new comments to the agent carrying their work's fingerprint: messages an idle or done agent
/// once it has a slot, waits while the agent works, and launches one in the checkout carrying the fingerprint when none
/// is alive.
#[derive(Debug, Clone, Copy, Default)]
pub struct CommentHandover;

impl Reconciler for CommentHandover {
    fn name(&self) -> &'static str {
        "comment handover"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut slots = Slots::from_world(world);
        let mut intents = Vec::new();
        for project in &world.snapshot.projects {
            let (skips, batches) = sort_comments(world, project);
            intents.extend(skips);
            intents.extend(batches.into_iter().filter_map(|batch| hand_over(world, &mut slots, project, batch)));
        }
        intents
    }
}

/// Splits `project`'s unhandled comments into skips and one batch per branch.
pub(crate) fn sort_comments(world: &WorldView<'_>, project: &ProjectWorld) -> (Vec<Intent>, Vec<CommentBatch>) {
    let (Some(comments), Some(open_prs)) = (project.comments.as_ref(), project.open_prs.as_ref()) else {
        return (Vec::new(), Vec::new());
    };
    let issues = project.issues.as_slice();
    let mut skips = Vec::new();
    let mut batches: BTreeMap<Fingerprint, CommentBatch> = BTreeMap::new();
    for comment in comments {
        if world.is_comment_handled(&comment_key(&project.repo, comment)) {
            continue;
        }
        let Some(Route { branch, work, title }) = route(comment.target, open_prs, issues, project.tracker) else {
            continue;
        };
        let fingerprint = route_fingerprint(world, &project.repo, comment.target, open_prs, &work);
        let fingerprint = match (skip_reason(comment, &work.marker()), fingerprint) {
            (None, Some(fingerprint)) => fingerprint,
            (Some(reason), _) => {
                skips.push(Intent::skip_comment(project.repo.clone(), comment.clone(), reason));
                continue;
            }
            (None, None) => {
                skips.push(Intent::skip_comment(project.repo.clone(), comment.clone(), SkipReason::NotFactoryWork));
                continue;
            }
        };
        let repo = project.repo.clone();
        let batch = batches.entry(fingerprint.clone()).or_insert_with(|| CommentBatch {
            repo,
            branch,
            work,
            title,
            comments: Vec::new(),
            fingerprint,
        });
        batch.comments.push(comment.clone());
    }
    let mut batches: Vec<CommentBatch> = batches.into_values().collect();
    for batch in &mut batches {
        batch.comments.sort_by_key(|comment| (comment.created_at_epoch_secs, comment.id));
    }
    (skips, batches)
}

fn skip_reason(comment: &ForgeComment, marker: &AgentMarker) -> Option<SkipReason> {
    if is_lint_report(&comment.body) {
        Some(SkipReason::LintReport)
    } else if !comment.author_can_write {
        Some(SkipReason::NoWriteAccess)
    } else if marker.marks(&comment.body) {
        Some(SkipReason::OwnComment)
    } else {
        None
    }
}

/// Returns the fingerprint of the work a comment was left on: its pull request's, or the one stored for its issue.
fn route_fingerprint(
    world: &WorldView<'_>,
    repo: &RepoId,
    target: CommentTarget,
    open_prs: &[OpenPullRequest],
    work: &BranchWork,
) -> Option<Fingerprint> {
    match (target, work) {
        (CommentTarget::PullRequest(number), _) => {
            world.pr_fingerprint(repo, open_prs.iter().find(|pr| pr.number == number)?).cloned()
        }
        (CommentTarget::Issue(_), BranchWork::Issue { issue, .. }) => world.issue_fingerprint(repo, issue).cloned(),
        (CommentTarget::Issue(_), BranchWork::PullRequest(_)) => None,
    }
}

/// Holds back comments on an issue whose spec awaits handover: the spec handover starts the implementing agent, and
/// the comments reach it on a later pass instead of waking the finished spec agent.
fn hand_over(world: &WorldView<'_>, slots: &mut Slots, project: &ProjectWorld, batch: CommentBatch) -> Option<Intent> {
    if let BranchWork::Issue { issue, .. } = &batch.work
        && world.awaiting_handover(&batch.repo, issue).is_some()
    {
        return None;
    }
    match slots.hand_over(world, &batch.repo, &batch.fingerprint, &batch.branch, MissingCheckout::Waits)? {
        BranchHandover::Deliver(terminal) => {
            let model = terminal.labels.get(MODEL_LABEL).map(String::as_str);
            let signature = CommentSignature::new(&project.comment_signature, model, batch.work.marker());
            Some(slots.deliver(world, terminal, MessagePurpose::Comments { batch: Box::new(batch), signature }))
        }
        BranchHandover::Mail(owned) => {
            // Which model the archon wakes on is not known yet, so it signs with the marker alone.
            let signature = CommentSignature::new(&project.comment_signature, None, batch.work.marker());
            let purpose = MessagePurpose::Comments { batch: Box::new(batch), signature };
            Some(Intent::mail_archon(purpose, owned))
        }
        BranchHandover::Launch(checkout, entry) => Some(Intent::launch_for_comments(batch, checkout?, entry)),
    }
}

/// Branch a comment goes to, what the agent there works for, and the title of that work.
struct Route {
    branch: String,
    work: BranchWork,
    title: String,
}

/// Routes a comment on a pull request to its head branch, and a comment on an issue to the issue's branch.
fn route(
    target: CommentTarget,
    open_prs: &[OpenPullRequest],
    issues: &[QueuedIssue],
    tracker: TrackerKind,
) -> Option<Route> {
    let (branch, work, pull_request) = match target {
        CommentTarget::PullRequest(number) => {
            let pr = open_prs.iter().find(|pr| pr.number == number)?;
            (pr.head_ref.clone(), BranchWork::on_branch(&pr.head_ref, issues, tracker, number), Some(pr))
        }
        CommentTarget::Issue(number) => {
            let issue = IssueId::from_number(tracker, number)?;
            let branch = issue.issue_branch();
            let pr = open_prs.iter().find(|pr| pr.head_ref == branch);
            let work = BranchWork::Issue { issue, pull_request: pr.map(|pr| pr.number) };
            (branch, work, pr)
        }
    };
    let listed = match &work {
        BranchWork::Issue { issue, .. } => issues.iter().find(|listed| &listed.issue_id == issue),
        BranchWork::PullRequest(_) => None,
    };
    let title =
        listed.map(|issue| &issue.title).or(pull_request.map(|pr| &pr.title)).map_or_else(String::new, Clone::clone);
    Some(Route { branch, work, title })
}

/// Returns the issue `branch` belongs to: a listed issue that opens it, else the issue an `egregore/issue-<n>` branch
/// names on a GitHub or GitLab tracker.
pub(crate) fn branch_issue(branch: &str, issues: &[QueuedIssue], tracker: TrackerKind) -> Option<IssueId> {
    issues
        .iter()
        .find(|issue| issue.branch() == branch)
        .map(|issue| issue.issue_id.clone())
        .or_else(|| IssueId::from_issue_branch(branch, tracker))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;

    use proptest::prelude::*;

    use super::{
        AgentMarker, BranchWork, CommentBatch, CommentHandover, CommentSignature, SkipReason, comment_key,
        format_comment_message, watched_targets,
    };
    use crate::config::TrackerKind;
    use crate::daemon::effect::{Effect, EffectKind, Intent, LaunchIntent, MessagePurpose};
    use crate::daemon::reconciler::Reconciler;
    use crate::daemon::world::testing::{
        branch_fingerprint, ci_verdict, empty_project, fingerprint_factory_work, passed_pr,
    };
    use crate::daemon::world::{
        HARNESS_LABEL, LedgerSnapshot, MODEL_LABEL, Observed, PassOverlay, ProjectWorld, REPO_LABEL, SubmittedSpec,
        WorldDiff, WorldSnapshot, WorldView,
    };
    use crate::daemon::{DaemonConfig, QueuedIssue, Stage};
    use crate::fingerprint::Fingerprint;
    use crate::labels::Priority;
    use crate::ports::{
        Checkout, CodeLocation, CommentKind, CommentTarget, ForgeComment, HeldMessage, IssueId, OpenPullRequest,
        RepoId, TerminalActivity, TerminalInfo, WatchedTargets,
    };
    use crate::ports::{Mergeability, SpecReview};
    use crate::templates::COMMENT_SIGNATURE;

    const ISSUE_86: &str = "egregore/issue-86";
    const ISSUE_86_PATH: &str = "/repo/.agents/worktrees/issue-86";

    fn repo() -> RepoId {
        RepoId::parse("acme/app").expect("repo")
    }

    fn config(slots: u8) -> DaemonConfig {
        DaemonConfig::parse(&format!(
            "[harnesses.claude]\ndaytime_slots = {slots}\nnighttime_slots = {slots}\n\
             default_model = \"sonnet\"\ndefault_effort = \"high\"\n"
        ))
        .expect("config")
    }

    fn passing_pr(number: u64, head_ref: &str) -> OpenPullRequest {
        OpenPullRequest {
            mergeable: Mergeability::Unknown,
            review_triage: Some(ci_verdict("success", "Pass")),
            ..passed_pr(number, head_ref)
        }
    }

    fn checkout(branch: &str, path: &str) -> Checkout {
        Checkout { path: PathBuf::from(path), branch: branch.to_owned(), head: "head".to_owned(), fingerprint: None }
    }

    fn comment(id: u64, target: CommentTarget, created_at: u64) -> ForgeComment {
        ForgeComment {
            id,
            kind: CommentKind::Comment,
            target,
            author: "xarillian".to_owned(),
            author_can_write: true,
            body: format!("Comment {id}"),
            url: format!("https://forge.example/acme/app/c/{id}"),
            created_at_epoch_secs: created_at,
            location: None,
        }
    }

    fn agent(address: &str, cwd: &str, status: &str) -> TerminalInfo {
        TerminalInfo {
            address: address.to_owned(),
            name: Some(address.to_owned()),
            cwd: PathBuf::from(cwd),
            status_state: status.to_owned(),
            labels: BTreeMap::from([
                (HARNESS_LABEL.to_owned(), "claude".to_owned()),
                (REPO_LABEL.to_owned(), repo().to_string()),
            ]),
            activity: TerminalActivity::default(),
        }
    }

    fn project(open_prs: Vec<OpenPullRequest>, checkouts: Vec<Checkout>, comments: Vec<ForgeComment>) -> ProjectWorld {
        ProjectWorld {
            open_prs: Observed::Fresh(open_prs),
            checkouts: Observed::Fresh(checkouts),
            comments: Observed::Fresh(comments),
            ..empty_project(repo())
        }
    }

    fn linear_issue(identifier: &str, branch: &str) -> QueuedIssue {
        QueuedIssue {
            repo: repo(),
            issue_id: IssueId::Linear(identifier.to_owned()),
            stage: Stage::InProgress,
            title: "Linear work".to_owned(),
            priority: Priority::Unset,
            issue_type: None,
            labels: Vec::new(),
            created_at: "2026-12-07T00:00:00Z".to_owned(),
            branch_hint: Some(branch.to_owned()),
            open_blockers: Vec::new(),
            stage_actor: None,
            previous_stage: None,
            label_actors: Vec::new(),
        }
    }

    /// One project, its live terminals, and the ledger, as a pass sees them.
    struct World {
        config: DaemonConfig,
        snapshot: WorldSnapshot,
        diff: WorldDiff,
        ledger: LedgerSnapshot,
        overlay: PassOverlay,
    }

    impl World {
        /// Builds a world whose managed worktrees, their agents and pull requests are the factory's work.
        fn new(project: ProjectWorld, terminals: Vec<TerminalInfo>) -> Self {
            let mut world = Self::unfingerprinted(project, terminals);
            fingerprint_factory_work(&mut world.snapshot, &mut world.ledger);
            world
        }

        fn unfingerprinted(project: ProjectWorld, terminals: Vec<TerminalInfo>) -> Self {
            Self {
                config: config(1),
                snapshot: WorldSnapshot { projects: vec![project], terminals, current_hour: 14, now_epoch_secs: 1_000 },
                diff: WorldDiff::default(),
                ledger: LedgerSnapshot::default(),
                overlay: PassOverlay::default(),
            }
        }

        fn view(&self) -> WorldView<'_> {
            WorldView {
                config: &self.config,
                snapshot: &self.snapshot,
                diff: &self.diff,
                ledger: &self.ledger,
                overlay: &self.overlay,
            }
        }

        fn hand_over(&self) -> Vec<Intent> {
            CommentHandover.reconcile(&self.view())
        }
    }

    fn messaged(intent: &Intent) -> Option<(&str, String, &CommentBatch)> {
        match &intent.effect {
            Effect::MessageAgent { terminal, purpose: purpose @ MessagePurpose::Comments { batch, .. } } => {
                Some((terminal.as_str(), purpose.message(), batch))
            }
            Effect::MessageAgent { .. }
            | Effect::MailArchon { .. }
            | Effect::RemoveWorktree { .. }
            | Effect::RecordPause { .. }
            | Effect::PostLintHold { .. }
            | Effect::PostMentionNotice(_)
            | Effect::MailLetter { .. }
            | Effect::LaunchAgent(_)
            | Effect::ClaimIssue { .. }
            | Effect::RemoveIssueLabels { .. }
            | Effect::MoveIssueStage(_)
            | Effect::TriageIssue { .. }
            | Effect::RecheckIssueQuestion { .. }
            | Effect::WithdrawIssueQuestion { .. }
            | Effect::DispatchTriage { .. }
            | Effect::JudgeReview { .. }
            | Effect::PostReviewVerdict { .. }
            | Effect::SkipComment { .. }
            | Effect::RecordStackedBase { .. }
            | Effect::ChangePullRequestBase { .. }
            | Effect::ConcludeHandover
            | Effect::SendSpecToOperator { .. }
            | Effect::WithdrawSpec { .. }
            | Effect::MergePullRequest { .. }
            | Effect::UpdatePullRequestBranch { .. }
            | Effect::NotifyReapprovalNeeded { .. }
            | Effect::RevertReadyStage { .. }
            | Effect::RecordUsageLimit(_)
            | Effect::HoldMessage(_)
            | Effect::AskAboutStall { .. }
            | Effect::EndStall(_)
            | Effect::SendBackStalled { .. }
            | Effect::StopAgent(_) => None,
        }
    }

    fn comment_ids(batch: &CommentBatch) -> Vec<u64> {
        batch.comments.iter().map(|comment| comment.id).collect()
    }

    #[test]
    fn an_inline_review_comment_on_a_passing_pull_request_reaches_its_idle_agent_with_file_and_line() {
        let inline = ForgeComment {
            kind: CommentKind::Inline,
            location: Some(CodeLocation { path: "src/lib.rs".to_owned(), line: Some(42) }),
            body: "Rename this.".to_owned(),
            ..comment(7, CommentTarget::PullRequest(12), 500)
        };
        let world = World::new(
            project(vec![passing_pr(12, ISSUE_86)], vec![checkout(ISSUE_86, ISSUE_86_PATH)], vec![inline]),
            vec![agent("t86", ISSUE_86_PATH, "idle")],
        );

        let intents = world.hand_over();

        assert_eq!(intents.len(), 1, "{intents:?}");
        let (terminal, message, batch) = messaged(&intents[0]).expect("a comment message");
        assert_eq!(terminal, "t86");
        assert_eq!(comment_ids(batch), [7]);
        assert!(message.contains("inline review comment"), "{message}");
        assert!(message.contains("src/lib.rs line 42"), "{message}");
        assert!(message.contains("   > Rename this."), "{message}");
    }

    #[test]
    fn a_live_agent_signs_its_comments_with_the_projects_signature_and_the_model_of_its_terminal() {
        // Setup
        let mut labelled = agent("t86", ISSUE_86_PATH, "idle");
        labelled.labels.insert(MODEL_LABEL.to_owned(), "opus".to_owned());
        let messages = [labelled, agent("t86", ISSUE_86_PATH, "idle")].map(|terminal| {
            let project = ProjectWorld {
                comment_signature: "{{model}} on {{work}}\n".to_owned(),
                ..project(
                    Vec::new(),
                    vec![checkout(ISSUE_86, ISSUE_86_PATH)],
                    vec![comment(3, CommentTarget::Issue(86), 500)],
                )
            };

            // Execute
            let intents = World::new(project, vec![terminal]).hand_over();
            messaged(&intents[0]).expect("a comment message").1
        });

        // Assert
        let marker = "<!-- egregore:agent issue-86 -->";
        assert!(messages[0].contains(&format!("```\nopus on issue-86\n\n{marker}\n```")), "{}", messages[0]);
        assert!(messages[1].contains(&format!("```\n{marker}\n```")), "{}", messages[1]);
    }

    #[test]
    fn a_signature_fills_in_every_placeholder_that_its_template_declares() {
        // Setup
        let template: String = COMMENT_SIGNATURE
            .placeholders()
            .iter()
            .map(|placeholder| format!("{{{{{}}}}} ", placeholder.name))
            .collect();

        // Execute
        let signature = CommentSignature::new(&template, Some("opus"), AgentMarker::for_pull_request(47)).to_string();

        // Assert
        assert_eq!(signature, "opus pr-47\n\n<!-- egregore:agent pr-47 -->");
    }

    #[test]
    fn an_empty_template_or_an_unknown_model_leaves_the_marker_alone() {
        // Setup
        let marker = AgentMarker::for_pull_request(47);
        let sign = |template: &str, model| CommentSignature::new(template, model, marker.clone()).to_string();

        // Execute
        let signatures = [sign(" \n", Some("opus")), sign("Written by {{model}}.", None), sign("Ours.", None)];

        // Assert
        assert_eq!(signatures, [marker.to_string(), marker.to_string(), marker.to_string()]);
    }

    proptest! {
        #[test]
        fn a_marker_finds_its_own_comment_and_not_another_issues_under_any_signature(
            template in "(\\PC|\n|<!--|-->|`|\\{\\{(model|work)\\}\\}){0,12}",
            model in proptest::option::of("\\PC{0,12}"),
            own in 1_u64..200,
            other in 1_u64..200,
        ) {
            // Setup
            prop_assume!(own != other);
            let marker = AgentMarker::for_issue(&IssueId::GitHub(own));
            let signature = CommentSignature::new(&template, model.as_deref(), marker.clone());

            // Execute
            let body = format!("Done.\n\n{signature}");

            // Assert
            prop_assert!(marker.marks(&body));
            prop_assert!(!AgentMarker::for_issue(&IssueId::GitHub(other)).marks(&body));
            prop_assert!(!AgentMarker::for_pull_request(own).marks(&body));
        }
    }

    #[test]
    fn a_comment_on_an_issue_with_an_open_pull_request_reaches_that_pull_requests_agent() {
        let world = World::new(
            project(
                vec![passing_pr(12, ISSUE_86)],
                vec![checkout(ISSUE_86, ISSUE_86_PATH)],
                vec![comment(3, CommentTarget::Issue(86), 500)],
            ),
            vec![agent("t86", ISSUE_86_PATH, "done")],
        );

        let intents = world.hand_over();

        assert_eq!(intents.len(), 1, "{intents:?}");
        let (terminal, message, batch) = messaged(&intents[0]).expect("a comment message");
        assert_eq!(terminal, "t86");
        assert_eq!(batch.work, BranchWork::Issue { issue: IssueId::GitHub(86), pull_request: Some(12) });
        assert!(message.starts_with("New comments on acme/app pull request #12 and issue #86"), "{message}");
    }

    #[test]
    fn a_comment_by_someone_without_write_access_is_skipped_and_reaches_no_agent() {
        let reader = ForgeComment {
            author: "mallory".to_owned(),
            author_can_write: false,
            ..comment(4, CommentTarget::PullRequest(12), 500)
        };
        let world = World::new(
            project(vec![passing_pr(12, ISSUE_86)], vec![checkout(ISSUE_86, ISSUE_86_PATH)], vec![reader.clone()]),
            vec![agent("t86", ISSUE_86_PATH, "idle")],
        );

        let intents = world.hand_over();

        assert_eq!(intents, [Intent::skip_comment(repo(), reader, SkipReason::NoWriteAccess)]);
    }

    #[test]
    fn the_agents_own_marker_is_skipped_while_another_issues_marker_is_handed_over() {
        let own = ForgeComment {
            body: format!("Done.\n\n{}", AgentMarker::for_issue(&IssueId::GitHub(86))),
            ..comment(5, CommentTarget::Issue(86), 500)
        };
        let other = ForgeComment {
            body: format!("See #9.\n\n{}", AgentMarker::for_issue(&IssueId::GitHub(8))),
            ..comment(6, CommentTarget::Issue(86), 501)
        };
        let world = World::new(
            project(Vec::new(), vec![checkout(ISSUE_86, ISSUE_86_PATH)], vec![own.clone(), other]),
            vec![agent("t86", ISSUE_86_PATH, "idle")],
        );

        let intents = world.hand_over();

        assert_eq!(intents.len(), 2, "{intents:?}");
        assert_eq!(intents[0], Intent::skip_comment(repo(), own, SkipReason::OwnComment));
        let (_, _, batch) = messaged(&intents[1]).expect("a comment message");
        assert_eq!(comment_ids(batch), [6]);
    }

    #[test]
    fn two_comments_on_one_branch_make_one_message_oldest_first() {
        let world = World::new(
            project(
                vec![passing_pr(12, ISSUE_86)],
                vec![checkout(ISSUE_86, ISSUE_86_PATH)],
                vec![comment(9, CommentTarget::PullRequest(12), 700), comment(2, CommentTarget::Issue(86), 600)],
            ),
            vec![agent("t86", ISSUE_86_PATH, "idle")],
        );

        let intents = world.hand_over();

        assert_eq!(intents.len(), 1, "{intents:?}");
        let (_, message, batch) = messaged(&intents[0]).expect("a comment message");
        assert_eq!(comment_ids(batch), [2, 9]);
        let (first, second) = (message.find("c/2").expect("comment 2"), message.find("c/9").expect("comment 9"));
        assert!(first < second, "{message}");
    }

    #[test]
    fn a_comment_handed_over_in_an_earlier_pass_is_not_handed_over_again() {
        let handled = comment(1, CommentTarget::PullRequest(12), 500);
        let mut world = World::new(
            project(vec![passing_pr(12, ISSUE_86)], vec![checkout(ISSUE_86, ISSUE_86_PATH)], vec![handled.clone()]),
            vec![agent("t86", ISSUE_86_PATH, "idle")],
        );
        world.ledger.handled_comments = BTreeSet::from([comment_key(&repo(), &handled)]);

        assert_eq!(world.hand_over(), []);
        assert_eq!(world.view().pending_comment_floor(&repo()), None);
    }

    #[test]
    fn a_busy_agent_leaves_its_comment_pending_and_holds_the_comment_cursor_at_it() {
        let world = World::new(
            project(
                vec![passing_pr(12, ISSUE_86)],
                vec![checkout(ISSUE_86, ISSUE_86_PATH)],
                vec![comment(1, CommentTarget::PullRequest(12), 640), comment(2, CommentTarget::PullRequest(12), 620)],
            ),
            vec![agent("t86", ISSUE_86_PATH, "working")],
        );

        assert_eq!(world.hand_over(), []);
        assert_eq!(world.view().pending_comment_floor(&repo()), Some(620));
    }

    #[test]
    fn a_comment_on_a_branch_checked_out_nowhere_launches_nothing_and_leaves_the_slot_for_the_next_comment() {
        // Setup
        let checked_out = checkout(ISSUE_86, ISSUE_86_PATH);
        let comments =
            vec![comment(1, CommentTarget::PullRequest(11), 100), comment(2, CommentTarget::PullRequest(12), 200)];
        let nowhere = branch_fingerprint("hand/fix");
        let marked = OpenPullRequest { body: nowhere.marker(), ..passing_pr(11, "hand/fix") };
        let open_prs = vec![marked, passing_pr(12, ISSUE_86)];
        let mut world = World::new(project(open_prs, vec![checked_out], comments), Vec::new());
        world.ledger.fingerprints.insert((repo(), IssueId::GitHub(11)), nowhere);

        // Execute
        let intents = world.hand_over();

        // Assert
        let [Intent { effect: Effect::LaunchAgent(launch), .. }] = intents.as_slice() else {
            panic!("expected one launch: {intents:?}");
        };
        let LaunchIntent::Comments { batch, .. } = launch.as_ref() else {
            panic!("expected a comment launch: {launch:?}");
        };
        assert_eq!(batch.branch, ISSUE_86);
    }

    #[test]
    fn a_checkout_without_a_live_agent_gets_one_launched_in_it() {
        let world = World::new(
            project(
                Vec::new(),
                vec![checkout(ISSUE_86, ISSUE_86_PATH)],
                vec![comment(1, CommentTarget::Issue(86), 500)],
            ),
            vec![agent("t-shell", ISSUE_86_PATH, "")],
        );

        let intents = world.hand_over();

        assert_eq!(intents.len(), 1, "{intents:?}");
        let Effect::LaunchAgent(launch) = &intents[0].effect else {
            panic!("expected a launch, got {:?}", intents[0].effect);
        };
        let LaunchIntent::Comments { batch, checkout, entry } = launch.as_ref() else {
            panic!("expected a comment launch, got {launch:?}");
        };
        assert_eq!(checkout, &PathBuf::from(ISSUE_86_PATH));
        assert_eq!(entry.harness, "claude");
        assert_eq!(batch.work, BranchWork::Issue { issue: IssueId::GitHub(86), pull_request: None });
    }

    #[test]
    fn an_agent_that_stopped_on_an_error_keeps_its_work_so_its_comments_wait_instead_of_starting_a_second_agent() {
        let world = World::new(
            project(
                Vec::new(),
                vec![checkout(ISSUE_86, ISSUE_86_PATH)],
                vec![comment(1, CommentTarget::Issue(86), 500)],
            ),
            vec![agent("t-err", ISSUE_86_PATH, "error")],
        );

        let intents = world.hand_over();

        assert_eq!(intents, []);
    }

    #[test]
    fn a_comment_on_a_pull_request_without_a_fingerprint_is_skipped_once_and_reaches_no_agent() {
        let world = World::unfingerprinted(
            project(
                vec![passing_pr(12, "feature/by-hand")],
                vec![checkout("feature/by-hand", "/repo")],
                vec![comment(4, CommentTarget::PullRequest(12), 500)],
            ),
            vec![agent("t-hand", "/repo", "idle")],
        );

        let intents = world.hand_over();

        let skipped = comment(4, CommentTarget::PullRequest(12), 500);
        assert_eq!(intents, [Intent::skip_comment(repo(), skipped, SkipReason::NotFactoryWork)]);
    }

    #[test]
    fn comments_whose_branch_is_checked_out_nowhere_wait_and_leave_the_last_slot_to_others() {
        // Setup
        let (gone, open) = ("egregore/issue-85", ISSUE_86);
        let mut world = World::new(
            project(
                Vec::new(),
                vec![checkout(gone, "/repo/.agents/worktrees/issue-85"), checkout(open, ISSUE_86_PATH)],
                vec![comment(1, CommentTarget::Issue(85), 400), comment(2, CommentTarget::Issue(86), 500)],
            ),
            Vec::new(),
        );
        let Observed::Fresh(checkouts) = &mut world.snapshot.projects[0].checkouts else {
            panic!("checkouts");
        };
        checkouts.retain(|checkout| checkout.branch != gone);

        // Execute
        let intents = world.hand_over();

        // Assert
        let [Intent { effect: Effect::LaunchAgent(launch), .. }] = intents.as_slice() else {
            panic!("expected one launch: {intents:?}");
        };
        let LaunchIntent::Comments { batch, .. } = launch.as_ref() else {
            panic!("expected a launch for comments: {launch:?}");
        };
        assert_eq!(batch.branch, open);
    }

    #[test]
    fn a_ready_agent_hears_nothing_of_a_pull_request_carrying_another_fingerprint_on_its_branch() {
        let mut world = World::new(
            project(
                vec![passing_pr(12, ISSUE_86)],
                vec![checkout(ISSUE_86, ISSUE_86_PATH)],
                vec![comment(4, CommentTarget::PullRequest(12), 500)],
            ),
            vec![agent("t86", ISSUE_86_PATH, "idle")],
        );
        let other = Fingerprint::parse("thr-bbbbbb").expect("fingerprint");
        world.ledger.fingerprints.insert((repo(), IssueId::GitHub(99)), other.clone());
        let Observed::Fresh(open_prs) = &mut world.snapshot.projects[0].open_prs else {
            panic!("open pull requests");
        };
        open_prs[0].body = other.marker();

        let intents = world.hand_over();

        assert!(intents.iter().all(|intent| messaged(intent).is_none()), "{intents:?}");
    }

    #[test]
    fn a_checkout_without_a_live_agent_waits_when_no_harness_slot_is_free() {
        let world = World::new(
            project(
                Vec::new(),
                vec![checkout(ISSUE_86, ISSUE_86_PATH)],
                vec![comment(1, CommentTarget::Issue(86), 500)],
            ),
            vec![agent("t-other", "/elsewhere", "working")],
        );

        let intents = world.hand_over();

        assert_eq!(intents, []);
        assert_eq!(world.view().pending_comment_floor(&repo()), Some(500));
    }

    #[test]
    fn an_agent_messaged_earlier_in_the_pass_waits_for_its_comments() {
        let mut world = World::new(
            project(
                Vec::new(),
                vec![checkout(ISSUE_86, ISSUE_86_PATH)],
                vec![comment(1, CommentTarget::Issue(86), 500)],
            ),
            vec![agent("t86", ISSUE_86_PATH, "idle")],
        );
        world.overlay.message_terminal("t86");

        assert_eq!(world.hand_over(), []);
    }

    #[test]
    fn comments_are_watched_on_checked_out_pull_requests_and_issue_branches_whatever_their_labels() {
        let open_prs = [passing_pr(12, ISSUE_86), passing_pr(13, "hand/elsewhere")];
        let checkouts = [
            checkout(ISSUE_86, ISSUE_86_PATH),
            checkout("egregore/issue-90", "/repo/wt-90"),
            checkout("main", "/repo"),
        ];

        let github = watched_targets(&open_prs, &checkouts, TrackerKind::GitHub);
        let linear = watched_targets(&open_prs, &checkouts, TrackerKind::Linear);

        assert_eq!(github, WatchedTargets { pull_requests: vec![12], issues: vec![86, 90] });
        assert_eq!(linear, WatchedTargets { pull_requests: vec![12], issues: Vec::new() });
    }

    #[test]
    fn the_message_names_each_comments_author_kind_link_and_location_and_the_agents_marker() {
        let batch = CommentBatch {
            repo: repo(),
            branch: "hand/fix".to_owned(),
            work: BranchWork::PullRequest(12),
            title: "Fix 12".to_owned(),
            comments: vec![
                ForgeComment {
                    kind: CommentKind::Review,
                    body: "Two things.\n\nFirst, tests.".to_owned(),
                    ..comment(1, CommentTarget::PullRequest(12), 500)
                },
                ForgeComment {
                    kind: CommentKind::Inline,
                    author: "alice".to_owned(),
                    location: Some(CodeLocation { path: "src/main.rs".to_owned(), line: None }),
                    ..comment(2, CommentTarget::PullRequest(12), 501)
                },
            ],
            fingerprint: branch_fingerprint(ISSUE_86),
        };
        let signature = CommentSignature::new("Written by {{model}}.\n", Some("opus"), batch.work.marker());

        let message = format_comment_message(&batch, &signature);

        assert_eq!(
            message,
            "New comments on acme/app pull request #12, oldest first. Address each one, reply on the forge where a \
             reply helps, and end every comment you post on the forge with this text:\n\n\
             ```\nWritten by opus.\n\n<!-- egregore:agent pr-12 -->\n```\n\n\
             1. xarillian, review, https://forge.example/acme/app/c/1\n   > Two things.\n   >\n   > First, tests.\n\n\
             2. alice, inline review comment, https://forge.example/acme/app/c/2, src/main.rs\n   > Comment 2"
        );
    }

    #[test]
    fn an_agent_works_for_its_branchs_issue_and_otherwise_for_its_pull_request() {
        let issues = [linear_issue("ENG-12", "eng-12-flags")];

        let numbered = BranchWork::on_branch(ISSUE_86, &[], TrackerKind::GitHub, 40);
        let hinted = BranchWork::on_branch("eng-12-flags", &issues, TrackerKind::Linear, 41);
        let by_hand = BranchWork::on_branch("hand/fix", &issues, TrackerKind::GitHub, 42);
        let numbered_on_linear = BranchWork::on_branch(ISSUE_86, &issues, TrackerKind::Linear, 43);

        assert_eq!(numbered.marker().to_string(), "<!-- egregore:agent issue-86 -->");
        assert_eq!(hinted.marker().to_string(), "<!-- egregore:agent issue-ENG-12 -->");
        assert_eq!(by_hand.marker().to_string(), "<!-- egregore:agent pr-42 -->");
        assert_eq!(numbered_on_linear.marker(), AgentMarker::for_pull_request(43));
    }

    #[test]
    fn a_marker_matches_only_its_own_issue() {
        let marker = AgentMarker::for_issue(&IssueId::GitLab(8));

        assert!(marker.marks("Done.\n<!-- egregore:agent issue-8 -->"));
        assert!(!marker.marks("Done.\n<!-- egregore:agent issue-86 -->"));
        assert!(!marker.marks("Done."));
    }

    #[test]
    fn a_comment_key_names_the_repository_the_comment_kind_and_the_id() {
        let review = ForgeComment { kind: CommentKind::Review, ..comment(77, CommentTarget::PullRequest(12), 500) };

        let key = comment_key(&repo(), &review);

        assert_eq!(
            (key.kind, key.subject.as_str(), key.event.as_str()),
            (EffectKind::Comment, "acme/app review", "77")
        );
    }

    #[test]
    fn a_comment_for_an_idle_agent_on_a_full_harness_is_held_and_stays_unhandled() {
        let world = World::new(
            project(
                vec![passing_pr(12, ISSUE_86)],
                vec![checkout(ISSUE_86, ISSUE_86_PATH)],
                vec![comment(7, CommentTarget::PullRequest(12), 500)],
            ),
            vec![agent("t86", ISSUE_86_PATH, "idle"), agent("t9", "/repo/.agents/worktrees/issue-9", "working")],
        );

        let intents = world.hand_over();

        let effects: Vec<&Effect> = intents.iter().map(|intent| &intent.effect).collect();
        let held = Effect::HoldMessage(HeldMessage {
            terminal: "t86".to_owned(),
            about: "1 comment on pull request #12 and issue #86".to_owned(),
            reason: "no free claude slot (1 of 1 held)".to_owned(),
        });
        assert_eq!(effects, [&held]);
        assert_eq!(world.view().pending_comment_floor(&repo()), Some(500));
    }

    #[test]
    fn comments_on_an_issue_awaiting_its_implementing_agent_wait_even_beside_its_done_spec_agent() {
        let mut world = World::new(
            project(
                Vec::new(),
                vec![checkout(ISSUE_86, ISSUE_86_PATH)],
                vec![comment(3, CommentTarget::Issue(86), 500)],
            ),
            vec![agent("t86", ISSUE_86_PATH, "done")],
        );
        world.ledger.awaiting_handover.insert(
            (repo(), IssueId::GitHub(86)),
            SubmittedSpec { episode: 1, revision: 1, review: SpecReview::WithAeon, delivered: BTreeSet::new() },
        );

        let intents = world.hand_over();

        assert!(intents.is_empty(), "{intents:?}");
    }
}

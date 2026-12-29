//! Merges each project's oldest passing pull request once its head is built on the default branch tip, and brings the
//! default branch into a factory pull request that has fallen behind.
//!
//! The forge updates a behind branch asynchronously, so the updated pull request waits for CI and `Review triage` on
//! its new head before it can merge. Once a later pass sees that head, the agent on the branch hears of the update, so
//! it pulls before it pushes again.

use crate::config::ForgeKind;
use crate::daemon::effect::{EffectKey, EffectKind, Intent, MessagePurpose, pr_subject};
use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::lint_gate::{lints_clear, lints_passed};
use crate::daemon::reconciler::Reconciler;
use crate::daemon::slots::Slots;
use crate::daemon::work_state::Condition;
use crate::daemon::world::{LintRequirement, MergeState, ProjectWorld, WorldView};
use crate::ports::{Approval, BranchUpdate, HeadCi, MergeBasis, Mergeability, OpenPullRequest, RepoId, StatusVerdict};
use crate::template::fill;

/// A requirement a pull request does not meet yet before it can merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MergeHold {
    /// It targets another branch than the default one.
    Base,
    /// Neither a trusted passing `Review triage` status nor the maintainer's approval covers its head.
    ReviewTriage,
    /// Its lints have not passed and no approval of its head clears them.
    Lints,
    /// CI has not passed on its head.
    Ci,
    /// A review thread waits for an answer.
    UnresolvedThreads,
    /// The forge does not report that it merges cleanly.
    Mergeability,
}

/// Returns each requirement `pr` still misses before it may merge into `default_branch` once its head is built on the
/// tip.
///
/// CI is checked apart from review triage because maintainer approval passes review triage without checking CI.
#[must_use]
pub(crate) fn merge_holds(
    pr: &OpenPullRequest,
    default_branch: &str,
    forge: ForgeKind,
    maintainer: &str,
    lints: LintRequirement,
) -> Vec<MergeHold> {
    let triaged =
        pr.review_triage.as_ref().is_some_and(|v| v.passed() && v.is_trusted_triage_status(forge, maintainer));
    [
        (MergeHold::Base, pr.base_ref != default_branch),
        (MergeHold::ReviewTriage, !triaged && !pr.approval.is_maintainer()),
        (MergeHold::Lints, !lints_clear(pr, forge, maintainer, lints)),
        (MergeHold::Ci, pr.ci != HeadCi::Passed),
        (MergeHold::UnresolvedThreads, pr.unresolved_threads),
        (MergeHold::Mergeability, pr.mergeable != Mergeability::Clean),
    ]
    .into_iter()
    .filter_map(|(hold, missed)| missed.then_some(hold))
    .collect()
}

/// Returns whether `pr` misses none of the requirements `merge_holds` checks.
#[must_use]
pub fn is_merge_candidate(
    pr: &OpenPullRequest,
    default_branch: &str,
    forge: ForgeKind,
    maintainer: &str,
    lints: LintRequirement,
) -> bool {
    merge_holds(pr, default_branch, forge, maintainer, lints).is_empty()
}

/// Returns what keeps `project`'s merge queue from acting on any pull request: `auto_merge` is off, or the default
/// branch is not green.
pub(crate) fn queue_hold(project: &ProjectWorld) -> Option<Condition> {
    if project.auto_merge.merge_method().is_none() {
        return Some(Condition::MergeByHand);
    }
    (!project.is_default_branch_green()).then_some(Condition::DefaultBranchRed)
}

/// Returns the key recording that the agent on pull request `pr_number` heard of the update from `old_head_sha`.
#[must_use]
pub fn notice_key(repo: &RepoId, pr_number: u64, old_head_sha: &str) -> EffectKey {
    EffectKey {
        kind: EffectKind::BranchUpdateNotice,
        subject: pr_subject(repo, pr_number),
        event: format!("from {old_head_sha}"),
    }
}

/// Branch update that has landed, for the agent on the branch to hear of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchUpdateNotice {
    pub repo: RepoId,
    /// Forge that brought the default branch in: GitHub merges it into the branch, and GitLab rebases the branch.
    pub forge: ForgeKind,
    pub pr_number: u64,
    pub head_ref: String,
    pub default_branch: String,
    pub old_head_sha: String,
    pub new_head_sha: String,
}

/// Formats the single-line message telling an agent that the default branch came into its branch.
///
/// The pull it asks for matches what the forge did. After GitHub merges the default branch in, the agent merges too.
/// GitLab rebases the branch, which rewrites its commits, so the agent rebases its own onto them: merging would
/// duplicate every rebased commit.
#[must_use]
pub fn format_branch_update_message(notice: &BranchUpdateNotice) -> String {
    let BranchUpdateNotice { repo, forge, pr_number, head_ref, default_branch, old_head_sha, new_head_sha } = notice;
    let pull = match forge {
        ForgeKind::GitHub | ForgeKind::Forgejo => "git pull --no-rebase",
        ForgeKind::GitLab => "git pull --rebase",
    };
    fill(
        BRANCH_UPDATE_MESSAGE,
        &[
            ("default_branch", default_branch),
            ("head_ref", head_ref),
            ("repo", &repo.to_string()),
            ("pr_number", &pr_number.to_string()),
            ("old_head_sha", old_head_sha),
            ("new_head_sha", new_head_sha),
            ("pull", pull),
        ],
    )
}

const BRANCH_UPDATE_MESSAGE: &str = include_str!("prompts/branch_update_message.md").trim_ascii_end();

/// Merges or updates one pull request per project each pass, and tells agents of the branch updates that landed.
#[derive(Debug, Clone, Copy, Default)]
pub struct MergeQueue;

impl Reconciler for MergeQueue {
    fn name(&self) -> &'static str {
        "merge queue"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut slots = Slots::from_world(world);
        let mut intents = Vec::new();
        for project in &world.snapshot.projects {
            intents.extend(next_step(world, project));
            intents.extend(update_notices(world, &mut slots, project));
        }
        intents
    }
}

/// Merges the oldest pull request the queue can act on when its head is built on the default branch tip, and
/// otherwise brings the tip into it. Neither happens unless default-branch CI reads green: dispatch logs the pause for
/// a red branch.
fn next_step(world: &WorldView<'_>, project: &ProjectWorld) -> Option<Intent> {
    if queue_hold(project).is_some() {
        return None;
    }
    let method = project.auto_merge.merge_method()?;
    let merge_state = project.merge_state.as_ref()?;
    let in_flight = world.pending_branch_updates(&project.repo);
    let next = oldest_actionable(project, merge_state, in_flight)?;
    let repo = project.repo.clone();
    let head_sha = next.head_sha.clone();
    if merge_state.current.contains(&next.number) {
        let untriaged =
            next.approval.is_maintainer() && !next.review_triage.as_ref().is_some_and(StatusVerdict::passed);
        let unlinted = !lints_passed(next, project.forge, &project.maintainer, project.lints);
        let basis = if untriaged || unlinted { MergeBasis::MaintainerApproval } else { MergeBasis::ReviewTriage };
        Some(Intent::merge_pull_request(repo, next.number, head_sha, method, basis))
    } else {
        let prior = if next.review_triage.as_ref().is_some_and(StatusVerdict::is_maintainer_approval) {
            Approval::Maintainer
        } else {
            Approval::None
        };
        Some(Intent::update_branch(repo, next.number, head_sha, merge_state.default_tip.clone(), prior))
    }
}

/// Returns the lowest-numbered clean candidate that is built on the default branch tip, or that egregore can update
/// because the factory owns its branch.
///
/// A conflicting candidate goes to conflict hand-over, one whose mergeability is unknown or blocked waits, an external
/// one that fell behind waits for its contributor, and one whose update to this tip the forge has yet to apply waits for
/// it, so none of them holds back the rest. An update that never lands is retried once the tip moves.
fn oldest_actionable<'a>(
    project: &'a ProjectWorld,
    merge_state: &MergeState,
    in_flight: &[BranchUpdate],
) -> Option<&'a OpenPullRequest> {
    let open_prs = project.open_prs.as_ref()?;
    // Without the worktrees, the queue cannot tell a factory pull request from an external one.
    project.worktrees.as_ref()?;
    let factory = project.factory_pull_requests();
    let updatable = |pr: &OpenPullRequest| factory.iter().any(|owned| owned.number == pr.number);
    open_prs
        .iter()
        .filter(|pr| is_merge_candidate(pr, &project.default_branch, project.forge, &project.maintainer, project.lints))
        .filter(|pr| merge_state.current.contains(&pr.number) || updatable(pr))
        .filter(|pr| !awaits_update(pr, &merge_state.default_tip, in_flight))
        .min_by_key(|pr| pr.number)
}

fn awaits_update(pr: &OpenPullRequest, default_tip: &str, in_flight: &[BranchUpdate]) -> bool {
    in_flight.iter().any(|update| {
        update.pr_number == pr.number && update.old_head_sha == pr.head_sha && update.default_tip_sha == default_tip
    })
}

/// Tells the agent carrying each updated pull request's fingerprint once the new head shows and the agent has a slot.
/// A busy agent, or one without a slot, hears on a later pass. With no live agent, or no fingerprint, the notice
/// concludes unsent, so an agent started later never hears of an update it already has.
fn update_notices(world: &WorldView<'_>, slots: &mut Slots, project: &ProjectWorld) -> Vec<Intent> {
    let Some(open_prs) = project.open_prs.as_ref() else {
        return Vec::new();
    };
    let mut intents = Vec::new();
    for update in world.pending_branch_updates(&project.repo) {
        let Some(pr) = open_prs.iter().find(|pr| update.has_landed_on(pr)) else {
            continue;
        };
        if update.prior_approval.is_maintainer() {
            intents.push(Intent::notify_reapproval_needed(
                project.repo.clone(),
                pr.number,
                update.old_head_sha.clone(),
                pr.head_sha.clone(),
            ));
        }
        let notice = landed_notice(project, pr, update);
        match world.pr_agent(&project.repo, pr) {
            ImplementingAgent::Ready(terminal) => {
                intents.push(slots.deliver(world, terminal, MessagePurpose::BranchUpdated(Box::new(notice))));
            }
            ImplementingAgent::Absent => intents.push(Intent::conclude_branch_update(&notice)),
            // An agent stopped on an error still owns the branch, so it hears once the maintainer resumes it.
            ImplementingAgent::Busy | ImplementingAgent::Errored(_) => {}
        }
    }
    intents
}

fn landed_notice(project: &ProjectWorld, pr: &OpenPullRequest, update: &BranchUpdate) -> BranchUpdateNotice {
    BranchUpdateNotice {
        repo: project.repo.clone(),
        forge: project.forge,
        pr_number: pr.number,
        head_ref: pr.head_ref.clone(),
        default_branch: project.default_branch.clone(),
        old_head_sha: update.old_head_sha.clone(),
        new_head_sha: pr.head_sha.clone(),
    }
}

#[cfg(test)]
mod tests {
    use crate::config::ReviewRuns;
    use crate::daemon::world::HeadReview;
    use crate::daemon::world::LintRequirement;
    use crate::ports::StatusSource;
    use proptest::prelude::*;
    use proptest::sample::select;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::{BranchUpdateNotice, MergeQueue, format_branch_update_message, notice_key};
    use crate::config::{AutoMergeMode, ForgeKind, MergeMethod, TrackerKind};
    use crate::daemon::DaemonConfig;
    use crate::daemon::effect::{Effect, EffectKind, Intent, MessagePurpose};
    use crate::daemon::reconciler::Reconciler;
    use crate::daemon::slots::{HoldReason, SlotUse};
    use crate::daemon::world::testing::fingerprint_factory_work;
    use crate::daemon::world::{
        HARNESS_LABEL, LedgerSnapshot, MergeState, Observed, PassOverlay, ProjectWorld, REPO_LABEL, SourceFailure,
        WorktreeState, WorldDiff, WorldSnapshot, WorldView,
    };
    use crate::ports::{
        Approval, BranchUpdate, Checkout, CiFailure, HeadCi, MergeBasis, Mergeability, OpenPullRequest,
        PullRequestBranchState, RepoId, StatusVerdict, TerminalActivity, TerminalInfo,
    };

    const TIP: &str = "tip-sha";
    const RED_RUN: &str = "https://ci.example/runs/9";

    fn repo() -> RepoId {
        RepoId::parse("acme/app").expect("repo")
    }

    fn worktree_path(number: u64) -> PathBuf {
        PathBuf::from(format!("/repo/.agents/worktrees/issue-{number}"))
    }

    /// Factory pull request that passed review triage, targets `main`, and merges cleanly.
    fn candidate(number: u64) -> OpenPullRequest {
        OpenPullRequest {
            lints: None,
            number,
            approval: crate::ports::Approval::None,
            title: format!("Fix {number}"),
            head_sha: format!("sha-{number}"),
            head_ref: format!("egregore/issue-{number}"),
            base_ref: "main".to_owned(),
            labels: Vec::new(),
            ci: HeadCi::Passed,
            review_triage: Some(StatusVerdict {
                state: "success".to_owned(),
                description: "Pass".to_owned(),
                source: StatusSource::Forge(Some("github-actions[bot]".to_owned())),
            }),
            body: String::new(),
            label_actors: Vec::new(),
            mergeable: Mergeability::Clean,
            unresolved_threads: false,
        }
    }

    /// Candidate from a contributor's fork, whose branch has no worktree here.
    fn external(number: u64) -> OpenPullRequest {
        OpenPullRequest { head_ref: format!("contributor/fix-{number}"), ..candidate(number) }
    }

    fn worktree(pr: &OpenPullRequest) -> WorktreeState {
        WorktreeState {
            worktree: Checkout {
                path: worktree_path(pr.number),
                branch: pr.head_ref.clone(),
                head: pr.head_sha.clone(),
                fingerprint: None,
            },
            pull_request: PullRequestBranchState::Open,
            dirty: false,
        }
    }

    /// Squash-merging project whose default branch is green, with a worktree for every `egregore/` branch and
    /// `current` naming the candidates built on the tip.
    fn project(open_prs: Vec<OpenPullRequest>, current: &[u64]) -> ProjectWorld {
        let worktrees: Vec<WorktreeState> =
            open_prs.iter().filter(|pr| pr.head_ref.starts_with("egregore/")).map(worktree).collect();
        let checkouts = worktrees.iter().map(|state| state.worktree.clone()).collect();
        ProjectWorld {
            lint_reports: Observed::Fresh(Default::default()),
            lints: LintRequirement::NotRequired,
            repo: repo(),
            spec_enabled: false,
            ci: crate::config::CiConfig::default(),
            triage_on_fail: crate::config::TriageOnFail::default(),
            auto_merge: AutoMergeMode::Squash,
            default_branch: "main".to_owned(),
            forge: crate::config::ForgeKind::GitHub,
            tracker: TrackerKind::GitHub,
            maintainer: "acme".to_owned(),
            default_branch_failure: Observed::Fresh(None),
            issues: Observed::Fresh(Vec::new()),
            closed_issues: Observed::Fresh(Vec::new()),
            open_prs: Observed::Fresh(open_prs),
            closed_prs: Observed::Fresh(Vec::new()),
            worktrees: Observed::Fresh(worktrees),
            checkouts: Observed::Fresh(checkouts),
            comments: Observed::Fresh(Vec::new()),
            stacked_prs: Observed::Skipped,
            merge_state: Observed::Fresh(MergeState {
                default_tip: TIP.to_owned(),
                current: current.iter().copied().collect(),
            }),
            failed_runs: Observed::Skipped,
            review_runs: ReviewRuns::Ci,
            head_reviews: Observed::Skipped,
            triage_statuses: Observed::Skipped,
        }
    }

    fn agent(number: u64, status: &str) -> TerminalInfo {
        TerminalInfo {
            address: format!("t{number}"),
            name: Some(format!("issue-{number}")),
            cwd: worktree_path(number),
            status_state: status.to_owned(),
            labels: BTreeMap::from([
                (HARNESS_LABEL.to_owned(), "claude".to_owned()),
                (REPO_LABEL.to_owned(), repo().to_string()),
            ]),
            activity: TerminalActivity::default(),
        }
    }

    fn queue(project: ProjectWorld, terminals: Vec<TerminalInfo>, ledger: &LedgerSnapshot) -> Vec<Intent> {
        queue_with("", project, terminals, ledger)
    }

    fn queue_with(
        config: &str,
        project: ProjectWorld,
        terminals: Vec<TerminalInfo>,
        ledger: &LedgerSnapshot,
    ) -> Vec<Intent> {
        let mut snapshot =
            WorldSnapshot { projects: vec![project], terminals, current_hour: 14, now_epoch_secs: 1_000 };
        let mut ledger = ledger.clone();
        fingerprint_factory_work(&mut snapshot, &mut ledger);
        run_queue(config, &snapshot, &ledger)
    }

    fn run_queue(config: &str, snapshot: &WorldSnapshot, ledger: &LedgerSnapshot) -> Vec<Intent> {
        let config = DaemonConfig::parse(config).expect("config");
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        let view = WorldView { config: &config, snapshot, diff: &diff, ledger, overlay: &overlay };
        MergeQueue.reconcile(&view)
    }

    fn step(project: ProjectWorld) -> Vec<Intent> {
        queue(project, Vec::new(), &LedgerSnapshot::default())
    }

    fn merge(number: u64) -> Intent {
        Intent::merge_pull_request(
            repo(),
            number,
            format!("sha-{number}"),
            MergeMethod::Squash,
            MergeBasis::ReviewTriage,
        )
    }

    fn update(number: u64) -> Intent {
        Intent::update_branch(repo(), number, format!("sha-{number}"), TIP.to_owned(), Approval::None)
    }

    #[test]
    fn a_candidate_built_on_the_default_branch_tip_merges_at_its_head_by_the_configured_method() {
        let intents = step(project(vec![candidate(7)], &[7]));

        assert_eq!(intents, [merge(7)]);
        assert_eq!(
            intents[0].effect,
            Effect::MergePullRequest {
                pr_number: 7,
                head_sha: "sha-7".to_owned(),
                method: MergeMethod::Squash,
                basis: MergeBasis::ReviewTriage,
            }
        );
        let key = intents[0].key.as_ref().expect("a merge is keyed");
        assert_eq!((key.kind, key.event.as_str()), (EffectKind::Merge, "sha-7"));
    }

    #[test]
    fn a_factory_candidate_behind_the_tip_gets_the_tip_merged_in_and_does_not_merge() {
        let intents = step(project(vec![candidate(7)], &[]));

        assert_eq!(intents, [update(7)]);
        assert_eq!(
            intents[0].effect,
            Effect::UpdatePullRequestBranch {
                pr_number: 7,
                head_sha: "sha-7".to_owned(),
                default_tip: TIP.to_owned(),
                prior_approval: Approval::None,
            }
        );
        let key = intents[0].key.as_ref().expect("an update is keyed");
        assert_eq!((key.kind, key.event.as_str()), (EffectKind::UpdateBranch, "sha-7 onto tip-sha"));
    }

    #[test]
    fn only_the_oldest_candidate_acts_and_the_rest_wait_for_later_passes() {
        let intents = step(project(vec![candidate(7), candidate(5), candidate(9)], &[7, 9]));

        assert_eq!(intents, [update(5)]);
    }

    #[test]
    fn a_red_default_branch_merges_and_updates_nothing() {
        let red = ProjectWorld {
            default_branch_failure: Observed::Fresh(Some(RED_RUN.to_owned())),
            ..project(vec![candidate(5), candidate(7)], &[7])
        };

        assert_eq!(step(red), []);
    }

    #[test]
    fn an_unread_default_branch_merges_and_updates_nothing() {
        let failure = SourceFailure { call: "read default branch CI", message: "timeout".to_owned() };
        let unread =
            ProjectWorld { default_branch_failure: Observed::Failed(failure), ..project(vec![candidate(7)], &[7]) };

        assert_eq!(step(unread), []);
    }

    #[test]
    fn a_red_default_branch_logs_nothing_when_no_candidate_could_act() {
        let red = ProjectWorld {
            default_branch_failure: Observed::Fresh(Some(RED_RUN.to_owned())),
            ..project(vec![OpenPullRequest { review_triage: None, ..candidate(7) }], &[])
        };

        assert_eq!(step(red), []);
    }

    #[test]
    fn auto_merge_off_turns_the_queue_off_for_the_project() {
        let off = ProjectWorld { auto_merge: AutoMergeMode::Off, ..project(vec![candidate(5), candidate(7)], &[7]) };

        assert_eq!(step(off), []);
    }

    #[test]
    fn unread_worktrees_or_merge_state_leave_the_project_alone() {
        let no_worktrees = ProjectWorld { worktrees: Observed::Skipped, ..project(vec![candidate(7)], &[7]) };
        let no_merge_state = ProjectWorld { merge_state: Observed::Skipped, ..project(vec![candidate(7)], &[7]) };

        assert_eq!(step(no_worktrees), []);
        assert_eq!(step(no_merge_state), []);
    }

    #[test]
    fn an_approved_pull_request_whose_head_ci_failed_or_is_unfinished_neither_merges_nor_updates() {
        let approved = StatusVerdict {
            state: "success".to_owned(),
            description: "Approved by the maintainer".to_owned(),
            source: StatusSource::Forge(Some("github-actions[bot]".to_owned())),
        };
        let failed = HeadCi::Failed(CiFailure {
            workflow_name: "CI".to_owned(),
            run_url: "https://ci.example/7".to_owned(),
            run_id: None,
            failed_at_epoch_secs: 0,
            has_newer_run: false,
        });

        for ci in [failed, HeadCi::Unfinished] {
            let red = OpenPullRequest { review_triage: Some(approved.clone()), ci: ci.clone(), ..candidate(7) };

            assert_eq!(step(project(vec![red.clone()], &[7])), [], "{ci:?} on a head at the tip");
            assert_eq!(step(project(vec![red], &[])), [], "{ci:?} on a head behind the tip");
        }
    }

    #[test]
    fn a_github_review_triage_status_not_created_by_actions_is_ignored() {
        let spoofed = OpenPullRequest {
            review_triage: Some(StatusVerdict {
                state: "success".to_owned(),
                description: "Approved by the maintainer".to_owned(),
                source: StatusSource::Forge(Some("egregore-servitor[bot]".to_owned())),
            }),
            ..candidate(5)
        };
        let missing_creator = OpenPullRequest {
            review_triage: Some(StatusVerdict {
                state: "success".to_owned(),
                description: "Pass".to_owned(),
                source: StatusSource::Forge(None),
            }),
            ..candidate(6)
        };

        assert_eq!(step(project(vec![spoofed, missing_creator, candidate(7)], &[5, 6, 7])), [merge(7)]);
    }

    #[test]
    fn updating_an_approved_branch_records_its_approval_and_requests_reapproval_when_new_head_lands() {
        let approved = OpenPullRequest {
            review_triage: Some(StatusVerdict {
                state: "success".to_owned(),
                description: "Approved by the maintainer".to_owned(),
                source: StatusSource::Forge(Some("github-actions[bot]".to_owned())),
            }),
            ..candidate(7)
        };
        let intents = step(project(vec![approved], &[]));
        assert_eq!(
            intents,
            [Intent::update_branch(repo(), 7, "sha-7".to_owned(), TIP.to_owned(), Approval::Maintainer)]
        );

        let approved_update = BranchUpdate {
            pr_number: 7,
            old_head_sha: "sha-old".to_owned(),
            default_tip_sha: TIP.to_owned(),
            updated_at: 900,
            prior_approval: Approval::Maintainer,
        };
        let ledger = LedgerSnapshot {
            pending_branch_updates: BTreeMap::from([(repo(), vec![approved_update])]),
            ..LedgerSnapshot::default()
        };
        let landed = queue(awaiting_ci(vec![candidate(7)]), vec![agent(7, "idle")], &ledger);
        assert_eq!(
            landed,
            [
                Intent::notify_reapproval_needed(repo(), 7, "sha-old".to_owned(), "sha-7".to_owned()),
                Intent::message_agent(MessagePurpose::BranchUpdated(Box::new(notice())), "t7".to_owned()),
            ]
        );
    }

    #[test]
    fn held_pending_unchecked_blocked_conflicting_and_discussed_pull_requests_are_skipped_for_the_next_oldest() {
        let verdict = |state: &str| {
            Some(StatusVerdict {
                state: state.to_owned(),
                description: String::new(),
                source: StatusSource::Forge(Some("github-actions[bot]".to_owned())),
            })
        };
        let skipped = [
            OpenPullRequest { review_triage: verdict("failure"), ..candidate(5) },
            OpenPullRequest { review_triage: verdict("pending"), ..candidate(5) },
            OpenPullRequest { review_triage: None, ..candidate(5) },
            OpenPullRequest { mergeable: Mergeability::Unknown, ..candidate(5) },
            OpenPullRequest { mergeable: Mergeability::Blocked, ..candidate(5) },
            OpenPullRequest { mergeable: Mergeability::Conflicting, ..candidate(5) },
            OpenPullRequest { unresolved_threads: true, ..candidate(5) },
            OpenPullRequest { base_ref: "egregore/issue-3".to_owned(), ..candidate(5) },
        ];

        for pr in skipped {
            let intents = step(project(vec![pr.clone(), candidate(7)], &[5, 7]));

            assert_eq!(intents, [merge(7)], "{pr:?}");
        }
    }

    #[test]
    fn an_external_candidate_merges_only_when_already_built_on_the_tip() {
        let behind = step(project(vec![external(5), candidate(7)], &[7]));
        let current = step(project(vec![external(5), candidate(7)], &[5, 7]));

        assert_eq!(behind, [merge(7)]);
        assert_eq!(current, [merge(5)]);
    }

    #[test]
    fn a_candidate_whose_update_to_this_tip_has_not_landed_lets_the_next_oldest_act() {
        let open_prs = vec![candidate(5), candidate(7)];

        let in_flight = queue(project(open_prs.clone(), &[7]), Vec::new(), &pending(5, "sha-5"));
        let onto_an_older_tip = queue(project(open_prs, &[7]), Vec::new(), &pending_onto(5, "sha-5", "old-tip"));

        assert_eq!(in_flight, [merge(7)]);
        assert_eq!(onto_an_older_tip, [update(5)]);
    }

    fn pending(number: u64, old_head_sha: &str) -> LedgerSnapshot {
        pending_onto(number, old_head_sha, TIP)
    }

    fn pending_onto(number: u64, old_head_sha: &str, default_tip: &str) -> LedgerSnapshot {
        let update = BranchUpdate {
            pr_number: number,
            old_head_sha: old_head_sha.to_owned(),
            default_tip_sha: default_tip.to_owned(),
            updated_at: 900,
            prior_approval: Approval::None,
        };
        LedgerSnapshot { pending_branch_updates: BTreeMap::from([(repo(), vec![update])]), ..LedgerSnapshot::default() }
    }

    fn notice() -> BranchUpdateNotice {
        BranchUpdateNotice {
            repo: repo(),
            forge: ForgeKind::GitHub,
            pr_number: 7,
            head_ref: "egregore/issue-7".to_owned(),
            default_branch: "main".to_owned(),
            old_head_sha: "sha-old".to_owned(),
            new_head_sha: "sha-7".to_owned(),
        }
    }

    /// Off, so the notices are all the queue does.
    fn awaiting_ci(open_prs: Vec<OpenPullRequest>) -> ProjectWorld {
        ProjectWorld { auto_merge: AutoMergeMode::Off, ..project(open_prs, &[]) }
    }

    #[test]
    fn a_ready_agent_hears_once_the_updated_head_shows() {
        let intents = queue(awaiting_ci(vec![candidate(7)]), vec![agent(7, "idle")], &pending(7, "sha-old"));

        assert_eq!(
            intents,
            [Intent::message_agent(MessagePurpose::BranchUpdated(Box::new(notice())), "t7".to_owned())]
        );
        assert_eq!(intents[0].key, Some(notice_key(&repo(), 7, "sha-old")));
    }

    #[test]
    fn an_idle_agent_whose_harness_has_no_free_slot_hears_of_the_update_on_a_later_pass() {
        // Setup
        let one_slot = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n";
        let terminals = vec![agent(7, "idle"), agent(9, "working")];

        // Execute
        let intents = queue_with(one_slot, awaiting_ci(vec![candidate(7)]), terminals, &pending(7, "sha-old"));

        // Assert
        let full =
            HoldReason::HarnessFull { harness: "claude".to_owned(), slots: SlotUse { held: 1, planned: 0, limit: 1 } };
        let purpose = MessagePurpose::BranchUpdated(Box::new(notice()));
        assert_eq!(intents, [Intent::hold_message("t7", &purpose, &full)]);
        assert_eq!(intents[0].key, None, "a held notice records nothing, so the next pass tries again");
    }

    #[test]
    fn a_busy_agent_hears_of_the_update_on_a_later_pass() {
        let intents = queue(awaiting_ci(vec![candidate(7)]), vec![agent(7, "working")], &pending(7, "sha-old"));

        assert_eq!(intents, []);
    }

    #[test]
    fn an_agent_stopped_on_an_error_hears_of_the_update_once_it_is_resumed() {
        let stopped = queue(awaiting_ci(vec![candidate(7)]), vec![agent(7, "error")], &pending(7, "sha-old"));
        let resumed = queue(awaiting_ci(vec![candidate(7)]), vec![agent(7, "idle")], &pending(7, "sha-old"));

        assert_eq!(stopped, []);
        assert_eq!(
            resumed,
            [Intent::message_agent(MessagePurpose::BranchUpdated(Box::new(notice())), "t7".to_owned())]
        );
    }

    #[test]
    fn with_no_live_agent_the_update_concludes_without_a_message() {
        let intents = queue(awaiting_ci(vec![candidate(7)]), Vec::new(), &pending(7, "sha-old"));

        assert_eq!(intents, [Intent::conclude_branch_update(&notice())]);
        assert_eq!(intents[0].effect, Effect::ConcludeHandover);
        assert_eq!(intents[0].key, Some(notice_key(&repo(), 7, "sha-old")));
    }

    #[test]
    fn an_update_to_a_pull_request_without_a_fingerprint_concludes_without_telling_the_agent_on_its_branch() {
        let snapshot = WorldSnapshot {
            projects: vec![awaiting_ci(vec![candidate(7)])],
            terminals: vec![agent(7, "idle")],
            current_hour: 14,
            now_epoch_secs: 1_000,
        };

        let intents = run_queue("", &snapshot, &pending(7, "sha-old"));

        assert_eq!(intents, [Intent::conclude_branch_update(&notice())]);
    }

    #[test]
    fn the_notice_waits_while_the_forge_has_not_moved_the_head() {
        let intents = queue(awaiting_ci(vec![candidate(7)]), vec![agent(7, "idle")], &pending(7, "sha-7"));

        assert_eq!(intents, []);
    }

    #[test]
    fn after_a_github_branch_update_the_message_names_the_pull_request_both_heads_and_a_merging_pull() {
        let message = format_branch_update_message(&notice());

        assert_eq!(
            message,
            "egregore brought `main` into branch `egregore/issue-7` of acme/app pull request #7, moving its head from \
             sha-old to sha-7. Run `git pull --no-rebase` on `egregore/issue-7` before you push again."
        );
    }

    #[test]
    fn after_a_gitlab_rebase_the_message_asks_for_a_rebasing_pull() {
        let rebased = BranchUpdateNotice { forge: ForgeKind::GitLab, ..notice() };

        let message = format_branch_update_message(&rebased);

        assert_eq!(
            message,
            "egregore brought `main` into branch `egregore/issue-7` of acme/app pull request #7, moving its head from \
             sha-old to sha-7. Run `git pull --rebase` on `egregore/issue-7` before you push again."
        );
    }
    #[test]
    fn a_maintainer_approval_merges_without_a_triage_verdict() {
        // Setup
        let approved = OpenPullRequest { review_triage: None, approval: Approval::Maintainer, ..candidate(5) };
        let unapproved = OpenPullRequest { review_triage: None, approval: Approval::None, ..candidate(6) };

        // Execute
        let approved_merges =
            super::is_merge_candidate(&approved, "main", ForgeKind::Forgejo, "xarillian", LintRequirement::NotRequired);
        let unapproved_merges = super::is_merge_candidate(
            &unapproved,
            "main",
            ForgeKind::Forgejo,
            "xarillian",
            LintRequirement::NotRequired,
        );

        // Assert
        assert!(approved_merges);
        assert!(!unapproved_merges);
    }

    /// Any status that someone could post as `Review triage` on a head, or none.
    fn posted() -> impl Strategy<Value = Option<StatusVerdict>> {
        let login =
            proptest::option::of(select(vec!["github-actions[bot]", "egregore-servitor[bot]", "acme", "mallory"]));
        let state = select(vec!["success", "failure", "failed", "error", "pending"]);
        let description = prop_oneof![Just("Pass".to_owned()), "[ -~]{0,20}"];
        proptest::option::of((state, description, login).prop_map(|(state, description, login)| StatusVerdict {
            state: state.to_owned(),
            description,
            source: StatusSource::Forge(login.map(str::to_owned)),
        }))
    }

    /// The verdict stored for a head, or none for one the daemon has yet to judge.
    fn stored() -> impl Strategy<Value = Option<StatusVerdict>> {
        proptest::option::of(select(vec!["success", "failure"]).prop_map(|state| StatusVerdict {
            state: state.to_owned(),
            description: "Pass".to_owned(),
            source: StatusSource::Ledger,
        }))
    }

    proptest! {
        #[test]
        fn a_posted_status_changes_no_merge_where_the_daemon_judges(posted in posted(), stored in stored()) {
            // Setup
            let judged_here = |posted| {
                let pr = OpenPullRequest { review_triage: stored.clone(), ..candidate(7) };
                let reviews = BTreeMap::from([(7, HeadReview { posted, release: None })]);
                ProjectWorld {
                    review_runs: ReviewRuns::Daemon,
                    head_reviews: Observed::Fresh(reviews),
                    ..project(vec![pr], &[7])
                }
            };

            // Execute
            let (planned, without_status) = (step(judged_here(posted)), step(judged_here(None)));

            // Assert
            prop_assert_eq!(&planned, &without_status);
            prop_assert_eq!(planned.is_empty(), !stored.is_some_and(|verdict| verdict.passed()));
        }
    }
}

//! Where each issue is and what it waits for, computed from a [`WorldView`] and stored nowhere as a source of truth.
//!
//! Each check on one issue lives with the reconciler that acts on it and returns the [`Condition`] that holds the work,
//! or nothing. The reconcilers act when it returns nothing, and [`state_of`] reports what it returns.

mod condition;

#[cfg(test)]
mod agreement;
#[cfg(test)]
mod tests;

pub use condition::{Condition, Repair, WaitsOn};

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::daemon::comment_handover::{BranchWork, CommentBatch, branch_issue, sort_comments};
use crate::daemon::conflict_handover::{conflict_repair, conflicts_with_default_branch};
use crate::daemon::effect::SpecDenial;
use crate::daemon::implementing_agent::{ImplementingAgent, classify_agents};
use crate::daemon::merge_queue::{MergeHold, merge_holds, queue_hold};
use crate::daemon::reconciler::{
    DenialRoute, ci_repair, denial, denial_route, forecast_dispatch, handover_fingerprint, pickup_hold, review_hold,
    unheard_verdict,
};
use crate::daemon::roles::Role;
use crate::daemon::slots::{Reach, Slots, reach};
use crate::daemon::world::{ISSUE_LABEL, ProjectWorld, REPO_LABEL, SubmittedSpec, WorldView, fingerprint_of};
use crate::daemon::{DispatchForecast, QueuedIssue};
use crate::fingerprint::Fingerprint;
use crate::ports::{
    AgentStage, HeadCi, IssueId, Mergeability, OpenPullRequest, PullRequestBranchState, RepoId, RequestKind,
    SpecReview, SpecVerdict, TerminalInfo,
};
use crate::triage::lints::is_lint_failure;
use crate::triage::review_rules::linked_issue_number;

/// Where one issue is, and everything it waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkState {
    pub step: Step,
    /// Ordered by who they wait on. A queued issue with none is the next dispatch.
    pub conditions: Vec<Condition>,
}

/// The step of the factory an issue is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Queued,
    Spec,
    SpecReview,
    Implementation,
    PullRequest,
    Merged,
}

impl Step {
    /// Returns the words `egregore status` shows and the ledger stores for this step.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Spec => "spec",
            Self::SpecReview => "spec review",
            Self::Implementation => "implementation",
            Self::PullRequest => "pull request",
            Self::Merged => "merged",
        }
    }
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Returns the state of `issue` in `repo`, or `None` when `world` shows nothing of it.
#[must_use]
pub fn state_of(world: &WorldView<'_>, repo: &RepoId, issue: &IssueId) -> Option<WorkState> {
    let forecast = forecast_dispatch(world);
    let pass = Pass::new(world, &forecast);
    pass.state_of(&ProjectIssues::read(world, world.project(repo)?), issue)
}

/// Returns the state of every issue `world` shows. `forecast` divides the free slots between the queued ones.
#[must_use]
pub fn work_states(world: &WorldView<'_>, forecast: &DispatchForecast) -> BTreeMap<(RepoId, IssueId), WorkState> {
    let pass = Pass::new(world, forecast);
    let mut states = BTreeMap::new();
    for project in &world.snapshot.projects {
        let issues = ProjectIssues::read(world, project);
        for issue in issues.known(world) {
            if let Some(state) = pass.state_of(&issues, &issue) {
                states.insert((project.repo.clone(), issue), state);
            }
        }
    }
    states
}

/// Returns the issue of the agent in `terminal`: the one its fingerprint is stored for, else the one its label names.
#[must_use]
pub fn issue_of_agent(world: &WorldView<'_>, terminal: &TerminalInfo) -> Option<(RepoId, IssueId)> {
    let repo = RepoId::parse(terminal.labels.get(REPO_LABEL)?).ok()?;
    let owner = fingerprint_of(terminal).and_then(|fingerprint| world.fingerprint_owner(&repo, &fingerprint));
    let issue = owner.map(|(issue, _)| issue.clone()).or_else(|| {
        let tracker = world.project(&repo)?.tracker;
        IssueId::parse_for_tracker(terminal.labels.get(ISSUE_LABEL)?, tracker).ok()
    })?;
    Some((repo, issue))
}

/// Returns the issues in `project` whose factory pull request is open. Such an issue is past the queue whether or not
/// anyone has claimed it, and dispatch launches no agent for it.
pub(crate) fn issues_with_factory_pull_request(world: &WorldView<'_>, project: &ProjectWorld) -> BTreeSet<IssueId> {
    let pull_requests = pull_requests_by_issue(world, project).into_iter();
    pull_requests.filter(|(_, pr)| is_factory_work(world, project, pr)).map(|(issue, _)| issue).collect()
}

/// Returns each issue's open pull request: a factory one before any other, then the lowest-numbered.
fn pull_requests_by_issue<'a>(
    world: &WorldView<'_>,
    project: &'a ProjectWorld,
) -> BTreeMap<IssueId, &'a OpenPullRequest> {
    let mut open: Vec<&OpenPullRequest> = project.open_prs.as_ref().into_iter().flatten().collect();
    open.sort_by_key(|pr| {
        (world.pr_fingerprint(&project.repo, pr).is_none(), !has_worktree(project, &pr.head_ref), pr.number)
    });
    let mut pull_requests = BTreeMap::new();
    for pr in open {
        let fingerprint = world.pr_fingerprint(&project.repo, pr);
        if let Some(issue) = owner(world, project, fingerprint, &pr.body, &pr.head_ref) {
            pull_requests.entry(issue).or_insert(pr);
        }
    }
    pull_requests
}

/// Returns whether `pr` is the factory's: it carries a stored fingerprint, or its branch has a managed worktree. While
/// the worktrees are unread, any pull request may be.
fn is_factory_work(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> bool {
    let unread = project.worktrees.as_ref().is_none();
    unread || world.pr_fingerprint(&project.repo, pr).is_some() || has_worktree(project, &pr.head_ref)
}

fn has_worktree(project: &ProjectWorld, branch: &str) -> bool {
    project.worktrees.as_ref().is_some_and(|worktrees| worktrees.iter().any(|state| state.worktree.branch == branch))
}

/// What the state of every issue is read from.
struct Pass<'p, 'w> {
    world: &'p WorldView<'w>,
    forecast: &'p DispatchForecast,
    slots: Slots,
    busy_branches: BTreeSet<(RepoId, String)>,
}

/// One project's pull requests and comments, sorted out by issue once for all of its issues.
struct ProjectIssues<'w> {
    project: &'w ProjectWorld,
    /// Each issue's open pull request, as [`pull_requests_by_issue`] picks it.
    pull_requests: BTreeMap<IssueId, &'w OpenPullRequest>,
    /// The issues [`issues_with_factory_pull_request`] names.
    underway: BTreeSet<IssueId>,
    /// The issues whose pull request merged, as the closed pull requests and the worktrees show.
    merged: BTreeSet<IssueId>,
    /// The new comments waiting for an agent.
    comments: Vec<CommentBatch>,
}

impl<'w> ProjectIssues<'w> {
    fn read(world: &WorldView<'_>, project: &'w ProjectWorld) -> Self {
        Self {
            project,
            pull_requests: pull_requests_by_issue(world, project),
            underway: issues_with_factory_pull_request(world, project),
            merged: merged_issues(world, project),
            comments: sort_comments(world, project).1,
        }
    }

    /// Returns the issues the project lists, claimed agents' specs are stored for, or its pull requests belong to.
    fn known(&self, world: &WorldView<'_>) -> BTreeSet<IssueId> {
        let repo = &self.project.repo;
        let listed = self.project.issues.as_ref().into_iter().flatten().map(|issue| issue.issue_id.clone());
        let specs = world.ledger.awaiting_handover.keys().chain(world.ledger.unspecced.keys());
        let specs = specs.filter(|(owner, _)| owner == repo).map(|(_, issue)| issue.clone());
        let pulled = self.pull_requests.keys().chain(&self.merged).cloned();
        listed.chain(specs).chain(pulled).collect()
    }

    /// Returns the oldest new comments `matches` picks among those waiting for an agent.
    fn comments_on(&self, matches: impl Fn(&CommentBatch) -> bool) -> Option<&CommentBatch> {
        self.comments.iter().find(|batch| matches(batch))
    }
}

impl<'p, 'w> Pass<'p, 'w> {
    fn new(world: &'p WorldView<'w>, forecast: &'p DispatchForecast) -> Self {
        Self { world, forecast, slots: Slots::from_world(world), busy_branches: world.busy_branches() }
    }

    fn state_of(&self, issues: &ProjectIssues<'_>, issue: &IssueId) -> Option<WorkState> {
        let (world, project) = (self.world, issues.project);
        let repo = &project.repo;
        let listed = project.listed_issue(issue);
        let claimed_now = world.is_issue_claimed(repo, issue);
        let claimed = claimed_now || listed.is_some_and(|listed| listed.stage.is_claimed());
        let queued = listed.filter(|_| !claimed && !issues.underway.contains(issue));
        let (step, mut conditions) = if let Some(queued) = queued {
            (Step::Queued, self.queued_conditions(project, queued))
        } else if let Some(pr) = issues.pull_requests.get(issue) {
            (Step::PullRequest, self.pull_request_conditions(issues, issue, pr))
        } else if !(claimed && owes_spec(world, repo, issue)) && self.is_merged(issues, issue) {
            return Some(WorkState { step: Step::Merged, conditions: Vec::new() });
        } else if let Some(spec) = standing_spec(world, repo, issue) {
            self.spec_state(repo, issue, spec)
        } else if world.ledger.unspecced.contains_key(&(repo.clone(), issue.clone()))
            || (claimed_now && project.spec_enabled)
        {
            (Step::Spec, self.agent_conditions(issues, issue, Condition::WritingSpec))
        } else if claimed {
            (Step::Implementation, self.agent_conditions(issues, issue, Condition::Implementing))
        } else {
            return None;
        };
        conditions.extend(issue_agents(world, repo, issue).filter_map(|agent| request_condition(world, agent)));
        Some(WorkState { step, conditions: ordered(conditions) })
    }

    fn queued_conditions(&self, project: &ProjectWorld, issue: &QueuedIssue) -> Vec<Condition> {
        let same = |other: &QueuedIssue| other.repo == issue.repo && other.issue_id == issue.issue_id;
        let waiting = self.forecast.waiting.iter().find(|waiting| same(&waiting.issue));
        waiting.map_or_else(
            || pickup_hold(self.world, project, issue).into_iter().collect(),
            |waiting| waiting.conditions.clone(),
        )
    }

    /// Returns what a claimed issue with no pull request waits for while its agent does `working`.
    fn agent_conditions(&self, issues: &ProjectIssues<'_>, issue: &IssueId, working: Condition) -> Vec<Condition> {
        let world = self.world;
        let agents = issue_agents(world, &issues.project.repo, issue);
        match classify_agents(agents, |terminal| world.is_terminal_busy(terminal)) {
            ImplementingAgent::Busy => vec![working],
            ImplementingAgent::Errored(agent) => vec![Condition::agent_errored(world, agent)],
            ImplementingAgent::Absent => {
                vec![self.comment_launch(issues, issue, working).unwrap_or_else(|| Condition::no_agent(world))]
            }
            ImplementingAgent::Ready(agent) if world.open_request(agent).is_some() => Vec::new(),
            ImplementingAgent::Ready(agent) => {
                let commented = issues.comments_on(|batch| is_about(batch, issue)).is_some();
                let due = commented || !world.letters_for(agent).is_empty();
                vec![due.then(|| self.slots.delivery_hold(world, agent)).flatten().unwrap_or(working)]
            }
        }
    }

    /// Returns what comment hand-over's launch of an agent for `issue` waits for, `working` once nothing holds it, or
    /// `None` when no comment calls for one.
    fn comment_launch(&self, issues: &ProjectIssues<'_>, issue: &IssueId, working: Condition) -> Option<Condition> {
        let repo = &issues.project.repo;
        let batch = issues.comments_on(|batch| is_about(batch, issue))?;
        match reach(self.world, repo, &batch.fingerprint, &batch.branch) {
            Err(hold) => Some(hold),
            Ok(Some(Reach::Launch(Some(_)))) => {
                Some(self.slots.launch_hold(self.world, Role::Implementation, repo).unwrap_or(working))
            }
            Ok(_) => None,
        }
    }

    fn spec_state(&self, repo: &RepoId, issue: &IssueId, spec: &SubmittedSpec) -> (Step, Vec<Condition>) {
        let world = self.world;
        let denied = matches!(&spec.review, SpecReview::Ruled(ruling) if ruling.verdict == SpecVerdict::Denied);
        let step = if denied { Step::Spec } else { Step::SpecReview };
        let spec_agents: Vec<&TerminalInfo> = world.agents_on(repo, issue, AgentStage::Spec).collect();
        if spec_agents.iter().any(|terminal| world.is_terminal_busy(terminal)) {
            return (step, vec![Condition::WritingSpec]);
        }
        let conditions = match handover_fingerprint(world, repo, issue, &spec_agents) {
            Err(hold) => vec![hold],
            Ok(fingerprint) => match &spec.review {
                SpecReview::Ruled(ruling) if denied => {
                    self.denial_conditions(spec, &denial(repo, issue, spec, ruling), fingerprint)
                }
                SpecReview::Ruled(_) => self.slots.launch_hold(world, Role::Implementation, repo).into_iter().collect(),
                SpecReview::WithAeon | SpecReview::WithOperator => review_hold(world, spec).into_iter().collect(),
            },
        };
        (step, conditions)
    }

    fn denial_conditions(
        &self,
        spec: &SubmittedSpec,
        denial: &SpecDenial,
        fingerprint: &Fingerprint,
    ) -> Vec<Condition> {
        let world = self.world;
        let hold = match denial_route(world, spec, denial, fingerprint) {
            DenialRoute::Message(agent) | DenialRoute::Told(agent) if world.open_request(agent).is_some() => {
                return Vec::new();
            }
            DenialRoute::Message(agent) => self.slots.delivery_hold(world, agent),
            DenialRoute::Told(_) | DenialRoute::Busy => None,
            DenialRoute::Launch => self.slots.launch_hold(world, Role::Spec, &denial.repo),
            DenialRoute::Gone => Some(Condition::no_agent(world)),
            DenialRoute::Errored(agent) => Some(Condition::agent_errored(world, agent)),
        };
        vec![hold.unwrap_or(Condition::WritingSpec)]
    }

    /// Returns whether `issue`'s pull request merged and no agent still works under its fingerprint, as one does on a
    /// reopened issue that reuses the branch.
    fn is_merged(&self, issues: &ProjectIssues<'_>, issue: &IssueId) -> bool {
        let busy = self
            .world
            .issue_fingerprint(&issues.project.repo, issue)
            .is_some_and(|fingerprint| self.world.fingerprinted_agent(fingerprint) == ImplementingAgent::Busy);
        !busy && issues.merged.contains(issue)
    }

    fn pull_request_conditions(
        &self,
        issues: &ProjectIssues<'_>,
        issue: &IssueId,
        pr: &OpenPullRequest,
    ) -> Vec<Condition> {
        let (world, project) = (self.world, issues.project);
        let repo = &project.repo;
        let held =
            |fingerprint: &Fingerprint, branch: &str| self.slots.hand_over_hold(world, repo, fingerprint, branch);
        let mut conditions = Vec::new();
        let repair = ci_repair(world, project, pr, &self.busy_branches);
        match &pr.ci {
            // Failed lints are repaired without waiting for a CI run that goes again.
            HeadCi::Unfinished if matches!(repair, Some(Ok(_))) => {}
            HeadCi::Unfinished => conditions.push(Condition::Ci),
            HeadCi::Failed(_) => {}
            HeadCi::Passed => conditions.extend(passed_conditions(world, project, pr)),
            HeadCi::Other(conclusion) => {
                conditions.push(Condition::CiInconclusive { conclusion: conclusion.clone() });
            }
        }
        // The lints wait for CI to pass, so CI that did not says nothing of them until they posted a status.
        if pr.lints.is_some() && matches!(pr.ci, HeadCi::Failed(_) | HeadCi::Other(_)) {
            conditions.extend(lints_condition(world, project, pr));
        }
        conditions.extend(repair.map(|repair| {
            repair.map_or_else(|hold| hold, |due| held(&due.fingerprint, &pr.head_ref).unwrap_or(Condition::FixingCi))
        }));
        match conflict_repair(world, project, pr) {
            Some(repair) => conditions.push(repair.map_or_else(
                |hold| hold,
                |due| held(due.fingerprint, &pr.head_ref).unwrap_or(Condition::ResolvingConflict),
            )),
            // No reconciler takes a conflict on a branch without a managed worktree.
            None if conflicts_with_default_branch(pr, &project.default_branch) => {
                conditions.push(Condition::ConflictWithoutWorktree);
            }
            None => {}
        }
        let batch = issues.comments_on(|batch| batch.branch == pr.head_ref || is_about(batch, issue));
        if let Some(batch) = batch {
            conditions.push(Condition::AnsweringReview);
            conditions.extend(held(&batch.fingerprint, &batch.branch));
        }
        let agents = issue_agents(world, repo, issue);
        let stuck = match classify_agents(agents, |terminal| world.is_terminal_busy(terminal)) {
            ImplementingAgent::Errored(agent) => Some(Condition::agent_errored(world, agent)),
            // Comment hand-over starts an agent for a new comment. Nothing starts one for a thread it already handled.
            ImplementingAgent::Absent if batch.is_none() && pr.unresolved_threads => Some(Condition::no_agent(world)),
            ImplementingAgent::Absent | ImplementingAgent::Ready(_) | ImplementingAgent::Busy => None,
        };
        if let Some(stuck) = stuck {
            if batch.is_none() {
                conditions.retain(|condition| *condition != Condition::AnsweringReview);
            }
            conditions.push(stuck);
        }
        conditions.extend(self.due_message_hold(project, pr));
        conditions.extend(busy_condition(world, repo, issue, &conditions));
        conditions
    }

    /// Returns why the resting agent on `pr` cannot hear a verdict, a branch update, or an answer that waits for it.
    fn due_message_hold(&self, project: &ProjectWorld, pr: &OpenPullRequest) -> Option<Condition> {
        let world = self.world;
        let ImplementingAgent::Ready(agent) = world.pr_agent(&project.repo, pr) else {
            return None;
        };
        let updates = world.pending_branch_updates(&project.repo);
        let due = !world.letters_for(agent).is_empty()
            || unheard_verdict(world, project, pr).is_some()
            || updates.iter().any(|update| update.has_landed_on(pr));
        due.then(|| self.slots.delivery_hold(world, agent)).flatten()
    }
}

/// Returns `conditions` ordered by who they wait on, each listed once.
fn ordered(conditions: Vec<Condition>) -> Vec<Condition> {
    let mut unique: Vec<Condition> = Vec::new();
    for condition in conditions {
        if !unique.contains(&condition) {
            unique.push(condition);
        }
    }
    unique.sort_by_key(Condition::waits_on);
    unique
}

/// Returns the live agents working on `issue`: those carrying its fingerprint, and those labelled with it.
fn issue_agents<'a>(world: &WorldView<'a>, repo: &RepoId, issue: &IssueId) -> impl Iterator<Item = &'a TerminalInfo> {
    let fingerprint = world.issue_fingerprint(repo, issue);
    let carries = move |terminal: &TerminalInfo| {
        fingerprint.is_some_and(|fingerprint| fingerprint_of(terminal).as_ref() == Some(fingerprint))
    };
    let labelled: BTreeSet<&str> = world.agents_labelled(repo, issue).map(|t| t.address.as_str()).collect();
    world.active_terminals().filter(move |t| labelled.contains(t.address.as_str()) || carries(t))
}

fn request_condition(world: &WorldView<'_>, agent: &TerminalInfo) -> Option<Condition> {
    let request = world.open_request(agent)?;
    let id = request.id.clone();
    Some(match &request.kind {
        RequestKind::Question(asked) => Condition::Question { id, with: asked.with },
        RequestKind::Approval { title } => Condition::FileRequest { id, title: title.clone() },
    })
}

/// Returns whether the claim on `issue` still waits for its spec, or for the hand-over of one, which no merged pull
/// request ends.
fn owes_spec(world: &WorldView<'_>, repo: &RepoId, issue: &IssueId) -> bool {
    let unspecced = world.ledger.unspecced.contains_key(&(repo.clone(), issue.clone()));
    unspecced || world.awaiting_handover(repo, issue).is_some()
}

/// Returns the spec no implementing agent has taken over. One launched earlier in this pass takes it over.
fn standing_spec<'a>(world: &WorldView<'a>, repo: &RepoId, issue: &IssueId) -> Option<&'a SubmittedSpec> {
    let mut implementers = world.agents_on(repo, issue, AgentStage::Implement);
    let taken = implementers.any(|agent| world.was_launched_this_pass(&agent.address));
    world.awaiting_handover(repo, issue).filter(|_| !taken)
}

/// Returns the issue the pull request with this `body` and `head_ref` belongs to: the one `fingerprint` is stored for,
/// else the one its branch or description names.
fn owner(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    fingerprint: Option<&Fingerprint>,
    body: &str,
    head_ref: &str,
) -> Option<IssueId> {
    let issues = project.issues.as_ref().map_or(&[][..], Vec::as_slice);
    fingerprint
        .and_then(|fingerprint| world.fingerprint_owner(&project.repo, fingerprint))
        .map(|(issue, _)| issue.clone())
        .or_else(|| branch_issue(head_ref, issues, project.tracker))
        .or_else(|| IssueId::from_number(project.tracker, linked_issue_number(body, head_ref)?))
}

/// Returns the issues whose pull request merged, as the closed pull requests and the worktrees show.
fn merged_issues(world: &WorldView<'_>, project: &ProjectWorld) -> BTreeSet<IssueId> {
    let closed = project.closed_prs.as_ref().into_iter().flatten().filter(|pr| pr.merged);
    let closed = closed.filter_map(|pr| {
        let fingerprint = Fingerprint::in_body(&pr.body);
        owner(world, project, fingerprint.as_ref(), &pr.body, &pr.head_ref)
    });
    let issues = project.issues.as_ref().map_or(&[][..], Vec::as_slice);
    let worktrees = project.worktrees.as_ref().into_iter().flatten();
    let worktrees = worktrees
        .filter(|state| state.pull_request == PullRequestBranchState::Merged)
        .filter_map(|state| branch_issue(&state.worktree.branch, issues, project.tracker));
    closed.chain(worktrees).collect()
}

fn is_about(batch: &CommentBatch, issue: &IssueId) -> bool {
    matches!(&batch.work, BranchWork::Issue { issue: about, .. } if about == issue)
}

/// Returns what a working agent does on a pull request that `conditions` give no agent's work for.
fn busy_condition(
    world: &WorldView<'_>,
    repo: &RepoId,
    issue: &IssueId,
    conditions: &[Condition],
) -> Option<Condition> {
    let busy = issue_agents(world, repo, issue).any(|terminal| world.is_terminal_busy(terminal));
    if !busy || conditions.iter().any(|condition| condition.waits_on() == WaitsOn::Agent) {
        return None;
    }
    let held = conditions.iter().any(|condition| matches!(condition, Condition::HeldByReviewTriage { .. }));
    Some(if held { Condition::AnsweringReview } else { Condition::Implementing })
}

/// Returns what keeps a pull request whose CI passed from merging, and the merge itself once nothing does.
fn passed_conditions(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> Vec<Condition> {
    let holds = merge_holds(pr, &project.default_branch, project.forge, &project.maintainer, project.lints);
    // Count mergeability the forge still computes as egregore's wait for the merge.
    let mergeable = matches!(pr.mergeable, Mergeability::Clean | Mergeability::Unknown);
    if mergeable && holds.iter().all(|hold| *hold == MergeHold::Mergeability) {
        return vec![queue_hold(project).unwrap_or(Condition::Merge)];
    }
    holds
        .into_iter()
        .filter_map(|hold| match hold {
            MergeHold::Base => Some(Condition::StackedOn { base: pr.base_ref.clone() }),
            MergeHold::ReviewTriage => Some(review_triage_condition(world, project, pr)),
            MergeHold::Lints => lints_condition(world, project, pr),
            MergeHold::UnresolvedThreads => Some(Condition::AnsweringReview),
            MergeHold::Mergeability => (pr.mergeable == Mergeability::Blocked).then_some(Condition::MergeBlocked),
            MergeHold::Ci => None,
        })
        .collect()
}

/// Returns what `pr`'s lints wait for, or `None` when they hold nothing up or CI repair takes their failure.
fn lints_condition(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> Option<Condition> {
    match project.uncleared_lints(pr) {
        None => (!project.lints_clear(pr) || project.lints_hold_pipeline(pr)).then_some(Condition::Lints),
        Some(status) if is_lint_failure(&status.verdict) => {
            world.awaits_reapproval(&project.repo, pr).then_some(Condition::AwaitsReapproval)
        }
        Some(status) => Some(Condition::HeldByLints { reason: status.verdict.description.clone() }),
    }
}

fn review_triage_condition(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> Condition {
    let ruled = pr.review_triage.as_ref().filter(|verdict| {
        verdict.state != "pending" && verdict.is_trusted_triage_status(project.forge, &project.maintainer)
    });
    match ruled {
        None => Condition::ReviewTriage,
        Some(_) if world.awaits_reapproval(&project.repo, pr) => Condition::AwaitsReapproval,
        Some(verdict) => Condition::HeldByReviewTriage { reason: verdict.description.clone() },
    }
}

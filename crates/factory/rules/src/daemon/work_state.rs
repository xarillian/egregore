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
use crate::daemon::conflict_handover::conflict_repair;
use crate::daemon::implementing_agent::{ImplementingAgent, classify_agents};
use crate::daemon::merge_queue::{MergeHold, merge_holds, queue_hold};
use crate::daemon::reconciler::{
    DenialRoute, ci_repair, denial_route, forecast_dispatch, handover_fingerprint, is_news, pickup_hold, review_hold,
};
use crate::daemon::roles::Role;
use crate::daemon::slots::Slots;
use crate::daemon::world::{FINGERPRINT_LABEL, ISSUE_LABEL, ProjectWorld, REPO_LABEL, SubmittedSpec, WorldView};
use crate::daemon::{DispatchForecast, QueuedIssue};
use crate::fingerprint::Fingerprint;
use crate::ports::{
    AgentStage, HeadCi, IssueId, Mergeability, OpenPullRequest, PullRequestBranchState, RepoId, RequestKind,
    SpecReview, SpecVerdict, TerminalInfo,
};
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

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Queued => "queued",
            Self::Spec => "spec",
            Self::SpecReview => "spec review",
            Self::Implementation => "implementation",
            Self::PullRequest => "pull request",
            Self::Merged => "merged",
        })
    }
}

/// Returns the state of `issue` in `repo`, or `None` when `world` shows nothing of it.
#[must_use]
pub fn state_of(world: &WorldView<'_>, repo: &RepoId, issue: &IssueId) -> Option<WorkState> {
    state_in(world, &forecast_dispatch(world), world.project(repo)?, issue)
}

/// Returns the state of every issue `world` shows. `forecast` divides the free slots between the queued ones.
#[must_use]
pub fn work_states(world: &WorldView<'_>, forecast: &DispatchForecast) -> BTreeMap<(RepoId, IssueId), WorkState> {
    let mut states = BTreeMap::new();
    for project in &world.snapshot.projects {
        for issue in known_issues(world, project) {
            if let Some(state) = state_in(world, forecast, project, &issue) {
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
    let fingerprint = terminal.labels.get(FINGERPRINT_LABEL).and_then(|label| Fingerprint::parse(label));
    let issue = fingerprint.and_then(|fingerprint| fingerprint_issue(world, &repo, &fingerprint)).or_else(|| {
        let tracker = world.project(&repo)?.tracker;
        IssueId::parse_for_tracker(terminal.labels.get(ISSUE_LABEL)?, tracker).ok()
    })?;
    Some((repo, issue))
}

/// Returns the issues `project` lists, claimed agents' specs are stored for, or its pull requests belong to.
fn known_issues(world: &WorldView<'_>, project: &ProjectWorld) -> BTreeSet<IssueId> {
    let repo = &project.repo;
    let listed = project.issues.as_ref().into_iter().flatten().map(|issue| issue.issue_id.clone());
    let specs = world.ledger.awaiting_handover.keys().chain(world.ledger.unspecced.keys());
    let specs = specs.filter(|(owner, _)| owner == repo).map(|(_, issue)| issue.clone());
    let open = project.open_prs.as_ref().into_iter().flatten();
    let open = open.filter_map(|pr| issue_of_pull_request(world, project, pr));
    listed.chain(specs).chain(open).chain(merged_issues(world, project)).collect()
}

fn state_in(
    world: &WorldView<'_>,
    forecast: &DispatchForecast,
    project: &ProjectWorld,
    issue: &IssueId,
) -> Option<WorkState> {
    let repo = &project.repo;
    let listed = project.issues.as_ref().and_then(|issues| issues.iter().find(|listed| &listed.issue_id == issue));
    let claimed_now = world.is_issue_claimed(repo, issue);
    let claimed = claimed_now || listed.is_some_and(|listed| listed.stage.is_claimed());
    let (step, mut conditions) = if let Some(queued) = listed.filter(|_| !claimed) {
        (Step::Queued, queued_conditions(world, project, forecast, queued))
    } else if let Some(pr) = issue_pull_request(world, project, issue) {
        (Step::PullRequest, pull_request_conditions(world, project, issue, pr))
    } else if is_merged(world, project, issue) {
        return Some(WorkState { step: Step::Merged, conditions: Vec::new() });
    } else if let Some(spec) = standing_spec(world, repo, issue) {
        spec_state(world, repo, issue, spec)
    } else if world.ledger.unspecced.contains_key(&(repo.clone(), issue.clone()))
        || (claimed_now && project.spec_enabled)
    {
        (Step::Spec, agent_conditions(world, project, issue, Condition::WritingSpec))
    } else if claimed {
        (Step::Implementation, agent_conditions(world, project, issue, Condition::Implementing))
    } else {
        return None;
    };
    conditions.extend(issue_agents(world, repo, issue).filter_map(|agent| request_condition(world, agent)));
    Some(WorkState { step, conditions: ordered(conditions) })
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

fn queued_conditions(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    forecast: &DispatchForecast,
    issue: &QueuedIssue,
) -> Vec<Condition> {
    let same = |other: &QueuedIssue| other.repo == issue.repo && other.issue_id == issue.issue_id;
    if forecast.dispatched.iter().any(|plan| same(&plan.issue)) {
        return Vec::new();
    }
    forecast
        .waiting
        .iter()
        .find(|waiting| same(&waiting.issue))
        .map_or_else(|| pickup_hold(world, project, issue).into_iter().collect(), |waiting| waiting.conditions.clone())
}

/// Returns the live agents working on `issue`: those carrying its fingerprint, and those labelled with it.
fn issue_agents<'a>(world: &WorldView<'a>, repo: &RepoId, issue: &IssueId) -> impl Iterator<Item = &'a TerminalInfo> {
    let fingerprint = world.issue_fingerprint(repo, issue).map(Fingerprint::as_str);
    let (repo, issue) = (repo.to_string(), issue.to_string());
    world.active_terminals().filter(move |terminal| {
        let label = |key: &str| terminal.labels.get(key).map(String::as_str);
        let carries = fingerprint.is_some() && label(FINGERPRINT_LABEL) == fingerprint;
        carries || (label(REPO_LABEL) == Some(repo.as_str()) && label(ISSUE_LABEL) == Some(issue.as_str()))
    })
}

fn request_condition(world: &WorldView<'_>, agent: &TerminalInfo) -> Option<Condition> {
    let request = world.open_request(agent)?;
    let id = request.id.clone();
    Some(match &request.kind {
        RequestKind::Question(asked) => Condition::Question { id, with: asked.with },
        RequestKind::Approval { title } => Condition::FileRequest { id, title: title.clone() },
    })
}

/// Returns what a claimed issue with no pull request waits for while its agent does `working`.
fn agent_conditions(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    issue: &IssueId,
    working: Condition,
) -> Vec<Condition> {
    let agents = issue_agents(world, &project.repo, issue);
    match classify_agents(agents, |terminal| world.is_terminal_busy(terminal)) {
        ImplementingAgent::Busy => vec![working],
        ImplementingAgent::Errored(agent) => vec![Condition::agent_errored(world, agent)],
        ImplementingAgent::Absent => vec![Condition::no_agent(world)],
        ImplementingAgent::Ready(agent) if world.open_request(agent).is_some() => Vec::new(),
        ImplementingAgent::Ready(agent) => {
            let commented = comments_on(world, project, |batch| is_about(batch, issue)).is_some();
            let due = commented || !world.letters_for(agent).is_empty();
            vec![due.then(|| without_slot(world, agent)).flatten().unwrap_or(working)]
        }
    }
}

/// Returns why the resting agent in `terminal` cannot be messaged now.
fn without_slot(world: &WorldView<'_>, terminal: &TerminalInfo) -> Option<Condition> {
    let reason = Slots::from_world(world).message_hold(world, terminal)?;
    Some(Condition::AgentWithoutSlot { terminal: terminal.address.clone(), reason })
}

/// Returns the spec no implementing agent has taken over. One launched earlier in this pass takes it over.
fn standing_spec<'a>(world: &WorldView<'a>, repo: &RepoId, issue: &IssueId) -> Option<&'a SubmittedSpec> {
    let launched = |address: &str| world.overlay.launched_agents.iter().any(|agent| agent.address == address);
    let taken = world.agents_on(repo, issue, AgentStage::Implement).any(|agent| launched(&agent.address));
    world.awaiting_handover(repo, issue).filter(|_| !taken)
}

fn spec_state(world: &WorldView<'_>, repo: &RepoId, issue: &IssueId, spec: &SubmittedSpec) -> (Step, Vec<Condition>) {
    let denied = matches!(&spec.review, SpecReview::Ruled(ruling) if ruling.verdict == SpecVerdict::Denied);
    let step = if denied { Step::Spec } else { Step::SpecReview };
    let spec_agents: Vec<&TerminalInfo> = world.agents_on(repo, issue, AgentStage::Spec).collect();
    if spec_agents.iter().any(|terminal| world.is_terminal_busy(terminal)) {
        return (step, vec![Condition::WritingSpec]);
    }
    let conditions = match handover_fingerprint(world, repo, issue, &spec_agents) {
        Err(hold) => vec![hold],
        Ok(fingerprint) => match &spec.review {
            SpecReview::Ruled(_) if denied => denial_conditions(world, repo, issue, spec, fingerprint),
            SpecReview::Ruled(_) => {
                Slots::from_world(world).launch_hold(world, Role::Implementation, repo).into_iter().collect()
            }
            SpecReview::WithAeon | SpecReview::WithOperator => review_hold(world, spec).into_iter().collect(),
        },
    };
    (step, conditions)
}

fn denial_conditions(
    world: &WorldView<'_>,
    repo: &RepoId,
    issue: &IssueId,
    spec: &SubmittedSpec,
    fingerprint: &Fingerprint,
) -> Vec<Condition> {
    let hold = match denial_route(world, repo, issue, spec, fingerprint) {
        DenialRoute::Message(agent) if world.open_request(agent).is_some() => return Vec::new(),
        DenialRoute::Message(agent) => without_slot(world, agent),
        DenialRoute::Told(Some(agent)) if world.open_request(agent).is_some() => return Vec::new(),
        DenialRoute::Told(_) | DenialRoute::Busy => None,
        DenialRoute::Launch => Slots::from_world(world).launch_hold(world, Role::Spec, repo),
        DenialRoute::Gone => Some(Condition::no_agent(world)),
        DenialRoute::Errored(agent) => Some(Condition::agent_errored(world, agent)),
    };
    vec![hold.unwrap_or(Condition::WritingSpec)]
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
        .and_then(|fingerprint| fingerprint_issue(world, &project.repo, fingerprint))
        .or_else(|| branch_issue(head_ref, issues, project.tracker))
        .or_else(|| IssueId::from_number(project.tracker, linked_issue_number(body, head_ref)?))
}

fn issue_of_pull_request(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> Option<IssueId> {
    owner(world, project, world.pr_fingerprint(&project.repo, pr), &pr.body, &pr.head_ref)
}

/// Returns the issue `fingerprint` is stored for in `repo`.
fn fingerprint_issue(world: &WorldView<'_>, repo: &RepoId, fingerprint: &Fingerprint) -> Option<IssueId> {
    let mut known = world.ledger.fingerprints.iter().chain(&world.overlay.minted);
    known.find(|((owner, _), stored)| owner == repo && *stored == fingerprint).map(|((_, issue), _)| issue.clone())
}

/// Returns `issue`'s open pull request, preferring the one carrying a fingerprint, then the lowest-numbered.
fn issue_pull_request<'a>(
    world: &WorldView<'_>,
    project: &'a ProjectWorld,
    issue: &IssueId,
) -> Option<&'a OpenPullRequest> {
    let open = project.open_prs.as_ref()?.iter();
    open.filter(|pr| issue_of_pull_request(world, project, pr).as_ref() == Some(issue))
        .min_by_key(|pr| (world.pr_fingerprint(&project.repo, pr).is_none(), pr.number))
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

/// Returns whether `issue`'s pull request merged and no agent still works under its fingerprint, as one does on a
/// reopened issue that reuses the branch.
fn is_merged(world: &WorldView<'_>, project: &ProjectWorld, issue: &IssueId) -> bool {
    let busy = world
        .issue_fingerprint(&project.repo, issue)
        .is_some_and(|fingerprint| world.fingerprinted_agent(fingerprint) == ImplementingAgent::Busy);
    !busy && merged_issues(world, project).contains(issue)
}

/// Returns the oldest new comments `matches` picks among those waiting for an agent.
fn comments_on(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    matches: impl Fn(&CommentBatch) -> bool,
) -> Option<CommentBatch> {
    sort_comments(world, project).1.into_iter().find(|batch| matches(batch))
}

fn is_about(batch: &CommentBatch, issue: &IssueId) -> bool {
    matches!(&batch.work, BranchWork::Issue { issue: about, .. } if about == issue)
}

fn pull_request_conditions(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    issue: &IssueId,
    pr: &OpenPullRequest,
) -> Vec<Condition> {
    let repo = &project.repo;
    let slots = Slots::from_world(world);
    let held = |fingerprint: &Fingerprint| slots.hand_over_hold(world, repo, fingerprint, &pr.head_ref);
    let mut conditions = Vec::new();
    match &pr.ci {
        HeadCi::Unfinished => conditions.push(Condition::Ci),
        HeadCi::Failed(_) => conditions.extend(ci_repair(world, project, pr, &world.busy_branches()).map(|repair| {
            repair.map_or_else(|hold| hold, |due| held(&due.fingerprint).unwrap_or(Condition::FixingCi))
        })),
        HeadCi::Passed => conditions.extend(passed_conditions(world, project, pr)),
        HeadCi::Other(conclusion) => conditions.push(Condition::CiInconclusive { conclusion: conclusion.clone() }),
    }
    conditions.extend(conflict_repair(world, project, pr).map(|repair| {
        repair.map_or_else(|hold| hold, |due| held(due.fingerprint).unwrap_or(Condition::ResolvingConflict))
    }));
    if let Some(batch) = comments_on(world, project, |batch| batch.branch == pr.head_ref || is_about(batch, issue)) {
        conditions.push(Condition::AnsweringReview);
        conditions.extend(held(&batch.fingerprint));
    }
    conditions.extend(due_message_hold(world, project, pr));
    conditions.extend(busy_condition(world, repo, issue, &conditions));
    conditions
}

/// Returns why the resting agent on `pr` cannot hear a verdict, a branch update, or an answer that waits for it.
fn due_message_hold(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> Option<Condition> {
    let ImplementingAgent::Ready(agent) = world.pr_agent(&project.repo, pr) else {
        return None;
    };
    let verdict = project.triage_statuses.as_ref().and_then(|statuses| statuses.get(&pr.number));
    let updates = world.pending_branch_updates(&project.repo);
    let due = !world.letters_for(agent).is_empty()
        || verdict.is_some_and(|status| is_news(world, project, pr, status))
        || updates.iter().any(|update| update.pr_number == pr.number && update.old_head_sha != pr.head_sha);
    due.then(|| without_slot(world, agent)).flatten()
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
    let holds = merge_holds(pr, &project.default_branch, project.forge, &project.maintainer);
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
            MergeHold::UnresolvedThreads => Some(Condition::AnsweringReview),
            MergeHold::Mergeability => (pr.mergeable == Mergeability::Blocked).then_some(Condition::MergeBlocked),
            MergeHold::Ci => None,
        })
        .collect()
}

fn review_triage_condition(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> Condition {
    let ruled = pr.review_triage.as_ref().filter(|verdict| {
        verdict.state != "pending" && verdict.is_trusted_review_triage(project.forge, &project.maintainer)
    });
    match ruled {
        None => Condition::ReviewTriage,
        Some(_) if world.awaits_reapproval(&project.repo, pr) => Condition::AwaitsReapproval,
        Some(verdict) => Condition::HeldByReviewTriage { reason: verdict.description.clone() },
    }
}

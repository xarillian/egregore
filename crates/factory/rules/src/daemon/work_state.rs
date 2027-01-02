//! Where each issue is and what it waits for, computed from a [`WorldView`] and stored nowhere as a source of truth.
//!
//! Each check on one issue lives with the reconciler that acts on it and returns the [`Condition`] that holds the work,
//! or nothing. The reconcilers act when it returns nothing, and [`state_of`] reports what it returns. While the daemon
//! stands by, paused or stopped, work that nothing holds waits for the operator to resume instead.

mod blocking;
mod choice;
mod condition;
mod resume;
mod wait;

#[cfg(test)]
mod agreement;
#[cfg(test)]
mod tests;

pub use blocking::blocking_requests;
pub use choice::{PullRequestHead, UnchosenState};
pub use condition::{Condition, KeptUntil, Repair, WaitsOn};
use egregore_contracts::is_blocked_status;
pub use egregore_contracts::work::{PullRequestHold, Step};

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use crate::adversarial_review::{ChangeReview, ReviewState};
use crate::daemon::comment_handover::{BranchWork, CommentBatch, branch_issue, sort_comments};
use crate::daemon::conflict_handover::conflict_repair;
use crate::daemon::effect::SpecDenial;
use crate::daemon::implementing_agent::{ImplementingAgent, classify_agents};
use crate::daemon::merge_queue::{MergeHold, merge_holds, queue_hold};
use crate::daemon::operator_send_back::{operator_sent_back, triage_ruling};
use crate::daemon::reconciler::{
    DenialRoute, OpenReviewStep, aeon_to_ask, ci_repair, denial, denial_route, forecast_dispatch, handover_fingerprint,
    is_of_change, is_triage_due, judgement_due, launch_hold, next_of_open, review_hold, sent_back, unheard_verdict,
};
use crate::daemon::repair_fingerprint::{may_be_repaired, unmarked_issue_fingerprint};
use crate::daemon::roles::Role;
use crate::daemon::slots::{HandOverState, Reach, Slots, reach};
use crate::daemon::world::{
    ISSUE_LABEL, LedgerSnapshot, ProjectWorld, REPO_LABEL, SubmittedSpec, WorldView, fingerprint_of, is_reviewer,
};
use crate::daemon::{DispatchForecast, QueuedIssue};
use crate::fingerprint::Fingerprint;
use crate::ports::{
    AgentStage, ClosedPullRequest, DaemonPollingState, HeadCi, IssueId, Mergeability, OpenPullRequest,
    PullRequestBranchState, RepoId, RequestKind, SpecReview, TerminalInfo, newer_change,
};
use crate::triage::lints::is_lint_failure;
use crate::triage::review_rules::linked_issue_number;

use resume::ResumeWork;
use wait::Wait;

/// Where one issue is, and everything it waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkState {
    pub step: Step,
    /// What it waits for while the daemon polls, ordered by who it waits on. A queued issue with none is the next
    /// dispatch.
    pub conditions: Vec<Condition>,
    /// What it waits for while the daemon stands by: work that nothing else holds waits for a resume instead.
    pub standby_conditions: Vec<Condition>,
    /// The open pull request of an issue at [`Step::PullRequest`], or of one at [`Step::Implementation`] that the operator
    /// sent back.
    pub pull_request: Option<u64>,
}

impl WorkState {
    /// Returns what the issue waits for while the daemon is in `polling`.
    #[must_use]
    pub fn conditions_while(&self, polling: DaemonPollingState) -> &[Condition] {
        if polling.stands_by() { &self.standby_conditions } else { &self.conditions }
    }
}

/// Returns the state of `issue` in `repo`, or `None` when `world` shows nothing of it or the operator removed it from the
/// queue.
#[must_use]
pub fn state_of(world: &WorldView<'_>, repo: &RepoId, issue: &IssueId) -> Option<WorkState> {
    let ledger = ledger_without_choices(world);
    let unchosen = WorldView { ledger: &ledger, ..*world };
    let forecast = forecast_dispatch(world);
    let pass = Pass::new(&unchosen, &forecast, ResumeWork::planned(world));
    let state = pass.state_of(&ProjectIssues::read(&unchosen, unchosen.project(repo)?), issue)?;
    under_choices_of(world, repo, issue, &state)
}

/// Returns the state of every issue `world` shows, except those that the operator removed from the queue. `forecast`
/// divides the free slots between the queued ones.
#[must_use]
pub fn work_states(world: &WorldView<'_>, forecast: &DispatchForecast) -> BTreeMap<(RepoId, IssueId), WorkState> {
    WorkStates::read(world, forecast).chosen
}

/// The state of every issue that a pass read, before and under what the operator chose.
#[derive(Debug, Clone)]
pub struct WorkStates {
    pub unchosen: BTreeMap<(RepoId, IssueId), UnchosenState>,
    pub chosen: BTreeMap<(RepoId, IssueId), WorkState>,
}

impl WorkStates {
    /// Reads the states in `world`. `forecast` divides the free slots between the queued issues.
    #[must_use]
    pub fn read(world: &WorldView<'_>, forecast: &DispatchForecast) -> Self {
        let unchosen = unchosen_states(world, forecast);
        Self { chosen: under_choices(world, &unchosen), unchosen }
    }
}

/// Returns `states` under what the operator chose about each issue.
fn under_choices(
    world: &WorldView<'_>,
    states: &BTreeMap<(RepoId, IssueId), UnchosenState>,
) -> BTreeMap<(RepoId, IssueId), WorkState> {
    states
        .iter()
        .filter_map(|(key, state)| Some((key.clone(), under_choices_of(world, &key.0, &key.1, state)?)))
        .collect()
}

/// Returns `state` of `issue` under what the operator chose about it and did to its pull request.
fn under_choices_of(world: &WorldView<'_>, repo: &RepoId, issue: &IssueId, state: &UnchosenState) -> Option<WorkState> {
    let now = world.snapshot.now_epoch_secs;
    let changes = &world.ledger.pull_request_changes;
    let change = state.pull_request.as_ref().and_then(|head| newer_change(changes, repo, head.number, now));
    state.under(world.chosen(repo, issue), change, now)
}

/// Returns the state of every issue `world` shows, before what the operator chose about it. `forecast` divides the free
/// slots between the queued ones, by the operator's starts too.
fn unchosen_states(world: &WorldView<'_>, forecast: &DispatchForecast) -> BTreeMap<(RepoId, IssueId), UnchosenState> {
    // A paused issue leaves its slot to the work of another, so read what a resume starts with the choices.
    let resume_work = ResumeWork::planned(world);
    let ledger = ledger_without_choices(world);
    let world = &WorldView { ledger: &ledger, ..*world };
    let pass = Pass::new(world, forecast, resume_work);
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

fn ledger_without_choices<'a>(world: &WorldView<'a>) -> Cow<'a, LedgerSnapshot> {
    if world.ledger.issue_choices.is_empty() {
        return Cow::Borrowed(world.ledger);
    }
    let standing_send_backs = Some(standing_send_backs(world));
    Cow::Owned(LedgerSnapshot { issue_choices: BTreeMap::new(), standing_send_backs, ..world.ledger.clone() })
}

/// Returns the pull requests that the operator sent back and that are with an agent, or wait for one.
fn standing_send_backs(world: &WorldView<'_>) -> BTreeSet<(RepoId, u64)> {
    let stands = |(repo, number): &&(RepoId, u64)| {
        world
            .open_pull_request(repo, *number)
            .is_some_and(|(project, pr)| operator_sent_back(world, project, pr).is_some())
    };
    world.ledger.pull_request_changes.keys().filter(stands).cloned().collect()
}

/// Returns the issue of the agent in `terminal`: the one its fingerprint is stored for, else the one of the open pull
/// request its fingerprint is stored for, else the one its label names.
#[must_use]
pub fn issue_of_agent(world: &WorldView<'_>, terminal: &TerminalInfo) -> Option<(RepoId, IssueId)> {
    let repo = RepoId::parse(terminal.labels.get(REPO_LABEL)?).ok()?;
    let of_fingerprint =
        fingerprint_of(terminal).and_then(|fingerprint| issue_of_fingerprint(world, &repo, &fingerprint));
    let issue = of_fingerprint.or_else(|| {
        let tracker = world.project(&repo)?.tracker;
        IssueId::parse_for_tracker(terminal.labels.get(ISSUE_LABEL)?, tracker).ok()
    })?;
    Some((repo, issue))
}

/// Returns the issue in `repo` that `fingerprint` is stored for, else the issue of the open pull request that it is
/// stored for.
pub(crate) fn issue_of_fingerprint(world: &WorldView<'_>, repo: &RepoId, fingerprint: &Fingerprint) -> Option<IssueId> {
    if let Some((issue, _)) = world.fingerprint_owner(repo, fingerprint) {
        return Some(issue.clone());
    }
    let project = world.project(repo)?;
    let pr = project.open_pull_request(world.pull_request_of_fingerprint(repo, fingerprint)?)?;
    issue_of_pull_request(world, project, pr)
}

/// Returns the issues in `project` with an open factory pull request. Such an issue is past the queue whether or not
/// anyone has claimed it, and dispatch launches no agent for it.
pub(crate) fn issues_with_factory_pull_request(world: &WorldView<'_>, project: &ProjectWorld) -> BTreeSet<IssueId> {
    let open_prs = project.open_prs.as_ref().into_iter().flatten();
    open_prs
        .filter(|pr| is_factory_work(world, project, pr))
        .filter_map(|pr| issue_of_pull_request(world, project, pr))
        .collect()
}

/// Returns each issue's open pull request: one with the issue's own fingerprint before one whose branch has a managed
/// worktree, then one a repair may take, then the lowest-numbered.
fn pull_requests_by_issue<'a>(
    world: &WorldView<'_>,
    project: &'a ProjectWorld,
) -> BTreeMap<IssueId, &'a OpenPullRequest> {
    let mut open: Vec<&OpenPullRequest> = project.open_prs.as_ref().into_iter().flatten().collect();
    open.sort_by_cached_key(|pr| {
        (
            !has_issue_fingerprint(world, project, pr),
            !has_worktree(project, &pr.head_ref),
            !may_be_repaired(world, project, pr),
            pr.number,
        )
    });
    let mut pull_requests = BTreeMap::new();
    for pr in open {
        if let Some(issue) = issue_of_pull_request(world, project, pr) {
            pull_requests.entry(issue).or_insert(pr);
        }
    }
    pull_requests
}

/// Returns whether `pr` carries the fingerprint stored for its issue, or is on the issue's own branch with no marker.
fn has_issue_fingerprint(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> bool {
    let marked = world.pr_fingerprint(&project.repo, pr);
    marked.is_some_and(|fingerprint| world.fingerprint_owner(&project.repo, fingerprint).is_some())
        || unmarked_issue_fingerprint(world, project, pr).is_some()
}

/// Returns whether `pr` is the factory's: it has a stored fingerprint, its branch has a managed worktree, or it needs a
/// repair that an agent may take. While the worktrees are unread, any pull request may be.
fn is_factory_work(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> bool {
    let unread = project.worktrees.as_ref().is_none();
    unread
        || world.pr_fingerprint(&project.repo, pr).is_some()
        || has_worktree(project, &pr.head_ref)
        || may_be_repaired(world, project, pr)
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
    resume_work: ResumeWork,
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
    fn new(world: &'p WorldView<'w>, forecast: &'p DispatchForecast, resume_work: ResumeWork) -> Self {
        let (slots, busy_branches) = (Slots::from_world(world), world.busy_branches());
        Self { world, forecast, slots, busy_branches, resume_work }
    }

    fn state_of(&self, issues: &ProjectIssues<'_>, issue: &IssueId) -> Option<UnchosenState> {
        let (world, project) = (self.world, issues.project);
        let repo = &project.repo;
        let listed = project.listed_issue(issue);
        let claimed_now = world.is_issue_claimed(repo, issue);
        let claimed = claimed_now || listed.is_some_and(|listed| listed.stage.is_claimed());
        let dispatched = claimed_now || listed.is_some_and(|listed| world.is_dispatched(project, listed));
        // The snapshot still lists the stage that the issue left, so only the next pass can say where it is.
        let left_queue = world.has_left_triage_stage(repo, issue);
        let queued = listed.filter(|_| !claimed && !left_queue && !issues.underway.contains(issue));
        let mut pull_request = None;
        let (step, mut waits) = if let Some(queued) = queued {
            (Step::Queued, self.queued_waits(project, queued))
        } else if let Some(pr) = issues.pull_requests.get(issue) {
            pull_request = Some(PullRequestHead { number: pr.number, sha: pr.head_sha.clone() });
            let is_sent_back = operator_sent_back(world, project, pr).is_some();
            let step = if is_sent_back { Step::Implementation } else { Step::PullRequest };
            let review = self.review_wait_beside_pull_request(project, issue);
            (step, self.pull_request_waits(issues, issue, pr).into_iter().chain(review).collect())
        } else if !(claimed && owes_spec(world, repo, issue)) && self.is_merged(issues, issue) {
            (Step::Merged, Vec::new())
        } else if let Some(spec) = standing_spec(world, repo, issue) {
            self.spec_state(repo, issue, spec)
        } else if world.ledger.unspecced.contains_key(&(repo.clone(), issue.clone()))
            || (claimed_now && project.spec_enabled)
        {
            (Step::Spec, self.agent_waits(issues, issue, Condition::WritingSpec))
        } else if claimed && dispatched {
            (Step::Implementation, self.agent_waits(issues, issue, Condition::Implementing))
        } else {
            return None;
        };
        // A merged issue has no conditions, whatever its agents asked.
        if step != Step::Merged {
            let agents = issue_agents(world, repo, issue).chain(world.agents_on(repo, issue, AgentStage::Review));
            let requests = agents.filter_map(|agent| request_condition(world, agent));
            waits.extend(requests.map(Wait::Now));
        }
        let resumed = self.resume_work.includes(repo, issue, issues.pull_requests.get(issue).copied());
        waits.extend(resumed.then_some(Wait::Due(None)));
        Some(UnchosenState { step, waits, pull_request })
    }

    fn queued_waits(&self, project: &ProjectWorld, issue: &QueuedIssue) -> Vec<Wait> {
        let same = |other: &QueuedIssue| other.repo == issue.repo && other.issue_id == issue.issue_id;
        if let Some(waiting) = self.forecast.waiting.iter().find(|waiting| same(&waiting.issue)) {
            return waiting.conditions.iter().cloned().map(Wait::Now).collect();
        }
        vec![launch_hold(self.world, project, issue).map_or(Wait::Launch, Wait::Now)]
    }

    /// Returns what a claimed issue with no pull request waits for while its agent does `working`.
    fn agent_waits(&self, issues: &ProjectIssues<'_>, issue: &IssueId, working: Condition) -> Vec<Wait> {
        let world = self.world;
        let stall = self.issue_stall_wait(&issues.project.repo, issue);
        let waits: Vec<Wait> = self.open_review_wait(issues.project, issue).into_iter().chain(stall).collect();
        if !waits.is_empty() {
            return waits;
        }
        if let Some(wait) = self.review_outcome_wait(&issues.project.repo, issue, Some(&working)) {
            return vec![wait];
        }
        let agents = issue_agents(world, &issues.project.repo, issue);
        match classify_agents(agents, |terminal| world.is_terminal_busy(terminal)) {
            ImplementingAgent::Busy => {
                vec![self.work_wait(issue_agents(world, &issues.project.repo, issue), working)]
            }
            ImplementingAgent::Errored(agent) => vec![Wait::Now(Condition::agent_errored(world, agent))],
            ImplementingAgent::Archon(_) | ImplementingAgent::Stalled(_) => vec![Wait::Now(working)],
            ImplementingAgent::BarredArchon(owned) => vec![Wait::Now(Condition::barred_archon(owned))],
            ImplementingAgent::Absent => {
                let launch = self.comment_launch(issues, issue, working);
                vec![launch.unwrap_or_else(|| Wait::Now(Condition::no_agent(world)))]
            }
            ImplementingAgent::Ready(agent) if world.open_request(agent).is_some() => Vec::new(),
            ImplementingAgent::Ready(agent) => {
                let commented = issues.comments_on(|batch| is_about(batch, issue)).is_some();
                let due = commented || !world.letters_for(agent).is_empty();
                vec![if due { self.delivery_wait(agent, working) } else { Wait::Now(working) }]
            }
        }
    }

    /// Returns the wait for the review of a change that goes on while a pull request from another branch names its issue.
    fn review_wait_beside_pull_request(&self, project: &ProjectWorld, issue: &IssueId) -> Option<Wait> {
        let review = self.world.pending_review(&project.repo, issue)?;
        let of_change = project.open_prs.as_ref()?.iter().any(|pr| is_of_change(pr, review));
        if of_change {
            return None;
        }
        self.open_review_wait(project, issue).or_else(|| self.review_outcome_wait(&project.repo, issue, None))
    }

    /// Returns the wait for the implementing agent to hear how the review of its change ended and go on with `working`.
    /// `None` when it has heard, or still works.
    fn review_outcome_wait(&self, repo: &RepoId, issue: &IssueId, working: Option<&Condition>) -> Option<Wait> {
        let review = self.world.pending_review(repo, issue).filter(|review| !review.state.is_open())?;
        let fingerprint = self.world.issue_fingerprint(repo, issue)?;
        match self.slots.hand_over_state(self.world, repo, fingerprint, &review.branch) {
            HandOverState::Underway => None,
            HandOverState::Due => Some(Wait::Due(working.cloned())),
            HandOverState::Held(hold) => Some(Wait::Now(hold)),
        }
    }

    /// Returns the wait of a change for its open review.
    fn open_review_wait(&self, project: &ProjectWorld, issue: &IssueId) -> Option<Wait> {
        let world = self.world;
        let review = world.pending_review(&project.repo, issue).filter(|review| review.state.is_open())?;
        let reviewing = Condition::ReviewingChange;
        if !world.was_review_advanced(review)
            && let Some(next) = next_of_open(world, project, review)
        {
            return Some(match next {
                OpenReviewStep::Move(_) => Wait::Due(Some(reviewing)),
                OpenReviewStep::Start => Wait::unless_held(self.reviewer_hold(project, review), Some(reviewing)),
            });
        }
        if let Some(thread) = world.review_thread(review) {
            return Some(Wait::Now(Condition::ReviewWithOperator { thread: thread.to_owned() }));
        }
        if review.state == ReviewState::Requested && !world.was_review_advanced(review) {
            return Some(Wait::Now(self.reviewer_hold(project, review).unwrap_or(reviewing)));
        }
        let reviewer = world.reviewer_of(review);
        if let Some(blocked) = reviewer.filter(|reviewer| is_blocked_status(&reviewer.status_state)) {
            let asked = blocked.activity.status_message.clone();
            return Some(Wait::Now(Condition::ReviewerAwaitsOperator { terminal: blocked.address.clone(), asked }));
        }
        Some(self.work_wait(reviewer, reviewing))
    }

    /// Returns what keeps a reviewer from starting on `review`.
    fn reviewer_hold(&self, project: &ProjectWorld, review: &ChangeReview) -> Option<Condition> {
        let entry = self.world.chosen_reviewer(review)?;
        self.slots.check_reviewer(self.world, &project.repo, &entry).err()
    }

    fn issue_stall_wait(&self, repo: &RepoId, issue: &IssueId) -> Option<Wait> {
        self.stall_wait(self.world.issue_fingerprint(repo, issue)?)
    }

    /// Returns the wait of the work carrying `fingerprint` once its agent stalled: for the operator, or for the session or
    /// the new agent that goes on with it. `None` when nothing stalled, or another agent already took the work over.
    fn stall_wait(&self, fingerprint: &Fingerprint) -> Option<Wait> {
        let world = self.world;
        match world.fingerprinted_agent(fingerprint) {
            ImplementingAgent::Stalled(stalled) => Some(world.stall_with_operator(stalled).map_or_else(
                || {
                    let working = Condition::working_at(stalled.run.stage);
                    Wait::unless_held(self.slots.follow_up_hold(world, stalled), Some(working))
                },
                Wait::Now,
            )),
            // An agent that this pass stopped has no terminal left, and its follow-up starts in the next pass.
            ImplementingAgent::Busy if world.live_agents_with(fingerprint).next().is_none() => {
                world.stall_hold(fingerprint).map(|stall| Wait::Now(stall.condition(world)))
            }
            ImplementingAgent::Busy
            | ImplementingAgent::Ready(_)
            | ImplementingAgent::Errored(_)
            | ImplementingAgent::Archon(_)
            | ImplementingAgent::BarredArchon(_)
            | ImplementingAgent::Absent => None,
        }
    }

    /// Returns the wait of `working`, which the `agents` on an issue are taken with. Once all those asked to stop rest,
    /// and none other is mid-turn, the daemon has yet to tell them to continue.
    fn work_wait<'a>(&self, agents: impl IntoIterator<Item = &'a TerminalInfo>, working: Condition) -> Wait {
        let (asked, others): (Vec<_>, Vec<_>) =
            agents.into_iter().partition(|agent| self.world.rests_after_stop_request(agent));
        match asked.first() {
            Some(agent) if !others.iter().any(|other| self.world.is_terminal_mid_turn(other)) => {
                self.delivery_wait(agent, working)
            }
            _ => Wait::Now(working),
        }
    }

    /// Returns the wait of work that `working` names and the resting agent in `agent` has yet to hear of.
    fn delivery_wait(&self, agent: &TerminalInfo, working: Condition) -> Wait {
        Wait::unless_held(self.slots.delivery_hold(self.world, agent), Some(working))
    }

    /// Returns what comment hand-over's launch of an agent for `issue` waits for, `working` once nothing holds it, or
    /// `None` when no comment calls for one.
    fn comment_launch(&self, issues: &ProjectIssues<'_>, issue: &IssueId, working: Condition) -> Option<Wait> {
        let repo = &issues.project.repo;
        let batch = issues.comments_on(|batch| is_about(batch, issue))?;
        match reach(self.world, repo, &batch.fingerprint, &batch.branch) {
            Err(hold) => Some(Wait::Now(hold)),
            Ok(Some(Reach::Launch(Some(_)))) => Some(self.launch_wait(&Role::Implementation, repo, working)),
            Ok(_) => None,
        }
    }

    /// Returns the wait of work that `working` names and a new agent for `role` starts.
    fn launch_wait(&self, role: &Role, repo: &RepoId, working: Condition) -> Wait {
        Wait::unless_held(self.slots.launch_hold(self.world, role, repo), Some(working))
    }

    fn spec_state(&self, repo: &RepoId, issue: &IssueId, spec: &SubmittedSpec) -> (Step, Vec<Wait>) {
        let world = self.world;
        let denied = spec.denied_ruling().is_some();
        let step = if denied { Step::Spec } else { Step::SpecReview };
        let spec_agents: Vec<&TerminalInfo> = world.agents_on(repo, issue, AgentStage::Spec).collect();
        if spec_agents.iter().any(|terminal| world.is_terminal_busy(terminal)) {
            return (step, vec![self.work_wait(spec_agents, Condition::WritingSpec)]);
        }
        if let Some(wait) = self.issue_stall_wait(repo, issue) {
            return (step, vec![wait]);
        }
        let waits = match handover_fingerprint(world, repo, issue, &spec_agents) {
            Err(hold) => vec![Wait::Now(hold)],
            Ok(fingerprint) => match &spec.review {
                SpecReview::Ruled(ruling) if denied => {
                    self.denial_wait(spec, &denial(repo, issue, spec, ruling), fingerprint).into_iter().collect()
                }
                SpecReview::Ruled(_) => {
                    vec![Wait::HandOver(self.slots.launch_hold(world, &Role::Implementation, repo))]
                }
                SpecReview::WithAeon | SpecReview::WithOperator => {
                    self.review_wait(repo, issue, spec).into_iter().collect()
                }
            },
        };
        (step, waits)
    }

    /// Returns what `spec` waits for beside the open pull request of `issue`. An agent at work on the pull request can
    /// hold the hand-over, and the spec still waits for its ruling.
    fn standing_spec_waits(&self, repo: &RepoId, issue: &IssueId, spec: &SubmittedSpec) -> Vec<Wait> {
        let (_, mut waits) = self.spec_state(repo, issue, spec);
        let ruling = review_hold(self.world, repo, spec);
        let unlisted = ruling.filter(|ruling| !waits.iter().any(|wait| wait.condition() == Some(ruling)));
        waits.extend(unlisted.map(Wait::Now));
        waits
    }

    /// Returns the wait for a verdict on `spec`, which is due while the daemon has yet to put the spec before anyone.
    fn review_wait(&self, repo: &RepoId, issue: &IssueId, spec: &SubmittedSpec) -> Option<Wait> {
        let world = self.world;
        let hold = review_hold(world, repo, spec)?;
        let unsent = match spec.review {
            SpecReview::WithAeon if hold == Condition::SpecWithOperator => true,
            // An aeon this pass messaged was asked, and the ledger this pass read does not say so yet.
            SpecReview::WithAeon => aeon_to_ask(world, repo, issue, spec)
                .is_some_and(|aeon| !world.overlay.messaged_terminals.contains(&aeon.address)),
            SpecReview::WithOperator | SpecReview::Ruled(_) => false,
        };
        Some(if unsent { Wait::Due(Some(hold)) } else { Wait::Now(hold) })
    }

    fn denial_wait(&self, spec: &SubmittedSpec, denial: &SpecDenial, fingerprint: &Fingerprint) -> Option<Wait> {
        let world = self.world;
        Some(match denial_route(world, spec, denial, fingerprint) {
            DenialRoute::Message(agent) if world.open_request(agent).is_some() => {
                let held = self.slots.delivery_hold(world, agent).is_some();
                return (!held).then_some(Wait::Due(None));
            }
            DenialRoute::Told(agent) if world.open_request(agent).is_some() => return None,
            DenialRoute::Message(agent) => self.delivery_wait(agent, Condition::WritingSpec),
            DenialRoute::Told(_) | DenialRoute::Busy => Wait::Now(Condition::WritingSpec),
            DenialRoute::Launch => self.launch_wait(&Role::Spec, &denial.repo, Condition::WritingSpec),
            DenialRoute::Gone => Wait::Now(Condition::no_agent(world)),
            DenialRoute::Errored(agent) => Wait::Now(Condition::agent_errored(world, agent)),
        })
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

    fn pull_request_waits(&self, issues: &ProjectIssues<'_>, issue: &IssueId, pr: &OpenPullRequest) -> Vec<Wait> {
        let (world, project) = (self.world, issues.project);
        let repo = &project.repo;
        let repair = |fingerprint: &Fingerprint, working: Condition| match self.slots.hand_over_state(
            world,
            repo,
            fingerprint,
            &pr.head_ref,
        ) {
            HandOverState::Underway => Wait::Now(working),
            HandOverState::Due => Wait::Due(Some(working)),
            HandOverState::Held(hold) => Wait::Now(hold),
        };
        let of_pull_request = world.pr_fingerprint(repo, pr);
        let of_issue = world.issue_fingerprint(repo, issue).filter(|carried| of_pull_request != Some(*carried));
        let mut waits: Vec<Wait> =
            of_pull_request.into_iter().chain(of_issue).filter_map(|carried| self.stall_wait(carried)).collect();
        let has_stalled = !waits.is_empty();
        let is_sent_back = operator_sent_back(world, project, pr).is_some();
        let repair_due = ci_repair(world, project, pr, &self.busy_branches);
        match &pr.ci {
            // Failed lints are repaired without waiting for a CI run that goes again.
            HeadCi::Unfinished if matches!(repair_due, Some(Ok(_))) => {}
            HeadCi::Unfinished => waits.push(Wait::Now(Condition::Ci)),
            HeadCi::Failed(_) => {}
            // What keeps the head from merging waits for no one while an agent changes it.
            HeadCi::Passed if is_sent_back => {}
            HeadCi::Passed => waits.extend(passed_waits(world, project, pr)),
            HeadCi::Other(conclusion) => {
                waits.push(Wait::Now(Condition::CiInconclusive { conclusion: conclusion.clone() }));
            }
        }
        // The lints start once CI passes, so a status on any other head comes from an earlier run of its CI. It holds while
        // CI repeats, and `passed_waits` reads it once CI has passed.
        if pr.lints.is_some() && pr.ci != HeadCi::Passed {
            waits.extend(lints_condition(world, project, pr).map(Wait::Now));
        }
        waits.extend(repair_due.map(|due| {
            due.map_or_else(Wait::Now, |due| repair(due.fingerprint.as_fingerprint(), due.cause.working()))
        }));
        waits.extend(conflict_repair(world, project, pr).map(|due| {
            due.map_or_else(Wait::Now, |due| repair(due.fingerprint.as_fingerprint(), Condition::ResolvingConflict))
        }));
        let batch = issues.comments_on(|batch| batch.branch == pr.head_ref || is_about(batch, issue));
        if let Some(batch) = batch {
            waits.push(Wait::Now(Condition::AnsweringReview));
            let state = self.slots.hand_over_state(world, repo, &batch.fingerprint, &batch.branch);
            if let HandOverState::Held(hold) = state {
                waits.push(Wait::Now(hold));
            }
        }
        // An archon hears of its pull request in its mailbox, so no terminal that matches the issue can be stuck on it.
        let agent = world
            .archon_worktree_of(repo, pr)
            .is_none()
            .then(|| classify_agents(issue_agents(world, repo, issue), |terminal| world.is_terminal_busy(terminal)));
        let stuck = agent.and_then(|agent| match agent {
            ImplementingAgent::Errored(agent) => Some(Condition::agent_errored(world, agent)),
            // Comment hand-over starts an agent for a new comment. Nothing starts one for a thread it already handled.
            ImplementingAgent::Absent if batch.is_none() && pr.unresolved_threads && !has_stalled && !is_sent_back => {
                Some(Condition::no_agent(world))
            }
            ImplementingAgent::Absent
            | ImplementingAgent::Ready(_)
            | ImplementingAgent::Archon(_)
            | ImplementingAgent::BarredArchon(_)
            | ImplementingAgent::Stalled(_)
            | ImplementingAgent::Busy => None,
        });
        if let Some(stuck) = stuck {
            if batch.is_none() {
                waits.retain(|wait| *wait != Wait::Now(Condition::AnsweringReview));
            }
            waits.push(Wait::Now(stuck));
        }
        waits.extend(self.due_message_wait(project, pr));
        match due_triage(project, pr) {
            Some(DueTriage::Run) => start_triage(&mut waits, |run| {
                matches!(run, Condition::ReviewTriage | Condition::Lints).then(|| run.clone())
            }),
            Some(DueTriage::Judgement) => start_triage(&mut waits, |held| {
                matches!(held, Condition::ReviewTriage | Condition::HeldByReviewTriage { .. })
                    .then_some(Condition::ReviewTriage)
            }),
            None => {}
        }
        // The hand-over of a submitted spec goes on whatever its issue's pull request waits for.
        let spec_waits =
            standing_spec(world, repo, issue).map_or_else(Vec::new, |spec| self.standing_spec_waits(repo, issue, spec));
        waits.extend(busy_condition(world, repo, issue, waits.iter().chain(&spec_waits)).map(Wait::Now));
        let agent_work = |wait| match wait {
            Wait::Now(working) if working.waits_on() == WaitsOn::Agent => {
                self.work_wait(issue_agents(world, repo, issue), working)
            }
            other @ (Wait::Now(_) | Wait::Due(_) | Wait::Launch | Wait::HandOver(_) | Wait::Start(_)) => other,
        };
        waits.into_iter().map(agent_work).chain(spec_waits).collect()
    }

    /// Returns the wait of a verdict, a branch update, or an answer that the resting agent on `pr` has yet to hear.
    fn due_message_wait(&self, project: &ProjectWorld, pr: &OpenPullRequest) -> Option<Wait> {
        let world = self.world;
        let updates = world.pending_branch_updates(&project.repo);
        let news =
            unheard_verdict(world, project, pr).is_some() || updates.iter().any(|update| update.has_landed_on(pr));
        match world.pr_agent(&project.repo, pr) {
            ImplementingAgent::Ready(agent) if news || !world.letters_for(agent).is_empty() => {
                Some(Wait::unless_held(self.slots.delivery_hold(world, agent), None))
            }
            ImplementingAgent::Archon(_) if news => Some(Wait::Due(None)),
            ImplementingAgent::BarredArchon(owned) if news => Some(Wait::Now(Condition::barred_archon(owned))),
            ImplementingAgent::Ready(_)
            | ImplementingAgent::Archon(_)
            | ImplementingAgent::BarredArchon(_)
            | ImplementingAgent::Busy
            | ImplementingAgent::Stalled(_)
            | ImplementingAgent::Errored(_)
            | ImplementingAgent::Absent => None,
        }
    }
}

/// Review triage that the daemon has yet to start on a head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DueTriage {
    /// A run in the project's CI.
    Run,
    /// The daemon's own judgement.
    Judgement,
}

fn due_triage(project: &ProjectWorld, pr: &OpenPullRequest) -> Option<DueTriage> {
    if is_triage_due(project, pr) {
        return Some(DueTriage::Run);
    }
    judgement_due(project, pr).map(|_| DueTriage::Judgement)
}

/// Marks as due the review triage that the daemon has to start. `started` returns what a condition becomes once triage
/// starts, or `None` for one that triage does not settle.
fn start_triage(waits: &mut Vec<Wait>, started: impl Fn(&Condition) -> Option<Condition>) {
    let mut shown = false;
    for wait in waits.iter_mut() {
        if let Wait::Now(condition) = wait
            && let Some(run) = started(condition)
        {
            *wait = Wait::Due(Some(run));
            shown = true;
        }
    }
    // Triage also starts on a head whose CI failed, where the state does not show it.
    if !shown {
        waits.push(Wait::Due(None));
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

/// Returns the live agents working on `issue`: those carrying its fingerprint or that of a pull request which belongs to
/// it, and those labelled with it. Leaves out a reviewer, which changes nothing.
fn issue_agents<'a>(world: &WorldView<'a>, repo: &RepoId, issue: &IssueId) -> impl Iterator<Item = &'a TerminalInfo> {
    let carries = move |terminal: &TerminalInfo| {
        let carried = fingerprint_of(terminal).and_then(|carried| issue_of_fingerprint(world, repo, &carried));
        carried.as_ref() == Some(issue)
    };
    let labelled: BTreeSet<&str> = world.agents_labelled(repo, issue).map(|t| t.address.as_str()).collect();
    world.active_terminals().filter(move |t| !is_reviewer(t) && (labelled.contains(t.address.as_str()) || carries(t)))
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
    let spec = world.awaiting_handover(repo, issue)?;
    let mut implementers = world.agents_on(repo, issue, AgentStage::Implement);
    let taken = implementers.any(|agent| world.was_launched_this_pass(&agent.address));
    (!taken).then_some(spec)
}

/// Returns the issue the open pull request `pr` in `project` belongs to.
#[must_use]
pub fn issue_of_pull_request(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> Option<IssueId> {
    owner(world, project, world.pr_fingerprint(&project.repo, pr), &pr.body, &pr.head_ref)
}

/// Returns the issue the closed pull request `pr` in `project` belongs to.
pub(crate) fn issue_of_closed_pull_request(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &ClosedPullRequest,
) -> Option<IssueId> {
    owner(world, project, Fingerprint::in_body(&pr.body).as_ref(), &pr.body, &pr.head_ref)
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
    let issues = project.issues.as_slice();
    fingerprint
        .and_then(|fingerprint| world.fingerprint_owner(&project.repo, fingerprint))
        .map(|(issue, _)| issue.clone())
        .or_else(|| branch_issue(head_ref, issues, project.tracker))
        .or_else(|| IssueId::from_number(project.tracker, linked_issue_number(body, head_ref)?))
}

/// Returns the issues whose pull request merged, as the closed pull requests and the worktrees show.
pub(crate) fn merged_issues(world: &WorldView<'_>, project: &ProjectWorld) -> BTreeSet<IssueId> {
    let closed = project.closed_prs.as_ref().into_iter().flatten().filter(|pr| pr.merged);
    let closed = closed.filter_map(|pr| issue_of_closed_pull_request(world, project, pr));
    let issues = project.issues.as_slice();
    let worktrees = project.worktrees.as_ref().into_iter().flatten();
    let worktrees = worktrees
        .filter(|state| state.pull_request == PullRequestBranchState::Merged)
        .filter_map(|state| branch_issue(&state.worktree.branch, issues, project.tracker));
    closed.chain(worktrees).collect()
}

fn is_about(batch: &CommentBatch, issue: &IssueId) -> bool {
    matches!(&batch.work, BranchWork::Issue { issue: about, .. } if about == issue)
}

/// Returns what a working agent does on a pull request that `waits` give no agent's work for.
fn busy_condition<'a>(
    world: &WorldView<'_>,
    repo: &RepoId,
    issue: &IssueId,
    waits: impl Iterator<Item = &'a Wait> + Clone,
) -> Option<Condition> {
    let busy = issue_agents(world, repo, issue).any(|terminal| world.is_terminal_busy(terminal));
    // An agent that holds the spec hand-over is at work on the pull request, which `FingerprintLive` does not say.
    let mut conditions =
        waits.filter_map(Wait::condition).filter(|condition| !matches!(condition, Condition::FingerprintLive { .. }));
    if !busy || conditions.clone().any(|condition| condition.waits_on() == WaitsOn::Agent) {
        return None;
    }
    let held = conditions.any(|condition| matches!(condition, Condition::HeldByReviewTriage { .. }));
    Some(if held { Condition::AnsweringReview } else { Condition::Implementing })
}

/// Returns what keeps a pull request whose CI passed from merging, and the merge itself once nothing does.
fn passed_waits(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> Vec<Wait> {
    let holds = merge_holds(pr, &project.default_branch, project.forge, &project.maintainer, project.lints);
    // Count mergeability the forge still computes as egregore's wait for the merge.
    let mergeable = matches!(pr.mergeable, Mergeability::Clean | Mergeability::Unknown);
    if mergeable && holds.iter().all(|hold| *hold == MergeHold::Mergeability) {
        return vec![Wait::unless_held(queue_hold(project), Some(Condition::Merge))];
    }
    holds
        .into_iter()
        .filter_map(|hold| match hold {
            MergeHold::Base => Some(Condition::StackedOn { base: pr.base_ref.clone() }),
            MergeHold::ReviewTriage => review_triage_condition(world, project, pr),
            MergeHold::Lints => lints_condition(world, project, pr),
            MergeHold::UnresolvedThreads => Some(Condition::AnsweringReview),
            MergeHold::Mergeability => (pr.mergeable == Mergeability::Blocked).then_some(Condition::MergeBlocked),
            MergeHold::Ci => None,
        })
        .map(Wait::Now)
        .collect()
}

/// An open pull request that waits for the operator to approve it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeldPullRequest<'a> {
    pub pull_request: &'a OpenPullRequest,
    pub hold: PullRequestHold,
}

/// Returns each open pull request of `project` that is held for the operator, whether or not it belongs to an issue.
///
/// Includes one that review triage sent back to an agent which no longer takes it. Leaves out one that the operator sent
/// back, while it is with its agent, and one that only its lints hold, since that hold has a thread on the board.
#[must_use]
pub fn pull_requests_held_for_operator<'a>(
    world: &WorldView<'_>,
    project: &'a ProjectWorld,
) -> Vec<HeldPullRequest<'a>> {
    // The state of an issue shows a hold of its pull request before what the operator chose, so list the hold by it too.
    let ledger = ledger_without_choices(world);
    let unchosen = &WorldView { ledger: &ledger, ..*world };
    let busy_branches = unchosen.busy_branches();
    let open_prs = project.open_prs.as_slice();
    open_prs
        .iter()
        .filter(|pr| pr.ci == HeadCi::Passed && due_triage(project, pr).is_none())
        .filter(|pr| operator_sent_back(world, project, pr).is_none())
        .filter_map(|pr| {
            let waits = passed_waits(unchosen, project, pr);
            let unrepaired = ci_repair(unchosen, project, pr, &busy_branches).and_then(Result::err);
            let of_operator = waits.iter().filter_map(Wait::condition).any(|condition| *condition == Condition::Merge)
                && is_held_by_operator(world, project, pr);
            let hold = waits.iter().filter_map(Wait::condition).chain(&unrepaired).find_map(operator_hold);
            let hold = hold.or(of_operator.then_some(PullRequestHold::Operator))?;
            Some(HeldPullRequest { pull_request: pr, hold })
        })
        .collect()
}

/// Returns whether the operator keeps `pr` from merging. One that they released waits only for the undo time.
pub(crate) fn is_held_by_operator(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> bool {
    world.chosen_for_pull_request(project, pr).is_some_and(|chosen| chosen.choice.held_at.is_some())
}

const fn operator_hold(condition: &Condition) -> Option<PullRequestHold> {
    if matches!(
        condition,
        Condition::HeldByReviewTriage { .. } | Condition::RepairAttemptsUsedUp { repair: Repair::SendBack, .. }
    ) {
        Some(PullRequestHold::ReviewTriage)
    } else if matches!(condition, Condition::AwaitsReapproval) {
        Some(PullRequestHold::AwaitsReapproval)
    } else {
        None
    }
}

/// Returns what `pr`'s lints wait for, or `None` when they hold nothing up or CI repair takes their failure.
fn lints_condition(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> Option<Condition> {
    match project.uncleared_lints(pr) {
        None => (!project.lints_clear(pr) || project.lints_hold_pipeline(pr)).then_some(Condition::Lints),
        Some(status) if is_lint_failure(&status.verdict) => {
            let waits_for = if world.is_approved(project, pr) { Condition::Lints } else { Condition::AwaitsReapproval };
            world.awaits_reapproval(&project.repo, pr).then_some(waits_for)
        }
        Some(status) => Some(Condition::HeldByLints { reason: status.verdict.description.clone() }),
    }
}

/// Returns what `pr` waits for from review triage, or `None` when CI repair takes the change that it sent back.
fn review_triage_condition(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> Option<Condition> {
    if sent_back(world, project, pr).is_some() {
        return None;
    }
    Some(match triage_ruling(project, pr) {
        None => Condition::ReviewTriage,
        // Review triage passes a head that the maintainer approved, once it has read the approval.
        Some(_) if world.is_approved(project, pr) => Condition::ReviewTriage,
        Some(_) if world.awaits_reapproval(&project.repo, pr) => Condition::AwaitsReapproval,
        Some(verdict) => Condition::HeldByReviewTriage { reason: verdict.description.clone() },
    })
}

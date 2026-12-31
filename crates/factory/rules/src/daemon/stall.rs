//! Stall watch: judges each daemon-launched agent by its stage and what its session shows, nudges a stalled agent
//! once per stall, and stops it when it is still stalled a stall window after the nudge. `StalledRuns` then resumes the
//! session, starts a new agent, or asks the operator.

use std::fmt;

use crate::daemon::Stage;
use crate::daemon::effect::{EffectKey, EffectKind, Intent, MessagePurpose};
use crate::daemon::implementing_agent::innermost_checkout;
use crate::daemon::reconciler::Reconciler;
use crate::daemon::slots::Slots;
use crate::daemon::world::{
    HARNESS_LABEL, ISSUE_LABEL, PULL_REQUEST_LABEL, REPO_LABEL, STAGE_LABEL, WorldView, is_busy_status,
};
use crate::ports::{
    AgentObservation, AgentStage, HeadCi, IssueId, OpenPullRequest, PressureSpan, RepoId, RunWork, TerminalInfo,
};

mod follow_up;
#[cfg(test)]
mod tests;
mod text;
mod usage_limit;

pub use egregore_contracts::advance_activity;
use egregore_contracts::is_blocked_status;
pub(crate) use follow_up::{StallFollowUp, StalledWork, follow_up};
pub(crate) use text::stall_question;
pub use text::{earlier_agent_report, format_duration, pull_request_state, resume_message, send_back_comment, shorten};
pub use usage_limit::{EndedCooldown, RecordedPause, UsageLimitPause};
pub(crate) use usage_limit::{pause_event, running_limit};

/// Nudges each stalled agent once per stall and stops one still stalled a stall window after its nudge.
#[derive(Debug, Clone, Copy, Default)]
pub struct StallWatch;

/// A daemon-launched agent as its terminal labels name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelledAgent {
    pub terminal: String,
    pub repo: RepoId,
    pub harness: String,
    pub stage: AgentStage,
    pub work: Work,
}

/// The issue or pull request an agent works on, as its terminal label writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Work {
    /// An issue as `IssueId` displays it: `#21` or `OPS-7`.
    Issue(String),
    PullRequest(u64),
}

impl fmt::Display for Work {
    /// Writes the work as log lines name it: `#21`, `OPS-7`, or `pull request #47`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Issue(issue) => f.write_str(issue),
            Self::PullRequest(number) => write!(f, "pull request #{number}"),
        }
    }
}

/// What the daemon saw of an agent in one pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub agent: LabelledAgent,
    pub state: String,
    pub status_message: Option<String>,
    pub foreground: Option<String>,
    /// When the agent last changed its state, status message, or foreground command, or last got a transcript entry,
    /// whichever is latest (Unix epoch seconds).
    pub quiet_since: u64,
    /// When memory pressure held the agent back. The spans may overlap, or lie outside the quiet time.
    pub pressure: Vec<PressureSpan>,
    pub observed_at: u64,
    /// When the agent's terminal started (Unix epoch seconds), or `None` when the harness does not say.
    pub started_at: Option<u64>,
    /// The issue a spec or implementing agent works on and its stage, when the tracker lists it as open at a stage.
    pub issue: Option<(IssueId, Stage)>,
    /// The branch checked out where the agent works, or `None` when no checkout holds its working directory.
    pub branch: Option<BranchObservation>,
    /// When the harness's usage limit resets, if the agent rests at one and its screen shows the time.
    pub usage_limit_resets_at: Option<u64>,
}

/// A branch, its head commit, and its open pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchObservation {
    pub name: String,
    pub head: String,
    pub pull_request: Option<OpenPullRequest>,
}

/// An agent's observation and the daemon's judgment of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assessment {
    pub observation: Observation,
    pub verdict: Verdict,
}

/// Whether an agent is doing what its stage expects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Working, and not stuck on one status.
    Acting,
    /// Nothing is expected of it yet: its pull request awaits CI or review, it asked for an approval or an answer, or
    /// it was asked to stop.
    Waiting,
    Stalled(Stall),
}

/// The step an agent's stage expects and the agent has not taken for its stall window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stall {
    /// A spec agent rests with no spec submitted for the claim episode.
    NoSpec { episode: u64 },
    /// A spec agent rests with no new revision after it heard that `revision` was denied.
    DeniedSpec { episode: u64, revision: u32 },
    /// An implementing agent rests with no open pull request on its branch.
    NoPullRequest,
    /// A reviewer rests with no report submitted for this review of the change.
    NoReport { number: u32 },
    /// A CI repair agent rests while CI still fails on the head the daemon gave it.
    RedCi { pr_number: u64, head_sha: String },
    /// A working agent keeps one status message and foreground command, and its transcript gets no entry.
    SameStatus,
}

/// A stalled agent the daemon nudges, and the stall window it gives the nudge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StallNotice {
    pub observation: Observation,
    pub stall: Stall,
    pub window_minutes: u64,
}

/// A stalled agent the daemon stops, and when it was nudged (Unix epoch seconds).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StallReport {
    pub observation: Observation,
    pub stall: Stall,
    pub nudged_at: u64,
}

impl Reconciler for StallWatch {
    fn name(&self) -> &'static str {
        "stall watch"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut slots = Slots::from_world(world);
        world
            .active_terminals()
            .flat_map(|terminal| {
                let pause = UsageLimitPause::paused(world, terminal).map(Intent::record_usage_limit);
                pause.into_iter().chain(intervene(world, &mut slots, terminal))
            })
            .collect()
    }
}

fn intervene(world: &WorldView<'_>, slots: &mut Slots, terminal: &TerminalInfo) -> Option<Intent> {
    let Assessment { observation, verdict: Verdict::Stalled(stall) } = assess(world, terminal)? else {
        return None;
    };
    let window_minutes = world.config.stall_minutes(&observation.agent.harness);
    match nudged_at(world, &observation, &stall) {
        None => Some(nudge(world, slots, terminal, StallNotice { observation, stall, window_minutes })),
        Some(nudged_at) if observation.actionable_secs_since(nudged_at) >= window_minutes.saturating_mul(60) => {
            Some(Intent::stop_agent(StallReport { observation, stall, nudged_at }))
        }
        Some(_) => None,
    }
}

/// Nudges a working agent, which already holds its slot, at once. A resting agent wakes only once it gets a slot, and
/// its nudge is held for a later pass otherwise.
fn nudge(world: &WorldView<'_>, slots: &mut Slots, terminal: &TerminalInfo, notice: StallNotice) -> Intent {
    slots.deliver(world, terminal, MessagePurpose::Nudge(Box::new(notice)))
}

/// Judges the agent in `terminal`, or returns `None` when it cannot be judged: it lacks stage labels, the daemon
/// launched or messaged it earlier in this pass, it has no activity mark yet, or a slice its stage needs was not
/// freshly read.
#[must_use]
pub fn assess(world: &WorldView<'_>, terminal: &TerminalInfo) -> Option<Assessment> {
    let agent = LabelledAgent::read(terminal)?;
    let touched =
        world.overlay.messaged_terminals.contains(&terminal.address) || world.was_launched_this_pass(&terminal.address);
    if touched {
        return None;
    }
    let project = world.project(&agent.repo)?;
    let open_prs = project.open_prs.as_ref()?;
    let checkouts = world.active_checkouts(&agent.repo)?;
    let issue = match &agent.work {
        Work::Issue(label) => {
            let listed = project.issues.as_ref()?.iter().find(|issue| issue.issue_id.to_string() == *label);
            listed.map(|issue| (issue.issue_id.clone(), issue.stage))
        }
        Work::PullRequest(_) => None,
    };
    let mark = world.ledger.activity.get(&terminal.address)?;
    let branch = innermost_checkout(&terminal.cwd, &checkouts).map(|checkout| BranchObservation {
        name: checkout.branch.clone(),
        head: checkout.head.clone(),
        pull_request: open_prs.iter().find(|pr| pr.head_ref == checkout.branch).cloned(),
    });
    let observation = Observation {
        agent,
        state: terminal.status_state.clone(),
        status_message: terminal.activity.status_message.clone(),
        foreground: terminal.activity.foreground.clone(),
        quiet_since: mark.since.max(terminal.activity.status_since_epoch_secs.unwrap_or(0)),
        pressure: mark.pressure.clone(),
        observed_at: world.snapshot.now_epoch_secs,
        started_at: terminal.activity.started_at_epoch_secs,
        issue,
        branch,
        usage_limit_resets_at: terminal.activity.usage_limit.as_ref().and_then(|limit| limit.resets_at),
    };
    let waits = world.is_waiting(terminal);
    let verdict = if waits { Verdict::Waiting } else { judge(world, &observation, open_prs) };
    Some(Assessment { observation, verdict })
}

fn judge(world: &WorldView<'_>, observation: &Observation, open_prs: &[OpenPullRequest]) -> Verdict {
    if observation.waits_out_usage_limit() || observation.is_reviewer_awaiting_person() {
        return Verdict::Waiting;
    }
    let working = is_busy_status(&observation.state);
    let expected = if working { Some(Stall::SameStatus) } else { expected_step(world, observation, open_prs) };
    let window_secs = world.config.stall_minutes(&observation.agent.harness).saturating_mul(60);
    match expected {
        Some(stall) if observation.quiet_secs() >= window_secs => Verdict::Stalled(stall),
        _ if working => Verdict::Acting,
        _ => Verdict::Waiting,
    }
}

/// Returns the step a resting agent's stage still expects of it, or `None` when it waits on someone else.
fn expected_step(world: &WorldView<'_>, observation: &Observation, open_prs: &[OpenPullRequest]) -> Option<Stall> {
    let agent = &observation.agent;
    match (&agent.stage, &agent.work) {
        (AgentStage::Spec, _) => {
            let issue = observation.claimed_issue()?;
            if let Some(spec) = world.awaiting_handover(&agent.repo, issue) {
                return spec
                    .is_returned()
                    .then_some(Stall::DeniedSpec { episode: spec.episode, revision: spec.revision });
            }
            let episode = world.ledger.unspecced.get(&(agent.repo.clone(), issue.clone()))?;
            Some(Stall::NoSpec { episode: *episode })
        }
        (AgentStage::Implement, _) => {
            let issue = observation.claimed_issue()?;
            if world.pending_review(&agent.repo, issue).is_some() {
                // The agent ended its turn to wait for the reviewer, and hears from the daemon how the review ends.
                return None;
            }
            let branch = observation.branch.as_ref()?;
            branch.pull_request.is_none().then_some(Stall::NoPullRequest)
        }
        (AgentStage::Repair, Work::PullRequest(number)) => {
            let pr = open_prs.iter().find(|pr| pr.number == *number)?;
            let HeadCi::Failed(failure) = &pr.ci else {
                return None;
            };
            let handed_out = world.ci_repair_attempts(&agent.repo, pr.number, &pr.head_sha) >= 1;
            (handed_out && !failure.has_newer_run)
                .then(|| Stall::RedCi { pr_number: pr.number, head_sha: pr.head_sha.clone() })
        }
        (AgentStage::Review, _) => {
            let review = world.review_in(&agent.terminal)?;
            Some(Stall::NoReport { number: review.id.number })
        }
        (AgentStage::Repair, Work::Issue(_)) => None,
    }
}

/// Returns when the stall watch nudged the agent for this stall, if it did.
#[must_use]
pub fn nudged_at(world: &WorldView<'_>, observation: &Observation, stall: &Stall) -> Option<u64> {
    world.ledger.nudges.get(&(observation.agent.stall_subject(), recorded_event(observation, stall))).copied()
}

/// Returns the key recording `kind` ([`EffectKind::Nudge`] or [`EffectKind::Stop`]) for `stall` of the observed agent.
#[must_use]
pub fn stall_key(kind: EffectKind, observation: &Observation, stall: &Stall) -> EffectKey {
    EffectKey { kind, subject: observation.agent.stall_subject(), event: recorded_event(observation, stall) }
}

/// Returns the event of `stall` as the ledger records it. It names the start of the terminal, because the terminal of a
/// resumed session can get the address of the old one, and what happened there says nothing about the new one.
fn recorded_event(observation: &Observation, stall: &Stall) -> String {
    let event = stall.event(observation);
    match observation.started_at {
        Some(started_at) => format!("{event}, terminal started at {started_at}"),
        None => event,
    }
}

impl LabelledAgent {
    /// Reads an agent's labels, or returns `None` for a terminal lacking its harness, repository, stage, or the issue
    /// or pull request its stage works on.
    #[must_use]
    pub fn read(terminal: &TerminalInfo) -> Option<Self> {
        let label = |key: &str| terminal.labels.get(key);
        let stage = AgentStage::from_label(label(STAGE_LABEL)?)?;
        let work = match stage {
            AgentStage::Spec | AgentStage::Implement | AgentStage::Review => Work::Issue(label(ISSUE_LABEL)?.clone()),
            AgentStage::Repair => Work::PullRequest(label(PULL_REQUEST_LABEL)?.parse().ok()?),
        };
        Some(Self {
            terminal: terminal.address.clone(),
            repo: RepoId::parse(label(REPO_LABEL)?).ok()?,
            harness: label(HARNESS_LABEL)?.clone(),
            stage,
            work,
        })
    }

    /// Returns the agent of `run`.
    #[must_use]
    pub fn of_run(run: &AgentObservation) -> Self {
        Self {
            terminal: run.terminal.clone(),
            repo: run.repo.clone(),
            harness: run.harness.clone(),
            stage: run.stage,
            work: match &run.work {
                RunWork::Issue(issue) => Work::Issue(issue.clone()),
                RunWork::PullRequest(number) => Work::PullRequest(*number),
            },
        }
    }

    /// Returns the ledger subject of this agent's nudges, stops, and usage-limit pauses.
    #[must_use]
    pub fn stall_subject(&self) -> String {
        let work = match &self.work {
            Work::Issue(issue) => issue.clone(),
            Work::PullRequest(number) => format!("pull request {number}"),
        };
        format!("{} {} {work} {}", self.repo, self.stage.as_str(), self.terminal)
    }
}

impl Observation {
    /// Returns how long the agent has been quiet, without the time in which memory pressure held it back.
    #[must_use]
    pub fn quiet_secs(&self) -> u64 {
        self.actionable_secs_since(self.quiet_since)
    }

    /// Returns the time since `since` (Unix epoch seconds) in which the agent could act, because memory pressure did not
    /// hold it back.
    #[must_use]
    pub fn actionable_secs_since(&self, since: u64) -> u64 {
        self.observed_at.saturating_sub(since).saturating_sub(self.held_back_secs_since(since))
    }

    /// Returns how long memory pressure held the agent back since `since` (Unix epoch seconds). Time in several spans
    /// counts once.
    #[must_use]
    pub fn held_back_secs_since(&self, since: u64) -> u64 {
        let mut spans = self.pressure.clone();
        spans.sort_by_key(|span| span.from);
        let (held_back, _) = spans.iter().fold((0, since), |(held_back, counted_until), span| {
            let from = span.from.max(counted_until);
            let until = span.until.min(self.observed_at).max(from);
            (held_back + (until - from), until)
        });
        held_back
    }

    /// Returns whether the agent rests at its harness's usage limit and the reset time it shows is still ahead.
    #[must_use]
    pub fn waits_out_usage_limit(&self) -> bool {
        self.usage_limit_resets_at.is_some_and(|at| at > self.observed_at)
    }

    /// Returns whether the agent is a reviewer that only a person can help on, such as one whose harness asks whether to
    /// trust the copy that it reads.
    fn is_reviewer_awaiting_person(&self) -> bool {
        self.agent.stage == AgentStage::Review && is_blocked_status(&self.state)
    }

    /// Returns the agent's issue while the tracker shows it claimed.
    #[must_use]
    pub fn claimed_issue(&self) -> Option<&IssueId> {
        self.issue.as_ref().filter(|(_, stage)| stage.is_claimed()).map(|(issue, _)| issue)
    }
}

impl Stall {
    /// Returns the ledger event naming this stall. Each event gets one nudge.
    ///
    /// A resting agent keeps its event while it flips between resting and working, so an agent that answers a nudge
    /// with a few words and rests again is stopped rather than nudged again. A working agent's event changes with its
    /// status, so an agent that moved on and later sticks on another step gets a new nudge.
    #[must_use]
    pub fn event(&self, observation: &Observation) -> String {
        match self {
            Self::NoSpec { episode } => format!("no spec in episode {episode}"),
            Self::DeniedSpec { episode, revision } => {
                format!("no spec after denied revision {revision} in episode {episode}")
            }
            Self::NoPullRequest => "no pull request".to_owned(),
            Self::NoReport { number } => format!("no report for review {number}"),
            Self::RedCi { head_sha, .. } => format!("red CI at {head_sha}"),
            Self::SameStatus => format!("same status since {}", observation.quiet_since),
        }
    }
}

impl Assessment {
    /// Returns what `egregore status` adds to a stalled agent's line, or `None` for an acting or waiting agent.
    #[must_use]
    pub fn stall_note(&self, world: &WorldView<'_>) -> Option<String> {
        let Verdict::Stalled(stall) = &self.verdict else {
            return None;
        };
        let seen = stall.describe(&self.observation);
        Some(match nudged_at(world, &self.observation, stall) {
            Some(at) => {
                format!("nudged {} ago: {seen}", format_duration(self.observation.observed_at.saturating_sub(at)))
            }
            None => format!("stalled: {seen}"),
        })
    }
}

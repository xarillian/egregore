use crate::config::TrackerKind;
use crate::daemon::effect::{Intent, MessagePurpose, SpecDenial, SpecReturn, SpecReviewRequest};
use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::roles::Role;
use crate::daemon::slots::Slots;
use crate::daemon::world::{SubmittedSpec, WorldView};
use crate::daemon::{DispatchPlan, QueuedIssue, WaitReason};
use crate::fingerprint::Fingerprint;
use crate::ports::{AgentStage, IssueId, SpecReview, SpecRuling, SpecVerdict, TerminalInfo};

use super::Reconciler;

/// What the `waits` row of a spec hand-over starts with, before the issue.
const HANDOVER_WORK: &str = "spec hand-over for ";

/// Takes each submitted spec to whoever acts on it next: a reviewer while it has no verdict, a spec agent once denied,
/// and a fresh implementing agent once approved.
#[derive(Debug, Clone, Copy, Default)]
pub struct SpecHandover;

impl Reconciler for SpecHandover {
    fn name(&self) -> &'static str {
        "spec handover"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut slots = Slots::from_world(world);
        let mut intents = Vec::new();
        let claimed = world.snapshot.projects.iter().filter_map(|project| project.issues.as_ref()).flatten();
        for issue in claimed.filter(|issue| issue.stage.is_claimed()) {
            let Some(spec) = world.awaiting_handover(&issue.repo, &issue.issue_id) else {
                continue;
            };
            let spec_agents: Vec<&TerminalInfo> =
                world.agents_on(&issue.repo, &issue.issue_id, AgentStage::Spec).collect();
            if spec_agents.iter().any(|t| world.is_terminal_busy(t)) {
                continue;
            }
            let submission = Submission { issue, spec, spec_agents };
            intents
                .extend(submission.advance(world, &mut slots).unwrap_or_else(|reason| vec![submission.wait(reason)]));
        }
        intents
    }
}

/// Reads the issue back from the work of a waiting spec hand-over, or returns `None` for other work.
#[must_use]
pub fn handover_issue(work: &str, tracker: TrackerKind) -> Option<IssueId> {
    IssueId::parse_for_tracker(work.strip_prefix(HANDOVER_WORK)?, tracker).ok()
}

/// A spec submitted for a claimed issue, and the resting agents that wrote it.
struct Submission<'a> {
    issue: &'a QueuedIssue,
    spec: &'a SubmittedSpec,
    spec_agents: Vec<&'a TerminalInfo>,
}

impl Submission<'_> {
    /// Returns what moves the spec on in this pass.
    ///
    /// # Errors
    ///
    /// Returns why it waits.
    fn advance(&self, world: &WorldView<'_>, slots: &mut Slots) -> Result<Vec<Intent>, WaitReason> {
        let fingerprint = handover_fingerprint(world, self.issue, &self.spec_agents)?;
        match &self.spec.review {
            SpecReview::WithOperator => Err(WaitReason::SpecWithOperator),
            SpecReview::WithAeon => self.ask_for_review(world, slots),
            SpecReview::Ruled(ruling) => match ruling.verdict {
                SpecVerdict::Approved => self.hand_over(world, slots, fingerprint),
                SpecVerdict::Denied => self.send_back(world, slots, fingerprint, ruling),
            },
        }
    }

    fn wait(&self, reason: WaitReason) -> Intent {
        let work = format!("{HANDOVER_WORK}{}", self.issue.issue_id);
        Intent::launch_waiting(self.issue.repo.clone(), work, reason)
    }

    fn plan(
        &self,
        world: &WorldView<'_>,
        slots: &mut Slots,
        role: Role,
        fingerprint: &Fingerprint,
    ) -> Result<DispatchPlan, WaitReason> {
        let entry = slots.take(world, role, &self.issue.repo)?;
        Ok(DispatchPlan { issue: self.issue.clone(), entry, fingerprint: fingerprint.clone() })
    }

    /// Asks the live aeon for a verdict, once per aeon, and puts the spec before the operator when none is configured.
    fn ask_for_review(&self, world: &WorldView<'_>, slots: &mut Slots) -> Result<Vec<Intent>, WaitReason> {
        let QueuedIssue { repo, issue_id, title, .. } = self.issue;
        if world.config.aeon.is_none() {
            return Ok(vec![Intent::send_spec_to_operator(repo.clone(), issue_id.clone())]);
        }
        let aeon = world.active_aeon().ok_or(WaitReason::NoLiveAeon)?;
        let request = SpecReviewRequest {
            repo: repo.clone(),
            issue_id: issue_id.clone(),
            title: title.clone(),
            episode: self.spec.episode,
            revision: self.spec.revision,
            aeon: aeon.address.clone(),
        };
        if self.spec.delivered.contains(&request.key()) {
            return Err(WaitReason::SpecWithAeon);
        }
        let ask = slots.deliver(world, aeon, MessagePurpose::SpecReview(Box::new(request)));
        Ok(vec![ask, self.wait(WaitReason::SpecWithAeon)])
    }

    fn hand_over(
        &self,
        world: &WorldView<'_>,
        slots: &mut Slots,
        fingerprint: &Fingerprint,
    ) -> Result<Vec<Intent>, WaitReason> {
        let plan = self.plan(world, slots, Role::Implementation, fingerprint)?;
        let addresses = self.spec_agents.iter().map(|t| t.address.clone()).collect();
        Ok(vec![Intent::hand_over_spec(plan, addresses, self.spec.episode)])
    }

    /// Takes a denial to the agent that wrote the spec, or to a new one when that agent is gone.
    fn send_back(
        &self,
        world: &WorldView<'_>,
        slots: &mut Slots,
        fingerprint: &Fingerprint,
        ruling: &SpecRuling,
    ) -> Result<Vec<Intent>, WaitReason> {
        let denial = SpecDenial {
            repo: self.issue.repo.clone(),
            issue_id: self.issue.issue_id.clone(),
            episode: self.spec.episode,
            revision: self.spec.revision,
            ruling: ruling.clone(),
        };
        let sent = |by| self.spec.delivered.contains(&denial.key(by));
        match world.fingerprinted_agent(fingerprint) {
            ImplementingAgent::Ready(_) if sent(SpecReturn::Message) || sent(SpecReturn::Launch) => Ok(Vec::new()),
            ImplementingAgent::Ready(agent) => {
                Ok(vec![slots.deliver(world, agent, MessagePurpose::SpecDenied(Box::new(denial)))])
            }
            ImplementingAgent::Absent if sent(SpecReturn::Launch) => Ok(Vec::new()),
            ImplementingAgent::Absent => {
                Ok(vec![Intent::respec(self.plan(world, slots, Role::Spec, fingerprint)?, denial)])
            }
            ImplementingAgent::Errored(agent) => Err(WaitReason::AgentErrored { terminal: agent.address.clone() }),
            ImplementingAgent::Busy => Ok(Vec::new()),
        }
    }
}

/// Returns the fingerprint the implementing agent for `issue` takes over from `spec_agents`.
///
/// # Errors
///
/// Returns why the hand-over waits: the issue was claimed before fingerprints existed, or a live agent other than the
/// spec agents the hand-over closes carries its fingerprint.
fn handover_fingerprint<'a>(
    world: &WorldView<'a>,
    issue: &QueuedIssue,
    spec_agents: &[&TerminalInfo],
) -> Result<&'a Fingerprint, WaitReason> {
    let fingerprint = world.issue_fingerprint(&issue.repo, &issue.issue_id).ok_or(WaitReason::NoFingerprint)?;
    let closing = |terminal: &TerminalInfo| spec_agents.iter().any(|spec| spec.address == terminal.address);
    match world.live_agents_with(fingerprint).find(|terminal| !closing(terminal)) {
        Some(other) => Err(WaitReason::FingerprintLive { terminal: other.address.clone() }),
        None => Ok(fingerprint),
    }
}

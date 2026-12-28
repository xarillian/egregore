use crate::daemon::effect::{Intent, MessagePurpose, SpecDenial, SpecReturn, SpecReviewRequest};
use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::roles::Role;
use crate::daemon::slots::Slots;
use crate::daemon::work_state::Condition;
use crate::daemon::world::{SubmittedSpec, WorldView};
use crate::daemon::{DispatchPlan, QueuedIssue};
use crate::fingerprint::Fingerprint;
use crate::ports::{AgentStage, IssueId, RepoId, SpecReview, SpecRuling, SpecVerdict, TerminalInfo};

use super::Reconciler;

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
            // A held spec plans nothing. `state_of` reports what holds it.
            if let Ok(moves) = (Submission { issue, spec, spec_agents }).advance(world, &mut slots) {
                intents.extend(moves);
            }
        }
        intents
    }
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
    fn advance(&self, world: &WorldView<'_>, slots: &mut Slots) -> Result<Vec<Intent>, Condition> {
        let QueuedIssue { repo, issue_id, .. } = self.issue;
        let fingerprint = handover_fingerprint(world, repo, issue_id, &self.spec_agents)?;
        match &self.spec.review {
            SpecReview::Ruled(ruling) => match ruling.verdict {
                SpecVerdict::Approved => self.hand_over(world, slots, fingerprint),
                SpecVerdict::Denied => self.send_back(world, slots, fingerprint, ruling),
            },
            SpecReview::WithAeon if world.config.aeon.is_none() => {
                Ok(vec![Intent::send_spec_to_operator(repo.clone(), issue_id.clone())])
            }
            SpecReview::WithAeon | SpecReview::WithOperator => match review_hold(world, self.spec) {
                Some(Condition::SpecWithAeon) => self.ask_for_review(world, slots),
                Some(hold) => Err(hold),
                None => Ok(Vec::new()),
            },
        }
    }

    fn plan(
        &self,
        world: &WorldView<'_>,
        slots: &mut Slots,
        role: Role,
        fingerprint: &Fingerprint,
    ) -> Result<DispatchPlan, Condition> {
        let entry = slots.take(world, role, &self.issue.repo)?;
        Ok(DispatchPlan { issue: self.issue.clone(), entry, fingerprint: fingerprint.clone() })
    }

    /// Asks the live aeon for a verdict, once per aeon.
    fn ask_for_review(&self, world: &WorldView<'_>, slots: &mut Slots) -> Result<Vec<Intent>, Condition> {
        let QueuedIssue { repo, issue_id, title, .. } = self.issue;
        let aeon = world.active_aeon().ok_or(Condition::NoLiveAeon)?;
        let request = SpecReviewRequest {
            repo: repo.clone(),
            issue_id: issue_id.clone(),
            title: title.clone(),
            episode: self.spec.episode,
            revision: self.spec.revision,
            aeon: aeon.address.clone(),
        };
        if self.spec.delivered.contains(&request.key()) {
            return Err(Condition::SpecWithAeon);
        }
        Ok(vec![slots.deliver(world, aeon, MessagePurpose::SpecReview(Box::new(request)))])
    }

    fn hand_over(
        &self,
        world: &WorldView<'_>,
        slots: &mut Slots,
        fingerprint: &Fingerprint,
    ) -> Result<Vec<Intent>, Condition> {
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
    ) -> Result<Vec<Intent>, Condition> {
        let QueuedIssue { repo, issue_id, .. } = self.issue;
        let denial = denial(repo, issue_id, self.spec, ruling);
        match denial_route(world, repo, issue_id, self.spec, fingerprint) {
            DenialRoute::Message(agent) => {
                Ok(vec![slots.deliver(world, agent, MessagePurpose::SpecDenied(Box::new(denial)))])
            }
            DenialRoute::Launch => Ok(vec![Intent::respec(self.plan(world, slots, Role::Spec, fingerprint)?, denial)]),
            DenialRoute::Errored(agent) => Err(Condition::agent_errored(world, agent)),
            DenialRoute::Told(_) | DenialRoute::Gone | DenialRoute::Busy => Ok(Vec::new()),
        }
    }
}

/// Returns who rules on `spec` while it has no verdict, or `None` once it has one. A project with no `[aeon]` puts it
/// before the operator.
pub(crate) fn review_hold(world: &WorldView<'_>, spec: &SubmittedSpec) -> Option<Condition> {
    match spec.review {
        SpecReview::Ruled(_) => None,
        SpecReview::WithAeon if world.config.aeon.is_some() => {
            Some(world.active_aeon().map_or(Condition::NoLiveAeon, |_| Condition::SpecWithAeon))
        }
        SpecReview::WithAeon | SpecReview::WithOperator => Some(Condition::SpecWithOperator),
    }
}

/// How a denied spec gets back to a spec agent.
pub(crate) enum DenialRoute<'a> {
    /// The resting agent that wrote it has yet to hear.
    Message(&'a TerminalInfo),
    /// The resting agent heard already, or a new one was started on it.
    Told(Option<&'a TerminalInfo>),
    /// No agent is alive, and none was started on the denial yet.
    Launch,
    /// The agent started on the denial is gone.
    Gone,
    Busy,
    Errored(&'a TerminalInfo),
}

/// Returns how the denial of `spec` reaches the agent carrying `fingerprint`, once by each route.
pub(crate) fn denial_route<'a>(
    world: &WorldView<'a>,
    repo: &RepoId,
    issue_id: &IssueId,
    spec: &SubmittedSpec,
    fingerprint: &Fingerprint,
) -> DenialRoute<'a> {
    let SpecReview::Ruled(ruling) = &spec.review else {
        return DenialRoute::Told(None);
    };
    let denial = denial(repo, issue_id, spec, ruling);
    let sent = |by| spec.delivered.contains(&denial.key(by));
    match world.fingerprinted_agent(fingerprint) {
        ImplementingAgent::Ready(agent) if sent(SpecReturn::Message) || sent(SpecReturn::Launch) => {
            DenialRoute::Told(Some(agent))
        }
        ImplementingAgent::Ready(agent) => DenialRoute::Message(agent),
        ImplementingAgent::Absent if sent(SpecReturn::Launch) => DenialRoute::Gone,
        ImplementingAgent::Absent => DenialRoute::Launch,
        ImplementingAgent::Errored(agent) => DenialRoute::Errored(agent),
        ImplementingAgent::Busy => DenialRoute::Busy,
    }
}

fn denial(repo: &RepoId, issue_id: &IssueId, spec: &SubmittedSpec, ruling: &SpecRuling) -> SpecDenial {
    SpecDenial {
        repo: repo.clone(),
        issue_id: issue_id.clone(),
        episode: spec.episode,
        revision: spec.revision,
        ruling: ruling.clone(),
    }
}

/// Returns the fingerprint the implementing agent for the issue takes over from `spec_agents`.
///
/// # Errors
///
/// Returns why the hand-over waits: the issue was claimed before fingerprints existed, or a live agent other than the
/// spec agents the hand-over closes carries its fingerprint.
pub(crate) fn handover_fingerprint<'a>(
    world: &WorldView<'a>,
    repo: &RepoId,
    issue_id: &IssueId,
    spec_agents: &[&TerminalInfo],
) -> Result<&'a Fingerprint, Condition> {
    let fingerprint = world.issue_fingerprint(repo, issue_id).ok_or(Condition::NoFingerprint)?;
    let closing = |terminal: &TerminalInfo| spec_agents.iter().any(|spec| spec.address == terminal.address);
    match world.live_agents_with(fingerprint).find(|terminal| !closing(terminal)) {
        Some(other) => Err(Condition::FingerprintLive { terminal: other.address.clone() }),
        None => Ok(fingerprint),
    }
}

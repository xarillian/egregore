use crate::config::SpecApproval;
use egregore_contracts::issue_control::SlotGate;

use crate::daemon::effect::{
    Effect, Intent, MessagePurpose, SpecDenial, SpecReturn, SpecReviewRequest, WithdrawalCause, spec_review_request_key,
};
use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::roles::Role;
use crate::daemon::slots::Slots;
use crate::daemon::work_state::Condition;
use crate::daemon::world::{ProjectWorld, SubmittedSpec, WorldView};
use crate::daemon::{DispatchPlan, QueuedIssue};
use crate::fingerprint::Fingerprint;
use crate::ports::{AgentStage, IssueId, RepoId, SpecOnBoard, SpecReview, SpecRuling, SpecVerdict, TerminalInfo};

use super::Reconciler;

/// Takes each submitted spec to whoever acts on it next: a reviewer while it has no verdict, a spec agent once denied,
/// and a fresh implementing agent once approved. Takes a spec off the board once its claim episode ended.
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
            let paused = world.is_paused(&issue.repo, &issue.issue_id);
            // A pause keeps agents off the issue, and its spec still goes to whoever rules on it.
            let is_ruled = matches!(spec.review, SpecReview::Ruled(_));
            let is_taken = |t: &&TerminalInfo| {
                if paused { world.is_terminal_mid_turn(t) } else { world.is_terminal_busy(t) }
            };
            if (paused && is_ruled) || spec_agents.iter().any(is_taken) {
                continue;
            }
            // A held spec plans nothing. `state_of` reports what holds it.
            intents.extend((Submission { issue, spec, spec_agents }).advance(world, &mut slots).into_iter().flatten());
        }
        intents.extend(withdraw_ended_specs(world));
        intents
    }
}

/// Takes each spec whose claim episode ended off the board, because no agent would act on the operator's verdict.
fn withdraw_ended_specs(world: &WorldView<'_>) -> impl Iterator<Item = Intent> {
    world.snapshot.projects.iter().flat_map(move |project| {
        let slug = project.repo.to_string();
        world.ledger.specs_on_board.iter().filter(move |spec| spec.repo == slug).filter_map(move |spec| {
            let effect =
                Effect::WithdrawSpec { thread: spec.thread.clone(), cause: withdrawal_cause(world, project, spec)? };
            Some(Intent { repo: project.repo.clone(), key: None, effect })
        })
    })
}

/// Returns why the claim episode of `spec` ended, or `None` while it lasts. A listed issue that lost its claim keeps its
/// spec until the daemon claims it again, and so does every issue of a project whose issues the pass could not list.
fn withdrawal_cause(world: &WorldView<'_>, project: &ProjectWorld, spec: &SpecOnBoard) -> Option<WithdrawalCause> {
    let listed = project.issues.as_ref()?;
    let Some(issue) = listed.iter().find(|issue| spec.is_about(&project.repo, &issue.issue_id)) else {
        return IssueId::parse_for_tracker(&spec.issue, project.tracker).ok().map(WithdrawalCause::Unlisted);
    };
    let latest = world.latest_claim_episode(&project.repo, &issue.issue_id)?;
    (latest > spec.episode).then_some(WithdrawalCause::ClaimedAgain)
}

/// A spec submitted for a claimed issue, and the resting agents that wrote it.
struct Submission<'a> {
    issue: &'a QueuedIssue,
    spec: &'a SubmittedSpec,
    spec_agents: Vec<&'a TerminalInfo>,
}

impl Submission<'_> {
    /// Returns what moves the spec on in this pass, or `None` while it waits.
    fn advance(&self, world: &WorldView<'_>, slots: &mut Slots) -> Option<Vec<Intent>> {
        let QueuedIssue { repo, issue_id, .. } = self.issue;
        let fingerprint = handover_fingerprint(world, repo, issue_id, &self.spec_agents).ok()?;
        match &self.spec.review {
            SpecReview::Ruled(ruling) => match ruling.verdict {
                SpecVerdict::Approved => self.hand_over(world, slots, fingerprint),
                SpecVerdict::Denied => self.send_back(world, slots, fingerprint, ruling),
            },
            SpecReview::WithAeon if world.spec_approval(repo) == SpecApproval::Operator => {
                Some(vec![Intent::send_spec_to_operator(repo.clone(), issue_id.clone())])
            }
            SpecReview::WithAeon => self.ask_for_review(world, slots),
            SpecReview::WithOperator => None,
        }
    }

    fn plan(
        &self,
        world: &WorldView<'_>,
        slots: &mut Slots,
        role: &Role,
        fingerprint: &Fingerprint,
    ) -> Option<DispatchPlan> {
        let QueuedIssue { repo, issue_id, .. } = self.issue;
        let gate = match role {
            Role::Implementation => world.handover_slots(repo, issue_id),
            Role::Spec | Role::Reviewer | Role::Aeon | Role::Archon(_) => SlotGate::Respected,
        };
        let entry = slots.take(world, role, repo, gate).ok()?;
        Some(DispatchPlan { issue: self.issue.clone(), entry, fingerprint: fingerprint.clone() })
    }

    /// Asks the live aeon for a verdict, once per aeon.
    fn ask_for_review(&self, world: &WorldView<'_>, slots: &mut Slots) -> Option<Vec<Intent>> {
        let QueuedIssue { repo, issue_id, title, .. } = self.issue;
        let aeon = aeon_to_ask(world, repo, issue_id, self.spec)?;
        let request = SpecReviewRequest {
            repo: repo.clone(),
            issue_id: issue_id.clone(),
            title: title.clone(),
            episode: self.spec.episode,
            revision: self.spec.revision,
            aeon: aeon.address.clone(),
        };
        Some(vec![slots.deliver(world, aeon, MessagePurpose::SpecReview(Box::new(request)))])
    }

    fn hand_over(&self, world: &WorldView<'_>, slots: &mut Slots, fingerprint: &Fingerprint) -> Option<Vec<Intent>> {
        let plan = self.plan(world, slots, &Role::Implementation, fingerprint)?;
        let addresses = self.spec_agents.iter().map(|t| t.address.clone()).collect();
        Some(vec![Intent::hand_over_spec(plan, addresses, self.spec.episode)])
    }

    /// Takes a denial to the agent that wrote the spec, or to a new one when that agent is gone.
    fn send_back(
        &self,
        world: &WorldView<'_>,
        slots: &mut Slots,
        fingerprint: &Fingerprint,
        ruling: &SpecRuling,
    ) -> Option<Vec<Intent>> {
        let QueuedIssue { repo, issue_id, .. } = self.issue;
        let denial = denial(repo, issue_id, self.spec, ruling);
        match denial_route(world, self.spec, &denial, fingerprint) {
            DenialRoute::Message(agent) => {
                Some(vec![slots.deliver(world, agent, MessagePurpose::SpecDenied(Box::new(denial)))])
            }
            DenialRoute::Launch => {
                Some(vec![Intent::respec(self.plan(world, slots, &Role::Spec, fingerprint)?, denial)])
            }
            DenialRoute::Told(_) | DenialRoute::Gone | DenialRoute::Busy | DenialRoute::Errored(_) => None,
        }
    }
}

/// Returns the live aeon while it has yet to be asked for a verdict on `spec`, submitted for `issue_id`.
pub(crate) fn aeon_to_ask<'a>(
    world: &WorldView<'a>,
    repo: &RepoId,
    issue_id: &IssueId,
    spec: &SubmittedSpec,
) -> Option<&'a TerminalInfo> {
    let aeon = world.active_aeon()?;
    let key = spec_review_request_key(repo, issue_id, (spec.episode, spec.revision), &aeon.address);
    (!spec.delivered.contains(&key)).then_some(aeon)
}

/// Returns who rules next on `spec`, submitted in `repo`, while it has no verdict, or `None` once it has one.
pub(crate) fn review_hold(world: &WorldView<'_>, repo: &RepoId, spec: &SubmittedSpec) -> Option<Condition> {
    match spec.review {
        SpecReview::Ruled(_) => None,
        SpecReview::WithOperator => Some(Condition::SpecWithOperator),
        SpecReview::WithAeon if world.spec_approval(repo) == SpecApproval::Operator => {
            Some(Condition::SpecWithOperator)
        }
        SpecReview::WithAeon => Some(world.active_aeon().map_or(Condition::NoLiveAeon, |_| Condition::SpecWithAeon)),
    }
}

/// How a denied spec gets back to a spec agent.
pub(crate) enum DenialRoute<'a> {
    /// The resting agent that wrote it has yet to hear.
    Message(&'a TerminalInfo),
    /// The resting agent heard already, or a new one was started on it.
    Told(&'a TerminalInfo),
    /// No agent is alive, and none was started on the denial yet.
    Launch,
    /// The agent started on the denial is gone.
    Gone,
    Busy,
    Errored(&'a TerminalInfo),
}

/// Returns how `denial` of `spec` reaches the agent carrying `fingerprint`, once by each route.
pub(crate) fn denial_route<'a>(
    world: &WorldView<'a>,
    spec: &SubmittedSpec,
    denial: &SpecDenial,
    fingerprint: &Fingerprint,
) -> DenialRoute<'a> {
    let sent = |by| spec.delivered.contains(&denial.key(by));
    match world.fingerprinted_agent(fingerprint) {
        ImplementingAgent::Ready(agent) if sent(SpecReturn::Message) || sent(SpecReturn::Launch) => {
            DenialRoute::Told(agent)
        }
        ImplementingAgent::Ready(agent) => DenialRoute::Message(agent),
        ImplementingAgent::Absent if sent(SpecReturn::Launch) => DenialRoute::Gone,
        ImplementingAgent::Absent => DenialRoute::Launch,
        ImplementingAgent::Errored(agent) => DenialRoute::Errored(agent),
        // An archon owns no issue's branch, so its fingerprint never stands for a spec.
        ImplementingAgent::Busy
        | ImplementingAgent::Stalled(_)
        | ImplementingAgent::Archon(_)
        | ImplementingAgent::BarredArchon(_) => DenialRoute::Busy,
    }
}

/// Returns the denial `ruling` makes of `spec`, submitted for `issue_id`.
pub(crate) fn denial(repo: &RepoId, issue_id: &IssueId, spec: &SubmittedSpec, ruling: &SpecRuling) -> SpecDenial {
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
/// Returns why the hand-over waits: the issue was claimed before fingerprints existed, an open stall holds its
/// fingerprint, or a live or errored agent other than the spec agents the hand-over closes carries it.
pub(crate) fn handover_fingerprint<'a>(
    world: &WorldView<'a>,
    repo: &RepoId,
    issue_id: &IssueId,
    spec_agents: &[&TerminalInfo],
) -> Result<&'a Fingerprint, Condition> {
    let fingerprint = world.issue_fingerprint(repo, issue_id).ok_or(Condition::NoFingerprint)?;
    let closing = |terminal: &TerminalInfo| spec_agents.iter().any(|spec| spec.address == terminal.address);
    let others = world.live_agents_with(fingerprint).filter(|terminal| !closing(terminal));
    Condition::fingerprint_held(world, fingerprint, others).map_or(Ok(fingerprint), Err)
}

use crate::daemon::effect::{Intent, MessagePurpose, SpecReviewBypass, SpecReviewRequest};
use crate::daemon::roles::Role;
use crate::daemon::slots::Slots;
use crate::daemon::world::WorldView;
use crate::daemon::{DispatchPlan, QueuedIssue, WaitReason};
use crate::fingerprint::Fingerprint;
use crate::ports::{AgentStage, TerminalInfo};

use super::Reconciler;

/// Hands each specced issue to a fresh implementing agent once its spec agent has stopped working.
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
            let Some(episode) = world.awaiting_handover(&issue.repo, &issue.issue_id) else {
                continue;
            };
            let spec_agents: Vec<&TerminalInfo> =
                world.agents_on(&issue.repo, &issue.issue_id, AgentStage::Spec).collect();
            if spec_agents.iter().any(|t| world.is_terminal_busy(t)) {
                continue;
            }
            let work = || format!("spec hand-over for {}", issue.issue_id);
            let fingerprint = match handover_fingerprint(world, issue, &spec_agents) {
                Ok(fingerprint) => fingerprint,
                Err(reason) => {
                    intents.push(Intent::launch_waiting(issue.repo.clone(), work(), reason));
                    continue;
                }
            };
            let bypass = match review_gate(world, &mut slots, issue, episode) {
                ReviewGate::Proceed(bypass) => bypass,
                ReviewGate::Request(intent) => {
                    intents.push(*intent);
                    continue;
                }
                ReviewGate::Wait => continue,
            };
            let entry = match slots.take(world, Role::Implementation, &issue.repo) {
                Ok(entry) => entry,
                Err(reason) => {
                    intents.push(Intent::launch_waiting(issue.repo.clone(), work(), reason));
                    continue;
                }
            };
            let plan = DispatchPlan { issue: issue.clone(), entry, fingerprint: fingerprint.clone() };
            let addresses = spec_agents.iter().map(|t| t.address.clone()).collect();
            intents.push(Intent::hand_over_spec(plan, addresses, episode, bypass));
        }
        intents
    }
}

/// Whether the aeon's review of a submitted spec lets its hand-over go ahead.
enum ReviewGate {
    /// Hand over now, recording why the aeon did not review the spec, if it did not.
    Proceed(Option<SpecReviewBypass>),
    /// Ask the live aeon to review the spec, and hand over on a later pass.
    Request(Box<Intent>),
    /// The aeon has the spec and still has time to review it.
    Wait,
}

/// Decides whether `issue`'s spec from claim `episode` may go to an implementing agent. A spec needs no review when
/// no aeon is configured or the aeon already reviewed it. Otherwise the live aeon is asked once and given the project's
/// review minutes, and the hand-over bypasses the review when no aeon is live or the minutes run out.
fn review_gate(world: &WorldView<'_>, slots: &mut Slots, issue: &QueuedIssue, episode: u64) -> ReviewGate {
    if world.config.aeon.is_none() || world.is_spec_reviewed(&issue.repo, &issue.issue_id, episode) {
        return ReviewGate::Proceed(None);
    }
    let Some(aeon) = world.active_aeon() else {
        return ReviewGate::Proceed(Some(SpecReviewBypass::NoAeon));
    };
    let Some(requested_at) = world.spec_review_requested_at(&issue.repo, &issue.issue_id, episode) else {
        let request = SpecReviewRequest {
            repo: issue.repo.clone(),
            issue_id: issue.issue_id.clone(),
            title: issue.title.clone(),
            episode,
        };
        return ReviewGate::Request(Box::new(slots.deliver(
            world,
            aeon,
            MessagePurpose::SpecReview(Box::new(request)),
        )));
    };
    let minutes = world.spec_review_minutes(&issue.repo);
    if world.snapshot.now_epoch_secs.saturating_sub(requested_at) < minutes.saturating_mul(60) {
        ReviewGate::Wait
    } else {
        ReviewGate::Proceed(Some(SpecReviewBypass::TimedOut { minutes }))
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

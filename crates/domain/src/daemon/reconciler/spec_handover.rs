use crate::daemon::effect::{Intent, SpecReviewBypass, SpecReviewRequest};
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
            let bypass = match (&world.config.demiurge, world.is_spec_reviewed(&issue.repo, &issue.issue_id, episode)) {
                (Some(demiurge_cfg), false) => match world.active_demiurge() {
                    Some(demiurge) => match world.spec_review_requested_at(&issue.repo, &issue.issue_id, episode) {
                        None => {
                            intents.push(Intent::request_spec_review(
                                SpecReviewRequest {
                                    repo: issue.repo.clone(),
                                    issue_id: issue.issue_id.clone(),
                                    title: issue.title.clone(),
                                    episode,
                                },
                                demiurge.address.clone(),
                            ));
                            continue;
                        }
                        Some(requested_at) => {
                            let wait_secs = demiurge_cfg.spec_review_minutes.saturating_mul(60);
                            if world.snapshot.now_epoch_secs.saturating_sub(requested_at) < wait_secs {
                                continue;
                            }
                            Some(SpecReviewBypass::TimedOut { minutes: demiurge_cfg.spec_review_minutes })
                        }
                    },
                    None => Some(SpecReviewBypass::NoDemiurge),
                },
                _ => None,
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
            intents.push(Intent::hand_over_spec_with_bypass(plan, addresses, episode, bypass));
        }
        intents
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

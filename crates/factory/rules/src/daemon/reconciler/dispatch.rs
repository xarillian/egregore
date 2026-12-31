use std::collections::{BTreeMap, BTreeSet};

use crate::daemon::effect::{Intent, LaunchIntent};
use crate::daemon::roles::Role;
use crate::daemon::slots::Slots;
use crate::daemon::work_state::{Condition, issues_with_factory_pull_request};
use crate::daemon::world::{ProjectWorld, WorldView};
use crate::daemon::{DispatchForecast, DispatchRules, QueuedIssue, Stage, WaitingIssue};
use crate::fingerprint::Fingerprint;
use crate::ports::{RepoId, StartChoice};

use super::Reconciler;

/// Reconciles red default branches and picked-up issues into agent launches and claims. An issue offered on a tracker
/// that triages at pickup must have passed issue triage in this pass.
#[derive(Debug, Clone, Copy, Default)]
pub struct Dispatch;

impl Reconciler for Dispatch {
    fn name(&self) -> &'static str {
        "dispatch"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut intents: Vec<Intent> = world
            .snapshot
            .projects
            .iter()
            .filter_map(|project| {
                let failed_run_url = project.default_branch_failure.as_ref()?.as_ref()?;
                Some(Intent::record_pause(project.repo.clone(), failed_run_url.clone()))
            })
            .collect();

        let triaged = |project: &ProjectWorld, issue: &QueuedIssue| {
            !project.tracker.triages_at_pickup()
                || issue.stage == Stage::Ready
                || skips_triage(world, project, issue)
                || world.passed_triage(&project.repo, &issue.issue_id)
        };
        for plan in forecast(world, triaged).dispatched {
            let repo = plan.issue.repo.clone();
            let issue_id = plan.issue.issue_id.clone();
            let episode = world.claim_episode(&repo, &issue_id);
            let launch = match plan.entry.role {
                Role::Spec => LaunchIntent::Spec(plan),
                Role::Implementation | Role::Reviewer | Role::Aeon | Role::Archon(_) => LaunchIntent::Implement(plan),
            };
            intents.push(Intent::launch_issue(repo.clone(), &issue_id, launch, episode));
            intents.push(Intent::claim_issue(repo, issue_id, episode));
        }
        intents
    }
}

/// Computes the pickup queue forecast split into launches planned now and waiting issues with reasons. Offered issues
/// that issue triage has yet to judge count as candidates.
#[must_use]
pub fn forecast_dispatch(world: &WorldView<'_>) -> DispatchForecast {
    forecast(world, |_, _| true)
}

/// Returns whether `issue` in `project` may take a slot: nothing keeps it from pickup, no earlier intent of this
/// pass claimed it, and issue triage did not find it outside the triage stage in this pass.
#[must_use]
pub(super) fn is_pickup_candidate(world: &WorldView<'_>, project: &ProjectWorld, issue: &QueuedIssue) -> bool {
    pickup_hold(world, project, issue).is_none()
        && !world.is_issue_claimed(&issue.repo, &issue.issue_id)
        && !world.has_left_triage_stage(&issue.repo, &issue.issue_id)
}

/// Returns why `issue` in `project` is not ready for pickup: marked ready by an untrusted actor, not at the stage its
/// tracker picks issues up at, reverted in this pass, waiting for the operator to say whether to start it, or sent back
/// by issue triage. An issue that the operator added waits first for the undo time, and one that they started without
/// issue triage for nothing.
pub(crate) fn pickup_hold(world: &WorldView<'_>, project: &ProjectWorld, issue: &QueuedIssue) -> Option<Condition> {
    if let Some(until) = world.just_added(&project.repo, &issue.issue_id) {
        return Some(Condition::JustAdded { until });
    }
    if skips_triage(world, project, issue) { None } else { unchosen_pickup_hold(world, project, issue) }
}

/// Returns why `issue` in `project` is not ready for pickup, whatever the operator chose about it.
pub(crate) fn unchosen_pickup_hold(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    issue: &QueuedIssue,
) -> Option<Condition> {
    if project.unstaged.contains(&issue.issue_id) {
        return Some(Condition::NotReady { stage: issue.stage });
    }
    if let Some(actor) = issue.untrusted_ready_marker(&project.maintainer) {
        return Some(Condition::UntrustedReady { actor: actor.to_owned() });
    }
    if !project.tracker.pickup_stages().contains(&issue.stage)
        || world.is_issue_reverted(&project.repo, &issue.issue_id)
    {
        return Some(Condition::NotReady { stage: issue.stage });
    }
    if issue.stage == Stage::Triage
        && let Some(thread) = world.open_issue_question(&project.repo, &issue.issue_id)
    {
        return Some(Condition::StartWithOperator { thread: thread.to_owned() });
    }
    let sent_back = world.was_sent_back(&project.repo, &issue.issue_id) || project.left_judged_in_place(issue);
    sent_back.then_some(Condition::NotReady { stage: Stage::UnderSpecified })
}

/// Returns whether the operator started `issue` in `project` without issue triage, and no agent has begun it.
fn skips_triage(world: &WorldView<'_>, project: &ProjectWorld, issue: &QueuedIssue) -> bool {
    !issue.stage.is_claimed() && world.start_of(&project.repo, &issue.issue_id).is_some_and(StartChoice::skips_triage)
}

/// Computes the forecast over the pickup candidates that `admit` lets through.
fn forecast(world: &WorldView<'_>, admit: impl Fn(&ProjectWorld, &QueuedIssue) -> bool) -> DispatchForecast {
    let green_repos: BTreeSet<RepoId> = world
        .snapshot
        .projects
        .iter()
        .filter(|project| project.is_default_branch_green())
        .map(|project| project.repo.clone())
        .collect();
    let mut queued: Vec<QueuedIssue> = world
        .snapshot
        .projects
        .iter()
        .filter_map(|project| {
            let issues = project.issues.as_ref()?;
            let underway = issues_with_factory_pull_request(world, project);
            let admit = &admit;
            Some(issues.iter().filter(move |issue| {
                !underway.contains(&issue.issue_id)
                    && !world.is_paused(&issue.repo, &issue.issue_id)
                    && is_pickup_candidate(world, project, issue)
                    && admit(project, issue)
            }))
        })
        .flatten()
        .cloned()
        .collect();

    let spec_repos: BTreeSet<RepoId> = world
        .snapshot
        .projects
        .iter()
        .filter(|project| project.spec_enabled)
        .map(|project| project.repo.clone())
        .collect();
    let mut fingerprints = BTreeMap::new();
    let mut carried = Vec::new();
    queued.retain(|issue| match dispatch_fingerprint(world, issue) {
        Ok(fingerprint) => {
            fingerprints.insert((issue.repo.clone(), issue.issue_id.clone()), fingerprint);
            true
        }
        Err(hold) => {
            carried.push(WaitingIssue { issue: issue.clone(), conditions: vec![hold] });
            false
        }
    });
    let fingerprint = |issue: &QueuedIssue| {
        fingerprints
            .get(&(issue.repo.clone(), issue.issue_id.clone()))
            .cloned()
            .unwrap_or_else(|| Fingerprint::mint(&issue.repo, &issue.issue_id, &issue.title))
    };
    // Launch nothing where the open pull requests are unread, since one may already carry an issue's work. Such an issue
    // still waits for whatever else holds it.
    let (mut queued, unread): (Vec<QueuedIssue>, Vec<QueuedIssue>) = queued
        .into_iter()
        .partition(|issue| world.project(&issue.repo).is_some_and(|project| project.open_prs.as_ref().is_some()));
    let starts = queued.iter().filter_map(|issue| {
        let start = world.start_of(&issue.repo, &issue.issue_id)?;
        Some(((issue.repo.clone(), issue.issue_id.clone()), start))
    });
    let starts: BTreeMap<_, _> = starts.collect();
    let rules = DispatchRules {
        config: world.config,
        green_repos: &green_repos,
        spec_repos: &spec_repos,
        current_hour: world.snapshot.current_hour,
        starts: &starts,
    };
    let mut slots = Slots::from_world(world);
    let mut dispatched = Vec::new();
    while let Some(plan) = rules.select_next(&slots, &queued, fingerprint) {
        slots.occupy(&plan.entry, &plan.issue.repo);
        queued.retain(|q| !(q.repo == plan.issue.repo && q.issue_id == plan.issue.issue_id));
        dispatched.push(plan);
    }
    queued.extend(unread);
    let mut waiting = rules.waiting_issues(&slots, &queued);
    waiting.extend(carried);
    DispatchForecast { dispatched, waiting }
}

/// Returns the fingerprint an agent for `issue` launches with: the one the ledger stores, else the one the issue's
/// worktree carries after the ledger lost it, else a new one.
///
/// # Errors
///
/// Returns why the issue waits: a live or errored agent already carries its fingerprint, an open stall holds it, or its
/// worktree carries other work's.
fn dispatch_fingerprint(world: &WorldView<'_>, issue: &QueuedIssue) -> Result<Fingerprint, Condition> {
    let branch = issue.branch();
    let worktree = world
        .active_checkouts(&issue.repo)
        .unwrap_or_default()
        .into_iter()
        .find(|checkout| checkout.branch == branch && checkout.fingerprint.is_some());
    let carried = worktree.and_then(|checkout| checkout.fingerprint.as_ref());
    let fingerprint = match (world.issue_fingerprint(&issue.repo, &issue.issue_id), worktree, carried) {
        (Some(stored), Some(worktree), Some(carried)) if carried != stored => {
            return Err(Condition::WorktreeCarriesOther { path: worktree.path.clone(), fingerprint: carried.clone() });
        }
        (Some(stored), _, _) => stored.clone(),
        (None, _, Some(carried)) => carried.clone(),
        (None, _, None) => Fingerprint::mint(&issue.repo, &issue.issue_id, &issue.title),
    };
    Condition::fingerprint_held(world, &fingerprint, world.live_agents_with(&fingerprint)).map_or(Ok(fingerprint), Err)
}

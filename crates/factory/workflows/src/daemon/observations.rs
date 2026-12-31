//! Records what a pass observed of agents, pull requests, and waiting work in the ledger, and logs each change.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use egregore_contracts::board_name;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::stall::{LabelledAgent, Work};
use egregore_factory_rules::daemon::work_state::{Condition, Step, WorkState, issue_of_pull_request};
use egregore_factory_rules::daemon::world::{
    LedgerSnapshot, MODEL_LABEL, ProjectDiff, ProjectWorld, WorldSnapshot, WorldView, fingerprint_of, is_busy_status,
};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{
    AgentObservation, AgentReadings, AgentSession, Change, ClosedObservation, FinishedTerminal, HeadCi, IssueId,
    PullRequestEnding, PullRequestObservation, RepoId, RunWork, StepObservation, StopProgress, TerminalInfo,
    WaitObservation,
};

use super::{DaemonDeps, PassSummary, ProjectHandle};

/// Records the agents and pull requests a pass observed, then logs each change and each label change.
///
/// # Errors
///
/// Returns an error if the ledger or the log cannot be written.
pub(super) fn record_observations(deps: &DaemonDeps<'_>, view: &WorldView<'_>) -> Result<()> {
    let WorldView { snapshot, diff, ledger, .. } = *view;
    let at = snapshot.now_epoch_secs;
    let AgentReadings { sessions, models, .. } =
        deps.check(None, "read agent sessions", deps.runtime_state.agent_readings())?;
    let agents: Vec<AgentObservation> =
        snapshot.terminals.iter().filter_map(|terminal| observed_agent(terminal, ledger, &sessions)).collect();
    let finished = finished_terminals(deps, snapshot)?;
    let changes = deps.check(None, "record agents", deps.ledger.observe_agents(&agents, &finished, at))?;
    log_changes(deps.log, &changes)?;
    record_models(deps, &snapshot.terminals, &models)?;
    // A closed agent's request has no agent to continue.
    deps.check(None, "drop stop requests", deps.ledger.drop_closed_stop_requests(&snapshot.terminals))?;
    for project in &snapshot.projects {
        let (open, closed) = observed_pull_requests(view, project);
        let observed = deps.ledger.observe_pull_requests(&project.repo, &open, &closed, at);
        log_changes(deps.log, &deps.check(Some(&project.repo), "record pull requests", observed)?)?;
    }
    diff.projects.iter().try_for_each(|project| log_labels(deps.log, project))
}

/// Records the models that answered the agent of each terminal on the terminal's open run.
fn record_models(
    deps: &DaemonDeps<'_>,
    terminals: &[TerminalInfo],
    models: &BTreeMap<String, BTreeMap<String, u64>>,
) -> Result<()> {
    for terminal in terminals {
        let answered = terminal.name.as_ref().and_then(|name| models.get(name));
        for (model, at) in answered.into_iter().flatten() {
            let recorded = deps.ledger.record_run_model(&terminal.address, model, *at);
            deps.check(None, "record the models of agents", recorded)?;
        }
    }
    Ok(())
}

/// Asks the launcher when each terminal with an open run finished, for those `snapshot` no longer lists. A terminal it
/// cannot answer for is left out, so its run ends at the time of the pass.
fn finished_terminals(deps: &DaemonDeps<'_>, snapshot: &WorldSnapshot) -> Result<Vec<FinishedTerminal>> {
    // Ask before the ledger's transaction opens, so no `hc` process runs under its write lock.
    let open = deps.check(None, "read open runs", deps.ledger.open_run_terminals())?;
    let listed = |terminal: &str| snapshot.terminals.iter().any(|listed| listed.address == terminal);
    let mut finished = Vec::new();
    for terminal in open.into_iter().filter(|terminal| !listed(terminal)) {
        let asked = deps.launcher.finished_at(&terminal);
        if let Some(finished_at) = deps.tolerate(None, "read finish time", asked)?.flatten() {
            finished.push(FinishedTerminal { terminal, finished_at });
        }
    }
    Ok(finished)
}

/// Records the step each issue in `states` is at, so the ledger holds each change of step. A project the pass could not
/// read in full keeps the steps last stored, since a missing read can move an issue back a step and forward again. It
/// still records its merged issues when the pass read its open pull requests, because no later pass reads that merge.
///
/// # Errors
///
/// Returns an error if the ledger or the log cannot be written.
pub(super) fn record_steps(
    deps: &DaemonDeps<'_>,
    snapshot: &WorldSnapshot,
    states: &BTreeMap<(RepoId, IssueId), WorkState>,
) -> Result<()> {
    for project in &snapshot.projects {
        let read_in_full = is_read_in_full(project);
        // The closed pull request cursor moves past a merge once both lists of pull requests are read.
        let keeps_merges = project.open_prs.as_ref().is_some();
        let issues = states.iter().filter(|((repo, _), state)| {
            *repo == project.repo && (read_in_full || (keeps_merges && state.step == Step::Merged))
        });
        let steps: Vec<StepObservation> = issues
            .map(|((_, issue), state)| StepObservation {
                issue: issue.to_string(),
                step: state.step,
                waits_on: state.conditions.first().map(Condition::waits_on),
            })
            .collect();
        let observed = deps.ledger.observe_steps(&project.repo, &steps, snapshot.now_epoch_secs);
        deps.check(Some(&project.repo), "record issue steps", observed)?;
    }
    Ok(())
}

/// Returns whether the pass read everything an issue's step comes from. Closed pull requests may be skipped, which the
/// pass does until it has a cursor for them.
pub(crate) fn is_read_in_full(project: &ProjectWorld) -> bool {
    project.issues.as_ref().is_some()
        && project.open_prs.as_ref().is_some()
        && project.worktrees.as_ref().is_some()
        && project.closed_prs.failure().is_none()
}

/// Records the work that waits in each project once a pass ends with `states` and `summary`, and logs each change. An
/// issue has one row for each of its conditions that no agent ends by going on with its work.
///
/// # Errors
///
/// Returns an error if the ledger or the log cannot be written.
pub(super) fn record_waits(
    deps: &DaemonDeps<'_>,
    snapshot: &WorldSnapshot,
    states: &BTreeMap<(RepoId, IssueId), WorkState>,
    summary: &PassSummary,
) -> Result<()> {
    for project in &snapshot.projects {
        let issues = states.iter().filter(|((repo, _), _)| *repo == project.repo).flat_map(|((_, issue), state)| {
            let recorded = state.conditions.iter().filter(|condition| condition.is_recorded());
            recorded.map(move |condition| issue_wait(issue, condition))
        });
        let others = summary.other_waits.iter().filter(|(repo, _)| *repo == project.repo).map(|(_, wait)| wait.clone());
        let waits = one_per_condition(issues.chain(others));
        let observed = deps.ledger.observe_waits(&project.repo, &waits, snapshot.now_epoch_secs);
        log_changes(deps.log, &deps.check(Some(&project.repo), "record waiting work", observed)?)?;
    }
    Ok(())
}

fn issue_wait(issue: &IssueId, condition: &Condition) -> WaitObservation {
    WaitObservation {
        work: issue.to_string(),
        condition: condition.name().to_owned(),
        waits_on: condition.waits_on(),
        reason: condition.to_string(),
        until: condition.until(),
    }
}

/// Joins the reasons of the waits that share a work and a condition, such as two open questions, since the ledger holds
/// one row for each pair.
fn one_per_condition(waits: impl Iterator<Item = WaitObservation>) -> Vec<WaitObservation> {
    let mut rows: BTreeMap<(String, String), WaitObservation> = BTreeMap::new();
    for wait in waits {
        match rows.entry((wait.work.clone(), wait.condition.clone())) {
            Entry::Vacant(row) => {
                row.insert(wait);
            }
            Entry::Occupied(row) => {
                let row = row.into_mut();
                if row.reason != wait.reason {
                    row.reason = format!("{}; {}", row.reason, wait.reason);
                }
            }
        }
    }
    rows.into_values().collect()
}

/// Clears each fault not seen since `since` and logs that it cleared.
///
/// # Errors
///
/// Returns an error if the ledger or the log cannot be written.
pub(super) fn clear_faults(deps: &DaemonDeps<'_>, since: u64, at: u64) -> Result<()> {
    log_changes(deps.log, &deps.ledger.clear_faults(since, at)?)
}

fn log_changes(log: &dyn DaemonLog, changes: &[Change]) -> Result<()> {
    changes.iter().try_for_each(|change| log.record(&DaemonEvent::Changed { change }))
}

fn log_labels(log: &dyn DaemonLog, project: &ProjectDiff) -> Result<()> {
    let repo = &project.repo;
    for change in &project.label_changes {
        log.record(&DaemonEvent::LabelChanged { repo, change })?;
    }
    project.unlisted_issues.iter().try_for_each(|issue| log.record(&DaemonEvent::IssueUnlisted { repo, issue }))
}

/// The state of an agent at rest until someone answers what it asked.
const BLOCKED: &str = "blocked";

fn observed_agent(
    terminal: &TerminalInfo,
    ledger: &LedgerSnapshot,
    sessions: &BTreeMap<String, AgentSession>,
) -> Option<AgentObservation> {
    let agent = LabelledAgent::read(terminal)?;
    let waits_on = board_name(terminal)
        .filter(|_| !is_busy_status(&terminal.status_state))
        .and_then(|name| ledger.open_request_of(name));
    let (state, status_message) = match waits_on {
        Some(request) => (BLOCKED.to_owned(), Some(request.to_string())),
        None => (terminal.status_state.clone(), terminal.activity.status_message.clone()),
    };
    let state = StopProgress::of(&ledger.stop_requests, terminal).map_or(state, |stop| stop.as_str().to_owned());
    Some(AgentObservation {
        repo: agent.repo,
        work: match agent.work {
            Work::Issue(issue) => RunWork::Issue(issue),
            Work::PullRequest(number) => RunWork::PullRequest(number),
        },
        stage: agent.stage,
        agent: terminal.name_or_address().to_owned(),
        terminal: terminal.address.clone(),
        harness: agent.harness,
        model: terminal.labels.get(MODEL_LABEL).cloned(),
        effort: None,
        worktree: terminal.cwd.display().to_string(),
        branch: None,
        state,
        status_message,
        fingerprint: fingerprint_of(terminal),
        session: terminal.name.as_ref().and_then(|name| sessions.get(name)).cloned(),
    })
}

/// Records the issues that each project's tracker updated since the last read, and drops what the operator chose about
/// those that closed and have no open pull request. A tracker that cannot be read is logged and read again in the next
/// pass, since only the published tables hold these issues.
pub(super) fn record_issues(deps: &DaemonDeps<'_>, projects: &[ProjectHandle<'_>]) -> Result<()> {
    for ProjectHandle { repo, tracker, config, .. } in projects {
        let source = issue_source(config);
        let read_until =
            deps.check(Some(repo), "read recorded issues", deps.ledger.issues_read_until(repo, &source))?;
        let updated = tracker.list_issues_updated_since(read_until);
        if let Some(issues) = deps.tolerate(Some(repo), "list updated issues", updated)? {
            deps.check(Some(repo), "record issues", deps.ledger.observe_issues(repo, &source, &issues))?;
            let dropped = deps.ledger.drop_choices_of_closed_issues(repo);
            deps.check(Some(repo), "drop choices about closed issues", dropped)?;
        }
    }
    Ok(())
}

/// Drops what the operator did to the pull requests of each project that are no longer open. Keeps all of a project whose
/// open pull requests were not freshly read.
pub(super) fn drop_changes_of_closed_pull_requests(deps: &DaemonDeps<'_>, snapshot: &WorldSnapshot) -> Result<()> {
    for project in &snapshot.projects {
        let Some(open_prs) = project.open_prs.as_ref() else { continue };
        let open = open_prs.iter().map(|pr| pr.number).collect();
        let dropped = deps.ledger.drop_changes_of_closed_pull_requests(&project.repo, &open);
        deps.check(Some(&project.repo), "drop changes of closed pull requests", dropped)?;
    }
    Ok(())
}

/// Returns what decides which issues a project's tracker lists, so that a change to it reads every issue again.
fn issue_source(config: &ProjectConfig) -> String {
    let tracker = &config.tracker;
    let project = config.pickup.as_ref().and_then(|pickup| pickup.project());
    let scope = [tracker.host.as_deref(), tracker.team_key.as_deref(), project];
    scope.into_iter().flatten().fold(tracker.kind.as_str().to_owned(), |source, part| format!("{source}, {part}"))
}

fn observed_pull_requests(
    view: &WorldView<'_>,
    project: &ProjectWorld,
) -> (Vec<PullRequestObservation>, Vec<ClosedObservation>) {
    let open = project.open_prs.as_ref().into_iter().flatten().map(|pr| PullRequestObservation {
        number: pr.number,
        issue: issue_of_pull_request(view, project, pr),
        title: pr.title.clone(),
        opened_at: pr.opened_at,
        head_sha: pr.head_sha.clone(),
        ci: pr.ci.summary().describe().to_owned(),
        ci_run: match &pr.ci {
            HeadCi::Failed(failure) => Some(format!("{} in {}", failure.workflow_name, failure.run_url)),
            HeadCi::Unfinished | HeadCi::Passed | HeadCi::Other(_) => None,
        },
        review: pr.review_triage.as_ref().map(|verdict| verdict.describe()),
    });
    let closed = project.closed_prs.as_ref().into_iter().flatten().map(|pr| ClosedObservation {
        number: pr.number,
        ending: if pr.merged { PullRequestEnding::Merged } else { PullRequestEnding::Closed },
        title: pr.title.clone(),
        url: pr.url.clone(),
        ended_at: pr.closed_at_epoch_secs,
    });
    (open.collect(), closed.collect())
}

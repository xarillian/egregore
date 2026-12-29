//! Records what a pass observed of agents, pull requests, and waiting work in the ledger, and logs each change.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use egregore_contracts::board_name;
use egregore_factory_rules::daemon::stall::{LabelledAgent, Work};
use egregore_factory_rules::daemon::work_state::{Condition, WorkState};
use egregore_factory_rules::daemon::world::{
    LedgerSnapshot, MODEL_LABEL, ProjectDiff, ProjectWorld, WorldSnapshot, is_busy_status,
};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{
    AgentObservation, Change, ClosedObservation, HeadCi, IssueId, PullRequestEnding, PullRequestObservation, RepoId,
    RunWork, StopProgress, TerminalInfo, WaitObservation,
};
use egregore_factory_rules::triage::review_rules::linked_issue_number;

use super::{DaemonDeps, ObservedPass, PassSummary};

/// Records the agents and pull requests a pass observed, then logs each change and each label change.
///
/// # Errors
///
/// Returns an error if the ledger or the log cannot be written.
pub(super) fn record_observations(deps: &DaemonDeps<'_>, observed: &ObservedPass) -> Result<()> {
    let ObservedPass { snapshot, diff, ledger, .. } = observed;
    let at = snapshot.now_epoch_secs;
    let agents: Vec<AgentObservation> =
        snapshot.terminals.iter().filter_map(|terminal| observed_agent(terminal, ledger)).collect();
    let changes = deps.check(None, "record agents", deps.ledger.observe_agents(&agents, at))?;
    log_changes(deps.log, &changes)?;
    // A closed agent's request has no agent to continue.
    deps.check(None, "drop stop requests", deps.ledger.drop_closed_stop_requests(&snapshot.terminals))?;
    for project in &snapshot.projects {
        let (open, closed) = observed_pull_requests(project);
        let observed = deps.ledger.observe_pull_requests(&project.repo, &open, &closed, at);
        log_changes(deps.log, &deps.check(Some(&project.repo), "record pull requests", observed)?)?;
    }
    diff.projects.iter().try_for_each(|project| log_labels(deps.log, project))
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

fn observed_agent(terminal: &TerminalInfo, ledger: &LedgerSnapshot) -> Option<AgentObservation> {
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
    })
}

fn observed_pull_requests(project: &ProjectWorld) -> (Vec<PullRequestObservation>, Vec<ClosedObservation>) {
    let open = project.open_prs.as_ref().into_iter().flatten().map(|pr| PullRequestObservation {
        number: pr.number,
        issue: linked_issue_number(&pr.body, &pr.head_ref),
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
    });
    (open.collect(), closed.collect())
}

//! Records what a pass observed of agents, pull requests, and waiting work in the ledger, and logs each change.

use std::collections::BTreeMap;

use egregore_contracts::board_name;
use egregore_factory_rules::daemon::stall::{LabelledAgent, Work};
use egregore_factory_rules::daemon::world::{
    LedgerSnapshot, MODEL_LABEL, ProjectDiff, ProjectWorld, WorldSnapshot, is_busy_status,
};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{
    AgentObservation, Change, ClosedObservation, HeadCi, PullRequestEnding, PullRequestObservation, RunWork,
    StopProgress, TerminalInfo, WaitObservation,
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
    // A closed terminal's request has no agent to continue, and Herdr may give its address to a new one.
    let live: Vec<&str> = snapshot.terminals.iter().map(|terminal| terminal.address.as_str()).collect();
    deps.check(None, "drop stop requests", deps.ledger.drop_closed_stop_requests(&live))?;
    for project in &snapshot.projects {
        let (open, closed) = observed_pull_requests(project);
        let observed = deps.ledger.observe_pull_requests(&project.repo, &open, &closed, at);
        log_changes(deps.log, &deps.check(Some(&project.repo), "record pull requests", observed)?)?;
    }
    diff.projects.iter().try_for_each(|project| log_labels(deps.log, project))
}

/// Records the work that waits in each project once a pass ends with `summary`, and logs each change.
///
/// # Errors
///
/// Returns an error if the ledger or the log cannot be written.
pub(super) fn record_waits(deps: &DaemonDeps<'_>, snapshot: &WorldSnapshot, summary: &PassSummary) -> Result<()> {
    for project in &snapshot.projects {
        // Keyed by the work, since a reconciler that plans again names the same wait twice.
        let waits: BTreeMap<String, String> = summary
            .waiting
            .iter()
            .filter(|waiting| waiting.issue.repo == project.repo)
            .map(|waiting| (waiting.issue.issue_id.to_string(), waiting.reason.to_string()))
            .chain(
                summary
                    .other_waits
                    .iter()
                    .filter(|(repo, _)| *repo == project.repo)
                    .map(|(_, wait)| (wait.work.clone(), wait.reason.clone())),
            )
            .collect();
        let waits: Vec<WaitObservation> =
            waits.into_iter().map(|(work, reason)| WaitObservation { work, reason }).collect();
        let observed = deps.ledger.observe_waits(&project.repo, &waits, snapshot.now_epoch_secs);
        log_changes(deps.log, &deps.check(Some(&project.repo), "record waiting work", observed)?)?;
    }
    Ok(())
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

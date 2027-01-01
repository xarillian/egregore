//! Asks working agents to finish their step and end their turn, and tells them to continue: all of them, those of one
//! issue, or one.

use std::collections::BTreeSet;

use egregore_contracts::work::WorkAgent;
use egregore_factory_rules::daemon::effect::{CONTINUE_MESSAGE, STOP_REQUEST_MESSAGE};
use egregore_factory_rules::daemon::stall::{LabelledAgent, Work};
use egregore_factory_rules::daemon::world::is_busy_status;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog, LedgerLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    ChosenIssue, DaemonPollingState, HarnessLauncher, IssueId, LedgerStore, RepoId, StopRequest, TerminalInfo,
};

use crate::work_registry::WorkRegistry;

/// Asks each working agent that the daemon launched to stop, once, and only while polling is stopped. It skips an agent
/// that already has a stop request, open or resumed. A resting agent has no step to finish, and the aeon is not a
/// launched agent, so neither is asked.
///
/// An agent that does not take the message keeps no request, so the next call asks it again.
///
/// # Errors
///
/// Returns an error if the terminals cannot be listed, or the ledger or the log cannot be written.
pub fn ask_agents_to_stop(
    launcher: &dyn HarnessLauncher,
    ledger: &dyn LedgerStore,
    log: &dyn DaemonLog,
    now_epoch_secs: u64,
) -> Result<()> {
    if ledger.daemon_polling_state()? != DaemonPollingState::Stopped {
        return Ok(());
    }
    let log = LedgerLog::new(ledger, log, now_epoch_secs);
    let terminals = launcher.list_terminals()?;
    // A closed agent's request would otherwise hold its address against the agent that has it now.
    ledger.drop_closed_stop_requests(&terminals)?;
    let asked: BTreeSet<String> = ledger.stop_requests()?.into_iter().map(|request| request.terminal).collect();
    for terminal in &terminals {
        if !is_busy_status(&terminal.status_state) || asked.contains(&terminal.address) {
            continue;
        }
        let Some(agent) = LabelledAgent::read(terminal) else {
            continue;
        };
        // An undo or Play during the sweep tells only the agents already asked to continue.
        if ledger.daemon_polling_state()? != DaemonPollingState::Stopped {
            return Ok(());
        }
        // An undo that landed since the check above may have told the asked agents to continue already.
        if ask_to_stop(launcher, ledger, &log, (terminal, &agent), now_epoch_secs)? == Asked::Taken
            && ledger.daemon_polling_state()? != DaemonPollingState::Stopped
        {
            return tell_to_continue(launcher, ledger, &log, &agent);
        }
    }
    Ok(())
}

/// Whether an agent took the message that asks it to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    Taken,
    Refused,
}

/// Asks the agent in `terminal` to stop. One that does not take the message keeps no request, and its failure is logged.
fn ask_to_stop(
    launcher: &dyn HarnessLauncher,
    ledger: &dyn LedgerStore,
    log: &dyn DaemonLog,
    (terminal, agent): (&TerminalInfo, &LabelledAgent),
    now_epoch_secs: u64,
) -> Result<Asked> {
    // Record first, so a crash before the send cannot leave an agent that stopped and that Play never continues.
    ledger.record_stop_request(&StopRequest::of(terminal, now_epoch_secs))?;
    match launcher.send(&terminal.address, STOP_REQUEST_MESSAGE) {
        Ok(()) => log.record(&DaemonEvent::AgentAskedToStop { agent }).map(|()| Asked::Taken),
        Err(error) => {
            ledger.clear_stop_request(&terminal.address)?;
            let call = "ask agent to stop";
            log.record(&DaemonEvent::CallFailed { repo: Some(&agent.repo), call, error: &error })?;
            Ok(Asked::Refused)
        }
    }
}

/// One issue, with the agents that the daemon last saw on it. An agent on the pull request of an issue carries a label
/// that names only the pull request, so its own label is not enough.
#[derive(Debug, Clone)]
pub struct IssueAgents {
    pub repo: RepoId,
    pub issue: IssueId,
    pub seen: Vec<WorkAgent>,
}

impl IssueAgents {
    /// Returns `issue` with the agents that `registry` has on it, or with none when nothing is published.
    #[must_use]
    pub fn on(repo: RepoId, issue: IssueId, registry: Option<&WorkRegistry>) -> Self {
        let seen = registry.map(|registry| registry.agents_on(&repo, &issue)).unwrap_or_default();
        Self { repo, issue, seen }
    }

    /// Returns whether the agent in `terminal` works on the issue.
    #[must_use]
    pub fn work_in(&self, terminal: &TerminalInfo) -> bool {
        LabelledAgent::read(terminal).is_some_and(|agent| self.include(terminal, &agent))
    }

    fn include(&self, terminal: &TerminalInfo, agent: &LabelledAgent) -> bool {
        let is_seen = |seen: &WorkAgent| seen.terminal == terminal.address && seen.name == terminal.name_or_address();
        agent.repo == self.repo && (agent.work == Work::Issue(self.issue.to_string()) || self.seen.iter().any(is_seen))
    }
}

/// Asks each working agent of an issue to stop, whatever the polling state, unless it has an open stop request.
///
/// An agent that does not take the message keeps no request, and its failure is logged.
///
/// # Errors
///
/// Returns an error if the terminals cannot be listed, or the ledger or the log cannot be written.
pub fn pause_issue(
    launcher: &dyn HarnessLauncher,
    ledger: &dyn LedgerStore,
    log: &dyn DaemonLog,
    agents: &IssueAgents,
    now_epoch_secs: u64,
) -> Result<()> {
    let log = LedgerLog::new(ledger, log, now_epoch_secs);
    let terminals = launcher.list_terminals()?;
    ledger.drop_closed_stop_requests(&terminals)?;
    let requests = ledger.stop_requests()?;
    let asked = |terminal: &TerminalInfo| requests.iter().any(|request| request.is_open() && request.is_for(terminal));
    for terminal in terminals.iter().filter(|terminal| is_busy_status(&terminal.status_state) && !asked(terminal)) {
        let Some(agent) = LabelledAgent::read(terminal).filter(|agent| agents.include(terminal, agent)) else {
            continue;
        };
        // A request that the operator resumed would keep the new one out.
        ledger.clear_stop_request(&terminal.address)?;
        ask_to_stop(launcher, ledger, &log, (terminal, &agent), now_epoch_secs)?;
    }
    Ok(())
}

/// Asks each working agent of every paused issue to stop, unless it has a stop request, open or resumed. Repeated calls
/// reach an agent that a pass launched as the pause landed, one whose terminal refused the message, and one that woke by
/// itself.
///
/// # Errors
///
/// Returns an error if the terminals cannot be listed, or the ledger or the log cannot be read or written.
pub fn ask_agents_of_paused_issues(
    launcher: &dyn HarnessLauncher,
    ledger: &dyn LedgerStore,
    log: &dyn DaemonLog,
    registry: Option<&WorkRegistry>,
    now_epoch_secs: u64,
) -> Result<()> {
    let mut chosen = ledger.chosen_issues()?;
    chosen.retain(|_, chosen| chosen.is_paused());
    if chosen.is_empty() {
        return Ok(());
    }
    let paused: Vec<IssueAgents> =
        chosen.into_keys().map(|(repo, issue)| IssueAgents::on(repo, issue, registry)).collect();
    let log = LedgerLog::new(ledger, log, now_epoch_secs);
    let terminals = launcher.list_terminals()?;
    ledger.drop_closed_stop_requests(&terminals)?;
    let requests = ledger.stop_requests()?;
    let is_unasked = |terminal: &&TerminalInfo| !requests.iter().any(|request| request.is_for(terminal));
    for terminal in terminals.iter().filter(|terminal| is_busy_status(&terminal.status_state)).filter(is_unasked) {
        let Some(agent) = LabelledAgent::read(terminal) else {
            continue;
        };
        let Some(IssueAgents { repo, issue, .. }) = paused.iter().find(|agents| agents.include(terminal, &agent))
        else {
            continue;
        };
        // A resume that landed since the choices were read may have told the asked agents to continue already.
        if ask_to_stop(launcher, ledger, &log, (terminal, &agent), now_epoch_secs)? == Asked::Taken
            && !ledger.chosen_issues()?.get(&(repo.clone(), issue.clone())).is_some_and(ChosenIssue::is_paused)
        {
            tell_to_continue(launcher, ledger, &log, &agent)?;
        }
    }
    Ok(())
}

/// Tells each agent of an issue that was asked to stop at or after `asked_since` (Unix epoch seconds) to continue, as
/// [`resume_agent`] does. A failure of one agent is logged and does not keep the others from continuing.
///
/// # Errors
///
/// Returns an error if the terminals cannot be listed, or the ledger or the log cannot be read or written.
pub fn resume_issue(
    launcher: &dyn HarnessLauncher,
    ledger: &dyn LedgerStore,
    log: &dyn DaemonLog,
    agents: &IssueAgents,
    asked_since: u64,
    now_epoch_secs: u64,
) -> Result<()> {
    let mut requests = ledger.stop_requests()?;
    requests.retain(|request| request.is_open() && request.asked_at >= asked_since);
    if requests.is_empty() {
        return Ok(());
    }
    let terminals = launcher.list_terminals()?;
    for request in &requests {
        let is_on_issue = |terminal: &TerminalInfo| request.is_for(terminal) && agents.work_in(terminal);
        if terminals.iter().any(is_on_issue)
            && let Err(error) =
                resume_one(launcher, ledger, log, &request.terminal, now_epoch_secs, ResumeScope::UnpausedIssue)
        {
            let failed = DaemonEvent::CallFailed { repo: Some(&agents.repo), call: "resume agent", error: &error };
            LedgerLog::new(ledger, log, now_epoch_secs).record(&failed)?;
        }
    }
    Ok(())
}

/// Tells `agent` to continue and clears its stop request.
fn tell_to_continue(
    launcher: &dyn HarnessLauncher,
    ledger: &dyn LedgerStore,
    log: &dyn DaemonLog,
    agent: &LabelledAgent,
) -> Result<()> {
    launcher.send(&agent.terminal, CONTINUE_MESSAGE)?;
    ledger.clear_stop_request(&agent.terminal)?;
    log.record(&DaemonEvent::AgentToldToContinue { agent })
}

/// Tells one agent that was asked to stop to continue, whatever the polling state and without taking a slot. `name` is
/// its terminal address or its name.
///
/// While polling is stopped or an issue is paused, the request stays as resumed, so the agent is not asked again until
/// the next stop or pause.
///
/// # Errors
///
/// Returns [`Error::Validation`] when no live agent with an open stop request goes by `name`, and an error if the
/// terminal does not take the message or the ledger or the log cannot be written.
pub fn resume_agent(
    launcher: &dyn HarnessLauncher,
    ledger: &dyn LedgerStore,
    log: &dyn DaemonLog,
    name: &str,
    now_epoch_secs: u64,
) -> Result<()> {
    resume_one(launcher, ledger, log, name, now_epoch_secs, ResumeScope::SingleAgent)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResumeScope {
    /// Resuming one agent while its issue may still be paused.
    SingleAgent,
    /// Resuming an agent of an issue that the operator just unpaused.
    UnpausedIssue,
}

fn resume_one(
    launcher: &dyn HarnessLauncher,
    ledger: &dyn LedgerStore,
    log: &dyn DaemonLog,
    name: &str,
    now_epoch_secs: u64,
    scope: ResumeScope,
) -> Result<()> {
    let terminals = launcher.list_terminals()?;
    let agent = asked_agent(&ledger.stop_requests()?, &terminals, name)?;
    launcher.send(&agent.terminal, CONTINUE_MESSAGE)?;
    let keep_resumed = match ledger.daemon_polling_state()? {
        DaemonPollingState::Stopped => true,
        DaemonPollingState::Polling | DaemonPollingState::Paused => {
            scope == ResumeScope::SingleAgent && ledger.chosen_issues()?.values().any(ChosenIssue::is_paused)
        }
    };
    if keep_resumed {
        ledger.mark_stop_request_resumed(&agent.terminal, now_epoch_secs)?;
    } else {
        ledger.clear_stop_request(&agent.terminal)?;
    }
    let log = LedgerLog::new(ledger, log, now_epoch_secs);
    log.record(&DaemonEvent::AgentToldToContinue { agent: &agent })
}

/// Returns the labels of the live agent named `name` whose stop request is open.
fn asked_agent(requests: &[StopRequest], terminals: &[TerminalInfo], name: &str) -> Result<LabelledAgent> {
    let live = |request: &StopRequest| LabelledAgent::read(terminals.iter().find(|terminal| request.is_for(terminal))?);
    let named = requests.iter().filter(|request| request.is_open() && request.names(name)).find_map(live);
    named.ok_or_else(|| Error::Validation(format!("`{name}` has no open stop request, so there is nothing to resume")))
}

//! Asks working agents to finish their step and end their turn, and tells one of them to continue.

use std::collections::BTreeSet;

use egregore_factory_rules::daemon::effect::{CONTINUE_MESSAGE, STOP_REQUEST_MESSAGE};
use egregore_factory_rules::daemon::stall::LabelledAgent;
use egregore_factory_rules::daemon::world::is_busy_status;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog, LedgerLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{DaemonPollingState, HarnessLauncher, LedgerStore, StopRequest, TerminalInfo};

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
        // Record first, so a crash before the send cannot leave an agent that stopped and that Play never continues.
        ledger.record_stop_request(&StopRequest::of(terminal, now_epoch_secs))?;
        match launcher.send(&terminal.address, STOP_REQUEST_MESSAGE) {
            Ok(()) => {
                log.record(&DaemonEvent::AgentAskedToStop { agent: &agent })?;
                // An undo that landed since the check above may have told the asked agents to continue already.
                if ledger.daemon_polling_state()? != DaemonPollingState::Stopped {
                    return tell_to_continue(launcher, ledger, &log, &agent);
                }
            }
            Err(error) => {
                ledger.clear_stop_request(&terminal.address)?;
                let call = "ask agent to stop";
                log.record(&DaemonEvent::CallFailed { repo: Some(&agent.repo), call, error: &error })?;
            }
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
/// While polling is stopped, the request stays as resumed, so the agent is not asked again until the next stop.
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
    let terminals = launcher.list_terminals()?;
    let agent = asked_agent(&ledger.stop_requests()?, &terminals, name)?;
    launcher.send(&agent.terminal, CONTINUE_MESSAGE)?;
    match ledger.daemon_polling_state()? {
        DaemonPollingState::Stopped => ledger.mark_stop_request_resumed(&agent.terminal, now_epoch_secs)?,
        DaemonPollingState::Polling | DaemonPollingState::Paused => ledger.clear_stop_request(&agent.terminal)?,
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

//! Takes the limits and the session's cost that Claude Code shows in an agent's status line. Every agent's socket grants a
//! `UsageDesk`, and the daemon keeps the last reading of each limit, whichever agent sent it, because all of them draw on
//! one allowance.

use std::cell::RefCell;
use std::path::Path;
use std::time::Duration;

use capnp::capability::Rc;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::usage::AllowanceLimit;
use egregore_contracts::wire::usage::{read_limits, write_limit};
use egregore_contracts::wire::{list_len, write_list};
use egregore_contracts::{divining_capnp as dc, factory_capnp::usage_desk};
use egregore_harness_core::HarnessKind;
use egregore_swarm_core::InMemorySwarmState;

use crate::rpc::call_if_live_within;
use crate::wiring::now_epoch_secs;

/// How long a report waits for the daemon. Claude Code draws the status line only once the command ends.
const TAKEN_WITHIN: Duration = Duration::from_secs(1);

/// Returns the `UsageDesk` of `agent`, which keeps each new reading in `state`.
pub(crate) fn usage_desk_client(state: InMemorySwarmState, agent: &str) -> usage_desk::Client {
    capnp_rpc::new_client(UsageDeskServer { state, agent: agent.to_owned(), last: RefCell::default() })
}

/// What the status line of one agent shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StatusLineReport {
    pub(crate) limits: Vec<AllowanceLimit>,
    /// What the session has cost since its process started, in millionths of a US dollar.
    pub(crate) cost_microusd: u64,
}

struct UsageDeskServer {
    state: InMemorySwarmState,
    agent: String,
    /// The agent's last report. Claude Code sends it again whenever it draws the status line, so an idle agent would
    /// otherwise put its old reading over the newer one of another agent.
    last: RefCell<Vec<AllowanceLimit>>,
}

impl UsageDeskServer {
    /// Keeps the limits of `reported` that differ from the agent's last report and have not reset.
    fn take(&self, reported: Vec<AllowanceLimit>, now_epoch_secs: u64) -> Result<()> {
        // An unbounded set of groups would let an agent fill the daemon's memory.
        if reported.iter().any(|limit| limit.group.is_some()) {
            return Err(Error::Validation("a limit of Claude Code covers every model, so it has no group".to_owned()));
        }
        let last = self.last.replace(reported.clone());
        let new =
            reported.into_iter().filter(|limit| !last.contains(limit) && !limit.has_reset(now_epoch_secs)).collect();
        self.state.update_allowance(HarnessKind::Claude.as_str(), new)
    }
}

impl usage_desk::Server for UsageDeskServer {
    async fn report(
        self: Rc<Self>,
        params: usage_desk::ReportParams,
        _results: usage_desk::ReportResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        self.take(read_limits(params.get_limits()?)?, now_epoch_secs())?;
        Ok(self.state.report_session_cost(&self.agent, params.get_cost_microusd())?)
    }
}

/// Sends `report` to the daemon at `socket`. Without a daemon, it does nothing.
///
/// # Errors
///
/// Returns [`Error::Config`] when the daemon does not take the report within a second, and the daemon's own error when it
/// refuses it.
pub(crate) fn report_status_line(socket: &Path, report: &StatusLineReport) -> Result<()> {
    call_if_live_within(socket, TAKEN_WITHIN, async |service: dc::divining_service::Client| {
        Ok(send(&service, report).await?)
    })?;
    Ok(())
}

async fn send(service: &dc::divining_service::Client, shown: &StatusLineReport) -> capnp::Result<()> {
    let desk = service.usage_desk_request().send().promise.await?.get()?.get_desk()?;
    let mut report = desk.report_request();
    report.get().set_cost_microusd(shown.cost_microusd);
    write_list(report.get().init_limits(list_len(shown.limits.len())), &shown.limits, write_limit);
    report.send().promise.await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use egregore_contracts::usage::{AllowanceLimit, LimitWindow};
    use egregore_swarm_core::InMemorySwarmState;

    use super::UsageDeskServer;

    const NOW: u64 = 100;

    fn hours(used_percent: u32, resets_at: Option<u64>) -> AllowanceLimit {
        AllowanceLimit { window: LimitWindow::FiveHour, group: None, used_percent, resets_at }
    }

    #[test]
    fn a_new_reading_wins_even_when_it_is_lower_and_a_repeated_or_ended_one_does_not() {
        // Setup
        let state = InMemorySwarmState::new();
        let desk = || UsageDeskServer { state: state.clone(), agent: "herald".to_owned(), last: RefCell::default() };
        let (idle, busy) = (desk(), desk());
        let stored = |desk: &UsageDeskServer, limit: AllowanceLimit| {
            desk.take(vec![limit], NOW).expect("take");
            state.allowance("claude", 0).expect("read")
        };

        // Execute
        let first = stored(&idle, hours(20, None));
        let newer = stored(&busy, hours(85, None));
        let repeated = stored(&idle, hours(20, None));
        let lower = stored(&busy, hours(48, Some(200)));
        let ended = stored(&idle, hours(99, Some(NOW)));

        // Assert
        assert_eq!(first, [hours(20, None)]);
        assert_eq!([newer, repeated], [[hours(85, None)], [hours(85, None)]]);
        assert_eq!([lower, ended], [[hours(48, Some(200))], [hours(48, Some(200))]]);
    }

    #[test]
    fn a_limit_with_a_group_is_refused() {
        // Setup
        let state = InMemorySwarmState::new();
        let desk = UsageDeskServer { state: state.clone(), agent: "herald".to_owned(), last: RefCell::default() };
        let grouped = AllowanceLimit { group: Some("any name".to_owned()), ..hours(20, None) };

        // Execute
        let taken = desk.take(vec![hours(10, None), grouped], NOW);

        // Assert
        assert!(taken.is_err());
        assert_eq!(state.allowance("claude", 0).expect("read"), []);
    }
}

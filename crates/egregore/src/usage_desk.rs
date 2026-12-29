//! Takes the limits that Claude Code shows in an agent's status line. Every agent's socket grants a `UsageDesk`, and
//! the daemon keeps the last report, whichever agent sent it, because all of them draw on one allowance.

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

use crate::rpc::call_if_live;

/// How long a report waits for the daemon. Claude Code draws the status line only once the command ends.
const TAKEN_WITHIN: Duration = Duration::from_secs(1);

/// Returns a `UsageDesk` that keeps each report in `state`.
pub(crate) fn usage_desk_client(state: InMemorySwarmState) -> usage_desk::Client {
    capnp_rpc::new_client(UsageDeskServer { state })
}

struct UsageDeskServer {
    state: InMemorySwarmState,
}

impl usage_desk::Server for UsageDeskServer {
    async fn report(
        self: Rc<Self>,
        params: usage_desk::ReportParams,
        _results: usage_desk::ReportResults,
    ) -> capnp::Result<()> {
        let limits = read_limits(params.get()?.get_limits()?)?;
        Ok(self.state.set_allowance(HarnessKind::Claude.as_str(), limits)?)
    }
}

/// Reports `limits` to the daemon at `socket`. Without a daemon, it does nothing.
///
/// # Errors
///
/// Returns [`Error::Config`] when the daemon does not take the report within a second, and the daemon's own error when
/// it refuses it.
pub(crate) fn report_limits(socket: &Path, limits: &[AllowanceLimit]) -> Result<()> {
    call_if_live(socket, async |service: dc::divining_service::Client| {
        match tokio::time::timeout(TAKEN_WITHIN, send(&service, limits)).await {
            Ok(sent) => Ok(sent?),
            Err(_elapsed) => Err(Error::Config(format!("the daemon at {} gave no answer", socket.display()))),
        }
    })?;
    Ok(())
}

async fn send(service: &dc::divining_service::Client, limits: &[AllowanceLimit]) -> capnp::Result<()> {
    let desk = service.usage_desk_request().send().promise.await?.get()?.get_desk()?;
    let mut report = desk.report_request();
    write_list(report.get().init_limits(list_len(limits.len())), limits, write_limit);
    report.send().promise.await?;
    Ok(())
}

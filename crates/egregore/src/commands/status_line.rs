//! `egregore hook claude-status-line`: reports the limits and the cost that Claude Code shows its status line command, and
//! draws the status line that the user configured.

use std::io::{self, ErrorKind, Read as _, Write as _};
use std::process::{Child, Command, ExitCode, Stdio};

use egregore_factory_rules::error::{Error, Result};
use egregore_harness_adapters::allowance::{claude_status_line_cost, claude_status_line_limits};

use crate::rpc::agent_socket;
use crate::usage_desk::{StatusLineReport, report_status_line};

/// Runs `then`, the user's own status line command, on the payload that Claude Code wrote to stdin, and reports the
/// payload's limits and cost to the daemon. Returns the exit code of `then`. A failed report goes to stderr and changes neither
/// the status line nor the exit code.
///
/// # Errors
///
/// Returns [`Error::Io`] if stdin cannot be read or `then` cannot run.
pub(crate) fn draw_status_line(then: Option<&str>) -> Result<ExitCode> {
    let mut payload = Vec::new();
    io::stdin().read_to_end(&mut payload)?;
    let own = then.map(|command| start_with_stdin(command, &payload)).transpose()?;
    let reported = report(&payload);
    let exit = own.map_or(Ok(ExitCode::SUCCESS), exit_code)?;
    if let Err(err) = reported {
        writeln!(io::stderr().lock(), "egregore: the usage limits and the cost were not reported: {err}")?;
    }
    Ok(exit)
}

fn start_with_stdin(command: &str, stdin: &[u8]) -> Result<Child> {
    let mut child = Command::new("sh").args(["-c", command]).stdin(Stdio::piped()).spawn()?;
    if let Some(mut pipe) = child.stdin.take() {
        match pipe.write_all(stdin) {
            // The command ended or closed its stdin without reading all of it.
            Err(err) if err.kind() == ErrorKind::BrokenPipe => {}
            written => written?,
        }
    }
    Ok(child)
}

fn exit_code(mut command: Child) -> Result<ExitCode> {
    let code = command.wait()?.code().and_then(|code| u8::try_from(code).ok());
    Ok(code.map_or(ExitCode::FAILURE, ExitCode::from))
}

/// Reports nothing outside an agent, or when the payload has neither limits nor a cost.
fn report(payload: &[u8]) -> Result<()> {
    let Some(socket) = agent_socket() else {
        return Ok(());
    };
    let payload = serde_json::from_slice(payload)
        .map_err(|err| Error::Validation(format!("the status line payload is not JSON: {err}")))?;
    let (limits, cost) = (claude_status_line_limits(&payload), claude_status_line_cost(&payload));
    if limits.is_empty() && cost.is_none() {
        return Ok(());
    }
    report_status_line(&socket, &StatusLineReport { limits, cost_microusd: cost.unwrap_or(0) })
}

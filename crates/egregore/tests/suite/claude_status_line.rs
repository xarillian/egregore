//! Runs `egregore hook claude-status-line` as Claude Code does, against a daemon that takes the limits, one that never
//! answers, and none.

use crate::board_agent_socket::serve_agent_with_desks;
use crate::isolated;

use std::fs;
use std::io::{self, Write as _};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use capnp::capability::Rc;
use egregore_contracts::factory_capnp::usage_desk;
use egregore_contracts::wire::usage::read_limits;
use egregore_contracts::xdg::BOARD_SOCKET_ENV;
use egregore_divining_server::AgentDesks;
use egregore_test_support::temp_socket_dir;

/// Keeps the payload it is given, draws a line, and fails, so that a test sees each of the three pass through.
const OWN_STATUS_LINE: &str = "cat > seen.json; printf 'main | 42%%'; exit 7";

/// Sends on the percentages of each report.
struct RecordingDesk(Sender<Vec<u32>>);

impl usage_desk::Server for RecordingDesk {
    async fn report(
        self: Rc<Self>,
        params: usage_desk::ReportParams,
        _results: usage_desk::ReportResults,
    ) -> capnp::Result<()> {
        let limits = read_limits(params.get()?.get_limits()?)?;
        self.0
            .send(limits.iter().map(|limit| limit.used_percent).collect())
            .map_err(|err| capnp::Error::failed(err.to_string()))
    }
}

fn payload() -> String {
    let limits = serde_json::json!({
        "five_hour": {"used_percentage": 23.4, "resets_at": 1_798_502_400},
        "seven_day": {"used_percentage": 62.0, "resets_at": 1_798_902_400},
    });
    serde_json::json!({"model": {"display_name": "Opus"}, "rate_limits": limits}).to_string()
}

/// Draws the status line in `dir` with `then`, for an agent with the socket `socket`.
fn draw(dir: &Path, then: Option<&str>, socket: Option<&Path>) -> io::Result<Output> {
    let mut command = isolated::egregore(dir);
    command.args(["hook", "claude-status-line"]).current_dir(dir);
    if let Some(then) = then {
        command.args(["--then", then]);
    }
    if let Some(socket) = socket {
        command.env(BOARD_SOCKET_ENV, socket);
    }
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(payload().as_bytes())?;
    }
    child.wait_with_output()
}

fn scratch(label: &str) -> io::Result<PathBuf> {
    let dir = temp_socket_dir(label);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Asserts that the user's own status line got the payload, and that its output and exit code passed through.
fn assert_passed_through(dir: &Path, output: &Output) -> io::Result<()> {
    assert_eq!(String::from_utf8_lossy(&output.stdout), "main | 42%");
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(fs::read_to_string(dir.join("seen.json"))?, payload());
    Ok(())
}

#[test]
fn a_status_line_reports_its_limits_and_draws_the_users_own_line() {
    // Setup
    let dir = scratch("status-line-daemon").expect("scratch");
    let socket = dir.join("ldthmrgp.sock");
    let (reports, reported) = mpsc::channel();
    let desks =
        move || AgentDesks { issue: None, usage: Some(capnp_rpc::new_client(RecordingDesk(reports))), worktree: None };
    let (stop, join) =
        serve_agent_with_desks(&dir.join("egregore.db"), &socket, "ldthmrgp", desks).expect("agent socket");

    // Execute
    let own = draw(&dir, Some(OWN_STATUS_LINE), Some(&socket)).expect("status line");
    let none = draw(&dir, None, Some(&socket)).expect("status line");

    // Assert
    stop.send(()).expect("stop");
    join.join().expect("agent socket");
    assert_passed_through(&dir, &own).expect("the payload");
    assert!(own.stderr.is_empty(), "{}", String::from_utf8_lossy(&own.stderr));
    assert!(none.status.success() && none.stdout.is_empty(), "{none:?}");
    assert_eq!(reported.iter().collect::<Vec<_>>(), [[23, 62], [23, 62]]);
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn a_status_line_draws_the_users_own_line_without_a_daemon_and_with_one_that_never_answers() {
    // Setup
    let dir = scratch("status-line-hang").expect("scratch");
    let (silent, stale) = (dir.join("silent.sock"), dir.join("stale.sock"));
    let listener = UnixListener::bind(&silent).expect("a daemon that never answers");
    drop(UnixListener::bind(&stale).expect("a socket nothing serves"));

    // Execute
    let outside = draw(&dir, Some(OWN_STATUS_LINE), None).expect("status line");
    let without = draw(&dir, Some(OWN_STATUS_LINE), Some(&stale)).expect("status line");
    let started = Instant::now();
    let hanging = draw(&dir, Some(OWN_STATUS_LINE), Some(&silent)).expect("status line");
    let waited = started.elapsed();

    // Assert
    drop(listener);
    for output in [&outside, &without, &hanging] {
        assert_passed_through(&dir, output).expect("the payload");
    }
    assert!(outside.stderr.is_empty() && without.stderr.is_empty(), "{outside:?} {without:?}");
    assert!(String::from_utf8_lossy(&hanging.stderr).contains("gave no answer"), "{hanging:?}");
    assert!(waited < Duration::from_secs(10), "waited {waited:?}");
    drop(fs::remove_dir_all(&dir));
}

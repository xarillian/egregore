//! Starts, watches, and signals what the tests of a running daemon need around it.

use std::io;
use std::process::{Child, Command, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

use egregore_test_support::http::{MockHttpServer, MockResponse};

/// Answers every request with a `/v1/models` listing that serves `qwen`, as a running Strata server does.
pub(crate) fn serving_strata() -> io::Result<MockHttpServer> {
    MockHttpServer::with_handler(|_| MockResponse::json(200, r#"{"data":[{"id":"qwen"}]}"#))
}

/// Polls `done` until it holds or `deadline` passes, and returns whether it holds.
pub(crate) fn wait_until(deadline: Duration, done: impl Fn() -> bool) -> bool {
    let until = Instant::now() + deadline;
    while !done() && Instant::now() < until {
        thread::sleep(Duration::from_millis(50));
    }
    done()
}

/// Returns how `child` exited, or kills it and returns `None` once `deadline` passes.
pub(crate) fn wait_for_exit(child: &mut Child, deadline: Duration) -> io::Result<Option<ExitStatus>> {
    let until = Instant::now() + deadline;
    while Instant::now() < until {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        thread::sleep(Duration::from_millis(50));
    }
    child.kill()?;
    child.wait()?;
    Ok(None)
}

/// Sends `daemon` the signal called `name`, such as `TERM`.
pub(crate) fn signal(daemon: &Child, name: &str) -> io::Result<()> {
    let sent = Command::new("kill").arg(format!("-{name}")).arg(daemon.id().to_string()).status()?;
    sent.success().then_some(()).ok_or_else(|| io::Error::other(format!("kill -{name} failed")))
}

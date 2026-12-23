//! The daemon stops the Strata servers that egregore started: at startup and as a `--once` run exits once a server has
//! gone unused for its idle minutes, and at once when SIGTERM stops a looping daemon. Only a second SIGINT cuts that
//! shutdown short.

mod isolated;
mod processes;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::thread;
use std::time::{Duration, SystemTime};

use egregore_test_support::write_executable;
use processes::{serving_strata, signal, wait_for_exit, wait_until};

const MODEL: &str = "local/qwen";

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(name: &str) -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!("egregore-{name}-{}", std::process::id()));
        drop(fs::remove_dir_all(&path));
        fs::create_dir_all(path.join("bin"))?;
        Ok(Self(path))
    }

    fn write_script(&self, name: &str, body: &str) -> io::Result<()> {
        write_executable(&self.0.join("bin").join(name), body)
    }

    fn marker(&self) -> PathBuf {
        self.0.join("state/egregore/strata/local%2Fqwen.started")
    }

    /// Records that egregore started the server for `MODEL` and an agent last used it `minutes` ago, as
    /// `StrataServer` does after `serve`.
    fn mark_started(&self, minutes: u64) -> io::Result<()> {
        fs::create_dir_all(self.0.join("state/egregore/strata"))?;
        fs::write(self.marker(), "")?;
        let last_used = SystemTime::now() - Duration::from_secs(minutes * 60);
        fs::File::options().write(true).open(self.marker())?.set_modified(last_used)
    }

    fn marked_started(&self) -> bool {
        self.marker().exists()
    }

    /// Writes a fake `hc` that lists no terminals and records each call, and a `stop` that records each call and
    /// then runs `then`.
    fn write_fakes(&self, then: &str) -> io::Result<()> {
        let root = self.0.display();
        self.write_script(
            "hc",
            &format!(
                "#!/bin/sh
echo \"$1\" >> '{root}/hc.calls'
if [ \"$1\" = ls ]; then echo '{{\"terminals\":[]}}'; fi
"
            ),
        )?;
        self.write_script(
            "stop.sh",
            &format!(
                "#!/bin/sh
echo stop >> '{root}/stop.calls'
{then}
"
            ),
        )
    }

    /// Returns whether the daemon has asked `hc` anything, which it does only after it handles signals.
    fn asked_hc(&self) -> bool {
        self.0.join("hc.calls").exists()
    }

    fn stop_calls(&self) -> usize {
        fs::read_to_string(self.0.join("stop.calls")).map_or(0, |text| text.lines().count())
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

fn start_daemon(dir: &Path, base_url: &str, mode: &str) -> io::Result<Child> {
    let stop = dir.join("bin/stop.sh");
    let config = format!(
        "[strata.\"{MODEL}\"]\nserve = [\"true\"]\nstop = [\"{}\"]\nbase_url = \"{base_url}\"\n",
        stop.display()
    );
    fs::write(dir.join("config.toml"), config)?;
    isolated::egregore(dir)
        .args(["daemon", "run", mode, "--config"])
        .arg(dir.join("config.toml"))
        .arg("--ledger")
        .arg(dir.join("ledger.db"))
        .env("PATH", format!("{}:/usr/bin:/bin", dir.join("bin").display()))
        .env("XDG_STATE_HOME", dir.join("state"))
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// Returns whether `daemon` is still running after `after`.
fn still_running(daemon: &mut Child, after: Duration) -> io::Result<bool> {
    thread::sleep(after);
    Ok(daemon.try_wait()?.is_none())
}

#[test]
fn the_daemon_stops_a_server_unused_for_its_idle_minutes_at_startup_and_the_one_it_holds_on_sigterm() {
    // Setup
    let dir = ScratchDir::new("strata-shutdown").expect("scratch");
    dir.write_fakes("").expect("fakes");
    let strata = serving_strata().expect("strata");
    dir.mark_started(31).expect("marker");

    // Execute
    let mut daemon = start_daemon(&dir.0, &strata.base_url(), "--foreground").expect("daemon");
    let stopped_at_startup = wait_until(Duration::from_secs(20), || dir.stop_calls() == 1 && !dir.marked_started());
    dir.mark_started(0).expect("marker");
    signal(&daemon, "TERM").expect("SIGTERM");
    let exit = wait_for_exit(&mut daemon, Duration::from_secs(20)).expect("wait");

    // Assert
    assert!(stopped_at_startup, "the daemon stops a server no agent used for 30 minutes");
    assert!(exit.is_some_and(|status| status.success()), "SIGTERM ends the daemon cleanly: {exit:?}");
    assert_eq!(dir.stop_calls(), 2, "the daemon stops the server it holds as it exits");
}

#[test]
fn a_once_run_leaves_a_server_used_within_its_idle_minutes() {
    // Setup
    let dir = ScratchDir::new("strata-once-recent").expect("scratch");
    dir.write_fakes("").expect("fakes");
    let strata = serving_strata().expect("strata");
    dir.mark_started(29).expect("marker");

    // Execute
    let mut daemon = start_daemon(&dir.0, &strata.base_url(), "--once").expect("daemon");
    let exit = wait_for_exit(&mut daemon, Duration::from_secs(20)).expect("wait");

    // Assert
    assert!(exit.is_some(), "the run exits");
    assert_eq!(dir.stop_calls(), 0, "a looping daemon beside the run may hold the server");
    assert!(dir.marked_started());
}

#[test]
fn a_once_run_stops_a_server_unused_for_its_idle_minutes() {
    // Setup
    let dir = ScratchDir::new("strata-once-idle").expect("scratch");
    dir.write_fakes("").expect("fakes");
    let strata = serving_strata().expect("strata");
    dir.mark_started(31).expect("marker");

    // Execute
    let mut daemon = start_daemon(&dir.0, &strata.base_url(), "--once").expect("daemon");
    let exit = wait_for_exit(&mut daemon, Duration::from_secs(20)).expect("wait");

    // Assert
    assert!(exit.is_some(), "the run exits");
    assert_eq!(dir.stop_calls(), 1);
    assert!(!dir.marked_started());
}

#[test]
fn only_a_second_sigint_ends_a_daemon_stuck_stopping_its_server() {
    // Setup
    let dir = ScratchDir::new("strata-stuck-stop").expect("scratch");
    let hold = dir.0.join("hold");
    fs::write(&hold, "").expect("hold");
    dir.write_fakes(&format!("while [ -e '{}' ]; do sleep 0.1; done", hold.display())).expect("fakes");
    let strata = serving_strata().expect("strata");
    dir.mark_started(0).expect("marker");
    let mut daemon = start_daemon(&dir.0, &strata.base_url(), "--foreground").expect("daemon");
    assert!(wait_until(Duration::from_secs(20), || dir.asked_hc()), "the daemon starts");

    // Execute
    signal(&daemon, "HUP").expect("SIGHUP");
    let stopping = wait_until(Duration::from_secs(20), || dir.stop_calls() == 1);
    signal(&daemon, "TERM").expect("SIGTERM");
    signal(&daemon, "HUP").expect("SIGHUP");
    let after_hup_and_term = still_running(&mut daemon, Duration::from_millis(500)).expect("try_wait");
    signal(&daemon, "INT").expect("SIGINT");
    let after_one_sigint = still_running(&mut daemon, Duration::from_millis(500)).expect("try_wait");
    signal(&daemon, "INT").expect("SIGINT");
    let exit = wait_for_exit(&mut daemon, Duration::from_secs(5)).expect("wait");
    drop(fs::remove_file(&hold));

    // Assert
    assert!(stopping, "the daemon runs stop as it shuts down");
    assert!(after_hup_and_term, "more SIGHUP and SIGTERM signals leave the shutdown running");
    assert!(after_one_sigint, "the first SIGINT only asks for a stop");
    assert!(exit.is_some_and(|status| !status.success()), "a second SIGINT ends the daemon: {exit:?}");
}

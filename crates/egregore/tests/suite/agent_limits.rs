//! The daemon and `egregore diagnose` against stand-ins for `systemctl` and `systemd-run`, with and without a systemd
//! user session.

use crate::isolated;
use crate::support::window::open_window;
use crate::support::{stderr, stdout, user_session_stand_ins, write_stand_in};
use egregore_contracts::window::WINDOW_ENV;
use egregore_swarm_runtime::agent_slice::{AGENTS_SLICE, runs_inside};

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use egregore_test_support::{temp_socket_dir, write_executable};

/// Fake `hc`: records each `run`, and reports every terminal it is asked about as working.
const FAKE_HC: &str = r#"#!/bin/sh
dir=$(dirname "$0")
case "$1" in
  ls) echo '{"terminals":[]}' ;;
  get) echo '{"address":"t1","status":{"state":"working"}}' ;;
  run) printf '%s ' "$@" >> "$dir/hc_runs"; echo >> "$dir/hc_runs" ;;
esac
"#;

/// An aeon on Claude's fable.
const CLAUDE_AEON: &str = "[aeon]\n\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\n[[role_slots]]\nrole = \"aeon\"\nharness = \"claude\"\nmodel = \"fable\"\ndaytime_slots = 1\nnighttime_slots = 1\n";

const NO_BUS: &str = "Failed to connect to bus: No such file or directory";

/// The systemd user session that the stand-ins play.
#[derive(Clone, Copy)]
enum UserSession {
    Present,
    Missing,
}

/// A home whose `PATH` starts with the fake `hc` and the systemd stand-ins. Dropping it removes the home.
struct Machine(PathBuf);

impl Machine {
    fn new(session: UserSession) -> io::Result<Self> {
        let home = temp_socket_dir("limits");
        fs::create_dir_all(home.join(".run"))?;
        write_executable(&home.join("bin/hc"), FAKE_HC)?;
        user_session_stand_ins(&home.join("bin"), "")?;
        if matches!(session, UserSession::Missing) {
            write_stand_in(&home.join("bin/systemd-run"), &format!("echo '{NO_BUS}' >&2\nexit 1"))?;
        }
        fs::write(home.join("config.toml"), CLAUDE_AEON)?;
        Ok(Self(home))
    }

    fn egregore(&self, args: &[&str]) -> io::Result<Output> {
        isolated::egregore(&self.0)
            .args(args)
            .arg("--config")
            .arg(self.0.join("config.toml"))
            .env("PATH", format!("{}:/usr/bin:/bin", self.0.join("bin").display()))
            .env_remove("HC_TERMINAL_ID")
            .env(WINDOW_ENV, open_window(&self.0)?)
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .output()
    }

    /// Runs one pass of the daemon, which launches the aeon, and returns the `hc run` that did.
    fn launch_aeon(&self) -> io::Result<String> {
        let ledger = self.0.join("ledger.db").display().to_string();
        let ran = self.egregore(&["daemon", "serve", "--once", "--ledger", &ledger])?;
        if !ran.status.success() {
            return Err(io::Error::other(stderr(&ran)));
        }
        fs::read_to_string(self.0.join("bin/hc_runs"))
    }

    /// Returns the `daemon.log` lines about limits.
    fn logged_about_limits(&self) -> io::Result<Vec<String>> {
        let log = fs::read_to_string(self.0.join(".local/state/egregore/daemon.log"))?;
        Ok(log.lines().filter(|line| line.contains("memory limits")).map(str::to_owned).collect())
    }

    fn bin(&self, program: &str) -> String {
        Path::new(&self.0).join("bin").join(program).display().to_string()
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

/// Returns what follows `before` in `run`, up to the next space, or nothing when `run` lacks it.
fn word_after<'a>(run: &'a str, before: &str) -> &'a str {
    run.split_once(before).and_then(|(_, rest)| rest.split_whitespace().next()).unwrap_or_default()
}

/// Returns the context file that the `hc run` of an agent on Claude names.
fn context_of(run: &str) -> io::Result<String> {
    fs::read_to_string(word_after(run, "--append-system-prompt-file "))
}

#[cfg(target_os = "linux")]
#[test]
fn the_daemon_starts_the_aeon_in_a_scope_of_the_agents_slice_when_the_user_session_can_limit_it() -> io::Result<()> {
    // Setup
    let machine = Machine::new(UserSession::Present)?;

    // Execute
    let run = machine.launch_aeon()?;
    let diagnosed = stdout(&machine.egregore(&["diagnose"])?);

    // Assert
    let scope =
        format!("-- {} --user --scope --quiet --collect --slice egregore-agents.slice", machine.bin("systemd-run"));
    assert!(run.contains(&scope), "{run}");
    let jobs: u32 = word_after(&run, "CARGO_BUILD_JOBS=").parse().map_err(io::Error::other)?;
    assert!(jobs >= 1, "{run}");
    let context = context_of(&run)?;
    assert!(
        context.contains("# From Egregore's limits\n\nThe agents that Egregore starts on this machine"),
        "{context}"
    );
    assert!(context.contains("CPU cores and") && context.contains("GiB of memory"), "{context}");
    assert!(machine.logged_about_limits()?.is_empty());
    assert!(diagnosed.contains("all agents together may use 75% of all cores and 50% of the memory"), "{diagnosed}");
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn without_a_user_session_agents_start_without_limits_and_the_daemon_and_diagnose_say_why() -> io::Result<()> {
    // Setup
    let machine = Machine::new(UserSession::Missing)?;

    // Execute
    let run = machine.launch_aeon()?;
    let diagnose = machine.egregore(&["diagnose"])?;

    // Assert
    assert!(!run.contains("systemd-run") && run.contains("claude"), "{run}");
    assert!(!run.contains("CARGO_BUILD_JOBS"), "{run}");
    let context = context_of(&run)?;
    assert!(!context.contains("Egregore's limits"), "{context}");
    let logged = machine.logged_about_limits()?;
    let reason = format!("agents run without CPU and memory limits, because `{}` failed", machine.bin("systemd-run"));
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert!(logged[0].contains(&reason) && logged[0].contains(NO_BUS), "{logged:?}");
    let diagnosed = stdout(&diagnose);
    let failed = diagnosed.lines().find(|line| line.contains("agent-limits")).unwrap_or_default();
    // Diagnose does not fail from inside the slice, where these tests run when an agent runs them.
    if runs_inside(AGENTS_SLICE) {
        assert!(failed.contains("SKIP"), "{diagnosed}");
    } else {
        assert!(failed.contains("FAIL") && failed.contains(&reason) && failed.contains(NO_BUS), "{diagnosed}");
        assert!(!diagnose.status.success());
    }
    Ok(())
}

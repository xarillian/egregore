//! Runs a bare `egregore` against a fake `hc` and checks what it starts and what the maintainer is shown.

use crate::isolated;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use egregore_test_support::write_executable;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// Fake `hc`: remembers each terminal `run` names and lists them as live and working, and records `run` and `attach`.
const FAKE_HC: &str = r#"#!/bin/sh
dir=$(dirname "$0")
cmd=$1
shift
case "$cmd" in
  ls)
    printf '{"terminals":['
    sep=
    for name in $(cat "$dir/names" 2>/dev/null); do
      printf '%s{"address":"t-%s","name":"%s","cwd":"/tmp","state":"live","status":"working"}' "$sep" "$name" "$name"
      sep=,
    done
    echo ']}' ;;
  get) printf '{"address":"%s","status":{"state":"working"},"labels":{}}\n' "$2" ;;
  run)
    printf '%s\n' "$@" end-of-run >> "$dir/hc_runs"
    while [ $# -gt 0 ]; do
      [ "$1" = --name ] && echo "$2" >> "$dir/names"
      shift
    done ;;
  attach) echo "$*" >> "$dir/hc_attach" ;;
esac
"#;

/// An aeon on Claude's fable.
const CLAUDE_AEON: &str = "[aeon]\n\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\n[[role_slots]]\nrole = \"aeon\"\nharness = \"claude\"\nmodel = \"fable\"\ndaytime_slots = 1\nnighttime_slots = 1\n";

struct Setup(PathBuf);

impl Setup {
    fn new() -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "egregore-cli-start-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("bin"))?;
        write_executable(&path.join("bin/hc"), FAKE_HC)?;
        fs::write(path.join("bin/hc_runs"), "")?;
        fs::write(path.join("bin/hc_attach"), "")?;
        fs::write(path.join("config.toml"), CLAUDE_AEON)?;
        Ok(Self(path))
    }

    /// Runs bare `egregore` outside Herdr.
    fn start(&self) -> io::Result<Output> {
        self.start_in(None)
    }

    /// Runs bare `egregore` in Herdr terminal `terminal`, or outside Herdr for `None`.
    fn start_in(&self, terminal: Option<&str>) -> io::Result<Output> {
        let mut command = isolated::egregore(&self.0);
        command
            .args(["--config"])
            .arg(self.0.join("config.toml"))
            .args(["--ledger"])
            .arg(self.0.join("egregore.db"))
            .env("PATH", format!("{}:/usr/bin:/bin", self.0.join("bin").display()))
            .env_remove("HC_TERMINAL_ID")
            .current_dir(&self.0)
            .stdin(Stdio::null());
        if let Some(terminal) = terminal {
            command.env("HC_TERMINAL_ID", terminal);
        }
        command.output()
    }

    fn run_cli(&self, args: &[&str]) -> io::Result<Output> {
        isolated::egregore(&self.0)
            .args(args)
            .env("PATH", format!("{}:/usr/bin:/bin", self.0.join("bin").display()))
            .env_remove("HC_TERMINAL_ID")
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .output()
    }

    /// Returns each recorded `hc run` as its arguments.
    fn hc_runs(&self) -> io::Result<Vec<Vec<String>>> {
        let recorded = fs::read_to_string(self.0.join("bin/hc_runs"))?;
        Ok(recorded
            .split("end-of-run")
            .map(|run| run.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect::<Vec<_>>())
            .filter(|run| !run.is_empty())
            .collect())
    }

    fn attached_to(&self) -> io::Result<String> {
        fs::read_to_string(self.0.join("bin/hc_attach"))
    }

    fn status(&self) -> io::Result<String> {
        let cfg = self.0.join("config.toml").display().to_string();
        let ledger = self.0.join("egregore.db").display().to_string();
        let output = self.run_cli(&["status", "--config", &cfg, "--ledger", &ledger])?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

fn has_pair(run: &[String], flag: &str, value: &str) -> bool {
    run.windows(2).any(|pair| pair[0] == flag && pair[1] == value)
}

#[test]
fn outside_herdr_egregore_starts_itself_in_a_herdr_terminal_and_attaches_to_it() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;

    // Execute
    let output = setup.start()?;

    // Assert
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let runs = setup.hc_runs()?;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(has_pair(&runs[0], "--name", "egregore"), "{runs:?}");
    assert!(runs[0].contains(&"--no-parent".to_owned()), "{runs:?}");
    assert!(has_pair(&runs[0], "--config", &setup.0.join("config.toml").display().to_string()), "{runs:?}");
    assert!(has_pair(&runs[0], "--ledger", &setup.0.join("egregore.db").display().to_string()), "{runs:?}");
    assert!(!runs[0].contains(&"daemon".to_owned()), "the terminal runs bare egregore: {runs:?}");
    assert_eq!(setup.attached_to()?.trim(), "egregore");
    Ok(())
}

#[test]
fn bare_egregore_refuses_when_aeon_is_unconfigured() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;
    fs::write(setup.0.join("config.toml"), "")?;

    // Execute
    let output = setup.start()?;

    // Assert
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("[aeon]") && stderr.contains("egregore daemon run"), "{stderr}");
    assert!(setup.hc_runs()?.is_empty());
    Ok(())
}

#[test]
fn daemon_run_resumes_the_running_daemon_and_daemon_pause_pauses_it() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;
    let ledger = setup.0.join("egregore.db").display().to_string();
    assert!(setup.start()?.status.success());

    // Execute
    let run_out = setup.run_cli(&["daemon", "run", "--ledger", &ledger])?;
    let polling = setup.status()?;
    let pause_out = setup.run_cli(&["daemon", "pause", "--ledger", &ledger])?;
    let paused = setup.status()?;

    // Assert
    assert!(run_out.status.success(), "{}", String::from_utf8_lossy(&run_out.stderr));
    assert_eq!(setup.hc_runs()?.len(), 1, "does not spawn another daemon");
    assert!(polling.contains("Daemon: polling"), "{polling}");
    assert!(pause_out.status.success(), "{}", String::from_utf8_lossy(&pause_out.stderr));
    assert!(paused.contains("Daemon: paused"), "{paused}");
    Ok(())
}

#[test]
fn starting_again_refuses_naming_the_running_daemon_and_starts_nothing() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;
    setup.start()?;

    // Execute
    let outside = setup.start()?;
    let inside = setup.start_in(Some("t-shell"))?;

    // Assert
    for output in [outside, inside] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        assert!(
            stderr.contains("egregore is already running. Its daemon's interface is terminal t-egregore"),
            "{stderr}"
        );
    }
    assert_eq!(setup.hc_runs()?.len(), 1, "the first start's terminal, and nothing more");
    Ok(())
}

#[test]
fn starting_refuses_in_the_maintainers_terminal_naming_every_project_without_pickup() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;
    let mut projects = String::from(CLAUDE_AEON);
    for (name, manifest) in [("billing", ""), ("ledger", ""), ("shop", "[pickup]\nunfiltered = true\n")] {
        let path = setup.0.join(name);
        fs::create_dir_all(path.join(".agents"))?;
        fs::write(path.join(".agents/egregore.toml"), format!("default_branch = \"main\"\n\n{manifest}"))?;
        projects.push_str(&format!("\n[projects.\"acme/{name}\"]\npath = \"{}\"\n", path.display()));
    }
    fs::write(setup.0.join("config.toml"), projects)?;

    // Execute
    let output = setup.start()?;

    // Assert
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("acme/billing: ") && stderr.contains("acme/ledger: "), "{stderr}");
    assert!(!stderr.contains("acme/shop"), "{stderr}");
    assert!(setup.hc_runs()?.is_empty(), "starts nothing");
    Ok(())
}

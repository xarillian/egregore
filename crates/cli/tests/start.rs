//! Runs a bare `egregore` against a fake `hc` and checks what it starts and what the maintainer is shown.

mod isolated;

use std::fs;
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// Fake `hc`: remembers each terminal `run` names, lists them as live and working (except those named in `gone`), shows
/// the text in `screen` as every terminal's screen, and records `run` and `attach`.
const FAKE_HC: &str = r#"#!/bin/sh
dir=$(dirname "$0")
cmd=$1
shift
case "$cmd" in
  ls)
    printf '{"terminals":['
    sep=
    for name in $(cat "$dir/names" 2>/dev/null); do
      grep -qx "$name" "$dir/gone" 2>/dev/null && continue
      printf '%s{"address":"t-%s","name":"%s","cwd":"/tmp","state":"live","status":"working"}' "$sep" "$name" "$name"
      sep=,
    done
    echo ']}' ;;
  get) echo '{"address":"t1","parent":null,"status":{"state":"working"},"labels":{}}' ;;
  run)
    printf '%s\n' "$@" end-of-run >> "$dir/hc_runs"
    while [ $# -gt 0 ]; do
      [ "$1" = --name ] && echo "$2" >> "$dir/names"
      shift
    done ;;
  read) printf '{"text":"%s"}' "$(cat "$dir/screen" 2>/dev/null)" ;;
  attach) echo "$*" >> "$dir/hc_attach" ;;
esac
"#;

/// A demiurge on Claude's fable, the model the start tests expect it to launch with.
const CLAUDE_DEMIURGE: &str = "[demiurge]\n\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\n[[role_slots]]\nrole = \"demiurge\"\nharness = \"claude\"\nmodel = \"fable\"\ndaytime_slots = 1\nnighttime_slots = 1\n";

struct Setup(PathBuf);

impl Setup {
    /// Returns a setup whose daemon, once `egregore` starts it, is ready with no warnings.
    fn new() -> io::Result<Self> {
        let setup = Self::without_daemon()?;
        setup.serve_as_daemon(&[])?;
        Ok(setup)
    }

    fn without_daemon() -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "egregore-cli-start-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("bin"))?;
        fs::write(path.join("bin/hc"), FAKE_HC)?;
        make_executable(&path.join("bin/hc"))?;
        fs::write(path.join("bin/hc_runs"), "")?;
        fs::write(path.join("bin/hc_attach"), "")?;
        fs::write(path.join("config.toml"), CLAUDE_DEMIURGE)?;
        Ok(Self(path))
    }

    fn start(&self) -> io::Result<Output> {
        isolated::egregore(&self.0)
            .args(["--config"])
            .arg(self.0.join("config.toml"))
            .args(["--ledger"])
            .arg(self.0.join("egregore.db"))
            .env("PATH", format!("{}:/usr/bin:/bin", self.0.join("bin").display()))
            .env_remove("HC_TERMINAL_ID")
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .output()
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

    /// Answers on the credential socket as a daemon that is ready would, reporting `warnings` from its startup.
    fn serve_as_daemon(&self, warnings: &[&str]) -> io::Result<()> {
        let dir = self.0.join(".run/egregore");
        fs::create_dir_all(&dir)?;
        let listener = UnixListener::bind(dir.join("broker.sock"))?;
        let warnings = format!("ok {}", serde_json::to_string(warnings)?);
        thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut word = String::new();
                drop(BufReader::new(&stream).read_line(&mut word));
                let reply = if word.trim() == "warnings" { warnings.as_str() } else { "ok ready" };
                drop(writeln!(stream, "{reply}"));
            }
        });
        Ok(())
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

fn make_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

fn has_pair(run: &[String], flag: &str, value: &str) -> bool {
    run.windows(2).any(|pair| pair[0] == flag && pair[1] == value)
}

#[test]
fn starting_puts_the_daemon_under_the_demiurge_and_shows_the_demiurge() -> io::Result<()> {
    let setup = Setup::new()?;

    let output = setup.start()?;

    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let runs = setup.hc_runs()?;
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert!(has_pair(&runs[0], "--name", "egregore-demiurge"), "{runs:?}");
    let raw_runs = fs::read_to_string(setup.0.join("bin/hc_runs"))?;
    assert!(raw_runs.contains("Egregore is a software factory"), "{raw_runs}");
    assert!(raw_runs.contains("Usage: egregore"), "{raw_runs}");
    assert!(has_pair(&runs[1], "--name", "egregore"), "{runs:?}");
    assert!(has_pair(&runs[1], "--parent", "egregore-demiurge"), "{runs:?}");
    assert!(runs[1].windows(3).any(|w| w == ["daemon", "run", "--paused"]), "{runs:?}");
    assert!(has_pair(&runs[1], "--config", &setup.0.join("config.toml").display().to_string()), "{runs:?}");
    assert_eq!(setup.attached_to()?.trim(), "egregore-demiurge");

    let cfg = setup.0.join("config.toml").display().to_string();
    let ledger = setup.0.join("egregore.db").display().to_string();
    let status_out = setup.run_cli(&["status", "--config", &cfg, "--ledger", &ledger])?;
    assert!(status_out.status.success(), "{}", String::from_utf8_lossy(&status_out.stderr));
    let status_text = String::from_utf8_lossy(&status_out.stdout);
    assert!(status_text.contains("Daemon: paused"), "{status_text}");
    Ok(())
}

#[test]
fn starting_shows_what_the_daemon_could_not_set_up() -> io::Result<()> {
    // Setup
    let setup = Setup::without_daemon()?;
    setup
        .serve_as_daemon(&["[notify.discord] is set, but no decision reaches Discord: DISCORD_BOT_TOKEN is not set"])?;

    // Execute
    let output = setup.start()?;

    // Assert
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("warning: [notify.discord] is set, but no decision reaches Discord"), "{stderr}");
    assert_eq!(setup.attached_to()?.trim(), "egregore-demiurge", "a warning does not stop the workspace");
    Ok(())
}

#[test]
fn a_daemon_that_stops_before_it_is_ready_fails_the_start_with_its_last_words() -> io::Result<()> {
    // Setup
    let setup = Setup::without_daemon()?;
    fs::write(setup.0.join("bin/gone"), "egregore\n")?;
    fs::write(setup.0.join("bin/screen"), "Error: LINEAR_API_KEY is not set")?;

    // Execute
    let output = setup.start()?;

    // Assert
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("egregore stopped before it was ready: Error: LINEAR_API_KEY is not set"), "{stderr}");
    assert!(setup.attached_to()?.is_empty(), "nothing is shown for a workspace that did not start");
    Ok(())
}

#[test]
fn bare_egregore_refuses_when_demiurge_is_unconfigured() -> io::Result<()> {
    let setup = Setup::new()?;
    fs::write(setup.0.join("config.toml"), "")?;

    let output = setup.start()?;

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("[demiurge]") && stderr.contains("egregore daemon run"), "{stderr}");
    assert!(setup.hc_runs()?.is_empty());
    Ok(())
}

#[test]
fn daemon_run_resumes_standby_daemon_and_daemon_pause_pauses_it() -> io::Result<()> {
    let setup = Setup::new()?;
    let cfg = setup.0.join("config.toml").display().to_string();
    let ledger = setup.0.join("egregore.db").display().to_string();
    assert!(setup.start()?.status.success());

    let run_out = setup.run_cli(&["daemon", "run", "--ledger", &ledger])?;
    assert!(run_out.status.success(), "{}", String::from_utf8_lossy(&run_out.stderr));
    assert_eq!(setup.hc_runs()?.len(), 2, "does not spawn another daemon");
    let status_polling = setup.run_cli(&["status", "--config", &cfg, "--ledger", &ledger])?;
    assert!(
        String::from_utf8_lossy(&status_polling.stdout).contains("Daemon: polling"),
        "{}",
        String::from_utf8_lossy(&status_polling.stdout)
    );

    let pause_out = setup.run_cli(&["daemon", "pause", "--ledger", &ledger])?;
    assert!(pause_out.status.success(), "{}", String::from_utf8_lossy(&pause_out.stderr));
    let status_paused = setup.run_cli(&["status", "--config", &cfg, "--ledger", &ledger])?;
    assert!(
        String::from_utf8_lossy(&status_paused.stdout).contains("Daemon: paused"),
        "{}",
        String::from_utf8_lossy(&status_paused.stdout)
    );
    Ok(())
}

#[test]
fn starting_again_refuses_naming_the_running_daemon_and_starts_nothing() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;
    setup.start()?;

    // Execute
    let output = setup.start()?;

    // Assert
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("egregore is already running"), "{stderr}");
    assert_eq!(setup.hc_runs()?.len(), 2, "the first start's demiurge and daemon, and nothing more");
    Ok(())
}

#[test]
fn starting_refuses_in_the_maintainers_terminal_naming_every_project_without_pickup() -> io::Result<()> {
    let setup = Setup::new()?;
    let mut projects = String::from(CLAUDE_DEMIURGE);
    for (name, manifest) in [("billing", ""), ("ledger", ""), ("shop", "[pickup]\nunfiltered = true\n")] {
        let path = setup.0.join(name);
        fs::create_dir_all(path.join(".agents"))?;
        fs::write(path.join(".agents/egregore.toml"), format!("default_branch = \"main\"\n\n{manifest}"))?;
        projects.push_str(&format!("\n[projects.\"acme/{name}\"]\npath = \"{}\"\n", path.display()));
    }
    fs::write(setup.0.join("config.toml"), projects)?;

    let output = setup.start()?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("acme/billing: ") && stderr.contains("acme/ledger: "), "{stderr}");
    assert!(!stderr.contains("acme/shop"), "{stderr}");
    assert!(setup.hc_runs()?.is_empty(), "starts neither the demiurge nor the daemon");
    Ok(())
}

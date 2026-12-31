//! Runs `egregore run --once` via the compiled CLI binary and verifies non-zero exit and `Pass failed` logging.

use crate::isolated;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};

use egregore_test_support::write_executable;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new() -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "egregore-cli-run-once-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

#[test]
fn run_once_exits_non_zero_and_logs_the_failed_call_when_hc_fails() {
    let dir = ScratchDir::new().expect("scratch");
    let bin_dir = dir.0.join("bin");
    let state_dir = dir.0.join("state");
    fs::create_dir_all(&bin_dir).expect("bin dir");
    fs::create_dir_all(&state_dir).expect("state dir");

    write_executable(&bin_dir.join("hc"), "#!/bin/sh\necho 'hc daemon not running' >&2\nexit 1\n").expect("write hc");

    let config_path = dir.0.join("config.toml");
    fs::write(&config_path, "").expect("write config");
    let ledger_path = dir.0.join("ledger.db");
    let path_env = format!("{}:/usr/bin:/bin", bin_dir.display());

    let output = isolated::egregore(&dir.0)
        .args(["daemon", "run", "--once", "--config"])
        .arg(&config_path)
        .arg("--ledger")
        .arg(&ledger_path)
        .env("PATH", path_env)
        .env("XDG_STATE_HOME", &state_dir)
        .current_dir(&dir.0)
        .stdin(Stdio::null())
        .output()
        .expect("run egregore");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Error:"), "{stderr}");
    let log = fs::read_to_string(state_dir.join("egregore/daemon.log")).expect("daemon.log");
    assert!(log.contains("list terminals   fault: Configuration error: `hc ls --json` failed"), "{log}");
}

const MAINTAINER: &str = "maintainer = \"austin\"\n";

/// Runs `egregore run --once` over one GitLab project `acme/billing` whose manifest holds `maintainer` in
/// `[tracker]` and `pickup` after its tables, returning stderr and whether the daemon logged a pass.
fn run_billing(maintainer: &str, pickup: &str) -> io::Result<(bool, String, bool)> {
    let dir = ScratchDir::new()?;
    let project = dir.0.join("billing");
    fs::create_dir_all(project.join(".agents"))?;
    let manifest = format!(
        "default_branch = \"main\"\n\n[forge]\nkind = \"gitlab\"\nhost = \"http://127.0.0.1:9\"\n\n\
         [tracker]\nkind = \"gitlab\"\n{maintainer}\n{pickup}"
    );
    fs::write(project.join(".agents/egregore.toml"), manifest)?;
    let config_path = dir.0.join("config.toml");
    fs::write(&config_path, format!("[projects.\"acme/billing\"]\npath = \"{}\"\n", project.display()))?;
    let bin_dir = dir.0.join("bin");
    fs::create_dir_all(&bin_dir)?;
    write_executable(&bin_dir.join("hc"), "#!/bin/sh\necho 'hc daemon not running' >&2\nexit 1\n")?;
    let state_dir = dir.0.join("state");

    let output = isolated::egregore(&dir.0)
        .args(["daemon", "run", "--once", "--config"])
        .arg(&config_path)
        .arg("--ledger")
        .arg(dir.0.join("ledger.db"))
        .env("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()))
        .env("GITLAB_TOKEN", "dummy")
        .env("XDG_STATE_HOME", &state_dir)
        .current_dir(&dir.0)
        .stdin(Stdio::null())
        .output()?;

    let passed = state_dir.join("egregore/daemon.log").exists();
    Ok((output.status.success(), String::from_utf8_lossy(&output.stderr).into_owned(), passed))
}

#[test]
fn run_once_refuses_a_project_without_a_pickup_section_before_any_pass() {
    let (succeeded, stderr, passed) = run_billing(MAINTAINER, "").expect("run egregore");

    assert!(!succeeded);
    assert!(stderr.contains("egregore daemon run starts no project while any manifest lacks [pickup]"), "{stderr}");
    assert!(stderr.contains("acme/billing: "), "{stderr}");
    assert!(!passed, "the daemon logs no pass");
}

#[test]
fn run_once_gets_past_the_gate_when_the_project_takes_every_issue() {
    let (_succeeded, stderr, passed) = run_billing(MAINTAINER, "[pickup]\nunfiltered = true\n").expect("run egregore");

    assert!(!stderr.contains("[pickup]"), "{stderr}");
    assert!(passed, "the daemon starts a pass");
}

#[test]
fn run_once_refuses_a_gitlab_project_without_a_maintainer_before_any_pass() {
    let (succeeded, stderr, passed) = run_billing("", "[pickup]\nunfiltered = true\n").expect("run egregore");

    assert!(!succeeded);
    assert!(stderr.contains("acme/billing: tracker.maintainer is required"), "{stderr}");
    assert!(!passed, "the daemon logs no pass");
}

#[test]
fn run_once_refuses_a_linear_project_without_a_maintainer_before_any_pass() {
    let dir = ScratchDir::new().expect("scratch");
    let project = dir.0.join("billing");
    fs::create_dir_all(project.join(".agents")).expect("project dir");
    fs::write(
        project.join(".agents/egregore.toml"),
        "default_branch = \"main\"\n\n[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n\n[pickup]\nassignee = [\"@daemon\"]\n",
    )
    .expect("write manifest");
    let config_path = dir.0.join("config.toml");
    fs::write(&config_path, format!("[projects.\"acme/billing\"]\npath = \"{}\"\n", project.display()))
        .expect("write config");
    let state_dir = dir.0.join("state");

    let output = isolated::egregore(&dir.0)
        .args(["daemon", "run", "--once", "--config"])
        .arg(&config_path)
        .arg("--ledger")
        .arg(dir.0.join("ledger.db"))
        .env("GH_TOKEN", "gh_fake")
        .env("LINEAR_API_KEY", "lin_fake")
        .env_remove("LINEAR_CLIENT_ID")
        .env_remove("LINEAR_CLIENT_SECRET")
        .env("XDG_STATE_HOME", &state_dir)
        .current_dir(&dir.0)
        .stdin(Stdio::null())
        .output()
        .expect("run egregore");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("acme/billing: tracker.maintainer is required"), "{stderr}");
    assert!(!state_dir.join("egregore/daemon.log").exists(), "the daemon logs no pass");
}

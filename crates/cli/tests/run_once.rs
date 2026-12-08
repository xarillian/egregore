//! Runs `egregore run --once` via the compiled CLI binary and verifies non-zero exit and `Pass failed` logging.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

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

#[cfg(unix)]
fn make_executable(path: &std::path::Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

#[test]
fn run_once_exits_non_zero_and_logs_pass_failed_stopping_when_hc_fails() {
    let dir = ScratchDir::new().expect("scratch");
    let bin_dir = dir.0.join("bin");
    let state_dir = dir.0.join("state");
    fs::create_dir_all(&bin_dir).expect("bin dir");
    fs::create_dir_all(&state_dir).expect("state dir");

    let fake_hc = bin_dir.join("hc");
    fs::write(&fake_hc, "#!/bin/sh\necho 'hc daemon not running' >&2\nexit 1\n").expect("write hc");
    make_executable(&fake_hc).expect("chmod hc");

    let config_path = dir.0.join("config.toml");
    fs::write(&config_path, "").expect("write config");
    let ledger_path = dir.0.join("ledger.db");
    let path_env = format!("{}:/usr/bin:/bin", bin_dir.display());

    let output = Command::new(env!("CARGO_BIN_EXE_egregore"))
        .args(["run", "--once", "--config"])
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
    assert!(log.contains("list terminals failed:"), "{log}");
    assert!(log.contains("Pass failed in ") && log.contains("Stopping."), "{log}");
}

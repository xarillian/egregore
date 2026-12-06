//! Runs `egregore snag report` as a subprocess to check what it tells the reporter.

use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Output};

/// Creates an empty scratch directory unique to `name` under the system temp directory.
fn scratch_dir(name: &str) -> io::Result<PathBuf> {
    let dir = env::temp_dir().join(format!("egregore-cli-{name}-{}", std::process::id()));
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Runs `egregore snag report` with no GitHub token variables set, recording into `ledger`.
fn report_without_token(ledger: &str, extra: &[&str]) -> io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_egregore"))
        .args(["snag", "report", "--kind", "repair", "--repo", "acme/widgets", "--ledger", ledger])
        .args(extra)
        .arg("node is missing from PATH in daemon-launched shells")
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .output()
}

#[test]
fn report_without_token_says_no_issue_was_filed() {
    let dir = scratch_dir("snag-no-token").expect("scratch dir");
    let ledger = dir.join("egregore.db");

    let output = report_without_token(&ledger.to_string_lossy(), &[]).expect("run egregore");

    assert!(output.status.success(), "the snag is still recorded: {output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Recorded snag"), "{stdout}");
    assert!(stdout.contains("No issue filed on xarillian/egregore"), "{stdout}");
    assert!(stdout.contains("no GitHub token found"), "{stdout}");
    fs::remove_dir_all(&dir).expect("clean up");
}

#[test]
fn report_with_no_issue_flag_stays_quiet_about_the_token() {
    let dir = scratch_dir("snag-no-issue").expect("scratch dir");
    let ledger = dir.join("egregore.db");

    let output = report_without_token(&ledger.to_string_lossy(), &["--no-issue"]).expect("run egregore");

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Recorded snag"), "{stdout}");
    assert!(!stdout.contains("No issue filed"), "--no-issue asked for no issue: {stdout}");
    fs::remove_dir_all(&dir).expect("clean up");
}

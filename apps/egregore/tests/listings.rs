//! Runs `egregore hook list`, `egregore prompt`, and `egregore verify` as an operator does.

use std::io;
use std::path::Path;
use std::process::{Command, Output};

const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn egregore(dir: &Path, args: &[&str]) -> io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_egregore")).args(args).current_dir(dir).output()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn hook_list_names_every_hook_whoever_answers_it() {
    // Setup
    let hooks = [
        "start",
        "guard",
        "preflight",
        "commit-msg",
        "stop",
        "secrets",
        "filter",
        "memory context",
        "memory ingest",
        "pi compaction",
        "pi heading",
        "pre-commit",
    ];

    // Execute
    let output = egregore(Path::new(REPO), &["hook", "list"]).expect("egregore runs");

    // Assert
    let text = stdout(&output);
    let listed: Vec<&str> = text.lines().filter(|line| !line.is_empty() && !line.starts_with(' ')).collect();
    assert!(output.status.success());
    assert_eq!(listed, hooks);
}

#[test]
fn prompt_show_prints_the_template() {
    // Execute
    let output = egregore(Path::new(REPO), &["prompt", "show", "ci_repair_failed_run"]).expect("egregore runs");

    // Assert
    assert_eq!(stdout(&output), "Failed run: {{run_url}}.\n");
}

#[test]
fn verify_outside_a_project_fails_and_names_the_manifest() {
    // Setup
    let elsewhere = std::env::temp_dir();

    // Execute
    let output = egregore(&elsewhere, &["verify"]).expect("egregore runs");

    // Assert
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("egregore.toml"));
}

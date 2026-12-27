//! Runs `egregore hook list`, `egregore prompt`, and `egregore verify` as an operator does.

use crate::isolated;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;
use std::process::{Output, Stdio};

const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn egregore(dir: &Path, args: &[&str]) -> io::Result<Output> {
    isolated::egregore(Path::new(env!("CARGO_TARGET_TMPDIR"))).args(args).current_dir(dir).output()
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
        "herdr",
        "mending",
        "oneironautics context",
        "oneironautics ingest",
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
fn the_herdr_hook_prints_instructions_only_in_a_herdr_terminal() {
    // Setup
    let home = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let hook = || {
        let mut command = isolated::egregore(home);
        command.args(["hook", "claude", "herdr"]).env_remove("HC_TERMINAL_ID");
        command
    };

    // Execute
    let outside = hook().output().expect("egregore runs");
    let inside = hook().env("HC_TERMINAL_ID", "t1").output().expect("egregore runs");

    // Assert
    assert!(outside.status.success() && inside.status.success());
    assert_eq!(stdout(&outside), "");
    assert!(stdout(&inside).contains("hc run --bg"), "{}", stdout(&inside));
}

#[test]
fn the_mending_hook_prints_the_reminder_the_pi_package_adds_to_a_failed_call() {
    // Setup
    let mut hook = isolated::egregore(Path::new(env!("CARGO_TARGET_TMPDIR")));
    hook.args(["hook", "pi", "mending"]).stdin(Stdio::null());

    // Execute
    let output = hook.output().expect("egregore runs");

    // Assert
    assert!(output.status.success());
    assert!(stdout(&output).starts_with("SYSTEM INTERRUPT: A tool call just failed."), "{}", stdout(&output));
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

/// Every event a pi extension handles, and the listed hook that covers it.
const PI_HANDLERS: &[(&str, &str, &str)] = &[
    ("crates/egregore/pi/index.ts", "tool_result", "mending"),
    ("crates/harness/adapters/src/pi_heading.ts", "session_start", "pi heading"),
    ("crates/harness/adapters/src/pi_heading.ts", "session_info_changed", "pi heading"),
    ("crates/harness/env/src/environment/pi_egregore_hooks.ts", "session_start", "start"),
    ("crates/harness/env/src/environment/pi_egregore_hooks.ts", "tool_call", "secrets"),
    ("crates/harness/env/src/environment/pi_egregore_hooks.ts", "tool_result", "filter"),
    ("crates/harness/env/src/environment/pi_egregore_hooks.ts", "input", "stop"),
    ("crates/harness/env/src/environment/pi_egregore_hooks.ts", "turn_end", "pi compaction"),
    ("crates/harness/env/src/environment/pi_egregore_hooks.ts", "session_compact_failed", "pi compaction"),
    ("crates/harness/env/src/environment/pi_egregore_hooks.ts", "agent_before_settle", "stop"),
];

fn listed_hooks() -> io::Result<BTreeSet<String>> {
    let text = stdout(&egregore(Path::new(REPO), &["hook", "list"])?);
    Ok(text.lines().filter(|line| !line.is_empty() && !line.starts_with(' ')).map(str::to_owned).collect())
}

/// Returns the path, relative to the repository, and text of each TypeScript file under `dir`.
fn typescript_files(dir: &Path) -> io::Result<Vec<(String, String)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            found.extend(typescript_files(&path)?);
        } else if path.extension().is_some_and(|extension| extension == "ts") {
            let relative = path.strip_prefix(REPO).map_err(io::Error::other)?.display().to_string();
            found.push((relative, fs::read_to_string(&path)?));
        }
    }
    Ok(found)
}

#[test]
fn every_event_a_pi_extension_handles_belongs_to_a_listed_hook() {
    // Setup
    let extensions = typescript_files(&Path::new(REPO).join("crates")).expect("pi extensions");
    let listed = listed_hooks().expect("hook list");

    // Execute
    let handled: BTreeSet<(&str, &str)> = extensions
        .iter()
        .flat_map(|(file, text)| {
            text.split("pi.on(\"").skip(1).filter_map(|rest| Some((file.as_str(), rest.split_once('"')?.0)))
        })
        .collect();

    // Assert
    assert_eq!(handled, PI_HANDLERS.iter().map(|(file, event, _)| (*file, *event)).collect());
    assert!(PI_HANDLERS.iter().all(|(_, _, hook)| listed.contains(*hook)), "{listed:?}");
}

#[test]
fn every_memory_command_that_answers_a_hook_is_listed() {
    // Setup
    let cli = fs::read_to_string(Path::new(REPO).join("oneironautics/src/cli.rs")).expect("memory CLI");
    let listed: BTreeSet<String> =
        listed_hooks().expect("hook list").into_iter().filter(|hook| hook.starts_with("oneironautics ")).collect();

    // Execute
    let answering: BTreeSet<String> = cli
        .split("/// Hook handler:")
        .skip(1)
        .filter_map(|rest| rest.lines().nth(1)?.trim().split([' ', '{', ',']).next())
        .map(|variant| format!("oneironautics {}", variant.to_lowercase()))
        .collect();

    // Assert
    assert_eq!(answering, listed);
}

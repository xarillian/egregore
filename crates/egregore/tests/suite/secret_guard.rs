//! Runs `egregore hook <harness> secrets` with a stand-in `betterleaks` on `PATH`, the way a harness runs it before a
//! tool call, and `egregore diagnose` without one.

use crate::isolated;
use crate::support::{self, stderr, stdout};

use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Output};

use egregore_contracts::BETTERLEAKS_MISSING;

pub(crate) const MARKER: &str = "ghs_FAKEFAKEFAKEFAKE";

/// Finds a GitHub App token in any text holding `MARKER`, as betterleaks does for a real one.
const FAKE_BETTERLEAKS: &str = "if [ \"$1\" = version ]; then echo 1.10.1; exit 0; fi
if grep -q ghs_FAKE; then
  echo '[{\"StartLine\":1,\"EndLine\":1,\"Match\":\"m\",\"Secret\":\"s\",\"RuleID\":\"github-app-token\"}]'
else
  echo '[]'
fi
";

/// A home and a `PATH` unique to one test, removed on drop.
pub(crate) struct Scratch {
    pub(crate) path: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> io::Result<Self> {
        let path = env::temp_dir().join(format!("egregore-cli-secrets-{name}-{}", std::process::id()));
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        // A `gh` that fails, so a guard that lets a command through still reaches no real forge.
        support::gh_on_path(&path.join("bin"), "exit 99")?;
        Ok(Self { path })
    }

    pub(crate) fn with_betterleaks(name: &str) -> io::Result<Self> {
        let scratch = Self::new(name)?;
        support::write_stand_in(&scratch.path.join("bin/betterleaks"), FAKE_BETTERLEAKS)?;
        Ok(scratch)
    }

    fn egregore(&self, args: &[&str]) -> io::Result<Output> {
        self.command(args).output()
    }

    /// Returns egregore with only this scratch's `bin` and the system directories on `PATH`.
    pub(crate) fn command(&self, args: &[&str]) -> Command {
        let mut command = isolated::egregore(&self.path);
        command
            .current_dir(&self.path)
            .args(args)
            .env("PATH", format!("{}:/usr/bin:/bin", self.path.join("bin").display()));
        command
    }

    fn hook(&self, harness: &str, payload: &str) -> io::Result<Output> {
        self.egregore(&["hook", harness, "secrets", payload])
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.path));
    }
}

fn claude_bash(command: &str) -> String {
    serde_json::json!({"tool_name": "Bash", "tool_input": {"command": command}, "cwd": "/tmp"}).to_string()
}

#[test]
fn claude_is_refused_the_2026_12_09_command_with_exit_2_and_the_reason_on_stderr() {
    let scratch = Scratch::with_betterleaks("incident").expect("scratch");

    let out = scratch
        .hook("claude", &claude_bash("gh issue comment 242 --body \"use the `fake-credential` output here\""))
        .expect("hook");

    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("Put the text in a file and pass the file"), "{}", stderr(&out));
}

#[test]
fn claude_runs_a_clean_command() {
    let scratch = Scratch::with_betterleaks("clean").expect("scratch");

    let out = scratch.hook("claude", &claude_bash("ls -la")).expect("hook");

    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
}

#[test]
fn antigravity_is_denied_a_secret_by_rule_and_never_shown_it() {
    let scratch = Scratch::with_betterleaks("agy").expect("scratch");
    let payload = serde_json::json!({
        "toolCall": {"name": "run_command", "args": {"CommandLine": format!("echo {MARKER}")}},
        "cwd": "/tmp",
    });

    let out = scratch.hook("antigravity", &payload.to_string()).expect("hook");

    assert_eq!(out.status.code(), Some(0));
    let reply: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json reply");
    assert_eq!(reply["decision"], "deny");
    let reason = reply["reason"].as_str().expect("reason");
    assert!(reason.contains("github-app-token"), "{reason}");
    assert!(!reason.contains(MARKER), "{reason}");
}

#[test]
fn antigravity_gets_no_decision_for_a_clean_call_so_its_own_checks_still_apply() {
    let scratch = Scratch::with_betterleaks("agy-clean").expect("scratch");
    let payload =
        serde_json::json!({"toolCall": {"name": "run_command", "args": {"CommandLine": "ls"}}, "cwd": "/tmp"});

    let out = scratch.hook("antigravity", &payload.to_string()).expect("hook");

    assert_eq!(stdout(&out).trim(), "{}");
}

#[test]
fn a_payload_that_is_not_json_is_refused_rather_than_failing_open() {
    let scratch = Scratch::with_betterleaks("bad-json").expect("scratch");

    let claude = scratch.hook("claude", "{not json").expect("claude");
    let agy = scratch.hook("antigravity", "{not json").expect("agy");

    assert_eq!(claude.status.code(), Some(2));
    let reply: serde_json::Value = serde_json::from_slice(&agy.stdout).expect("json reply");
    assert_eq!(reply["decision"], "deny");
}

#[test]
fn without_betterleaks_a_forge_command_is_refused_and_diagnose_fails_with_the_same_message() {
    let scratch = Scratch::new("missing").expect("scratch");

    let hook = scratch.hook("claude", &claude_bash("gh issue comment 1 --body-file body.md")).expect("hook");
    let other = scratch.hook("claude", &claude_bash("ls")).expect("hook");
    let diagnose = scratch.egregore(&["diagnose", "--repo-path", "."]).expect("diagnose");

    assert_eq!(hook.status.code(), Some(2));
    assert!(stderr(&hook).contains(BETTERLEAKS_MISSING), "{}", stderr(&hook));
    assert_eq!(other.status.code(), Some(0));
    let report = stdout(&diagnose);
    let line = report.lines().find(|line| line.contains("secret-scanner")).expect("secret-scanner line");
    assert!(line.contains("FAIL") && line.contains(BETTERLEAKS_MISSING), "{report}");
    assert!(!diagnose.status.success());
}

#[test]
fn a_forge_host_that_only_the_defaults_name_is_guarded() {
    // Setup
    let scratch = Scratch::with_betterleaks("default-host").expect("scratch");
    let project = scratch.path.join("project");
    fs::create_dir_all(project.join(".agents")).expect("project");
    fs::write(project.join(".agents/egregore.toml"), "").expect("manifest");
    let config = scratch.path.join(".config/egregore");
    fs::create_dir_all(&config).expect("config directory");
    let defaults = "[defaults.forge]\nkind = \"gitlab\"\nhost = \"https://git.example.test\"\n";
    fs::write(config.join("config.toml"), defaults).expect("machine config");
    let command = "curl -X POST https://git.example.test/api/v4/notes -d \"$BODY\"";
    let payload = serde_json::json!({"tool_name": "Bash", "tool_input": {"command": command}, "cwd": project});

    // Execute
    let guarded = scratch.hook("claude", &payload.to_string()).expect("hook");
    fs::remove_file(config.join("config.toml")).expect("remove the defaults");
    let unguarded = scratch.hook("claude", &payload.to_string()).expect("hook without defaults");

    // Assert
    assert_eq!(guarded.status.code(), Some(2), "{}", stderr(&guarded));
    assert_eq!(unguarded.status.code(), Some(0), "{}", stderr(&unguarded));
}

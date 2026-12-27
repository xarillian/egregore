//! What `HerdrAdapter` reports when an agent does not start, and when `hc` cannot describe a terminal it lists.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use egregore_contracts::declared_env::DeclaredEnvironment;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::fingerprint::Fingerprint;
use egregore_contracts::{
    AeonLaunchSpec, AgentLaunchSpec, EnvironmentBundle, HarnessCommandBuilder, HarnessLauncher as _, HookProfile,
    LaunchOutcome, RepoId, SubagentAccess, UsageLimit, WorkRef,
};
use egregore_test_support::{temp_socket_dir, write_executable};

use super::HerdrAdapter;

/// Builds `claude` for every agent, and takes "usage limit" for a refusal.
#[derive(Debug)]
struct Claude;

impl HarnessCommandBuilder for Claude {
    fn preflight(&self) -> Result<()> {
        Ok(())
    }
    fn build_agent_command(&self, _: &AgentLaunchSpec) -> Result<Vec<String>> {
        Ok(vec!["claude".to_owned()])
    }
    fn build_aeon_command(&self, _: &AeonLaunchSpec) -> Result<Vec<String>> {
        Err(Error::Config("no test starts an aeon".to_owned()))
    }
    fn looks_rate_limited(&self, text: &str) -> bool {
        text.contains("usage limit")
    }
    fn usage_limit_on_screen(&self, _: &str, _: u64) -> Option<UsageLimit> {
        None
    }
}

fn agent() -> AgentLaunchSpec {
    AgentLaunchSpec {
        name: "ldthmrgp".to_owned(),
        title: "#421: Board".to_owned(),
        heading: "(#421) Board".to_owned(),
        repo: RepoId::parse("acme/app").expect("repo"),
        harness: "claude".to_owned(),
        model: String::new(),
        effort: String::new(),
        work: WorkRef { kind: "issue".to_owned(), key: "#421".to_owned(), labels: Vec::new() },
        worktree: PathBuf::from("/wt/issue-421"),
        branch: "egregore/issue-421".to_owned(),
        prompt: "Implement #421".to_owned(),
        cargo_target_dir: None,
        environment: EnvironmentBundle {
            scope_label: String::new(),
            profile_label: String::new(),
            repo_root: None,
            declared: DeclaredEnvironment::default(),
            baseline_skills: Vec::new(),
            include_code_intelligence: false,
            hook_profile: HookProfile::TaskBranch,
            subagent_access: SubagentAccess::Unavailable,
            claude_disallowed_tools: Vec::new(),
            pi_excluded_tools: Vec::new(),
        },
        fingerprint: Fingerprint::parse("servitor-abc123").expect("fingerprint"),
    }
}

/// Returns an adapter over a fake `hc` that lists terminal `t9`, runs `get` when asked for its details, and logs
/// each terminal it removes to `removed`.
fn adapter(dir: &Path, get: &str) -> HerdrAdapter {
    let script = format!(
        r#"#!/bin/sh
case "$1" in
  ls) echo '{{"terminals":[{{"address":"t9","name":"ldthmrgp","cwd":"/wt","state":"live","status":"working"}}]}}' ;;
  get) {get} ;;
  rm) echo "$2" >> '{}/removed' ;;
esac
"#,
        dir.display()
    );
    let hc = dir.join("hc");
    write_executable(&hc, &script).expect("fake hc");
    HerdrAdapter::with_bin(hc.display().to_string(), Duration::from_millis(200), Duration::from_millis(10))
        .with_command_builder(Arc::new(Claude))
}

fn answers(state: &str, message: &str) -> String {
    format!(r#"echo '{{"address":"t9","status":{{"state":"{state}","msg":"{message}"}}}}'"#)
}

#[test]
fn an_agent_that_does_not_start_is_an_error_with_its_last_state_and_leaves_no_terminal() {
    // Setup
    let cases = [
        ("error", "bad flag", "terminal ldthmrgp failed to start: bad flag"),
        ("blocked", "Sign in to continue", "was last `blocked Sign in to continue`"),
    ];

    for (state, message, expected) in cases {
        let dir = temp_socket_dir(&format!("agent-{state}"));

        // Execute
        let refusal = adapter(&dir, &answers(state, message)).launch(&agent()).expect_err(state).to_string();

        // Assert
        assert!(refusal.contains(expected), "{refusal}");
        let removed = fs::read_to_string(dir.join("removed")).expect("a removed terminal");
        assert_eq!(removed.lines().count(), 1, "{state}");
        drop(fs::remove_dir_all(&dir));
    }
}

#[test]
fn an_agent_starts_once_it_works_and_is_rate_limited_only_at_a_usage_limit() {
    // Setup
    let dir = temp_socket_dir("agent-starts");

    // Execute
    let working = adapter(&dir, &answers("working", "")).launch(&agent()).expect("starts");
    let limited = adapter(&dir, &answers("error", "usage limit reached")).launch(&agent()).expect("is refused");

    // Assert
    assert!(matches!(working, LaunchOutcome::Launched { terminal_address, .. } if terminal_address == "t9"));
    assert_eq!(limited, LaunchOutcome::RateLimited { reason: "usage limit reached".to_owned() });
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn a_listing_fails_when_a_terminal_cannot_be_read_and_leaves_out_one_that_closed() {
    // Setup
    let dir = temp_socket_dir("terminal-listing");
    let closed = r#"echo '{"error":{"kind":"not_found","message":"no terminal"}}'; exit 3"#;
    let open = r#"echo '{"address":"t9","status":{"state":"working"},"created_ms":7000,"status_ms":9000}'"#;

    // Execute
    let unreadable = adapter(&dir, "echo 'herdr is restarting' >&2; exit 1").list_terminals();
    let after_closing = adapter(&dir, closed).list_terminals().expect("lists");
    let listed = adapter(&dir, open).list_terminals().expect("lists");

    // Assert
    assert!(unreadable.is_err_and(|err| err.to_string().contains("herdr is restarting")));
    assert_eq!(after_closing, []);
    let times: Vec<_> = listed
        .iter()
        .map(|terminal| (terminal.activity.started_at_epoch_secs, terminal.activity.status_since_epoch_secs))
        .collect();
    assert_eq!(times, [(Some(7), Some(9))]);
    drop(fs::remove_dir_all(&dir));
}

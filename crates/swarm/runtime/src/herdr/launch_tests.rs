//! What a launch comes to, from how `hc run` answers and what `hc get` then says of the agent's terminal.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use egregore_config::environment::AgentEnvironment;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::fingerprint::Fingerprint;
use egregore_contracts::{
    AeonLaunchSpec, AgentLaunchSpec, AgentSession, ContextLimit, HarnessCommandBuilder, HarnessLauncher as _,
    LaunchOutcome, LaunchRoom, NotResumedCause, RepoId, TabNaming, UsageLimit, WorkRef,
};
use egregore_test_support::write_executable;

use super::HerdrAdapter;

/// Starts `claude` for every launch, and takes text that names a usage limit for the harness's limit.
#[derive(Debug)]
struct Builder;

impl HarnessCommandBuilder for Builder {
    fn preflight(&self) -> Result<()> {
        Ok(())
    }

    fn build_agent_command(&self, _: &AgentLaunchSpec) -> Result<Vec<String>> {
        Ok(vec!["claude".to_owned()])
    }

    fn build_aeon_command(&self, _: &AeonLaunchSpec) -> Result<Vec<String>> {
        Ok(vec!["claude".to_owned()])
    }

    fn looks_rate_limited(&self, text: &str) -> bool {
        text.contains("usage limit")
    }

    fn usage_limit_on_screen(&self, screen: &str, rested_at: u64) -> Option<UsageLimit> {
        screen.contains("usage limit").then(|| UsageLimit { notice: screen.to_owned(), resets_at: Some(rested_at) })
    }

    fn last_message(&self, _: &AgentSession) -> Result<Option<String>> {
        Ok(None)
    }
}

/// Launches an agent when `hc run` runs the shell commands `run` and `hc get` prints `terminal`. The files of the
/// launch go in a directory named after `test`.
fn launch(test: &str, run: &str, terminal: &str) -> Result<LaunchOutcome> {
    let dir = launch_dir(test);
    let outcome = launch_in(&dir, run, terminal, |_| {});
    std::fs::remove_dir_all(&dir)?;
    outcome
}

fn launch_dir(test: &str) -> PathBuf {
    std::env::temp_dir().join(format!("eg-herdr-launch-{test}-{}", std::process::id()))
}

/// Launches an agent as [`launch`] does, with its files in `dir` and `change` applied to its launch spec. The file
/// `closed` in `dir` gets the arguments of each `hc kill` and `hc rm`.
fn launch_in(
    dir: &Path,
    run: &str,
    terminal: &str,
    change: impl FnOnce(&mut AgentLaunchSpec),
) -> Result<LaunchOutcome> {
    let hc = dir.join("hc");
    write_executable(
        &hc,
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n    run) {run} ;;\n    get) echo '{terminal}' ;;\n    \
             read) printf '%s' '{{\"text\":\"No conversation found\\n  \\n\"}}' ;;\n    \
             kill|rm) echo \"$@\" >> '{}' ;;\nesac\n",
            dir.join("closed").display()
        ),
    )?;
    let mut adapter =
        HerdrAdapter::with_bin(hc.to_string_lossy(), Duration::from_millis(100), Duration::from_millis(10))
            .with_command_builder(Arc::new(Builder));
    // A test run inside Herdr would otherwise join the space of its own terminal.
    adapter.own_terminal = None;
    let mut spec = AgentLaunchSpec {
        name: "fxbg".to_owned(),
        title: "#9: Work".to_owned(),
        heading: "(#9) Work".to_owned(),
        repo: RepoId::parse("acme/app")?,
        harness: "claude".to_owned(),
        model: "opus".to_owned(),
        effort: String::new(),
        context_limit: ContextLimit::Default,
        work: WorkRef { kind: "implement".to_owned(), key: "#9".to_owned(), labels: Vec::new() },
        worktree: dir.to_owned(),
        branch: "egregore/issue-9".to_owned(),
        prompt: "go".to_owned(),
        shared_target_dir: None,
        environment: AgentEnvironment::aeon_outside_projects(&BTreeMap::new()).to_environment_bundle(),
        fingerprint: Some(Fingerprint::parse("tst-abc123").ok_or_else(|| Error::Config("fingerprint".to_owned()))?),
        issue: Some("#9".to_owned()),
        resume: None,
        room: LaunchRoom::Servitor,
    };
    change(&mut spec);
    adapter.launch(&spec)
}

#[test]
fn a_launch_succeeds_once_the_terminal_starts_working() {
    // Execute
    let outcome = launch("working", ":", r#"{"address":"t9","status":"working"}"#);

    // Assert
    assert!(
        matches!(
            &outcome,
            Ok(LaunchOutcome::Launched { terminal_address, tab: TabNaming::Pending { .. } })
                if terminal_address == "t9"
        ),
        "{outcome:?}"
    );
}

#[test]
fn an_agents_own_process_gets_its_issue_and_the_shared_target_directory_that_hc_withholds() -> Result<()> {
    // Setup
    let dir = launch_dir("session-env");
    let seen = dir.join("seen");
    let agent = format!("#!/bin/sh\nprintenv EGREGORE_ISSUE EGREGORE_SHARED_TARGET > '{}'\n", seen.display());
    write_executable(&dir.join("claude"), &agent)?;
    let bare_terminal =
        format!(r#"while [ "$1" != -- ]; do shift; done; shift; env -i PATH="{}:$PATH" "$@""#, dir.display());

    // Execute
    let outcome = launch_in(&dir, &bare_terminal, r#"{"address":"t9","status":"working"}"#, |spec| {
        spec.shared_target_dir = Some("/shared dir".into());
    });

    // Assert
    let seen = std::fs::read_to_string(seen);
    std::fs::remove_dir_all(&dir)?;
    assert!(matches!(outcome, Ok(LaunchOutcome::Launched { .. })), "{outcome:?}");
    assert_eq!(seen?, "#9\n/shared dir\n");
    Ok(())
}

#[test]
fn a_launch_is_refused_for_a_usage_limit_that_hc_or_the_terminal_reports() {
    // Setup
    let refused_by_hc = "echo 'usage limit reached' >&2; exit 1";
    let erred_at_limit = r#"{"address":"t9","status":{"state":"error","msg":"usage limit reached"}}"#;

    // Execute
    let outcomes = [launch("hc-limit", refused_by_hc, "{}"), launch("terminal-limit", ":", erred_at_limit)];

    // Assert
    for outcome in outcomes {
        assert!(matches!(outcome, Ok(LaunchOutcome::RateLimited { .. })), "{outcome:?}");
    }
}

#[test]
fn a_new_agent_that_does_not_start_is_reported_with_its_last_state_and_leaves_no_terminal() -> Result<()> {
    // Setup
    let cases = [
        ("error", "no credentials", "terminal fxbg failed to start: no credentials", "kill t9\nrm t9\n"),
        ("blocked", "usage limit reached", "was last `blocked usage limit reached`", "kill fxbg\nrm fxbg\n"),
    ];

    for (state, message, expected, removed) in cases {
        let dir = launch_dir(state);
        let terminal = format!(r#"{{"address":"t9","status":{{"state":"{state}","msg":"{message}"}}}}"#);

        // Execute
        let outcome = launch_in(&dir, ":", &terminal, |_| {});

        // Assert
        let closed = std::fs::read_to_string(dir.join("closed"))?;
        std::fs::remove_dir_all(&dir)?;
        let reason = match outcome {
            Ok(LaunchOutcome::NotStarted { reason }) => reason,
            Ok(other) => panic!("{state}: {other:?}"),
            Err(error) => error.to_string(),
        };
        assert!(reason.contains(expected), "{state}: {reason}");
        assert_eq!(closed, removed, "{state}");
    }
    Ok(())
}

#[test]
fn a_reviewer_that_asks_a_person_a_question_has_started_and_keeps_its_terminal() -> Result<()> {
    // Setup
    let dir = launch_dir("reviewer-question");
    let asking = r#"{"address":"t9","status":{"state":"blocked","msg":"trust this folder"}}"#;

    // Execute
    let outcome = launch_in(&dir, ":", asking, |spec| spec.room = LaunchRoom::Reviewer);

    // Assert
    let was_closed = dir.join("closed").exists();
    std::fs::remove_dir_all(&dir)?;
    assert!(
        matches!(&outcome, Ok(LaunchOutcome::Launched { terminal_address, .. }) if terminal_address == "t9"),
        "{outcome:?}"
    );
    assert!(!was_closed, "the operator answers in this terminal");
    Ok(())
}

/// Launches an agent that continues the session in `transcript`, and returns the outcome and what `hc` closed.
fn resume(test: &str, transcript: Option<&str>, run: &str, terminal: &str) -> Result<(LaunchOutcome, String)> {
    let dir = launch_dir(test);
    std::fs::create_dir_all(&dir)?;
    let session = AgentSession {
        harness: "claude".to_owned(),
        session_id: "8ee3ad3c".to_owned(),
        transcript: dir.join("8ee3ad3c.jsonl"),
    };
    if let Some(transcript) = transcript {
        std::fs::write(&session.transcript, transcript)?;
    }
    std::fs::write(dir.join("closed"), "")?;
    let outcome = launch_in(&dir, run, terminal, |spec| spec.resume = Some(session));
    let closed = std::fs::read_to_string(dir.join("closed"))?;
    std::fs::remove_dir_all(&dir)?;
    Ok((outcome?, closed))
}

#[test]
fn a_session_without_a_transcript_or_that_ends_at_once_or_never_works_is_not_resumed_and_leaves_no_terminal()
-> Result<()> {
    // Setup
    let ended = r#"{"address":"t9","status":"done","finished_ms":1700000000000}"#;
    let resting = r#"{"address":"t9","status":"idle"}"#;
    let removed = "kill fxbg\nrm fxbg\n";

    // Execute
    let outcomes = [
        resume("no-transcript", None, "echo started >&2; exit 1", "{}")?,
        resume("ended", Some("{}"), ":", ended)?,
        resume("resting", Some("{}"), ":", resting)?,
    ];

    // Assert
    let [(no_transcript, untouched), (ended, ended_closed), (resting, resting_closed)] = outcomes;
    for (outcome, why, expected) in [
        (no_transcript, "no transcript", NotResumedCause::SessionLost),
        (ended, "ended at once", NotResumedCause::SessionLost),
        (resting, "did not start working", NotResumedCause::StartTimeout),
    ] {
        let LaunchOutcome::NotResumed { reason, cause } = &outcome else { panic!("{why}: {outcome:?}") };
        assert!(reason.contains(why), "{why}: {reason}");
        assert_eq!(*cause, expected, "{why}");
    }
    assert_eq!([untouched.as_str(), &ended_closed, &resting_closed], ["", removed, removed]);
    Ok(())
}

#[test]
fn the_list_of_terminals_shows_the_usage_limit_of_an_agent_at_rest_and_of_no_archon() -> Result<()> {
    // Setup
    let dir = launch_dir("limit-shown");
    let hc = dir.join("hc");
    let script = r#"#!/bin/sh
case "$1" in
ls) echo '{"terminals":[{"address":"t1","cwd":"/"},{"address":"t2","cwd":"/"},{"address":"t3","cwd":"/"},{"address":"t4","cwd":"/"}]}' ;;
get)
    state=idle; label=egregore.harness
    case "$3" in t2) state=working ;; t3) label=egregore.archon ;; t4) label=other ;; esac
    echo "{\"address\":\"$3\",\"status_ms\":7000,\"status\":{\"state\":\"$state\"},\"labels\":{\"$label\":\"claude\"}}" ;;
read) echo '{"text":"usage limit reached"}' ;;
esac
"#;
    write_executable(&hc, script)?;
    let adapter = HerdrAdapter::with_bin(hc.to_string_lossy(), Duration::ZERO, Duration::ZERO)
        .with_command_builder(Arc::new(Builder));

    // Execute
    let terminals = adapter.list_terminals()?;

    // Assert
    let limits: Vec<_> = terminals
        .iter()
        .map(|terminal| {
            (terminal.address.as_str(), terminal.activity.usage_limit.as_ref().map(|limit| limit.resets_at))
        })
        .collect();
    assert_eq!(limits, [("t1", Some(Some(7))), ("t2", None), ("t3", None), ("t4", None)]);
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn a_resume_that_meets_a_usage_limit_is_rate_limited_and_leaves_no_terminal() -> Result<()> {
    // Setup
    let at_limit = r#"{"address":"t9","status":{"state":"error","msg":"usage limit reached"}}"#;

    // Execute
    let (outcome, closed) = resume("resume-limit", Some("{}"), ":", at_limit)?;

    // Assert
    assert!(matches!(outcome, LaunchOutcome::RateLimited { .. }), "{outcome:?}");
    assert_eq!(closed, "kill fxbg\nrm fxbg\n");
    Ok(())
}

#[test]
fn a_failed_resume_whose_terminal_is_already_gone_is_still_not_resumed() -> Result<()> {
    // Setup
    let dir = launch_dir("already-gone");
    // The fake `hc rm` fails, because it cannot write to a directory.
    std::fs::create_dir_all(dir.join("closed"))?;
    let transcript = dir.join("8ee3ad3c.jsonl");
    std::fs::write(&transcript, "{}")?;
    let session = AgentSession { harness: "claude".to_owned(), session_id: "8ee3ad3c".to_owned(), transcript };
    let open = r#"{"address":"t9","status":"idle"}"#;

    // Execute
    let [gone, still_open] = ["'; exit 3; echo '", open]
        .map(|terminal| launch_in(&dir, ":", terminal, |spec| spec.resume = Some(session.clone())));
    std::fs::remove_dir_all(&dir)?;

    // Assert
    let outcome = gone?;
    assert!(still_open.is_err(), "a terminal that stays open would pass for the agent: {still_open:?}");
    assert!(matches!(&outcome, LaunchOutcome::NotResumed { .. }), "{outcome:?}");
    Ok(())
}

#[test]
fn a_session_that_did_not_resume_names_the_last_line_its_terminal_shows() -> Result<()> {
    // Execute
    let (outcome, _) = resume("shown", Some("{}"), ":", r#"{"address":"t9","status":"idle"}"#)?;

    // Assert
    let LaunchOutcome::NotResumed { reason, .. } = &outcome else { panic!("resumed: {outcome:?}") };
    assert!(reason.ends_with(", and its terminal shows: No conversation found"), "{reason}");
    Ok(())
}

#[test]
fn a_resumed_session_that_works_keeps_its_terminal() -> Result<()> {
    // Execute
    let (outcome, closed) = resume("resumed", Some("{}"), ":", r#"{"address":"t9","status":"working"}"#)?;

    // Assert
    assert!(matches!(&outcome, LaunchOutcome::Launched { .. }), "{outcome:?}");
    assert_eq!(closed, "");
    Ok(())
}

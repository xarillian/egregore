//! Runs `egregore hook <harness> start` and `secrets` as each harness does, against a daemon that takes the session, one
//! that never answers, and none.

use crate::board_agent_socket::serve_agent_with_desks;
use crate::support::betterleaks::{MARKER, Scratch};
use crate::support::{stderr, stdout};

use std::fs;
use std::io;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Output;
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use capnp::capability::Rc;
use egregore_contracts::ARCHON_ENV;
use egregore_contracts::factory_capnp::transcript_desk;
use egregore_contracts::xdg::BOARD_SOCKET_ENV;
use egregore_divining_server::AgentDesks;
use egregore_test_support::git::TempRepo;
use egregore_test_support::temp_socket_dir;
use serde_json::{Value, json};

const HARNESSES: [&str; 3] = ["claude", "antigravity", "pi"];

/// Sends on the harness, the session ID, the root session ID, and the transcript of each report.
struct RecordingDesk(Sender<[String; 4]>);

impl transcript_desk::Server for RecordingDesk {
    async fn report(
        self: Rc<Self>,
        params: transcript_desk::ReportParams,
        _results: transcript_desk::ReportResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let report = [
            params.get_harness()?.to_string()?,
            params.get_session_id()?.to_string()?,
            params.get_root_session_id()?.to_string()?,
            params.get_transcript()?.to_string()?,
        ];
        self.0.send(report).map_err(|err| capnp::Error::failed(err.to_string()))
    }
}

/// Returns the payload that `harness` sends before it runs `command`, for a session `s1`.
fn payload(harness: &str, command: &str) -> Value {
    match harness {
        "antigravity" => json!({
            "conversationId": "s1", "rootConversationId": "root", "transcriptPath": "/logs/s1.jsonl", "cwd": "/tmp",
            "toolCall": { "name": "run_command", "args": { "CommandLine": command } }
        }),
        _ => json!({
            "session_id": "s1", "transcript_path": "/logs/s1.jsonl", "cwd": "/tmp",
            "tool_name": if harness == "pi" { "bash" } else { "Bash" }, "tool_input": { "command": command }
        }),
    }
}

/// Runs `event` in an agent with the socket `socket`.
fn hook(scratch: &Scratch, socket: &Path, harness: &str, event: &str, payload: &Value) -> io::Result<Output> {
    scratch.command(&["hook", harness, event, &payload.to_string()]).env(BOARD_SOCKET_ENV, socket).output()
}

/// Returns whether `secrets` let the call through, as `harness` reads its answer.
fn allows(harness: &str, output: &Output) -> bool {
    match harness {
        "antigravity" => output.status.success() && stdout(output).trim() == "{}",
        _ => output.status.success(),
    }
}

#[test]
fn start_and_secrets_report_the_session_of_every_harness_and_a_payload_without_a_transcript_reports_none() {
    // Setup
    let scratch = Scratch::with_betterleaks("report").expect("scratch");
    let dir = temp_socket_dir("transcript-report");
    fs::create_dir_all(&dir).expect("directory");
    let socket = dir.join("ldthmrgp.sock");
    let (reports, reported) = mpsc::channel();
    let desks =
        move || AgentDesks { transcript: Some(capnp_rpc::new_client(RecordingDesk(reports))), ..AgentDesks::default() };
    let (stop, join) =
        serve_agent_with_desks(&dir.join("egregore.db"), &socket, "ldthmrgp", desks).expect("agent socket");

    // Execute
    let outputs: Vec<Output> = HARNESSES
        .iter()
        .flat_map(|harness| ["start", "secrets"].map(|event| (harness, event)))
        .map(|(harness, event)| hook(&scratch, &socket, harness, event, &payload(harness, "ls")).expect("hook"))
        .collect();
    let unsaved = json!({ "session_id": "s1", "cwd": "/tmp", "tool_name": "bash", "tool_input": { "command": "ls" } });
    let without_transcript = hook(&scratch, &socket, "pi", "secrets", &unsaved).expect("hook");

    // Assert
    stop.send(()).expect("stop");
    join.join().expect("agent socket");
    for output in outputs.iter().chain([&without_transcript]) {
        assert!(output.status.success() && output.stderr.is_empty(), "{output:?}");
    }
    let roots = [("claude", "s1"), ("antigravity", "root"), ("pi", "s1")];
    let expected: Vec<[&str; 4]> =
        roots.iter().flat_map(|(harness, root)| [[*harness, "s1", *root, "/logs/s1.jsonl"]; 2]).collect();
    assert_eq!(reported.iter().collect::<Vec<_>>(), expected);
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn start_sets_the_hooks_path_of_a_checkout_except_in_the_session_of_an_archon() {
    // Setup
    let scratch = Scratch::with_betterleaks("hooks-path").expect("scratch");
    let checkout = |name: &str| {
        let checkout = TempRepo::new(name).expect("checkout");
        checkout.write(".agents/egregore.toml", "").expect("manifest");
        checkout.write(".githooks/commit-msg", "#!/bin/sh\n").expect("hook");
        checkout.git(&["init", "--quiet"]).expect("init");
        checkout
    };
    let (of_archon, of_servitor) = (checkout("archon-checkout"), checkout("servitor-checkout"));
    let start = |checkout: &TempRepo| {
        scratch.command(&["hook", "claude", "start", &json!({ "cwd": checkout.path }).to_string()])
    };

    // Execute
    let archon = start(&of_archon).env(ARCHON_ENV, "herald").output().expect("hook");
    let servitor = start(&of_servitor).env_remove(ARCHON_ENV).output().expect("hook");

    // Assert
    assert!(archon.status.success() && servitor.status.success(), "{archon:?} {servitor:?}");
    let hooks_path = |checkout: &TempRepo| fs::read_to_string(checkout.path.join(".git/config")).expect("git config");
    assert!(!hooks_path(&of_archon).contains("hooksPath"));
    assert!(hooks_path(&of_servitor).contains("hooksPath = .githooks"));
}

#[test]
fn secrets_answers_the_same_without_a_daemon_and_with_one_that_never_answers() {
    // Setup
    let scratch = Scratch::with_betterleaks("no-report").expect("scratch");
    let dir = temp_socket_dir("transcript-hang");
    fs::create_dir_all(&dir).expect("directory");
    let (silent, stale) = (dir.join("silent.sock"), dir.join("stale.sock"));
    let listener = UnixListener::bind(&silent).expect("a daemon that never answers");
    drop(UnixListener::bind(&stale).expect("a socket nothing serves"));
    let secret = format!("echo {MARKER}");

    for harness in HARNESSES {
        // Execute
        let run = |socket: &Path, command: &str| {
            hook(&scratch, socket, harness, "secrets", &payload(harness, command)).expect("hook")
        };
        let [clean, refused] = ["ls", secret.as_str()].map(|command| run(&stale, command));
        let started = Instant::now();
        let [slow_clean, slow_refused] = ["ls", secret.as_str()].map(|command| run(&silent, command));
        let waited = started.elapsed();

        // Assert
        assert!(allows(harness, &clean) && allows(harness, &slow_clean), "{harness}: {clean:?} {slow_clean:?}");
        assert!(!allows(harness, &refused) && !allows(harness, &slow_refused), "{harness}: {refused:?}");
        assert!(clean.stderr.is_empty(), "{harness}: {clean:?}");
        assert!(stderr(&slow_clean).contains("transcript was not reported"), "{harness}: {slow_clean:?}");
        assert!(waited < Duration::from_secs(20), "{harness} waited {waited:?}");
    }
    drop(listener);
    drop(fs::remove_dir_all(&dir));
}

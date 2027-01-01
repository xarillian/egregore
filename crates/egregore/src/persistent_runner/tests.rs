use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use egregore_contracts::SwarmRuntimeState as _;
use egregore_contracts::ids::BoardId;
use egregore_divining_domain::{AuthorRole, NewReply, NewThread, Urgency};
use egregore_factory_ledger::{SqliteLedger, StateReader};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon_log::StructuredDaemonLog;
use egregore_factory_rules::ports::{
    BoardStore as _, ClosedObservation, DaemonPollingState, IssueId, LedgerStore as _, PullRequestEnding,
    PullRequestObservation, RepoId, StateStore as _,
};
use egregore_harness_core::HarnessKind;
use egregore_harness_env::environment::Machine as HarnessMachine;
use egregore_harness_env::identity::AgentIdentityConfig;
use egregore_swarm_core::{
    AgentLifecycle, ArchonState, BatchOutcome, CooldownState, HoldReason, InMemorySwarmState, MailboxPriority,
    MailboxStatus, PeerRole, ReportedSession, SlotAvailability, TriggerKind, TurnOutcome, WakeBatchRecord, WakeSource,
    WakeStart,
};
use egregore_swarm_daemon::{RouteOutcome, spec_from_config};
use egregore_swarm_runtime::daemon_log::{LogHub, StructuredLogWriter};
use egregore_swarm_runtime::herdr::HerdrAdapter;
use egregore_swarm_runtime::sandbox::SandboxHost;
use egregore_swarm_runtime::shutdown::ShutdownSignal;
use egregore_swarm_runtime::strata::StrataServer;
use egregore_swarm_store::{NewMailboxItem, NewWakeBatch, SwarmStore};
use egregore_test_support::git::TempRepo;
use egregore_test_support::write_executable;

use super::{
    ArchonServices, ArchonSite, CandidateSelection, ManualWakeQueue, NextWakes, PersistentRunner, ingest_board_events,
    ingest_factory_events, item_of_letter, reconcile_board_replies, running_wake, select_persistent_candidate,
};
use crate::archon_session::WakeClaims;
use crate::archon_watch::ArchonWatch;
use crate::divining_adapter::DiviningSpecStore;
use crate::live_machine::{Live, Machine};
use crate::local_models::LocalModels;
use crate::logged_lines::Lines;
use crate::served_log::ServedLog;
use crate::wiring::StandardHarnessBuilder;

/// 17:46:40 UTC on 19 December 2026.
const NOW: u64 = 1_797_700_000;

/// Stands in for `hc`. Each terminal is a folder named after its archon, which holds what the terminal reports.
const FAKE_HC: &str = r#"
gone() { echo gone >&2; exit 11; }
case "$1" in
ls)
    list=
    for one in */launch; do
        name=${one%/launch}
        [ -e "$one" ] || continue
        case "$5" in ''|egregore.archon="$name") ;; *) continue ;; esac
        life=live; [ -e "$name/finished" ] && life=finished
        list="$list,{\"address\":\"$name\",\"cwd\":\"/\",\"state\":\"$life\"}"
    done
    echo "{\"terminals\":[${list#,}]}" ;;
get)
    [ -e "$3/launch" ] || gone
    [ -e "$3/unreadable" ] && { echo 'no JSON'; exit; }
    finished=null; [ -e "$3/finished" ] && finished=1
    echo "{\"address\":\"$3\",\"turn\":$(cat "$3/turn"),\"status_ms\":$(cat "$3/since")000,\"finished_ms\":$finished,\"status\":{\"state\":\"$(cat "$3/state")\"},\"labels\":{\"egregore.archon\":\"$3\",\"egregore.archon-harness\":\"claude\",\"egregore.archon-launch\":\"$(cat "$3/launch")\"}}" ;;
read) cat "$3/screen" ;;
send)
    if [ -e "$2/waits" ]; then touch "$2/typing"; exec sleep 30; fi
    printf '%s' "$3" > "$2/sent" ;;
kill) echo "$2" >> closed ;;
rm) rm -r "$2" ;;
run)
    for argument in "$@"; do
        case "$argument" in
        egregore.archon=*) name=${argument#*=} ;;
        egregore.archon-launch=*) launch=${argument#*=} ;;
        esac
    done
    mkdir "$name"
    printf '%s\n' "$@" > "$name.started"
    printf '%s' "$launch" > "$name/launch"
    echo 0 > "$name/turn"; echo 1 > "$name/since"; echo working > "$name/state" ;;
esac
"#;

/// What Claude Code shows below its last answer, with `typed` in its prompt box.
fn prompt_box(typed: &str) -> String {
    format!("● Done.\n────────────\n❯ {typed}\n────────────\n")
}

/// Archons with their terminals in a fake Herdr, and the runner that wakes them.
struct Terminals {
    dir: TempRepo,
    config: DaemonConfig,
    store: SwarmStore,
    divining: DiviningSpecStore,
    ledger: SqliteLedger,
    runtime_state: InMemorySwarmState,
    lines: Lines,
    manual_wakes: ManualWakeQueue,
    runner: PersistentRunner,
}

impl Terminals {
    fn of(archons: &str) -> Self {
        let dir = TempRepo::new("archon-terminals").expect("dir");
        write_executable(&dir.path.join("hc"), &format!("#!/bin/sh\ncd '{}'\n{FAKE_HC}", dir.path.display()))
            .expect("fake hc");
        fs::write(dir.path.join("closed"), "").expect("no terminal is closed yet");
        let manual_wakes = ManualWakeQueue::default();
        Self {
            config: machine_config(archons),
            store: SwarmStore::open_in_memory().expect("store"),
            divining: DiviningSpecStore::in_memory(),
            ledger: SqliteLedger::open(&dir.path.join("ledger.db")).expect("ledger"),
            runtime_state: InMemorySwarmState::new(),
            lines: Lines::default(),
            runner: runner_in(&dir, manual_wakes.clone()),
            manual_wakes,
            dir,
        }
    }

    /// Returns the archons `herald` on Claude and `smith` on a local model, whose server runs the shell commands `serve`
    /// in the directory of the terminals.
    fn with_a_local_model(serve: &str) -> Self {
        let mut herdr = Self::of(
            "[harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"local/tiny\"\n\
             [archons.herald]\n[archons.smith]\nharness = \"pi\"\nmodel = \"local/tiny\"\n",
        );
        let server = herdr.dir.path.join("serve");
        write_executable(&server, &format!("#!/bin/sh\ncd '{}'\n{serve}\n", herdr.dir.path.display())).expect("serve");
        let table = format!(
            "[strata.\"local/tiny\"]\nserve = [\"{}\"]\nbase_url = \"http://127.0.0.1:9\"\nmin_free_ram_gib = 1\n",
            server.display()
        );
        herdr.config.strata = DaemonConfig::parse(&table).expect("strata").strata;
        herdr
    }

    /// Asks for a wake of `archon` with `reason`, and lets the runner look at `now`.
    fn wake(&mut self, archon: &str, reason: &str, now: u64) -> Vec<(String, RouteOutcome)> {
        let (requests, _received) = mpsc::channel();
        self.manual_wakes.hook(requests)(archon, reason, WakeSource::Exempt).expect("ask for a wake");
        self.with_services(|runner, services| runner.tick(services, now)).expect("tick")
    }

    fn settle(&mut self, now: u64) -> Vec<(String, RouteOutcome)> {
        self.with_services(|runner, services| runner.settle_wakes(services, now)).expect("settle")
    }

    fn with_services<T>(&mut self, call: impl FnOnce(&mut PersistentRunner, ArchonServices<'_>) -> T) -> T {
        let log = StructuredDaemonLog::new(&self.lines);
        let services = ArchonServices {
            config: &self.config,
            store: &self.store,
            divining: &self.divining,
            ledger: &self.ledger,
            runtime_state: &self.runtime_state,
            log: &log,
        };
        call(&mut self.runner, services)
    }

    /// Puts the terminal of `archon` in `state` since `since`, after `turns` ended turns, with `screen` on it.
    fn show(&self, archon: &str, (state, turns, since): (&str, u64, u64), screen: &str) {
        let folder = self.dir.path.join(archon);
        let screen = serde_json::json!({ "text": screen }).to_string();
        for (file, text) in
            [("state", state), ("turn", &turns.to_string()), ("since", &since.to_string()), ("screen", &screen)]
        {
            fs::write(folder.join(file), text).expect("terminal");
        }
    }

    /// Ends turn `turns` of `archon` at `at`.
    fn end_turn(&self, archon: &str, turns: u64, at: u64) {
        self.show(archon, ("done", turns, at), &prompt_box(""));
    }

    fn mark(&self, archon: &str, mark: &str) {
        fs::write(self.dir.path.join(archon).join(mark), "").expect("mark");
    }

    /// Returns the arguments that the terminal of `archon` last started with, and forgets them.
    fn take_start(&self, archon: &str) -> Option<String> {
        let path = self.dir.path.join(format!("{archon}.started"));
        let started = fs::read_to_string(&path).ok()?;
        fs::remove_file(path).expect("forget the start");
        Some(started)
    }

    /// Returns the text last typed into the terminal of `archon`.
    fn typed(&self, archon: &str) -> Option<String> {
        fs::read_to_string(self.dir.path.join(archon).join("sent")).ok()
    }

    fn closed(&self) -> String {
        fs::read_to_string(self.dir.path.join("closed")).expect("the closed terminals")
    }

    fn report_session(&self, archon: &str, session_id: &str, transcript: &str) {
        let path = self.dir.path.join(format!("{session_id}.jsonl"));
        fs::write(&path, transcript).expect("transcript");
        let session = ReportedSession {
            harness: HarnessKind::Claude,
            session_id: session_id.to_owned(),
            root_session_id: session_id.to_owned(),
            transcript: path,
        };
        self.runtime_state.report_session(archon, session).expect("report");
    }

    fn batch(&self, archon: &str) -> WakeBatchRecord {
        self.store.recent_batches(archon, 1).expect("batches").remove(0)
    }
}

fn machine_config(archons: &str) -> DaemonConfig {
    let harness =
        "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\nstall_minutes = 10\ncontext_limit = 250000\n";
    DaemonConfig::parse(&format!("{harness}{archons}")).expect("config")
}

fn runner_in(dir: &TempRepo, manual_wakes: ManualWakeQueue) -> PersistentRunner {
    let builder = StandardHarnessBuilder::new(AgentIdentityConfig::Untouched);
    let herdr = HerdrAdapter::with_bin(dir.path.join("hc").display().to_string(), Duration::ZERO, Duration::ZERO)
        .with_app_bin("/bin/false")
        .with_command_builder(Arc::new(builder));
    let site = ArchonSite {
        machine: Live::new(Machine { config: machine_config(""), herdr }),
        config_path: None,
        sandbox_host: sandbox_host(dir),
        machine_env: HarnessMachine::new(&dir.path.join("home"), &dir.path.join("state")),
        local_models: LocalModels::new(StrataServer::new(
            dir.path.clone(),
            "pi",
            dir.path.clone(),
            Duration::from_millis(10),
            || Ok(1),
        )),
        claims: WakeClaims::default(),
    };
    PersistentRunner::new(site, manual_wakes, NextWakes::default(), ShutdownSignal::detached())
}

fn sandbox_host(dir: &TempRepo) -> SandboxHost {
    let dir = &dir.path;
    SandboxHost {
        home: dir.join("home"),
        bwrap: Some(PathBuf::from("/usr/bin/bwrap")),
        systemd_run: None,
        slice_shares: egregore_swarm_runtime::agent_slice::Shares::default(),
        runtime_dir: Some(dir.join("run")),
        state_dir: dir.join("state"),
        memory_dir: dir.join("memory"),
        broker_socket: dir.join("run/broker/broker.sock"),
        read_only: Vec::new(),
        writable: Vec::new(),
        locked: Vec::new(),
        masked: Vec::new(),
    }
}

/// Returns the outcome and the error of each settled wake, by archon.
fn settled(outcomes: &[(String, RouteOutcome)]) -> Vec<(&str, BatchOutcome, Option<&str>)> {
    outcomes
        .iter()
        .filter_map(|(archon, outcome)| match outcome {
            RouteOutcome::Dispatched { outcome, error_text, .. } => {
                Some((archon.as_str(), *outcome, error_text.as_deref()))
            }
            RouteOutcome::Slept { .. } | RouteOutcome::Held { .. } => None,
        })
        .collect()
}

#[test]
fn the_first_wake_starts_the_archons_terminal_and_the_next_one_is_typed_into_it() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n");
    let request = r#"{"type":"assistant","timestamp":"2026-12-19T17:47:00Z","requestId":"r1","message":{"id":"m1","role":"assistant","model":"opus","content":[],"usage":{"input_tokens":10,"cache_creation_input_tokens":20,"cache_read_input_tokens":300,"output_tokens":4}}}"#;

    // Execute
    let sent = herdr.wake("herald", "first errand", NOW);
    let start = herdr.take_start("herald").expect("a terminal");
    let running = herdr.settle(NOW + 10);
    herdr.report_session("herald", "s1", request);
    herdr.runtime_state.report_session_cost("herald", 500).expect("cost");
    herdr.end_turn("herald", 1, NOW + 30);
    let first = herdr.settle(NOW + 40);
    let first_batch = herdr.batch("herald");
    herdr.wake("herald", "second errand", NOW + 100);
    herdr.runtime_state.report_session_cost("herald", 800).expect("cost");
    let typed = herdr.typed("herald").expect("a second wake");
    herdr.end_turn("herald", 2, NOW + 130);
    let second = herdr.settle(NOW + 140);

    // Assert
    assert_eq!((sent, running), (Vec::new(), Vec::new()));
    assert!(start.contains("first errand") && start.contains("context_tokens: 0 / 250000"), "{start}");
    assert_eq!(settled(&first), [("herald", BatchOutcome::Completed, None)]);
    assert_eq!((first_batch.input_tokens, first_batch.cache_read_tokens, first_batch.output_tokens), (30, 300, 4));
    assert!(typed.contains("second errand") && typed.contains("context_tokens: 334 / 250000"), "{typed}");
    assert_eq!(settled(&second), [("herald", BatchOutcome::Completed, None)]);
    assert_eq!((first_batch.cost_microusd, herdr.batch("herald").cost_microusd), (500, 300));
    assert_eq!((herdr.take_start("herald"), herdr.closed()), (None, String::new()));
}

#[test]
fn a_restarted_daemon_settles_the_wake_in_the_terminal_it_finds_and_sends_the_next_one_there() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n");
    herdr.wake("herald", "first errand", NOW);
    herdr.end_turn("herald", 1, NOW + 30);
    herdr.take_start("herald").expect("a terminal");

    // Execute
    herdr.runner = runner_in(&herdr.dir, herdr.manual_wakes.clone());
    herdr.runtime_state = InMemorySwarmState::new();
    let settled_later = herdr.settle(NOW + 500);
    herdr.wake("herald", "second errand", NOW + 600);

    // Assert
    assert_eq!(settled(&settled_later), [("herald", BatchOutcome::Completed, None)]);
    assert!(herdr.typed("herald").is_some_and(|typed| typed.contains("second errand")));
    assert_eq!(herdr.take_start("herald"), None);
}

#[test]
fn a_restarted_daemon_gives_a_long_turn_a_whole_stall_time_before_it_counts_as_stalled() {
    // Setup: the harness stalls after 10 minutes, and a turn after twice that.
    let mut herdr = Terminals::of("[archons.herald]\n");
    herdr.wake("herald", "a long errand", NOW);
    herdr.show("herald", ("working", 0, NOW), &prompt_box(""));
    herdr.runner = runner_in(&herdr.dir, herdr.manual_wakes.clone());
    herdr.runtime_state = InMemorySwarmState::new();
    let restarted_at = NOW + 3_600;

    // Execute
    let at_the_start = herdr.settle(restarted_at);
    let before_the_limit = herdr.settle(restarted_at + 1_199);
    let at_the_limit = herdr.settle(restarted_at + 1_200);

    // Assert
    assert_eq!((settled(&at_the_start), settled(&before_the_limit)), (Vec::new(), Vec::new()));
    assert!(matches!(settled(&at_the_limit)[..], [("herald", BatchOutcome::Failed, Some(_))]), "{at_the_limit:?}");
}

#[test]
fn a_paused_daemon_wakes_its_archons_and_a_stopped_one_only_settles_their_turns() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n");
    herdr.ledger.set_daemon_polling_state(DaemonPollingState::Paused, NOW).expect("pause");

    // Execute
    herdr.wake("herald", "first errand", NOW);
    let while_paused = herdr.take_start("herald");
    herdr.ledger.set_daemon_polling_state(DaemonPollingState::Stopped, NOW + 10).expect("stop");
    herdr.end_turn("herald", 1, NOW + 30);
    let while_stopped = herdr.wake("herald", "second errand", NOW + 40);

    // Assert
    assert!(while_paused.is_some_and(|start| start.contains("first errand")));
    assert_eq!(settled(&while_stopped), [("herald", BatchOutcome::Completed, None)]);
    assert_eq!(herdr.typed("herald"), None);
}

#[test]
fn a_daemon_that_quits_leaves_a_due_wake_to_the_next_one() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n");
    herdr.runner.shutdown.request();

    // Execute
    let sent = herdr.wake("herald", "errand", NOW);

    // Assert
    assert_eq!(sent, []);
    assert_eq!(herdr.store.recent_batches("herald", 1).expect("batches"), []);
}

#[test]
fn a_wake_waits_while_the_operator_has_a_draft_in_the_terminal_and_no_turn_fails() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n");
    herdr.wake("herald", "first errand", NOW);
    herdr.end_turn("herald", 1, NOW + 30);
    herdr.settle(NOW + 40);
    herdr.show("herald", ("done", 1, NOW + 30), &prompt_box("look at"));

    // Execute
    let held = herdr.wake("herald", "second errand", NOW + 100);
    let typed_over_the_draft = herdr.typed("herald");
    let batch = herdr.batch("herald");
    herdr.end_turn("herald", 2, NOW + 200);
    herdr.with_services(|runner, services| runner.tick(services, NOW + 210)).expect("tick");

    // Assert
    let until = RouteOutcome::Held { reason: HoldReason::TerminalInUse, retry_at: NOW + 160 };
    assert_eq!(held, [("herald".to_owned(), until)]);
    assert_eq!((typed_over_the_draft, batch.outcome), (None, BatchOutcome::Completed));
    assert!(herdr.typed("herald").is_some_and(|typed| typed.contains("second errand")));
}

#[test]
fn a_wake_waits_for_the_server_of_a_local_model_while_other_archons_wake_and_fails_when_the_server_does() {
    // Setup
    let mut herdr = Terminals::with_a_local_model("until [ -e up ]; do sleep 0.05; done; exit 3");
    let up = herdr.dir.path.join("up");
    let (requests, _received) = mpsc::channel();
    herdr.manual_wakes.hook(requests)("smith", "errand", WakeSource::Exempt).expect("ask for a wake");

    // Execute
    let sent = herdr.wake("herald", "errand", NOW);
    let while_it_starts = [herdr.take_start("herald").is_some(), herdr.take_start("smith").is_some()];
    let waits = herdr.with_services(|runner, _| runner.waits_for_a_model());
    fs::write(&up, "").expect("the server ends");
    let mut ended = Vec::new();
    for look in 1..100 {
        ended.extend(herdr.with_services(|runner, services| runner.tick(services, NOW + look)).expect("tick"));
        if !settled(&ended).is_empty() {
            break;
        }
    }

    // Assert
    assert_eq!(sent, []);
    assert_eq!((while_it_starts, waits), ([true, false], true));
    assert!(!herdr.with_services(|runner, _| runner.waits_for_a_model()));
    let ended = settled(&ended);
    let [("smith", BatchOutcome::Failed, Some(why))] = ended[..] else {
        panic!("{ended:?}");
    };
    assert!(why.contains("serve"), "{why}");
}

#[test]
fn a_daemon_that_ends_after_one_pass_stays_until_the_server_of_a_local_model_answers_and_logs_the_wake() {
    // Setup
    let herdr = Terminals::with_a_local_model("sleep 1.5; exit 3");
    let (requests, received) = mpsc::channel();
    herdr.manual_wakes.hook(requests)("smith", "errand", WakeSource::Exempt).expect("ask for a wake");
    let hub = Arc::new(LogHub::new(16));
    let log = ServedLog::new(StructuredLogWriter::console_only(io::sink()).with_hub(Arc::clone(&hub)));
    let mut watch = ArchonWatch {
        runner: herdr.runner,
        requests: received,
        config: Live::new(herdr.config),
        store: herdr.store,
        divining: herdr.divining,
        ledger: herdr.ledger,
        runtime_state: &herdr.runtime_state,
        log: &log,
    };

    // Execute
    watch.tick_once(&ShutdownSignal::detached()).expect("tick");

    // Assert
    let wakes: Vec<String> = hub.recent_after(0, 16).into_iter().map(|record| record.text).collect();
    assert!(
        matches!(wakes.as_slice(), [wake] if wake.contains("archon `smith`") && wake.contains("failed")),
        "{wakes:?}"
    );
}

#[test]
fn a_reply_on_the_board_wakes_the_archon_that_started_the_thread() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n");
    let thread = NewThread {
        id: None,
        board_id: BoardId::parse("general").expect("board"),
        author_id: "herald".to_owned(),
        author_role: AuthorRole::Archon,
        title: "Status".to_owned(),
        body: "Opening thread".to_owned(),
        urgency: Urgency::Normal,
        tags: Vec::new(),
        parent_ref: None,
        attachments: Vec::new(),
        created_at: NOW - 200,
    };
    let thread = herdr.divining.with_store(|board| board.post_thread(&thread)).expect("post").summary.id;
    let reply = NewReply::by_operator(thread, "Paint the bikeshed.".to_owned(), NOW - 100);
    drop(herdr.divining.with_store(|board| board.add_reply(&reply)).expect("reply"));

    // Execute
    for now in [NOW, NOW + 600] {
        herdr.with_services(|runner, services| runner.tick(services, now)).expect("tick");
    }

    // Assert
    let start = herdr.take_start("herald").expect("a terminal");
    assert!(start.contains("Paint the bikeshed."), "{start}");
}

#[test]
fn a_hold_is_reported_once_for_as_long_as_it_stays_the_same() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n");
    herdr.runtime_state.set_harness_cooldown("claude", NOW + 600).expect("cooldown");

    // Execute
    let first = herdr.wake("herald", "errand", NOW);
    let second = herdr.with_services(|runner, services| runner.tick(services, NOW + 10)).expect("tick");

    // Assert
    let [(_, RouteOutcome::Held { reason: HoldReason::HarnessCooling, .. })] = first[..] else {
        panic!("{first:?}");
    };
    assert_eq!(second, []);
}

#[test]
fn closing_the_terminal_fails_the_wake_that_runs_in_it_and_none_when_the_archon_rests() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n");
    herdr.wake("herald", "first errand", NOW);
    herdr.end_turn("herald", 1, NOW + 30);
    herdr.report_session("herald", "s1", "");
    herdr.settle(NOW + 40);
    herdr.take_start("herald");

    // Execute
    herdr.mark("herald", "finished");
    let at_rest = herdr.settle(NOW + 50);
    herdr.wake("herald", "second errand", NOW + 100);
    let start = herdr.take_start("herald").expect("a new terminal");
    herdr.mark("herald", "finished");
    let in_a_turn = herdr.settle(NOW + 120);

    // Assert
    assert_eq!(at_rest, []);
    assert!(start.contains("--resume\ns1\n") && start.contains("second errand"), "{start}");
    assert!(
        matches!(settled(&in_a_turn).as_slice(), [("herald", BatchOutcome::Failed, Some(why))] if why.contains("ended before")),
        "{in_a_turn:?}"
    );
}

#[test]
fn an_archon_whose_prompt_changed_gets_a_new_terminal_that_resumes_its_session() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n");
    let prompt = herdr.dir.path.join("herald.md");
    fs::write(&prompt, "Tidy.").expect("prompt");
    herdr.config = machine_config(&format!("[archons.herald]\nprompt_file = \"{}\"\n", prompt.display()));
    herdr.wake("herald", "first errand", NOW);
    herdr.report_session("herald", "s1", "");
    herdr.end_turn("herald", 1, NOW + 30);
    herdr.settle(NOW + 40);
    herdr.take_start("herald");

    // Execute
    fs::write(&prompt, "Write.").expect("prompt");
    herdr.wake("herald", "second errand", NOW + 100);

    // Assert
    let start = herdr.take_start("herald").expect("a new terminal");
    assert!(start.contains("--resume\ns1\n") && start.contains("second errand"), "{start}");
    assert_eq!(herdr.closed(), "herald\n");
}

#[test]
fn a_restarted_archon_terminal_does_not_re_charge_the_previous_terminals_session_cost() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n");
    let prompt = herdr.dir.path.join("herald.md");
    fs::write(&prompt, "Tidy.").expect("prompt");
    herdr.config = machine_config(&format!("[archons.herald]\nprompt_file = \"{}\"\n", prompt.display()));
    herdr.wake("herald", "first errand", NOW);
    herdr.report_session("herald", "s1", "");
    herdr.runtime_state.report_session_cost("herald", 500).expect("cost");
    herdr.end_turn("herald", 1, NOW + 30);
    herdr.settle(NOW + 40);
    herdr.take_start("herald");

    // Execute
    fs::write(&prompt, "Write.").expect("prompt");
    herdr.wake("herald", "second errand", NOW + 100);
    herdr.end_turn("herald", 1, NOW + 130);
    herdr.settle(NOW + 140);

    // Assert
    assert_eq!(herdr.batch("herald").cost_microusd, 0);
}

#[test]
fn a_turn_fails_and_its_terminal_closes_after_twice_the_stall_time_unless_the_operator_types_there() {
    for (typed, turns, is_settled) in [("", 0, true), ("", 1, true), ("look at", 0, false)] {
        // Setup
        let mut herdr = Terminals::of("[archons.herald]\n");
        herdr.wake("herald", "first errand", NOW);
        herdr.show("herald", ("working", turns, NOW), &prompt_box(typed));

        // Execute
        let in_time = herdr.settle(NOW + 20 * 60 - 1);
        let late = herdr.settle(NOW + 20 * 60);

        // Assert
        assert_eq!(in_time, []);
        assert_eq!(!settled(&late).is_empty(), is_settled, "{late:?}");
        assert_eq!(herdr.closed(), if is_settled { "herald\n" } else { "" });
    }
}

#[test]
fn a_turn_that_ends_at_a_usage_limit_cools_the_harness_and_keeps_the_terminal() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n");
    herdr.wake("herald", "first errand", NOW);
    let screen = format!("  ⎿  You've hit your limit · resets 11:59pm (UTC)\n{}", prompt_box(""));
    herdr.show("herald", ("done", 1, NOW + 30), &screen);

    // Execute
    let limited = herdr.settle(NOW + 40);

    // Assert
    assert!(matches!(settled(&limited).as_slice(), [("herald", BatchOutcome::RateLimited, _)]), "{limited:?}");
    let cooldowns = herdr.runtime_state.cooldowns(NOW + 40).expect("cooldowns");
    assert!(matches!(cooldowns.as_slice(), [cooldown] if cooldown.harness == "claude"), "{cooldowns:?}");
    let recorded = StateReader::open(&herdr.dir.path.join("ledger.db")).expect("reader");
    assert_eq!(recorded.usage_limits().expect("limits").len(), 1);
    assert_eq!(herdr.closed(), "");
}

#[test]
fn a_wake_keeps_its_outcome_when_its_usage_limit_cannot_be_stored() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n");
    herdr.wake("herald", "first errand", NOW);
    let batch = running_wake(&herdr.store, "herald").expect("read").expect("a wake");
    let spec = spec_from_config(&herdr.config.archons[0]);
    // The swarm store accepts this time, and the ledger cannot write it as a date.
    let delivery = super::WakeTurnDelivery {
        session_id: None,
        terminal_address: None,
        harness: Some("claude".to_owned()),
        model: None,
        usage: egregore_swarm_core::TurnUsage::default(),
        context_tokens: 0,
        cost_microusd: 0,
        outcome: TurnOutcome::RateLimited,
        error_text: None,
        rate_limit_resets_at: Some(i64::MAX.unsigned_abs()),
    };

    // Execute
    let outcome = herdr.with_services(|runner, services| runner.settle(services, &spec, &batch, &delivery, NOW + 200));

    // Assert
    assert!(matches!(outcome, Ok(RouteOutcome::Dispatched { outcome: BatchOutcome::RateLimited, .. })), "{outcome:?}");
    assert_eq!(herdr.batch("herald").outcome, BatchOutcome::RateLimited);
    assert!(herdr.lines.0.borrow().iter().any(|line| line.contains("record a usage limit")));
}

#[test]
fn a_terminal_that_cannot_be_read_is_logged_once_and_leaves_the_other_archon_its_outcome() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n[archons.scribe]\n");
    herdr.wake("herald", "errand", NOW);
    herdr.wake("scribe", "errand", NOW + 1);
    herdr.mark("herald", "unreadable");
    herdr.end_turn("scribe", 1, NOW + 30);

    // Execute
    let outcomes = [NOW + 40, NOW + 50].map(|now| herdr.settle(now));

    // Assert
    assert_eq!(settled(&outcomes[0]), [("scribe", BatchOutcome::Completed, None)]);
    assert_eq!(outcomes[1], []);
    let lines = herdr.lines.0.borrow();
    assert!(matches!(lines.as_slice(), [line] if line.contains("settle a wake of archon `herald`")), "{lines:?}");
}

#[test]
fn the_terminal_of_an_archon_that_left_the_config_closes_once_its_wake_is_settled() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n[archons.scribe]\n");
    herdr.wake("herald", "errand", NOW);
    herdr.wake("scribe", "errand", NOW + 1);
    herdr.end_turn("scribe", 1, NOW + 2);
    herdr.config = machine_config("[archons.scribe]\n");

    // Execute
    let tick = |herdr: &mut Terminals, now| herdr.with_services(|runner, services| runner.tick(services, now));
    tick(&mut herdr, NOW + 10).expect("tick");
    let in_its_turn = herdr.closed();
    herdr.end_turn("herald", 1, NOW + 20);
    let ended = tick(&mut herdr, NOW + 30).expect("tick");

    // Assert
    assert_eq!(in_its_turn, "");
    assert!(settled(&ended).contains(&("herald", BatchOutcome::Completed, None)), "{ended:?}");
    assert_eq!(herdr.closed(), "herald\n");
}

#[test]
fn a_restarted_daemon_settles_the_wake_of_an_archon_that_left_the_config_and_closes_its_terminal() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n");
    herdr.wake("herald", "errand", NOW);
    herdr.config = machine_config("");
    herdr.runner = runner_in(&herdr.dir, herdr.manual_wakes.clone());

    // Execute
    herdr.end_turn("herald", 1, NOW + 20);
    let ended = herdr.with_services(|runner, services| runner.tick(services, NOW + 30)).expect("tick");

    // Assert
    assert_eq!(settled(&ended), [("herald", BatchOutcome::Completed, None)]);
    assert_eq!(herdr.closed(), "herald\n");
}

#[test]
fn a_wake_counts_as_sent_from_before_it_is_typed_until_the_daemon_gives_up_on_it() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n");
    let path = herdr.dir.path.join("egregore.db");
    herdr.store = SwarmStore::open(&path).expect("store");
    let observer = SwarmStore::open(&path).expect("second connection");
    herdr.wake("herald", "first errand", NOW);
    herdr.end_turn("herald", 1, NOW + 30);
    herdr.settle(NOW + 40);
    herdr.mark("herald", "waits");
    let (quit, dir) = (herdr.runner.shutdown.clone(), herdr.dir.path.clone());

    // Execute
    let typing = thread::spawn(move || {
        while !dir.join("herald/typing").exists() {
            thread::sleep(Duration::from_millis(10));
        }
        let start = observer.recent_batches("herald", 1).expect("batches").remove(0).start;
        quit.request();
        start
    });
    herdr.wake("herald", "second errand", NOW + 100);
    let while_it_is_typed = typing.join().expect("thread");

    // Assert
    assert_eq!(while_it_is_typed, Some(WakeStart { turns: 1, cost_microusd: 0 }));
    let batch = herdr.batch("herald");
    assert_eq!((batch.outcome, batch.start), (BatchOutcome::Running, None));
    assert!(!herdr.runner.waits_for_a_model(), "the wake waits for the terminal");
}

#[test]
fn a_wake_that_waited_resumes_the_session_that_the_operator_started_meanwhile() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n");
    herdr.wake("herald", "first errand", NOW);
    herdr.report_session("herald", "s1", "");
    herdr.end_turn("herald", 1, NOW + 30);
    herdr.settle(NOW + 40);
    herdr.take_start("herald");
    herdr.mark("herald", "waits");
    let (quit, dir) = (herdr.runner.shutdown.clone(), herdr.dir.path.clone());
    let quitting = thread::spawn(move || {
        while !dir.join("herald/typing").exists() {
            thread::sleep(Duration::from_millis(10));
        }
        quit.request();
    });
    herdr.wake("herald", "second errand", NOW + 100);
    quitting.join().expect("thread");
    herdr.runner.shutdown = ShutdownSignal::detached();

    // Execute
    herdr.report_session("herald", "s2", "");
    herdr.mark("herald", "finished");
    herdr.with_services(|runner, services| runner.tick(services, NOW + 110)).expect("tick");

    // Assert
    let start = herdr.take_start("herald").expect("a new terminal");
    assert!(start.contains("--resume\ns2\n") && start.contains("second errand"), "{start}");
}

#[test]
fn opening_the_terminal_of_an_archon_starts_one_that_waits_and_later_finds_it() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n");

    // Execute
    let mut open = |archon: &str| herdr.with_services(|runner, services| runner.open_terminal(services, archon, NOW));
    let (unknown, first, again) = (open("scribe"), open("herald"), open("herald"));

    // Assert
    assert!(unknown.is_err_and(|err| err.to_string().contains("no archon `scribe`")));
    assert_eq!((first.expect("start"), again.expect("find")), (Some("herald".to_owned()), Some("herald".to_owned())));
    let start = herdr.take_start("herald").expect("a terminal");
    assert!(!start.contains("egregore-wake"), "{start}");
    assert!(herdr.store.recent_batches("herald", 1).expect("batches").is_empty());
    assert_eq!(herdr.store.get_agent("herald").expect("read").expect("herald").state, ArchonState::Sleeping);
}

#[test]
fn a_terminal_that_closes_in_a_turn_opens_again_only_once_its_wake_is_settled() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\n");
    herdr.wake("herald", "errand", NOW);
    fs::remove_dir_all(herdr.dir.path.join("herald")).expect("close the terminal");
    let open = |herdr: &mut Terminals, now| {
        herdr.with_services(|runner, services| runner.open_terminal(services, "herald", now)).expect("open")
    };

    // Execute
    let before = open(&mut herdr, NOW + 10);
    let ended = herdr.settle(NOW + 12);
    let after = open(&mut herdr, NOW + 12);

    // Assert
    assert!(matches!(settled(&ended)[..], [("herald", BatchOutcome::Failed, Some(_))]), "{ended:?}");
    assert_eq!((before, after), (None, Some("herald".to_owned())));
}

#[test]
fn a_wake_that_the_operator_asked_for_outlasts_one_of_an_agent_and_waits_while_an_event_wakes_the_archon() {
    // Setup
    let mut herdr = Terminals::of("[archons.herald]\nagent_wakes_per_day = 1\n");
    let (requests, received) = mpsc::channel();
    let hook = herdr.manual_wakes.hook(requests);
    let now = NOW;
    drop(herdr.store.ensure_agent("herald", AgentLifecycle::OnDemand, now).expect("herald"));
    let used_up = NewWakeBatch {
        agent_name: "herald".to_owned(),
        trigger_kind: TriggerKind::Mailbox,
        source: WakeSource::OtherAgent,
        fired_at: now,
        attempt: 1,
    };
    let used_up = herdr.store.start_batch(&used_up).expect("used wake");
    herdr.settle(now + 10);
    assert_ne!(herdr.batch("herald").outcome, BatchOutcome::Running, "{}", used_up.batch_id);

    // Execute
    hook("herald", "operator ask", WakeSource::Exempt).expect("operator");
    hook("herald", "agent nudge", WakeSource::OtherAgent).expect("agent");
    let preserved = herdr.manual_wakes.peek("herald").expect("peek").expect("a wake");
    herdr.manual_wakes.remove("herald").expect("remove");
    let event = NewMailboxItem {
        agent_name: "herald".to_owned(),
        source: "memory".to_owned(),
        dedupe_key: "evt-1".to_owned(),
        priority: MailboxPriority::Waking,
        peer_id: Some("memory".to_owned()),
        peer_role: Some(PeerRole::System),
        thread_id: None,
        reply_channel: None,
        title: "oom".to_owned(),
        body: "stopped".to_owned(),
        payload_json: "{}".to_owned(),
        arrived_at: now,
        next_eligible_at: now,
    };
    drop(herdr.store.enqueue_item(&event).expect("enqueue event"));
    hook("herald", "other archon ask", WakeSource::OtherAgent).expect("agent");
    herdr.with_services(|runner, services| runner.tick(services, now + 1_000)).expect("tick");
    let still_queued = herdr.manual_wakes.peek("herald").expect("peek");

    // Assert
    assert_eq!((preserved.reason.as_str(), preserved.source), ("operator ask", WakeSource::Exempt));
    assert_eq!(still_queued.map(|wake| wake.reason).as_deref(), Some("other archon ask"));
    assert!(herdr.take_start("herald").is_some_and(|start| start.contains("oom")));
    assert_eq!(received.try_iter().count(), 2, "the archons' thread hears of the wakes that wait");
}

fn merged(number: u64) -> ClosedObservation {
    let (title, url) = (format!("Title of {number}"), format!("https://github.com/owner/app/pull/{number}"));
    ClosedObservation { number, ending: PullRequestEnding::Merged, title, url, ended_at: 100 }
}

#[test]
fn ingest_board_events_enqueues_new_replies_and_reconciles_when_agent_replies() {
    // Setup
    let cfg = DaemonConfig::parse("[archons.herald]\n").expect("cfg");
    let swarm_store = SwarmStore::open_in_memory().expect("swarm store");
    drop(swarm_store.ensure_agent("herald", AgentLifecycle::OnDemand, 100).expect("ensure"));
    let divining = DiviningSpecStore::in_memory();

    // Execute: nothing on board yet -> 0 queued
    let empty = ingest_board_events(&swarm_store, &divining, &cfg).expect("empty");
    let thread = divining
        .with_store(|board| {
            board.post_thread(&NewThread {
                id: None,
                board_id: BoardId::parse("general").expect("board"),
                author_id: "herald".to_owned(),
                author_role: AuthorRole::Archon,
                title: "Status".to_owned(),
                body: "Opening thread".to_owned(),
                urgency: Urgency::Normal,
                tags: Vec::new(),
                parent_ref: None,
                attachments: Vec::new(),
                created_at: 100,
            })
        })
        .expect("post");
    drop(
        divining
            .with_store(|board| {
                board.add_reply(&NewReply::by_operator(thread.summary.id.clone(), "Looks good".to_owned(), 200))
            })
            .expect("reply"),
    );
    let first = ingest_board_events(&swarm_store, &divining, &cfg).expect("first");
    let second = ingest_board_events(&swarm_store, &divining, &cfg).expect("second");
    let item = swarm_store.list_pending_items("herald").expect("pending").pop().expect("item");
    let batch = swarm_store
        .start_batch(&NewWakeBatch {
            agent_name: "herald".to_owned(),
            trigger_kind: TriggerKind::Mailbox,
            source: WakeSource::OtherAgent,
            fired_at: 250,
            attempt: 1,
        })
        .expect("batch");
    let _claimed: usize =
        swarm_store.claim_items_for_batch(std::slice::from_ref(&item.id), &batch.batch_id).expect("claim");
    let before_reply =
        reconcile_board_replies(&swarm_store, &divining, "herald", &batch.batch_id, 250, 260).expect("before");
    drop(
        divining
            .with_store(|board| {
                board.add_reply(&NewReply {
                    id: None,
                    thread_id: thread.summary.id.clone(),
                    parent_message_id: None,
                    author_id: "herald".to_owned(),
                    author_role: AuthorRole::Archon,
                    body: "Acknowledged.".to_owned(),
                    created_at: 265,
                })
            })
            .expect("agent reply"),
    );
    let after_reply =
        reconcile_board_replies(&swarm_store, &divining, "herald", &batch.batch_id, 250, 270).expect("after");
    let closed_item = swarm_store.get_mailbox_item(&item.id).expect("get").expect("item");

    // Assert
    assert_eq!(empty, 0);
    assert_eq!(first, 1);
    assert_eq!(second, 0);
    assert_eq!(before_reply, 0);
    assert_eq!(after_reply, 1);
    assert_eq!(closed_item.status, MailboxStatus::Answered);
}

#[test]
fn an_archon_mentioned_through_its_pull_request_on_a_thread_it_started_gets_the_reply_once() {
    // Setup
    let cfg = DaemonConfig::parse("[archons.herald]\n").expect("cfg");
    let store = SwarmStore::open_in_memory().expect("swarm store");
    drop(store.ensure_agent("herald", AgentLifecycle::OnDemand, 100).expect("ensure"));
    let divining = DiviningSpecStore::in_memory();
    let thread = NewThread {
        id: None,
        board_id: BoardId::parse("general").expect("board"),
        author_id: "herald".to_owned(),
        author_role: AuthorRole::Archon,
        title: "Status".to_owned(),
        body: "Opening thread".to_owned(),
        urgency: Urgency::Normal,
        tags: Vec::new(),
        parent_ref: None,
        attachments: Vec::new(),
        created_at: 100,
    };
    let thread = divining.with_store(|board| board.post_thread(&thread)).expect("post").summary.id;
    let reply = NewReply::by_operator(thread.clone(), "@pr-7 rebase this".to_owned(), 200);
    drop(divining.with_store(|board| board.add_reply(&reply)).expect("reply"));
    let mentions = divining.mentions().expect("mentions");

    // Execute
    for mention in &mentions {
        drop(store.enqueue_item(&item_of_letter("herald", &mention.letter, 210)).expect("queue"));
    }
    let from_the_thread = ingest_board_events(&store, &divining, &cfg).expect("ingest");

    // Assert
    let pending = store.list_pending_items("herald").expect("pending");
    assert_eq!(from_the_thread, 0);
    assert!(matches!(pending.as_slice(), [item] if item.thread_id == Some(thread.to_string())), "{pending:?}");
    assert!(pending.iter().all(|item| item.peer_role == Some(PeerRole::Operator)));
    assert!(pending.iter().all(|item| item.body.contains("@pr-7 rebase this")));
    let command = format!("egregore divine reply {thread} \"<text>\"");
    assert!(pending.iter().all(|item| item.reply_channel.as_ref() == Some(&command)), "{pending:?}");
}

#[test]
fn a_mention_wakes_the_archon_once_and_a_name_in_another_agents_reply_does_not() {
    // Setup
    let cfg = DaemonConfig::parse("[archons.herald]\n[archons.scribe]\n").expect("cfg");
    let swarm_store = SwarmStore::open_in_memory().expect("swarm store");
    for archon in ["herald", "scribe"] {
        drop(swarm_store.ensure_agent(archon, AgentLifecycle::OnDemand, 100).expect("ensure"));
    }
    let divining = DiviningSpecStore::in_memory();
    let thread = NewThread {
        id: None,
        board_id: BoardId::parse("general").expect("board"),
        author_id: "herald".to_owned(),
        author_role: AuthorRole::Archon,
        title: "Status".to_owned(),
        body: "Opening thread".to_owned(),
        urgency: Urgency::Normal,
        tags: Vec::new(),
        parent_ref: None,
        attachments: Vec::new(),
        created_at: 100,
    };
    let thread = divining.with_store(|board| board.post_thread(&thread)).expect("post").summary.id;
    let from_servitor = NewReply {
        author_id: "servitor-1".to_owned(),
        author_role: AuthorRole::Servitor,
        ..NewReply::by_operator(thread.clone(), "@scribe read this".to_owned(), 200)
    };
    let from_operator = NewReply::by_operator(thread, "@herald and @scribe, go on".to_owned(), 210);

    // Execute
    drop(divining.with_store(|board| board.add_reply(&from_servitor)).expect("reply"));
    let of_servitor = ingest_board_events(&swarm_store, &divining, &cfg).expect("servitor's");
    drop(divining.with_store(|board| board.add_reply(&from_operator)).expect("reply"));
    let of_operator = ingest_board_events(&swarm_store, &divining, &cfg).expect("operator's");
    let again = ingest_board_events(&swarm_store, &divining, &cfg).expect("again");

    // Assert
    assert_eq!(of_servitor, 1, "only herald, which started the thread, hears the servitor");
    assert_eq!((of_operator, again), (2, 0));
}

#[test]
fn select_persistent_candidate_falls_back_past_cooling_harness_to_ready_slot() {
    // Setup
    let cfg = DaemonConfig::parse(
        r#"
[harnesses.claude]
daytime_slots = 1
nighttime_slots = 1

[harnesses.antigravity]
daytime_slots = 1
nighttime_slots = 1
default_effort = "high"

[archons.herald]

[[role_slots]]
role = "herald"
harness = "claude"
model = "opus"
daytime_slots = 1
nighttime_slots = 1

[[role_slots]]
role = "herald"
harness = "antigravity"
model = "gemini"
effort = "medium"
daytime_slots = 1
nighttime_slots = 1
"#,
    )
    .expect("cfg");
    let state = InMemorySwarmState::new();
    state.set_harness_cooldown("claude", 500).expect("cooldown");

    // Execute
    let selected = select_persistent_candidate(&cfg, "herald", 12, &state, 100).expect("select");

    // Assert
    match selected {
        CandidateSelection::Ready(cand) => {
            assert_eq!(cand.harness, "antigravity");
            assert_eq!(cand.model, "gemini");
            assert_eq!(cand.effort, "medium");
        }
        CandidateSelection::Blocked(_) => panic!("expected fallback candidate to be selected"),
    }
}

#[test]
fn no_candidate_is_ready_while_agents_are_at_their_memory_limit() {
    // Setup
    let cfg = DaemonConfig::parse("[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n[archons.herald]\n")
        .expect("cfg");
    let state = InMemorySwarmState::new();
    let select = |now| select_persistent_candidate(&cfg, "herald", 12, &state, now).expect("select");

    // Execute
    state.set_memory_limit_since(Some(90)).expect("limit");
    let at_limit = [90, 389, 390].map(select);
    state.set_memory_limit_since(None).expect("below");
    let below = select(391);

    // Assert
    let blocked = at_limit.map(|selection| match selection {
        CandidateSelection::Blocked(blocked) => blocked,
        CandidateSelection::Ready(_) => panic!("expected no candidate at the limit"),
    });
    let until = |retry_at| (SlotAvailability::AtMemoryLimit { retry_at }, CooldownState::Ready);
    assert_eq!(blocked, [until(390), until(390), until(690)]);
    assert!(matches!(below, CandidateSelection::Ready(_)));
}

#[test]
fn ingest_factory_events_anchors_at_tail_and_filters_by_repo_and_event_kind() {
    // Setup
    let cfg = DaemonConfig::parse(
        r#"
[archons.watcher]
[archons.watcher.watch.factory]
repos = ["owner/app"]
events = ["pr_merged", "pr_closed"]
priority = "waking"
"#,
    )
    .expect("cfg");
    let swarm_store = SwarmStore::open_in_memory().expect("swarm store");
    drop(swarm_store.ensure_agent("watcher", AgentLifecycle::OnDemand, 100).expect("ensure"));
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let app = RepoId::parse("owner/app").expect("app");
    let other = RepoId::parse("owner/other").expect("other");

    // Record historical PR open+merge before the watcher ever runs.
    drop(
        ledger
            .observe_pull_requests(
                &app,
                &[PullRequestObservation {
                    opened_at: None,
                    title: "Load the manifest".to_owned(),
                    number: 1,
                    issue: Some(IssueId::GitHub(10)),
                    head_sha: "aaa".to_owned(),
                    ci: "passed".to_owned(),
                    ci_run: None,
                    review: None,
                }],
                &[],
                100,
            )
            .expect("historical open"),
    );
    drop(ledger.observe_pull_requests(&app, &[], &[merged(1)], 110).expect("historical merge"));

    // Execute: first call anchors at tail and replays nothing.
    let initial = ingest_factory_events(&swarm_store, &ledger, &cfg, 120).expect("initial");

    // Now open PR 2 in owner/app (unsubscribed event) and PR 3 in owner/other (unsubscribed repo), then merge both.
    drop(
        ledger
            .observe_pull_requests(
                &app,
                &[PullRequestObservation {
                    opened_at: None,
                    title: "Load the manifest".to_owned(),
                    number: 2,
                    issue: Some(IssueId::GitHub(20)),
                    head_sha: "bbb".to_owned(),
                    ci: "passed".to_owned(),
                    ci_run: None,
                    review: None,
                }],
                &[],
                200,
            )
            .expect("open 2"),
    );
    drop(
        ledger
            .observe_pull_requests(
                &other,
                &[PullRequestObservation {
                    opened_at: None,
                    title: "Load the manifest".to_owned(),
                    number: 3,
                    issue: Some(IssueId::GitHub(30)),
                    head_sha: "ccc".to_owned(),
                    ci: "passed".to_owned(),
                    ci_run: None,
                    review: None,
                }],
                &[],
                205,
            )
            .expect("open 3"),
    );
    drop(ledger.observe_pull_requests(&app, &[], &[merged(2)], 210).expect("merge 2"));
    drop(ledger.observe_pull_requests(&other, &[], &[merged(3)], 215).expect("merge 3"));

    let after_merge = ingest_factory_events(&swarm_store, &ledger, &cfg, 220).expect("after merge");
    let after_noop = ingest_factory_events(&swarm_store, &ledger, &cfg, 230).expect("after noop");
    let pending = swarm_store.list_pending_items("watcher").expect("pending");

    // Assert
    assert_eq!(initial, 0, "first ingest anchors at tail without replaying history");
    assert_eq!(after_merge, 1, "only owner/app pr_merged matches subscription");
    assert_eq!(after_noop, 0);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].source, "factory");
    assert_eq!(pending[0].priority, MailboxPriority::Waking);
    assert!(pending[0].title.contains("pr_merged: owner/app PR 2"), "{}", pending[0].title);
    assert!(pending[0].body.contains("new: merged"), "{}", pending[0].body);
}

#[test]
fn the_next_wake_of_an_archon_is_known_only_while_a_time_ends_its_sleep() {
    // Setup
    use egregore_swarm_core::HoldReason;
    use egregore_swarm_daemon::RouteOutcome;

    let next_wakes = NextWakes::default();
    let hook = next_wakes.hook();
    let outcomes = [
        Some(RouteOutcome::Slept { next_check_at: Some(500) }),
        Some(RouteOutcome::Held { reason: HoldReason::AgentBusy, retry_at: 130 }),
        Some(RouteOutcome::Held { reason: HoldReason::Settling, retry_at: 600 }),
        None,
    ];

    // Execute
    let known = outcomes.map(|outcome| {
        next_wakes.record("herald", outcome.as_ref()).expect("record");
        hook("herald").expect("read")
    });

    // Assert
    assert_eq!(known, [Some(500), None, Some(600), None]);
}

#[test]
fn a_change_of_a_pull_request_or_a_run_is_an_event_that_archons_watch_and_others_are_not() {
    // Setup
    use egregore_factory_rules::persistent::FactoryWatchEventConfig;
    use egregore_factory_rules::ports::{Change, ChangeEntry};
    let make_change = |subject: &str, field: &str, old: Option<&str>, new: Option<&str>| Change {
        id: 1,
        at: 100,
        entry: ChangeEntry {
            repo: Some(RepoId::parse("owner/app").expect("repo")),
            subject: subject.to_owned(),
            field: field.to_owned(),
            old: old.map(str::to_owned),
            new: new.map(str::to_owned),
            reason: None,
        },
    };
    // Execute
    let merged = super::classify_factory_change(&make_change("PR 7", "state", Some("open"), Some("merged")));
    let closed = super::classify_factory_change(&make_change("PR 7", "state", Some("open"), Some("closed")));
    let opened = super::classify_factory_change(&make_change("PR 7", "state", None, Some("open")));
    let run_ended = super::classify_factory_change(&make_change("run 3", "outcome", None, Some("passed")));
    let ignored_field = super::classify_factory_change(&make_change("PR 7", "title", None, Some("x")));
    let ignored_subject = super::classify_factory_change(&make_change("Issue 7", "state", None, Some("open")));

    // Assert
    assert_eq!(merged, Some(FactoryWatchEventConfig::PrMerged));
    assert_eq!(closed, Some(FactoryWatchEventConfig::PrClosed));
    assert_eq!(opened, Some(FactoryWatchEventConfig::PrOpened));
    assert_eq!(run_ended, Some(FactoryWatchEventConfig::RunEnded));
    assert_eq!(ignored_field, None);
    assert_eq!(ignored_subject, None);
}

//! Walking-skeleton integration tests verifying Step 6 subsystem boundaries:
//! - Live `SwarmService` (`SwarmObserver`, `LogStream` replay + live push, `DaemonControl`) over UDS
//! - Live `FactoryService` (`GraphViewer`) over UDS
//! - `SqliteLedger` schema v2 drops all 7 retired pure-RAM tables

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc as StdRc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use capnp::capability::Rc;
use egregore_client::{
    decode_log_record, rpc_all_graph_snapshots, rpc_get_thread, rpc_graph_snapshot, rpc_is_harness_in_cooldown,
    rpc_list_graph_projects, rpc_polling_state, rpc_post_thread, rpc_ranked_feed, rpc_recent_logs, rpc_reply,
    rpc_request_shutdown, rpc_set_polling_state, rpc_submit_verdict, rpc_subscribe_logs, rpc_swarm_snapshot,
};
use egregore_contracts::divining_capnp as dc;
use egregore_contracts::factory_capnp as fc;
use egregore_contracts::ids::BoardId;
use egregore_contracts::swarm_capnp as sc;
use egregore_contracts::{
    DaemonPollingState, HARNESS_LABEL, LogBlock, LogRecord, LogTone, SwarmRuntimeState as _, TerminalActivity,
    TerminalInfo,
};
use egregore_divining_domain::{
    AttachmentPayload, AuthorRole, NewAttachment, NewReply, NewThread, NewVerdict, ThreadFilter, Urgency, VerdictKind,
};
use egregore_divining_server::{HeldAnswers, StoreHandle, spawn_divining_uds_server};
use egregore_divining_store::DiviningStore;
use egregore_factory_graph::{CallerViewers, DependencyGraph, GraphRegistry, spawn_factory_uds_server};
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::ports::{Membership, Progress, RelatedIssue};
use egregore_ipc::rpc::connect_uds;
use egregore_swarm_core::InMemorySwarmState;
use egregore_swarm_runtime::daemon_log::LogHub;
use egregore_swarm_runtime::shutdown::ShutdownSignal;
use egregore_swarm_server::{SwarmHandle, spawn_swarm_uds_server};
use rusqlite::Connection;
use tokio::task::LocalSet;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("eg-int-{label}-{}-{n}", std::process::id()))
}

struct RecordingLogSink(StdRc<RefCell<Vec<LogRecord>>>);

impl sc::log_sink::Server for RecordingLogSink {
    async fn on_record(
        self: Rc<Self>,
        params: sc::log_sink::OnRecordParams,
        mut results: sc::log_sink::OnRecordResults,
    ) -> capnp::Result<()> {
        let rec = decode_log_record(params.get()?.get_record()?).map_err(|e| capnp::Error::failed(e.to_string()))?;
        let seq = rec.seq;
        self.0.borrow_mut().push(rec);
        results.get().init_ack().set_acked_seq(seq);
        Ok(())
    }
}

/// Viewers that answer no call, for a server that only its graphs are asked of.
struct NoViewer;

impl fc::work_viewer::Server for NoViewer {}

impl fc::usage_viewer::Server for NoViewer {}

#[tokio::test]
async fn swarm_and_factory_rpc_servers_run_together_over_uds() {
    // Setup
    let dir = temp_dir("rpc");
    let swarm_sock = dir.join("swarm.sock");
    let factory_sock = dir.join("factory.sock");
    let state = InMemorySwarmState::new();
    state.set_harness_cooldown("claude", 500).expect("cooldown");
    let hub = Arc::new(LogHub::new(32));
    hub.publish(LogRecord {
        seq: 0,
        timestamp: "2026-12-19T01:00:00-06:00".to_owned(),
        verb: "pass".to_owned(),
        text: "started".to_owned(),
        sentences: vec!["Pass started.".to_owned()],
        tone: LogTone::Quiet,
        block: LogBlock::PassStart,
        next_pass: None,
    });
    let shutdown = ShutdownSignal::detached();
    let term = TerminalInfo {
        address: "t1".to_owned(),
        name: Some("worker".to_owned()),
        cwd: PathBuf::from("/wt"),
        status_state: "working".to_owned(),
        labels: BTreeMap::from([(HARNESS_LABEL.to_owned(), "claude".to_owned())]),
        activity: TerminalActivity::default(),
    };
    let swarm_handle = SwarmHandle {
        state,
        log_hub: Arc::clone(&hub),
        shutdown: shutdown.clone(),
        list_terminals: Arc::new(move || Ok(vec![term.clone()])),
        ..idle_swarm()
    };
    let graph_snap = DependencyGraph::from_relations(
        "acme/app",
        vec![
            RelatedIssue {
                key: "acme/app#1".to_owned(),
                title: "First".to_owned(),
                status: "Todo".to_owned(),
                progress: Progress::NotStarted,
                membership: Membership::Inside,
                blocked_by: vec![],
                url: None,
            },
            RelatedIssue {
                key: "acme/app#2".to_owned(),
                title: "Second".to_owned(),
                status: "Todo".to_owned(),
                progress: Progress::NotStarted,
                membership: Membership::Inside,
                blocked_by: vec!["acme/app#1".to_owned()],
                url: None,
            },
        ],
    )
    .to_snapshot();
    let registry = GraphRegistry::new();
    registry.update(graph_snap.clone());
    let received = StdRc::new(RefCell::new(Vec::new()));
    let local = LocalSet::new();

    // Execute
    let (snap, recent, cooling, paused, projects, fetched, all_graphs, shutdown_flag) = local
        .run_until(async {
            let swarm_srv = spawn_swarm_uds_server(&swarm_sock, swarm_handle).expect("swarm srv");
            let viewers =
                CallerViewers { work: capnp_rpc::new_client(NoViewer), usage: capnp_rpc::new_client(NoViewer) };
            let factory_srv = spawn_factory_uds_server(&factory_sock, registry, viewers).expect("factory srv");
            let (swarm_svc, swarm_task) = connect_uds::<sc::swarm_service::Client>(&swarm_sock).await.expect("swarm");
            let (factory_svc, factory_task) =
                connect_uds::<fc::factory_service::Client>(&factory_sock).await.expect("factory");

            let snap = rpc_swarm_snapshot(&swarm_svc).await.expect("snapshot");
            let recent = rpc_recent_logs(&swarm_svc, 0, 10).await.expect("recent");
            let cooling = rpc_is_harness_in_cooldown(&swarm_svc, "claude", 200).await.expect("cooling");
            let sink: sc::log_sink::Client = capnp_rpc::new_client(RecordingLogSink(StdRc::clone(&received)));
            rpc_subscribe_logs(&swarm_svc, 0, sink).await.expect("subscribe");
            hub.publish(LogRecord {
                seq: 0,
                timestamp: "2026-12-19T01:00:05-06:00".to_owned(),
                verb: "done".to_owned(),
                text: "done".to_owned(),
                sentences: vec!["Pass complete.".to_owned()],
                tone: LogTone::Quiet,
                block: LogBlock::PassEnd,
                next_pass: None,
            });
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            rpc_set_polling_state(&swarm_svc, DaemonPollingState::Paused, 201).await.expect("pause");
            let paused = rpc_polling_state(&swarm_svc).await.expect("polling");
            rpc_request_shutdown(&swarm_svc).await.expect("shutdown");

            let projects = rpc_list_graph_projects(&factory_svc).await.expect("projects");
            let fetched = rpc_graph_snapshot(&factory_svc, "acme/app").await.expect("graph");
            let all_graphs = rpc_all_graph_snapshots(&factory_svc).await.expect("all graphs");

            drop(swarm_svc);
            drop(factory_svc);
            swarm_task.abort();
            factory_task.abort();
            drop(swarm_task.await);
            drop(factory_task.await);
            factory_srv.shutdown().await;
            swarm_srv.shutdown().await;
            (snap, recent, cooling, paused, projects, fetched, all_graphs, shutdown.requested())
        })
        .await;

    // Assert
    assert_eq!(snap.agents.working, 1);
    assert_eq!(recent.len(), 1);
    assert!(cooling);
    assert_eq!(paused, DaemonPollingState::Paused);
    assert!(shutdown_flag);
    assert_eq!(received.borrow().len(), 2);
    assert_eq!(projects, ["acme/app"]);
    assert_eq!(fetched, Some(graph_snap.clone()));
    assert_eq!(all_graphs, [graph_snap]);
    drop(fs::remove_dir_all(&dir));
}

/// Returns a `swarm` service that runs no agent.
fn idle_swarm() -> SwarmHandle {
    SwarmHandle {
        state: InMemorySwarmState::new(),
        log_hub: Arc::new(LogHub::new(1)),
        shutdown: ShutdownSignal::detached(),
        list_terminals: Arc::new(|| Ok(Vec::new())),
        on_polling_change: None,
        send_terminal: None,
        kill_terminal: None,
        launch_stop: Arc::new(|_| Ok(None)),
        stop_requests: Arc::new(|| Ok(Vec::new())),
        resume_agent: None,
        undo_time: Arc::new(|| std::time::Duration::from_secs(8)),
        log_failure: Arc::new(|_, _| {}),
        now_epoch_secs: Arc::new(|| 200),
        persistent: None,
    }
}

fn thread_with_a_note(board_id: BoardId) -> NewThread {
    NewThread {
        id: None,
        board_id,
        author_id: "servitor-7".to_owned(),
        author_role: AuthorRole::Servitor,
        title: "Read this".to_owned(),
        body: "While you are away".to_owned(),
        urgency: Urgency::Normal,
        parent_ref: None,
        attachments: vec![NewAttachment {
            id: None,
            payload: AttachmentPayload::Note { text: "Note".to_owned(), context: String::new() },
        }],
        tags: Vec::new(),
        created_at: 300,
    }
}

#[tokio::test]
async fn a_paused_daemon_still_serves_new_threads_replies_and_answers() {
    // Setup
    let dir = temp_dir("paused");
    fs::create_dir_all(&dir).expect("temp dir");
    let swarm_sock = dir.join("swarm.sock");
    let divining_sock = dir.join("divining.sock");
    let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("divining store"));

    // Execute
    let (polling, posted, replied, answered, open_feed) = LocalSet::new()
        .run_until(async {
            let swarm_srv = spawn_swarm_uds_server(&swarm_sock, idle_swarm()).expect("swarm srv");
            let held = HeldAnswers::new(store.clone(), || Duration::ZERO, |_| {});
            let divining_srv = spawn_divining_uds_server(&divining_sock, store, held).expect("divining srv");
            let (swarm, swarm_task) = connect_uds::<sc::swarm_service::Client>(&swarm_sock).await.expect("swarm");
            let (board, board_task) =
                connect_uds::<dc::divining_service::Client>(&divining_sock).await.expect("divining");
            rpc_set_polling_state(&swarm, DaemonPollingState::Paused, 201).await.expect("pause");

            let board_id = BoardId::parse("acme-widgets").expect("board id");
            let thread = rpc_post_thread(&board, &thread_with_a_note(board_id)).await.expect("post");
            let id = thread.summary.id.clone();
            let posted = rpc_ranked_feed(&board, None, ThreadFilter::OpenOnly, 310).await.expect("feed");
            let reply = NewReply::by_operator(id.clone(), "Seen".to_owned(), 320);
            rpc_reply(&board, &reply).await.expect("reply");
            let replied = rpc_get_thread(&board, &id).await.expect("thread");
            let verdict = NewVerdict::by_operator(thread.attachments[0].id.clone(), VerdictKind::Ack, 330);
            rpc_submit_verdict(&board, &verdict).await.expect("verdict");
            let answered = rpc_get_thread(&board, &id).await.expect("answered thread");
            let open_feed = rpc_ranked_feed(&board, None, ThreadFilter::OpenOnly, 340).await.expect("feed");
            let polling = rpc_polling_state(&swarm).await.expect("polling");

            drop(swarm);
            drop(board);
            swarm_task.abort();
            board_task.abort();
            drop(swarm_task.await);
            drop(board_task.await);
            divining_srv.shutdown().await;
            swarm_srv.shutdown().await;
            (polling, posted, replied, answered, open_feed)
        })
        .await;

    // Assert
    assert_eq!(polling, DaemonPollingState::Paused);
    assert_eq!(posted.iter().map(|ranked| ranked.summary.title.as_str()).collect::<Vec<_>>(), ["Read this"]);
    assert_eq!(replied.messages.iter().map(|message| message.body.as_str()).collect::<Vec<_>>(), ["Seen"]);
    assert_eq!(answered.attachments[0].verdict.as_ref().map(|v| v.verdict), Some(VerdictKind::Ack));
    assert!(open_feed.is_empty());
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn ledger_migration_v2_drops_all_seven_retired_ram_tables() {
    // Setup
    let dir = temp_dir("ledger-v2");
    fs::create_dir_all(&dir).expect("dir");
    let db = dir.join("egregore.db");
    let retired = [
        "agent_activity",
        "observed_prs",
        "observed_watch",
        "mirror_cursors",
        "held_messages",
        "harness_state",
        "model_cooldowns",
    ];
    {
        let conn = Connection::open(&db).expect("open");
        for table in retired {
            conn.execute_batch(&format!("CREATE TABLE {table} (id INTEGER PRIMARY KEY);")).expect("create");
        }
    }

    // Execute
    let _ledger = SqliteLedger::open(&db).expect("migrate");
    let conn = Connection::open(&db).expect("reopen");
    let tables: BTreeSet<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .expect("stmt")
        .query_map([], |r| r.get::<_, String>(0))
        .expect("rows")
        .map(|r| r.expect("name"))
        .collect();

    // Assert
    for table in retired {
        assert!(!tables.contains(table), "expected {table} to be dropped");
    }
    assert!(tables.contains("runs"));
    assert!(tables.contains("daemon_state"));
    drop(fs::remove_dir_all(&dir));
}

/// Returns the manifest path of each package in the Cargo workspace at `workspace`, by package name.
fn workspace_manifests(workspace: &Path) -> Result<BTreeMap<String, PathBuf>, Box<dyn std::error::Error>> {
    let output = std::process::Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(workspace)
        .output()?;
    if !output.status.success() {
        return Err(format!("cargo metadata failed in {}", workspace.display()).into());
    }
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let packages = metadata["packages"].as_array().ok_or("cargo metadata named no packages")?;
    packages
        .iter()
        .map(|package| {
            let text = |key: &str| package[key].as_str().ok_or_else(|| format!("a package without `{key}`"));
            Ok((text("name")?.to_owned(), PathBuf::from(text("manifest_path")?)))
        })
        .collect()
}

#[test]
fn mutants_policy_classifies_every_workspace_package_without_stale_entries() {
    // Setup
    let root = fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).expect("repository root");
    let manifests: BTreeMap<String, PathBuf> = [root.clone(), root.join("ui")]
        .iter()
        .flat_map(|workspace| workspace_manifests(workspace).expect("packages"))
        .collect();
    let workspace_pkgs: BTreeSet<String> = manifests.keys().cloned().collect();
    let policy_raw = fs::read_to_string(root.join(".cargo/mutants-policy.toml")).expect("read policy");
    let policy: toml::Value = toml::from_str(&policy_raw).expect("parse policy");

    // Execute
    let excluded: BTreeSet<String> = policy["defaults"]["excluded_packages"]
        .as_array()
        .expect("excluded_packages")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    let tracked: BTreeSet<String> = policy["packages"].as_table().expect("packages").keys().cloned().collect();
    let overlap: BTreeSet<String> = excluded.intersection(&tracked).cloned().collect();
    let classified: BTreeSet<String> = excluded.union(&tracked).cloned().collect();
    let missing: BTreeSet<String> = workspace_pkgs.difference(&classified).cloned().collect();
    let stale: BTreeSet<String> = classified.difference(&workspace_pkgs).cloned().collect();
    let subsystem_dirs: BTreeSet<PathBuf> = policy["subsystems"]
        .as_table()
        .expect("subsystems")
        .iter()
        .flat_map(|(subsystem, dirs)| {
            let workspace = if subsystem == "ui" { root.join("ui") } else { root.clone() };
            dirs.as_array()
                .expect("subsystem directories")
                .iter()
                .map(move |dir| workspace.join(dir.as_str().expect("directory")))
        })
        .collect();
    let package_dirs: BTreeSet<PathBuf> =
        manifests.values().filter_map(|manifest| manifest.parent().map(Path::to_path_buf)).collect();
    let outside_subsystems: Vec<&PathBuf> =
        package_dirs.iter().filter(|dir| !subsystem_dirs.iter().any(|subsystem| dir.starts_with(subsystem))).collect();
    let empty_subsystem_dirs: Vec<&PathBuf> =
        subsystem_dirs.iter().filter(|subsystem| !package_dirs.iter().any(|dir| dir.starts_with(subsystem))).collect();

    // Assert
    assert!(overlap.is_empty(), "packages listed in both excluded and tracked: {overlap:?}");
    assert!(missing.is_empty(), "workspace packages missing from .cargo/mutants-policy.toml: {missing:?}");
    assert!(stale.is_empty(), "stale packages in .cargo/mutants-policy.toml: {stale:?}");
    assert!(outside_subsystems.is_empty(), "packages outside every policy subsystem: {outside_subsystems:?}");
    assert!(
        empty_subsystem_dirs.is_empty(),
        "policy subsystem directories without a package: {empty_subsystem_dirs:?}"
    );
}

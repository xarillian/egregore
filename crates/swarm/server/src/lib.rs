#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Cap'n Proto RPC server implementing `SwarmObserver`, `LogStream`, `DaemonControl`, `SwarmControl`,
//! `MailboxIngress`, `ArchonControl`, and per-agent grant attenuation.

mod archon_changes;
mod capabilities;
mod handle;
mod persistent;
mod polling;

pub use capabilities::{
    AgentSwarmIdentity, agent_service_client, daemon_control_client, log_stream_client, service_client,
    spawn_agent_swarm_uds_server, spawn_swarm_uds_server, swarm_control_client, swarm_observer_client,
};
pub use handle::{
    Clock, EndCooldownHook, FailureLog, KillHook, LaunchStopHook, PollingHook, ResumeHook, SendHook, StopRequestLister,
    SwarmHandle, TerminalLister, UndoTime,
};
pub use persistent::{
    ArchonSwarmBackend, CompleteAttachHook, NextWakeHook, PrepareAttachHook, SwarmStoreBackend, WakeTriggerHook,
};

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::rc::Rc as StdRc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use capnp::capability::Rc;
    use egregore_client::{
        decode_log_record, rpc_cancel_alarm, rpc_clear_briefing, rpc_close_mailbox_item, rpc_complete_attach,
        rpc_end_cooldown, rpc_enqueue_mailbox_item, rpc_is_harness_in_cooldown, rpc_list_alarms, rpc_list_archons,
        rpc_polling_state, rpc_prepare_attach, rpc_recent_logs, rpc_request_shutdown, rpc_resume_agent,
        rpc_schedule_alarm, rpc_set_briefing, rpc_set_mute, rpc_set_polling_state, rpc_subscribe_logs,
        rpc_swarm_snapshot, rpc_trigger_wake,
    };
    use egregore_contracts::swarm_capnp as sc;
    use egregore_contracts::{
        AEON_TERMINAL_NAME, Cooldown, DaemonPollingState, Error, HARNESS_LABEL, LogBlock, LogRecord, LogTone,
        SwarmRuntimeState as _, TerminalActivity, TerminalInfo,
    };
    use egregore_ipc::rpc::connect_uds;
    use egregore_swarm_core::{InMemorySwarmState, MuteAction, RpcEnqueueOutcome, RpcMailboxItemRequest};
    use egregore_swarm_runtime::daemon_log::LogHub;
    use egregore_swarm_runtime::shutdown::ShutdownSignal;
    use tokio::task::LocalSet;

    use super::{SwarmHandle, spawn_swarm_uds_server};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_sock(label: &str) -> (PathBuf, PathBuf) {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("eg-swm-{label}-{}-{n}", std::process::id()));
        let sock = dir.join("swarm.sock");
        (dir, sock)
    }

    struct Sink(StdRc<RefCell<Vec<LogRecord>>>);

    impl sc::log_sink::Server for Sink {
        async fn on_record(
            self: Rc<Self>,
            params: sc::log_sink::OnRecordParams,
            mut results: sc::log_sink::OnRecordResults,
        ) -> capnp::Result<()> {
            let rec =
                decode_log_record(params.get()?.get_record()?).map_err(|e| capnp::Error::failed(e.to_string()))?;
            let seq = rec.seq;
            self.0.borrow_mut().push(rec);
            results.get().init_ack().set_acked_seq(seq);
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_snapshot_carries_each_usage_limit_until_the_clock_reaches_its_end() {
        // Setup
        let (dir, sock) = temp_sock("limits");
        let state = InMemorySwarmState::new();
        state.set_harness_cooldown("claude", 200).expect("harness");
        state.set_model_cooldown("claude", "fable", 210).expect("model");
        state.set_aeon_limit("t-aeon", Some("claude"), 200).expect("aeon");
        let aeon = TerminalInfo {
            address: "t-aeon".to_owned(),
            name: Some(AEON_TERMINAL_NAME.to_owned()),
            cwd: PathBuf::from("/"),
            status_state: "done".to_owned(),
            labels: BTreeMap::new(),
            activity: TerminalActivity::default(),
        };
        let clock = Arc::new(AtomicU64::new(199));
        let read = Arc::clone(&clock);
        let handle = SwarmHandle {
            state,
            list_terminals: Arc::new(move || Ok(vec![aeon.clone()])),
            launch_stop: Arc::new(|now| Ok((now < 200).then_some(200))),
            now_epoch_secs: Arc::new(move || read.load(Ordering::Relaxed)),
            ..SwarmHandle::idle()
        };

        // Execute
        let (before, after) = LocalSet::new()
            .run_until(async {
                let server = spawn_swarm_uds_server(&sock, handle).expect("server");
                let (service, task) = connect_uds::<sc::swarm_service::Client>(&sock).await.expect("connect");
                let before = rpc_swarm_snapshot(&service).await.expect("before");
                clock.store(200, Ordering::Relaxed);
                let after = rpc_swarm_snapshot(&service).await.expect("after");
                drop(service);
                task.abort();
                drop(task.await);
                server.shutdown().await;
                (before, after)
            })
            .await;

        // Assert
        let claude = Cooldown { harness: "claude".to_owned(), model: None, until: 200 };
        let fable = Cooldown { harness: "claude".to_owned(), model: Some("fable".to_owned()), until: 210 };
        assert_eq!(before.cooldowns, [claude, fable.clone()]);
        assert_eq!((before.no_agents_until, before.aeon_limit_until), (Some(200), Some(200)));
        assert_eq!(after.cooldowns, [fable]);
        assert_eq!((after.no_agents_until, after.aeon_limit_until), (None, None));
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn a_snapshot_says_since_when_agents_are_at_their_memory_limit_until_they_are_below_it() {
        // Setup
        let (dir, sock) = temp_sock("memory-limit");
        let state = InMemorySwarmState::new();
        state.set_memory_limit_since(Some(70)).expect("limit");
        let handle = SwarmHandle { state: state.clone(), ..SwarmHandle::idle() };

        // Execute
        let (at_limit, below) = LocalSet::new()
            .run_until(async {
                let server = spawn_swarm_uds_server(&sock, handle).expect("server");
                let (service, task) = connect_uds::<sc::swarm_service::Client>(&sock).await.expect("connect");
                let at_limit = rpc_swarm_snapshot(&service).await.expect("at the limit");
                state.set_memory_limit_since(None).expect("below");
                let below = rpc_swarm_snapshot(&service).await.expect("below");
                drop(service);
                task.abort();
                drop(task.await);
                server.shutdown().await;
                (at_limit, below)
            })
            .await;

        // Assert
        assert_eq!((at_limit.memory_limit_since, below.memory_limit_since), (Some(70), None));
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn swarm_uds_serves_snapshot_log_stream_and_daemon_control() {
        // Setup
        let (dir, sock) = temp_sock("all");
        let state = InMemorySwarmState::new();
        state.set_harness_cooldown("claude", 200).expect("cooldown");
        let hub = Arc::new(LogHub::new(16));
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
        let resumed = Arc::new(Mutex::new(Vec::new()));
        let told = Arc::clone(&resumed);
        let term = TerminalInfo {
            address: "t1".to_owned(),
            name: Some("worker".to_owned()),
            cwd: PathBuf::from("/wt"),
            status_state: "working".to_owned(),
            labels: BTreeMap::from([(HARNESS_LABEL.to_owned(), "claude".to_owned())]),
            activity: TerminalActivity::default(),
        };
        let handle = SwarmHandle {
            state,
            log_hub: Arc::clone(&hub),
            shutdown: shutdown.clone(),
            list_terminals: Arc::new(move || Ok(vec![term.clone()])),
            resume_agent: Some(Arc::new(move |agent| {
                told.lock().map_err(|_poisoned| Error::Ipc("resumed poisoned".to_owned()))?.push(agent.to_owned());
                Ok(())
            })),
            now_epoch_secs: Arc::new(|| 150),
            ..SwarmHandle::idle()
        };
        let received = StdRc::new(RefCell::new(Vec::new()));
        let local = LocalSet::new();

        // Execute
        let (snap, recent, cooling, paused, shutdown_after) = local
            .run_until(async {
                let server = spawn_swarm_uds_server(&sock, handle).expect("server");
                let (service, task) = connect_uds::<sc::swarm_service::Client>(&sock).await.expect("connect");

                let snap = rpc_swarm_snapshot(&service).await.expect("snapshot");
                let recent = rpc_recent_logs(&service, 0, 10).await.expect("recent");
                let cooling = rpc_is_harness_in_cooldown(&service, "claude", 150).await.expect("cooling");
                let sink: sc::log_sink::Client = capnp_rpc::new_client(Sink(StdRc::clone(&received)));
                rpc_subscribe_logs(&service, 0, sink).await.expect("subscribe");
                hub.publish(LogRecord {
                    seq: 0,
                    timestamp: "2026-12-19T01:00:05-06:00".to_owned(),
                    verb: "done".to_owned(),
                    text: "complete".to_owned(),
                    sentences: vec!["Pass complete.".to_owned()],
                    tone: LogTone::Quiet,
                    block: LogBlock::PassEnd,
                    next_pass: Some("2026-12-19T01:05:00-06:00".to_owned()),
                });
                tokio::task::yield_now().await;
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;

                rpc_set_polling_state(&service, DaemonPollingState::Paused, 151).await.expect("pause");
                let paused = rpc_polling_state(&service).await.expect("polling");
                rpc_resume_agent(&service, "worker").await.expect("resume");
                rpc_request_shutdown(&service).await.expect("shutdown");

                drop(service);
                task.abort();
                drop(task.await);
                server.shutdown().await;
                (snap, recent, cooling, paused, shutdown.requested())
            })
            .await;

        // Assert
        assert_eq!(snap.agents.working, 1);
        assert_eq!(snap.terminals.len(), 1);
        assert_eq!(recent.len(), 1);
        assert!(cooling);
        assert_eq!(paused, DaemonPollingState::Paused);
        assert_eq!(*resumed.lock().expect("resumed"), ["worker"]);
        assert!(shutdown_after);
        assert_eq!(received.borrow().len(), 2);
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn an_ended_cooldown_requests_a_pass_and_a_socket_without_daemon_control_ends_none() {
        // Setup
        let (dir, sock) = temp_sock("end-cooldown");
        let observer_sock = dir.join("observer.swarm.sock");
        let state = InMemorySwarmState::new();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let hook_asked = Arc::clone(&asked);
        let handle = SwarmHandle {
            state: state.clone(),
            end_cooldown: Some(Arc::new(move |harness| {
                let mut asked = hook_asked.lock().map_err(|_poisoned| Error::Ipc("asked poisoned".to_owned()))?;
                asked.push(harness.to_owned());
                Ok(harness == "claude")
            })),
            ..SwarmHandle::idle()
        };
        let observer = super::AgentSwarmIdentity::archon(
            "delvetown".to_owned(),
            egregore_swarm_core::SwarmGrants::from_capabilities([egregore_swarm_core::SwarmCapability::Observe]),
        );

        // Execute
        let (refused, not_cooling, ended) = LocalSet::new()
            .run_until(async {
                let observed =
                    super::spawn_agent_swarm_uds_server(&observer_sock, handle.clone(), observer).expect("observer");
                let server = spawn_swarm_uds_server(&sock, handle).expect("server");
                let (observing, observing_task) =
                    connect_uds::<sc::swarm_service::Client>(&observer_sock).await.expect("connect observer");
                let (service, task) = connect_uds::<sc::swarm_service::Client>(&sock).await.expect("connect");
                let refused = rpc_end_cooldown(&observing, "claude").await;
                let pi = rpc_end_cooldown(&service, "pi").await.expect("pi");
                let not_cooling = (pi, state.pass_requested().expect("no pass"));
                let claude = rpc_end_cooldown(&service, "claude").await.expect("claude");
                let ended = (claude, state.pass_requested().expect("pass"));
                drop((observing, service));
                for task in [observing_task, task] {
                    task.abort();
                    drop(task.await);
                }
                observed.shutdown().await;
                server.shutdown().await;
                (refused, not_cooling, ended)
            })
            .await;

        // Assert
        assert!(refused.is_err());
        assert_eq!((not_cooling, ended), ((false, false), (true, true)));
        assert_eq!(*asked.lock().expect("asked"), ["pi", "claude"]);
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn per_agent_swarm_socket_enforces_grants_and_pins_self_mailbox_closure() {
        // Setup
        let (dir, observer_sock) = temp_sock("grants");
        let aeon_sock = dir.join("aeon.swarm.sock");
        let db_path = dir.join("egregore.db");
        let store = egregore_swarm_store::SwarmStore::open(&db_path).expect("store");
        drop(
            store
                .ensure_agent("delvetown", egregore_swarm_core::AgentLifecycle::OnDemand, 100)
                .expect("ensure delvetown"),
        );
        drop(store.ensure_agent("aeon", egregore_swarm_core::AgentLifecycle::Resident, 100).expect("ensure aeon"));
        drop(
            store
                .start_batch(&egregore_swarm_store::NewWakeBatch {
                    agent_name: "delvetown".to_owned(),
                    trigger_kind: egregore_swarm_core::TriggerKind::Mailbox,
                    source: egregore_swarm_core::WakeSource::OtherAgent,
                    fired_at: 90_000,
                    attempt: 1,
                })
                .expect("batch"),
        );
        let backend = Arc::new(super::SwarmStoreBackend::new(store));
        let handle =
            SwarmHandle { now_epoch_secs: Arc::new(|| 100_000), persistent: Some(backend), ..SwarmHandle::idle() };
        let observer_identity = super::AgentSwarmIdentity::archon(
            "delvetown".to_owned(),
            egregore_swarm_core::SwarmGrants::from_capabilities([egregore_swarm_core::SwarmCapability::Observe]),
        );
        let aeon_identity = super::AgentSwarmIdentity::aeon();
        let local = LocalSet::new();

        // Execute
        let (
            observer_snap,
            observer_list,
            observer_daemon_err,
            observer_enqueue_err,
            observer_brief_err,
            observer_self_alarm,
            observer_other_alarm_err,
            observer_alarm_list_len,
            observer_alarm_cancelled,
            aeon_enqueue,
            aeon_enqueue_empty_fields,
            observer_self_close,
            observer_other_close_err,
            aeon_cross_close,
            state_while_attached,
            state_after_detach,
        ) = local
            .run_until(async {
                let obs_srv = super::spawn_agent_swarm_uds_server(&observer_sock, handle.clone(), observer_identity)
                    .expect("obs");
                let aeon_srv = super::spawn_agent_swarm_uds_server(&aeon_sock, handle, aeon_identity).expect("aeon");
                let (obs_svc, obs_task) =
                    connect_uds::<sc::swarm_service::Client>(&observer_sock).await.expect("connect obs");
                let (aeon_svc, aeon_task) =
                    connect_uds::<sc::swarm_service::Client>(&aeon_sock).await.expect("connect aeon");

                let observer_snap = rpc_swarm_snapshot(&obs_svc).await;
                let observer_list = rpc_list_archons(&obs_svc).await;
                let observer_daemon_err = rpc_request_shutdown(&obs_svc).await;
                let req = RpcMailboxItemRequest {
                    agent_name: "delvetown".to_owned(),
                    source: "sensor".to_owned(),
                    dedupe_key: "evt-1".to_owned(),
                    priority: egregore_swarm_core::MailboxPriority::Waking,
                    peer_id: Some("xarillian".to_owned()),
                    peer_role: Some(egregore_swarm_core::PeerRole::Operator),
                    thread_id: Some("thr-1".to_owned()),
                    reply_channel: None,
                    title: "Ping".to_owned(),
                    body: "Hello".to_owned(),
                    payload_json: "{}".to_owned(),
                    arrived_at: 100_000,
                };
                let observer_enqueue_err = rpc_enqueue_mailbox_item(&obs_svc, &req).await;
                let observer_brief_err = rpc_set_briefing(&obs_svc, "delvetown", "focus", "stay sharp", None).await;
                let observer_self_alarm =
                    rpc_schedule_alarm(&obs_svc, "", 120_000, "recheck build").await.expect("self alarm");
                let observer_other_alarm_err = rpc_schedule_alarm(&obs_svc, "aeon", 120_000, "forged alarm").await;
                let observer_alarm_list_len = rpc_list_alarms(&obs_svc, "").await.expect("list own alarms").len();
                let observer_alarm_cancelled =
                    rpc_cancel_alarm(&obs_svc, "", &observer_self_alarm.id).await.expect("cancel own alarm");

                let aeon_enqueue = rpc_enqueue_mailbox_item(&aeon_svc, &req).await.expect("aeon enqueue");
                let req2 = RpcMailboxItemRequest {
                    dedupe_key: "evt-2".to_owned(),
                    peer_id: None,
                    peer_role: None,
                    thread_id: None,
                    ..req
                };
                let aeon_enqueue_empty_fields =
                    rpc_enqueue_mailbox_item(&aeon_svc, &req2).await.expect("aeon enqueue 2");
                let observer_self_close = rpc_close_mailbox_item(
                    &obs_svc,
                    "",
                    &aeon_enqueue.1,
                    egregore_swarm_core::ItemClosure::Dismissed,
                    "not relevant",
                )
                .await;
                let observer_other_close_err = rpc_close_mailbox_item(
                    &obs_svc,
                    "aeon",
                    &aeon_enqueue.1,
                    egregore_swarm_core::ItemClosure::Dismissed,
                    "forged",
                )
                .await;
                let aeon_cross_close = rpc_close_mailbox_item(
                    &aeon_svc,
                    "delvetown",
                    &aeon_enqueue_empty_fields.1,
                    egregore_swarm_core::ItemClosure::Dismissed,
                    "triage",
                )
                .await;

                let inspect = egregore_swarm_store::SwarmStore::open(&db_path).expect("inspect");
                rpc_set_briefing(&aeon_svc, "delvetown", "focus", "stay sharp", None).await.expect("set brief");
                assert_eq!(inspect.list_active_briefings("delvetown", 100_000).expect("b1").len(), 1);
                rpc_clear_briefing(&aeon_svc, "delvetown", "focus").await.expect("clear brief");
                assert!(inspect.list_active_briefings("delvetown", 100_000).expect("b2").is_empty());

                rpc_set_mute(&aeon_svc, "delvetown", "noisy", MuteAction::Mute, "spam").await.expect("mute");
                assert_eq!(inspect.list_muted_peers("delvetown").expect("q1").len(), 1);
                rpc_set_mute(&aeon_svc, "delvetown", "noisy", MuteAction::Unmute, "").await.expect("unmute");
                assert!(inspect.list_muted_peers("delvetown").expect("q2").is_empty());

                drop(rpc_prepare_attach(&aeon_svc, "delvetown").await.expect("attach"));
                let list_attached = rpc_list_archons(&aeon_svc).await.expect("list attached");
                let state_while_attached =
                    list_attached.iter().find(|a| a.name == "delvetown").map(|a| a.state.clone()).unwrap_or_default();
                rpc_complete_attach(&aeon_svc, "delvetown").await.expect("complete attach");
                let list_detached = rpc_list_archons(&aeon_svc).await.expect("list detached");
                let state_after_detach =
                    list_detached.iter().find(|a| a.name == "delvetown").map(|a| a.state.clone()).unwrap_or_default();
                let unknown_brief = rpc_set_briefing(&aeon_svc, "ghost", "focus", "nope", None).await;

                drop(obs_svc);
                drop(aeon_svc);
                obs_task.abort();
                aeon_task.abort();
                drop(obs_task.await);
                drop(aeon_task.await);
                obs_srv.shutdown().await;
                aeon_srv.shutdown().await;
                assert!(unknown_brief.is_err());
                (
                    observer_snap,
                    observer_list,
                    observer_daemon_err,
                    observer_enqueue_err,
                    observer_brief_err,
                    observer_self_alarm,
                    observer_other_alarm_err,
                    observer_alarm_list_len,
                    observer_alarm_cancelled,
                    aeon_enqueue,
                    aeon_enqueue_empty_fields,
                    observer_self_close,
                    observer_other_close_err,
                    aeon_cross_close,
                    state_while_attached,
                    state_after_detach,
                )
            })
            .await;

        // Assert
        assert!(observer_snap.is_ok());
        let agents = observer_list.expect("list");
        assert_eq!(agents.len(), 2);
        let delvetown_summary = agents.iter().find(|a| a.name == "delvetown").expect("delvetown");
        assert_eq!(delvetown_summary.wakes_today, 1);
        assert!(observer_daemon_err.is_err());
        assert!(observer_enqueue_err.is_err());
        assert!(observer_brief_err.is_err());
        assert_eq!(observer_self_alarm.agent_name, "delvetown");
        assert_eq!(observer_self_alarm.created_by, "delvetown");
        assert!(observer_other_alarm_err.is_err());
        assert_eq!(observer_alarm_list_len, 1);
        assert!(observer_alarm_cancelled);
        assert_eq!(aeon_enqueue.0, RpcEnqueueOutcome::Queued);
        assert!(observer_self_close.is_ok());
        assert!(observer_other_close_err.is_err());
        assert!(aeon_cross_close.is_ok());
        assert_eq!(state_while_attached, "attached");
        assert_eq!(state_after_detach, "sleeping");
        let inspect = egregore_swarm_store::SwarmStore::open(&db_path).expect("inspect final");
        let item1 = inspect.get_mailbox_item(&aeon_enqueue.1).expect("item1").expect("present");
        assert_eq!(item1.status, egregore_swarm_core::MailboxStatus::Dismissed);
        assert_eq!(item1.peer_id.as_deref(), Some("aeon"), "agent socket must pin sender peer_id");
        assert_eq!(
            item1.peer_role,
            Some(egregore_swarm_core::PeerRole::Archon),
            "agent socket must not allow forging operator peer_role"
        );
        let item2 = inspect.get_mailbox_item(&aeon_enqueue_empty_fields.1).expect("item2").expect("present");
        assert_eq!(item2.status, egregore_swarm_core::MailboxStatus::Dismissed);
        assert_eq!(item2.peer_id.as_deref(), Some("aeon"));
        assert_eq!(item2.peer_role, Some(egregore_swarm_core::PeerRole::Archon));
        assert_eq!(item2.thread_id, None);
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn empty_grant_socket_denies_list_and_cross_close_missing_alarm_returns_false_and_wake_invokes_hook() {
        // Setup
        let (dir, empty_sock) = temp_sock("empty-grants-and-hooks");
        let aeon_sock = dir.join("aeon.swarm.sock");
        let db_path = dir.join("egregore.db");
        let store = egregore_swarm_store::SwarmStore::open(&db_path).expect("open store");
        drop(store.ensure_agent("delvetown", egregore_swarm_core::AgentLifecycle::OnDemand, 100).expect("delvetown"));
        drop(store.ensure_agent("aeon", egregore_swarm_core::AgentLifecycle::Resident, 100).expect("aeon"));
        let wake_log = Arc::new(std::sync::Mutex::new(Vec::<(String, String, egregore_swarm_core::WakeSource)>::new()));
        let wake_log_hook = Arc::clone(&wake_log);
        let backend =
            Arc::new(super::SwarmStoreBackend::new(store).with_wake_hook(Arc::new(move |agent, reason, source| {
                wake_log_hook.lock().map_err(|err| egregore_contracts::Error::Config(err.to_string()))?.push((
                    agent.to_owned(),
                    reason.to_owned(),
                    source,
                ));
                Ok(())
            })));
        let handle =
            SwarmHandle { now_epoch_secs: Arc::new(|| 100_000), persistent: Some(backend), ..SwarmHandle::idle() };
        let empty_identity =
            super::AgentSwarmIdentity::archon("delvetown".to_owned(), egregore_swarm_core::SwarmGrants::default());
        let aeon_identity = super::AgentSwarmIdentity::aeon();
        let op_sock = dir.join("operator.swarm.sock");
        let local = LocalSet::new();

        // Execute
        let (empty_list_err, aeon_item_id, cross_close_err, missing_alarm_cancelled) = local
            .run_until(async {
                let empty_srv = super::spawn_agent_swarm_uds_server(&empty_sock, handle.clone(), empty_identity)
                    .expect("empty srv");
                let aeon_srv =
                    super::spawn_agent_swarm_uds_server(&aeon_sock, handle.clone(), aeon_identity).expect("aeon srv");
                let op_srv = super::spawn_swarm_uds_server(&op_sock, handle).expect("op srv");
                let (empty_svc, empty_task) =
                    connect_uds::<sc::swarm_service::Client>(&empty_sock).await.expect("connect empty");
                let (aeon_svc, aeon_task) =
                    connect_uds::<sc::swarm_service::Client>(&aeon_sock).await.expect("connect aeon");
                let (op_svc, op_task) = connect_uds::<sc::swarm_service::Client>(&op_sock).await.expect("connect op");

                let empty_list_err = rpc_list_archons(&empty_svc).await;
                let aeon_item = rpc_enqueue_mailbox_item(
                    &aeon_svc,
                    &RpcMailboxItemRequest {
                        agent_name: "aeon".to_owned(),
                        source: "sensor".to_owned(),
                        dedupe_key: "aeon-evt-1".to_owned(),
                        priority: egregore_swarm_core::MailboxPriority::Waking,
                        peer_id: None,
                        peer_role: None,
                        thread_id: None,
                        reply_channel: None,
                        title: "Aeon work".to_owned(),
                        body: "Owned by aeon".to_owned(),
                        payload_json: "{}".to_owned(),
                        arrived_at: 100_000,
                    },
                )
                .await
                .expect("enqueue aeon item");
                let cross_close_err = rpc_close_mailbox_item(
                    &empty_svc,
                    "aeon",
                    &aeon_item.1,
                    egregore_swarm_core::ItemClosure::Dismissed,
                    "unauthorized",
                )
                .await;
                let missing_alarm_cancelled =
                    rpc_cancel_alarm(&empty_svc, "", "alm-nonexistent").await.expect("cancel missing");
                rpc_trigger_wake(&aeon_svc, "delvetown", "cross archon").await.expect("trigger cross");
                rpc_trigger_wake(&aeon_svc, "aeon", "self wake").await.expect("trigger self");
                rpc_trigger_wake(&op_svc, "delvetown", "operator wake").await.expect("trigger op");

                drop(empty_svc);
                drop(aeon_svc);
                drop(op_svc);
                empty_task.abort();
                aeon_task.abort();
                op_task.abort();
                drop(empty_task.await);
                drop(aeon_task.await);
                drop(op_task.await);
                empty_srv.shutdown().await;
                aeon_srv.shutdown().await;
                op_srv.shutdown().await;
                (empty_list_err, aeon_item.1, cross_close_err, missing_alarm_cancelled)
            })
            .await;

        // Assert
        assert!(empty_list_err.is_err(), "empty grants must deny list_archons");
        assert!(cross_close_err.is_err(), "archon without swarm_control must not close another archon's real item");
        assert!(!missing_alarm_cancelled, "cancelling a nonexistent alarm must return false");
        let inspect = egregore_swarm_store::SwarmStore::open(&db_path).expect("inspect");
        let still_pending = inspect.get_mailbox_item(&aeon_item_id).expect("get").expect("present");
        assert_eq!(still_pending.status, egregore_swarm_core::MailboxStatus::Pending);
        assert_eq!(
            *wake_log.lock().expect("wake log"),
            vec![
                ("delvetown".to_owned(), "cross archon".to_owned(), egregore_swarm_core::WakeSource::OtherAgent),
                ("aeon".to_owned(), "self wake".to_owned(), egregore_swarm_core::WakeSource::Exempt),
                ("delvetown".to_owned(), "operator wake".to_owned(), egregore_swarm_core::WakeSource::Exempt),
            ]
        );
        drop(fs::remove_dir_all(&dir));
    }
}

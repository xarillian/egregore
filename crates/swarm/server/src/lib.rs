#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Cap'n Proto RPC server implementing `SwarmObserver`, `LogStream`, `DaemonControl`, and `SwarmControl`.

mod capabilities;
mod client;
mod handle;
mod wire;

pub use capabilities::{
    daemon_control_client, log_stream_client, service_client, spawn_swarm_uds_server, swarm_control_client,
    swarm_observer_client,
};
pub use client::{
    SwarmSnapshot, decode_log_record, rpc_agent_activity, rpc_held_messages, rpc_is_harness_in_cooldown,
    rpc_is_model_in_cooldown, rpc_polling_state, rpc_recent_logs, rpc_request_shutdown, rpc_set_polling_state,
    rpc_subscribe_logs, rpc_swarm_snapshot,
};
pub use handle::{Clock, KillHook, LaunchStopHook, PollingHook, SendHook, SwarmHandle, TerminalLister};

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::rc::Rc as StdRc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use capnp::capability::Rc;
    use egregore_contracts::swarm_capnp as sc;
    use egregore_contracts::{
        AEON_TERMINAL_NAME, Cooldown, DaemonPollingState, HARNESS_LABEL, LogBlock, LogRecord, LogTone,
        SwarmRuntimeState as _, TerminalActivity, TerminalInfo,
    };
    use egregore_ipc::rpc::connect_uds;
    use egregore_swarm_core::InMemorySwarmState;
    use egregore_swarm_runtime::daemon_log::LogHub;
    use egregore_swarm_runtime::shutdown::ShutdownSignal;
    use tokio::task::LocalSet;

    use super::{
        SwarmHandle, decode_log_record, rpc_is_harness_in_cooldown, rpc_polling_state, rpc_recent_logs,
        rpc_request_shutdown, rpc_set_polling_state, rpc_subscribe_logs, rpc_swarm_snapshot, spawn_swarm_uds_server,
    };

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
        state.set_aeon_limit("t-aeon", 200).expect("aeon");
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
            log_hub: Arc::new(LogHub::new(1)),
            shutdown: ShutdownSignal::detached(),
            list_terminals: Arc::new(move || Ok(vec![aeon.clone()])),
            on_polling_change: None,
            send_terminal: None,
            kill_terminal: None,
            launch_stop: Arc::new(|now| Ok((now < 200).then_some(200))),
            now_epoch_secs: Arc::new(move || read.load(Ordering::Relaxed)),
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
            on_polling_change: None,
            send_terminal: None,
            kill_terminal: None,
            launch_stop: Arc::new(|_| Ok(None)),
            now_epoch_secs: Arc::new(|| 150),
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
        assert!(shutdown_after);
        assert_eq!(received.borrow().len(), 2);
        drop(fs::remove_dir_all(&dir));
    }
}

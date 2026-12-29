//! End-to-end integration tests for persistent agents: multi-agent anti-storm pacing,
//! operator bypass, `WarmWorkerPool` proactive context-handoff rotation, and `SwarmGrants` RPC attenuation.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use egregore_client::{
    rpc_cancel_alarm, rpc_enqueue_mailbox_item, rpc_list_alarms, rpc_list_archons, rpc_schedule_alarm,
    rpc_set_briefing, rpc_set_mute,
};
use egregore_config::DaemonConfig;
use egregore_contracts::ContextLimit;
use egregore_contracts::swarm_capnp as sc;
use egregore_contracts::{Result, SwarmRuntimeState};
use egregore_harness_core::HarnessKind;
use egregore_harness_core::stdio::{TurnOutcome, TurnUsage};
use egregore_ipc::rpc::connect_uds;
use egregore_swarm_core::{
    ArchonSpec, ArchonState, BatchOutcome, CooldownState, HoldReason, InMemorySwarmState, ItemClosure, MailboxPriority,
    MuteAction, PeerRole, RpcEnqueueOutcome, RpcMailboxItemRequest, SlotAvailability, SwarmCapability, SwarmGrants,
    TriggerKind,
};
use egregore_swarm_daemon::{RouteOutcome, WakeRouter, WakeTurnDelivery, WakeTurnExecutor, sync_archon_registry};
use egregore_swarm_runtime::daemon_log::LogHub;
use egregore_swarm_runtime::shutdown::ShutdownSignal;
use egregore_swarm_runtime::worker_pool::{WarmWorkerPool, WorkerSpawnConfig};
use egregore_swarm_server::{
    AgentSwarmIdentity, SwarmHandle, SwarmStoreBackend, spawn_agent_swarm_uds_server, spawn_swarm_uds_server,
};
use egregore_swarm_store::{NewMailboxItem, SwarmStore};
use egregore_test_support::{temp_socket_dir, write_executable};
use jiff::tz::TimeZone;

struct PeerEchoExecutor<'a> {
    store: &'a SwarmStore,
}

impl WakeTurnExecutor for PeerEchoExecutor<'_> {
    fn check_availability(
        &self,
        _spec: &ArchonSpec,
        _runtime_state: &dyn SwarmRuntimeState,
        _now_secs: u64,
    ) -> Result<(SlotAvailability, CooldownState)> {
        Ok((SlotAvailability::Open, CooldownState::Ready))
    }

    fn execute(
        &mut self,
        spec: &ArchonSpec,
        _envelope: &str,
        _active_session_id: Option<&str>,
        now_secs: u64,
    ) -> Result<WakeTurnDelivery> {
        // Close every item in the current batch as Answered so pairwise pacing advances.
        if let Some(batch) = self.store.recent_batches(&spec.name, 1)?.first() {
            for item in self.store.list_items_for_batch(&batch.batch_id)? {
                drop(self.store.close_item(&spec.name, &item.id, ItemClosure::Answered, "replied", now_secs)?);
            }
        }
        Ok(WakeTurnDelivery {
            session_id: Some(format!("sess-{}", spec.name)),
            terminal_address: None,
            harness: Some("claude".to_owned()),
            model: Some("sonnet".to_owned()),
            usage: TurnUsage {
                input_tokens: 400,
                cache_creation_tokens: 0,
                cache_read_tokens: 200,
                output_tokens: 50,
                thinking_tokens: 0,
            },
            context_tokens: 650,
            cost_microusd: 10,
            outcome: TurnOutcome::Success,
            error_text: None,
            rate_limit_resets_at: None,
            allowance: Vec::new(),
            handoff_captured: None,
        })
    }
}

fn two_agent_config() -> Result<DaemonConfig> {
    DaemonConfig::parse(
        r#"
[harnesses.claude]
daytime_slots = 2
nighttime_slots = 2

[archons.alpha]
lifecycle = "on_demand"
sandbox = "workspace"

[archons.alpha.wake]
settle_secs = 0
max_wait_secs = 60
pairwise_base_secs = 1200
pairwise_reset_secs = 21600

[archons.beta]
lifecycle = "on_demand"
sandbox = "workspace"

[archons.beta.wake]
settle_secs = 0
max_wait_secs = 60
pairwise_base_secs = 1200
pairwise_reset_secs = 21600

[[role_slots]]
role = "alpha"
harness = "claude"
model = "sonnet"
daytime_slots = 1
nighttime_slots = 1

[[role_slots]]
role = "beta"
harness = "claude"
model = "sonnet"
daytime_slots = 1
nighttime_slots = 1
"#,
    )
}

#[test]
fn multi_agent_pairwise_pacing_backs_off_exponentially_while_operator_bypasses() {
    // Setup
    let cfg = two_agent_config().expect("two-agent config");
    let store = SwarmStore::open_in_memory().expect("store");
    let specs = sync_archon_registry(&store, &cfg, 10_000, &TimeZone::UTC).expect("sync");
    let alpha = &specs[0];
    let state = InMemorySwarmState::new();
    let mut router = WakeRouter::new(TimeZone::UTC);
    let mut exec = PeerEchoExecutor { store: &store };

    let send_from_beta = |key: &str, ts: u64| {
        drop(
            store
                .enqueue_item(&NewMailboxItem {
                    agent_name: "alpha".to_owned(),
                    source: "divining".to_owned(),
                    dedupe_key: key.to_owned(),
                    priority: MailboxPriority::Waking,
                    peer_id: Some("beta".to_owned()),
                    peer_role: Some(PeerRole::Archon),
                    thread_id: Some("thr-storm".to_owned()),
                    reply_channel: Some("egregore divine reply thr-storm \"...\"".to_owned()),
                    title: "Peer ping".to_owned(),
                    body: "Continuing debate".to_owned(),
                    payload_json: "{}".to_owned(),
                    arrived_at: ts,
                    next_eligible_at: ts,
                })
                .expect("enqueue peer"),
        );
    };

    // Execute: 1st reply from alpha to beta sets 1200s (20m) backoff.
    send_from_beta("turn-1", 10_000);
    let r1 = router.route_agent(&store, alpha, &state, &mut exec, None, 10_000).expect("r1");

    // 2nd message 5m later is held by pairwise pacing until 11_200.
    send_from_beta("turn-2", 10_300);
    let r2_held = router.route_agent(&store, alpha, &state, &mut exec, None, 10_300).expect("r2 held");

    // Operator reply on the same thread bypasses pacing immediately.
    drop(
        store
            .enqueue_item(&NewMailboxItem {
                agent_name: "alpha".to_owned(),
                source: "divining".to_owned(),
                dedupe_key: "op-interject".to_owned(),
                priority: MailboxPriority::Waking,
                peer_id: Some("xarillian".to_owned()),
                peer_role: Some(PeerRole::Operator),
                thread_id: Some("thr-storm".to_owned()),
                reply_channel: Some("egregore divine reply thr-storm \"...\"".to_owned()),
                title: "Operator note".to_owned(),
                body: "Pause this thread".to_owned(),
                payload_json: "{}".to_owned(),
                arrived_at: 10_400,
                next_eligible_at: 10_400,
            })
            .expect("enqueue op"),
    );
    let r_op = router.route_agent(&store, alpha, &state, &mut exec, None, 10_400).expect("op wake");

    // Once 20m elapses (at 11_200), turn-2 wakes alpha and sets 2400s (40m) backoff.
    let r2_wake = router.route_agent(&store, alpha, &state, &mut exec, None, 11_200).expect("r2 wake");
    send_from_beta("turn-3", 12_500);
    let r3_held = router.route_agent(&store, alpha, &state, &mut exec, None, 12_500).expect("r3 held");

    // Assert
    assert!(matches!(
        r1,
        RouteOutcome::Dispatched { trigger: TriggerKind::Mailbox, outcome: BatchOutcome::Completed, .. }
    ));
    assert_eq!(r2_held, RouteOutcome::Held { reason: HoldReason::Paced, retry_at: 11_200 });
    assert!(matches!(
        r_op,
        RouteOutcome::Dispatched { trigger: TriggerKind::Mailbox, outcome: BatchOutcome::Completed, .. }
    ));
    assert!(matches!(
        r2_wake,
        RouteOutcome::Dispatched { trigger: TriggerKind::Mailbox, outcome: BatchOutcome::Completed, .. }
    ));
    assert_eq!(r3_held, RouteOutcome::Held { reason: HoldReason::Paced, retry_at: 13_600 });
}

struct RealPoolExecutor<'a> {
    store: &'a SwarmStore,
    pool: &'a mut WarmWorkerPool,
    rt: &'a tokio::runtime::Runtime,
    script: PathBuf,
    cwd: PathBuf,
    captured_envelopes: Vec<String>,
}

impl WakeTurnExecutor for RealPoolExecutor<'_> {
    fn check_availability(
        &self,
        _spec: &ArchonSpec,
        _runtime_state: &dyn SwarmRuntimeState,
        _now_secs: u64,
    ) -> Result<(SlotAvailability, CooldownState)> {
        Ok((SlotAvailability::Open, CooldownState::Ready))
    }

    fn execute(
        &mut self,
        spec: &ArchonSpec,
        envelope: &str,
        _active_session_id: Option<&str>,
        now_secs: u64,
    ) -> Result<WakeTurnDelivery> {
        self.captured_envelopes.push(envelope.to_owned());
        let spawn = WorkerSpawnConfig {
            agent_name: spec.name.clone(),
            harness: HarnessKind::Claude,
            model: "sonnet".to_owned(),
            scope: Vec::new(),
            argv: vec![self.script.display().to_string()],
            cwd: self.cwd.clone(),
            env: BTreeMap::new(),
            idle_ttl_secs: spec.idle_ttl_secs,
            stall_after: Duration::from_secs(10),
            context_limit: ContextLimit::Default,
        };
        let out = self.rt.block_on(self.pool.run_turn(&spawn, envelope, now_secs))?;
        if let Some(batch) = self.store.recent_batches(&spec.name, 1)?.first() {
            for item in self.store.list_items_for_batch(&batch.batch_id)? {
                drop(self.store.close_item(&spec.name, &item.id, ItemClosure::Answered, "handled", now_secs)?);
            }
        }
        Ok(WakeTurnDelivery {
            session_id: out.session_id,
            terminal_address: None,
            harness: Some("claude".to_owned()),
            model: Some("sonnet".to_owned()),
            usage: out.usage,
            context_tokens: out.context_tokens,
            cost_microusd: out.cost_microusd,
            outcome: out.outcome,
            error_text: out.error_text,
            rate_limit_resets_at: out.rate_limit_resets_at,
            allowance: out.allowance,
            handoff_captured: out.handoff_captured,
        })
    }
}

fn write_handoff_fake_worker(dir: &Path) -> Result<PathBuf> {
    let script = dir.join("fake-handoff-worker.sh");
    let body = "#!/bin/sh\n\
        printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-rot-1\"}'\n\
        while IFS= read -r line; do\n\
          case \"$line\" in\n\
            *\"Context budget reached\"*)\n\
              printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"session_id\":\"sess-rot-1\",\"result\":\"State: watching PR 476; discarded: old lint logs.\",\"total_cost_usd\":0.002,\"usage\":{\"input_tokens\":100,\"output_tokens\":20}}'\n\
              ;;\n\
            *)\n\
              printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"session_id\":\"sess-rot-1\",\"result\":\"Processed wake\",\"total_cost_usd\":0.01,\"usage\":{\"input_tokens\":400000,\"output_tokens\":50}}'\n\
              ;;\n\
          esac\n\
        done\n";
    write_executable(&script, body)?;
    Ok(script)
}

#[test]
fn warm_worker_pool_and_wake_router_persist_handoff_note_and_deliver_it_after_rotation() {
    // Setup
    let dir = std::env::temp_dir().join(format!("egregore-it-handoff-{}", std::process::id()));
    drop(fs::remove_dir_all(&dir));
    fs::create_dir_all(&dir).expect("dir");
    let script = write_handoff_fake_worker(&dir).expect("write script");
    let cfg = two_agent_config().expect("two-agent config");
    let store = SwarmStore::open_in_memory().expect("store");
    let specs = sync_archon_registry(&store, &cfg, 5_000, &TimeZone::UTC).expect("sync");
    let alpha = &specs[0];
    let state = InMemorySwarmState::new();
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("rt");
    let mut pool = WarmWorkerPool::new();
    let mut router = WakeRouter::new(TimeZone::UTC);
    let mut exec = RealPoolExecutor {
        store: &store,
        pool: &mut pool,
        rt: &rt,
        script,
        cwd: dir.clone(),
        captured_envelopes: Vec::new(),
    };

    for (key, ts) in [("first", 5_000), ("second", 6_000)] {
        drop(
            store
                .enqueue_item(&NewMailboxItem {
                    agent_name: "alpha".to_owned(),
                    source: "divining".to_owned(),
                    dedupe_key: key.to_owned(),
                    priority: MailboxPriority::Waking,
                    peer_id: Some("xarillian".to_owned()),
                    peer_role: Some(PeerRole::Operator),
                    thread_id: Some("thr-rot".to_owned()),
                    reply_channel: Some("egregore divine reply thr-rot \"...\"".to_owned()),
                    title: key.to_owned(),
                    body: format!("Wake {key}"),
                    payload_json: "{}".to_owned(),
                    arrived_at: ts,
                    next_eligible_at: ts,
                })
                .expect("enqueue"),
        );
    }

    // Execute
    let out1 = router.route_agent(&store, alpha, &state, &mut exec, None, 5_000).expect("turn 1");
    let mid_agent = store.get_agent("alpha").expect("agent").expect("present");
    let out2 = router.route_agent(&store, alpha, &state, &mut exec, None, 6_000).expect("turn 2");

    // Assert
    assert!(matches!(out1, RouteOutcome::Dispatched { outcome: BatchOutcome::Completed, .. }));
    assert!(matches!(out2, RouteOutcome::Dispatched { outcome: BatchOutcome::Completed, .. }));
    assert_eq!(mid_agent.state, ArchonState::Sleeping);
    assert_eq!(mid_agent.active_session_id, None);
    assert_eq!(mid_agent.handoff_note.as_deref(), Some("State: watching PR 476; discarded: old lint logs."));
    assert_eq!(mid_agent.handoff_session_id.as_deref(), Some("sess-rot-1"));
    assert_eq!(exec.captured_envelopes.len(), 2);
    assert!(!exec.captured_envelopes[0].contains("<<<HANDOFF:"));
    assert!(exec.captured_envelopes[1].contains("State: watching PR 476; discarded: old lint logs."));

    rt.block_on(pool.shutdown_all());
    drop(fs::remove_dir_all(&dir));
}

#[tokio::test]
async fn swarm_grants_attenuate_persistent_agent_control_and_mailbox_ingress_over_uds() {
    // Setup
    let dir = temp_socket_dir("persistent-grants");
    let operator_sock = dir.join("swarm.sock");
    let ingress_only_sock = dir.join("sensor.swarm.sock");
    let store = SwarmStore::open_in_memory().expect("store");
    drop(store.ensure_agent("alpha", egregore_swarm_core::AgentLifecycle::OnDemand, 100).expect("ensure alpha"));
    drop(store.ensure_agent("sensor", egregore_swarm_core::AgentLifecycle::OnDemand, 100).expect("ensure sensor"));
    let backend = Arc::new(SwarmStoreBackend::new(store));
    let handle = SwarmHandle {
        state: InMemorySwarmState::new(),
        log_hub: Arc::new(LogHub::new(8)),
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
        now_epoch_secs: Arc::new(|| 500),
        persistent: Some(backend),
    };
    let sensor_identity = AgentSwarmIdentity::archon(
        "sensor".to_owned(),
        SwarmGrants::from_capabilities([SwarmCapability::MailboxIngress]),
    );

    // Execute
    let (enq_ok, list_denied, self_alarm_ok, cross_alarm_denied, brief_ok, quiet_ok, final_list) =
        tokio::task::LocalSet::new()
            .run_until(async {
                let op_srv = spawn_swarm_uds_server(&operator_sock, handle.clone()).expect("op srv");
                let sensor_srv =
                    spawn_agent_swarm_uds_server(&ingress_only_sock, handle, sensor_identity).expect("sensor srv");

                let (op_client, op_task) = connect_uds::<sc::swarm_service::Client>(&operator_sock).await.expect("op");
                let (sensor_client, sensor_task) =
                    connect_uds::<sc::swarm_service::Client>(&ingress_only_sock).await.expect("sensor");

                let enq = rpc_enqueue_mailbox_item(
                    &sensor_client,
                    &RpcMailboxItemRequest {
                        agent_name: "alpha".to_owned(),
                        source: "sensor".to_owned(),
                        dedupe_key: "alert-1".to_owned(),
                        priority: MailboxPriority::Waking,
                        peer_id: Some("sensor".to_owned()),
                        peer_role: Some(PeerRole::System),
                        thread_id: None,
                        reply_channel: None,
                        title: "Alert".to_owned(),
                        body: "Disk at 85%".to_owned(),
                        payload_json: "{}".to_owned(),
                        arrived_at: 500,
                    },
                )
                .await;
                let list_denied = rpc_list_archons(&sensor_client).await;
                let self_alarm = rpc_schedule_alarm(&sensor_client, "", 900, "check sensor health").await;
                let self_alarm_ok = match &self_alarm {
                    Ok(alarm) => {
                        let listed = rpc_list_alarms(&sensor_client, "").await.expect("list own alarms");
                        let cancelled = rpc_cancel_alarm(&sensor_client, "", &alarm.id).await.expect("cancel own");
                        listed.len() == 1 && cancelled
                    }
                    Err(_) => false,
                };
                let cross_alarm_denied = rpc_schedule_alarm(&sensor_client, "alpha", 900, "forged").await;
                let brief_ok = rpc_set_briefing(&op_client, "alpha", "focus", "watch disk", None).await;
                let quiet_ok = rpc_set_mute(&op_client, "alpha", "noisy-bot", MuteAction::Mute, "spam").await;
                let final_list = rpc_list_archons(&op_client).await.expect("list");

                drop(op_client);
                drop(sensor_client);
                op_task.abort();
                sensor_task.abort();
                drop(op_task.await);
                drop(sensor_task.await);
                op_srv.shutdown().await;
                sensor_srv.shutdown().await;
                (enq, list_denied, self_alarm_ok, cross_alarm_denied, brief_ok, quiet_ok, final_list)
            })
            .await;

    // Assert
    assert!(matches!(enq_ok, Ok((RpcEnqueueOutcome::Queued, _))));
    assert!(list_denied.is_err(), "mailbox_ingress-only agent must not read persistent agent list");
    assert!(self_alarm_ok, "persistent agent may schedule, list, and cancel its own alarms without SwarmControl");
    assert!(cross_alarm_denied.is_err(), "agent without SwarmControl must not schedule alarms for another agent");
    assert!(brief_ok.is_ok());
    assert!(quiet_ok.is_ok());
    assert_eq!(final_list.len(), 2);
    let alpha = final_list.iter().find(|a| a.name == "alpha").expect("alpha present");
    assert_eq!(alpha.queued_waking, 1);

    drop(fs::remove_dir_all(&dir));
}

#[test]
fn bwrap_archon_profiles_can_write_memory_db_directory_while_keeping_ro_home_paths_read_only() {
    // Setup
    let Some(bwrap) = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|d| d.join("bwrap"))
        .find(|p| p.is_file())
    else {
        return;
    };
    let dir = std::env::temp_dir().join(format!("egregore-bwrap-mem-{}", std::process::id()));
    drop(fs::remove_dir_all(&dir));
    let home = dir.join("home");
    let state_dir = dir.join("state");
    let memory_dir = home.join(".local/state/oneironautics");
    let local_bin = home.join(".local/bin");
    let ro_repo = dir.join("repo");
    let sibling_secret = state_dir.join("archons/sibling/home/secret.txt");
    let gardener_cwd = state_dir.join("archons/gardener");
    fs::create_dir_all(&memory_dir).expect("memory_dir");
    fs::create_dir_all(&local_bin).expect("local_bin");
    fs::create_dir_all(&ro_repo).expect("ro_repo");
    fs::write(ro_repo.join("README.md"), "hello repo").expect("repo readme");
    fs::create_dir_all(&state_dir).expect("state_dir");
    fs::create_dir_all(&gardener_cwd).expect("gardener_cwd");
    fs::create_dir_all(sibling_secret.parent().expect("parent")).expect("sibling");
    fs::write(&sibling_secret, "top-secret").expect("secret");
    let host = egregore_swarm_runtime::sandbox::SandboxHost {
        bwrap: Some(bwrap),
        systemd_run: None,
        slice_shares: egregore_swarm_runtime::agent_slice::Shares::default(),
        home: home.clone(),
        runtime_dir: None,
        state_dir: state_dir.clone(),
        memory_dir: memory_dir.clone(),
        broker_socket: dir.join("broker/broker.sock"),
        read_only: Vec::new(),
        writable: Vec::new(),
        locked: Vec::new(),
        masked: Vec::new(),
    };
    let sandbox = egregore_swarm_runtime::sandbox::Sandbox::new(host);

    // Execute & Assert: both AgentWorkspace and ReadOnly allow WAL writes to memory_dir, refuse writes to .local/bin,
    // and cannot read another archon's home under state_dir/archons/.
    for (name, profile, cwd) in [
        ("herald", egregore_swarm_core::SandboxProfile::Workspace, state_dir.join("archons/herald/workspace")),
        ("gardener", egregore_swarm_core::SandboxProfile::ReadOnly, gardener_cwd),
    ] {
        let room = egregore_swarm_runtime::sandbox::ArchonRoom {
            agent_name: name,
            profile,
            network: egregore_swarm_core::NetworkPolicy::None,
            cwd: &cwd,
            overlay_source: None,
            read_only_paths: std::slice::from_ref(&ro_repo),
            board_socket: None,
            swarm_socket: None,
            env_allowlist: BTreeMap::new(),
        };
        let mut argv = sandbox.wrap_archon(&room).expect("wrap");
        let probe = format!(
            "printf 'ok' > '{}/probe-{name}.wal' && test \"$(cat '{}/README.md')\" = 'hello repo' && ! touch '{}/forbidden-{name}' 2>/dev/null && ! touch '{}/.local/bin/forbidden-{name}' 2>/dev/null && ! test -r '{}' 2>/dev/null",
            memory_dir.display(),
            ro_repo.display(),
            ro_repo.display(),
            home.display(),
            sibling_secret.display(),
        );
        argv.extend(["sh".to_owned(), "-c".to_owned(), probe]);
        let (prog, args) = argv.split_first().expect("prog");
        let status = std::process::Command::new(prog).args(args).status().expect("run bwrap");
        assert!(
            status.success(),
            "profile {profile} failed memory.db write, read_only_paths RO, .local/bin RO, or sibling isolation check"
        );
        assert!(memory_dir.join(format!("probe-{name}.wal")).is_file());
        assert!(!ro_repo.join(format!("forbidden-{name}")).exists());
        assert!(!local_bin.join(format!("forbidden-{name}")).exists());
    }

    drop(fs::remove_dir_all(&dir));
}

#[tokio::test]
async fn persistent_agent_board_socket_cannot_list_or_answer_servitor_questions() {
    // Setup
    use egregore_contracts::divining_capnp as dc;
    use egregore_divining_server::{AgentDesks, BoardIdentity, StoreHandle, VerdictPermission, spawn_agent_uds_server};
    use egregore_divining_store::DiviningStore;
    use tokio::task::LocalSet;

    let dir = temp_socket_dir("persistent-qdesk");
    let servitor_sock = dir.join("servitor.sock");
    let persistent_sock = dir.join("herald.sock");
    let aeon_sock = dir.join("aeon.sock");
    let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("divining store"));

    // Execute
    let (persistent_list_err, persistent_answer_err, aeon_list_count, aeon_answer_ok) = LocalSet::new()
        .run_until(async {
            let s_srv = spawn_agent_uds_server(
                &servitor_sock,
                store.clone(),
                BoardIdentity::servitor("s1".to_owned()),
                AgentDesks::default(),
            )
            .expect("s_srv");
            let p_srv = spawn_agent_uds_server(
                &persistent_sock,
                store.clone(),
                BoardIdentity::archon("herald".to_owned(), VerdictPermission::Denied),
                AgentDesks::default(),
            )
            .expect("p_srv");
            let a_srv = spawn_agent_uds_server(
                &aeon_sock,
                store.clone(),
                BoardIdentity::aeon("aeon".to_owned()),
                AgentDesks::default(),
            )
            .expect("a_srv");

            let (s_svc, s_task) = connect_uds::<dc::divining_service::Client>(&servitor_sock).await.expect("s");
            let (p_svc, p_task) = connect_uds::<dc::divining_service::Client>(&persistent_sock).await.expect("p");
            let (a_svc, a_task) = connect_uds::<dc::divining_service::Client>(&aeon_sock).await.expect("a");

            let s_desk = s_svc
                .question_desk_request()
                .send()
                .promise
                .await
                .expect("s desk")
                .get()
                .expect("g")
                .get_desk()
                .expect("d");
            let mut ask_req = s_desk.ask_request();
            ask_req.get().set_at(100);
            ask_req.get().set_repo("o/r");
            ask_req.get().set_issue("1");
            ask_req.get().set_question("May I change the schema?");
            ask_req.get().set_why("Needed for PR");
            let qid = ask_req
                .send()
                .promise
                .await
                .expect("ask")
                .get()
                .expect("g")
                .get_question()
                .expect("q")
                .get_id()
                .expect("id")
                .to_str()
                .expect("str")
                .to_owned();

            let p_desk = p_svc
                .question_desk_request()
                .send()
                .promise
                .await
                .expect("p desk")
                .get()
                .expect("g")
                .get_desk()
                .expect("d");
            let persistent_list_err = p_desk.list_request().send().promise.await.is_err();
            let mut p_ans = p_desk.answer_request();
            p_ans.get().set_id(&qid);
            p_ans.get().set_text("Yes, go ahead");
            p_ans.get().set_at(101);
            let persistent_answer_err = p_ans.send().promise.await.is_err();

            let a_desk = a_svc
                .question_desk_request()
                .send()
                .promise
                .await
                .expect("a desk")
                .get()
                .expect("g")
                .get_desk()
                .expect("d");
            let aeon_list_count = a_desk
                .list_request()
                .send()
                .promise
                .await
                .expect("a list")
                .get()
                .expect("g")
                .get_questions()
                .expect("qs")
                .len();
            let mut a_ans = a_desk.answer_request();
            a_ans.get().set_id(&qid);
            a_ans.get().set_text("No, keep schema");
            a_ans.get().set_at(102);
            let aeon_answer_ok = a_ans.send().promise.await.is_ok();

            drop((s_desk, p_desk, a_desk, s_svc, p_svc, a_svc));
            s_task.abort();
            p_task.abort();
            a_task.abort();
            drop((s_task.await, p_task.await, a_task.await));
            s_srv.shutdown().await;
            p_srv.shutdown().await;
            a_srv.shutdown().await;
            (persistent_list_err, persistent_answer_err, aeon_list_count, aeon_answer_ok)
        })
        .await;

    // Assert
    assert!(persistent_list_err, "persistent agent must not list servitor questions");
    assert!(persistent_answer_err, "persistent agent must not answer servitor questions");
    assert_eq!(aeon_list_count, 1);
    assert!(aeon_answer_ok);
    drop(fs::remove_dir_all(&dir));
}

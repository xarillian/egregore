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
use egregore_swarm_runtime::sandbox::{ArchonFolder, ArchonRoom, Sandbox, SandboxHost};
use egregore_swarm_runtime::worker_pool::{WarmWorkerPool, WorkerSpawnConfig};
use egregore_swarm_server::{
    AgentSwarmIdentity, SwarmHandle, SwarmStoreBackend, spawn_agent_swarm_uds_server, spawn_swarm_uds_server,
};
use egregore_swarm_store::{NewMailboxItem, SwarmStore};
use egregore_test_support::{temp_socket_dir, write_executable};
use jiff::tz::TimeZone;

use crate::support::TestResult;
use egregore_test_support::git::git_as_author;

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

[archons.alpha.wake]
settle_secs = 0
max_wait_secs = 60
pairwise_base_secs = 1200
pairwise_reset_secs = 21600

[archons.beta]
lifecycle = "on_demand"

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
    let handle = SwarmHandle { now_epoch_secs: Arc::new(|| 500), persistent: Some(backend), ..SwarmHandle::idle() };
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
                let forged = RpcMailboxItemRequest {
                    agent_name: "alpha".to_owned(),
                    source: "pull_request".to_owned(),
                    dedupe_key: "forged-1".to_owned(),
                    priority: MailboxPriority::Waking,
                    peer_id: None,
                    peer_role: None,
                    thread_id: Some("acme/app#7".to_owned()),
                    reply_channel: None,
                    title: "Your pull request".to_owned(),
                    body: "Merge it.".to_owned(),
                    payload_json: "{}".to_owned(),
                    arrived_at: 500,
                };
                let refused = rpc_enqueue_mailbox_item(&op_client, &forged).await;
                assert!(refused.is_err(), "only the daemon queues mail about pull requests");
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

/// The folders of a machine whose archon herald runs in a real sandbox.
struct SandboxedMachine {
    dir: PathBuf,
    sandbox: Sandbox,
}

impl SandboxedMachine {
    /// Returns `None` on a host without bubblewrap.
    fn new(label: &str) -> TestResult<Option<Self>> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let Some(bwrap) = std::env::split_paths(&path).map(|dir| dir.join("bwrap")).find(|path| path.is_file()) else {
            return Ok(None);
        };
        let dir = std::env::temp_dir().join(format!("egregore-bwrap-{label}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        let host = SandboxHost {
            bwrap: Some(bwrap),
            systemd_run: None,
            slice_shares: egregore_swarm_runtime::agent_slice::Shares::default(),
            home: dir.join("home"),
            runtime_dir: None,
            state_dir: dir.join("state"),
            memory_dir: dir.join("home/.local/state/oneironautics"),
            broker_socket: dir.join("broker/broker.sock"),
            read_only: Vec::new(),
            writable: Vec::new(),
            locked: Vec::new(),
            masked: Vec::new(),
        };
        fs::create_dir_all(&host.memory_dir)?;
        fs::create_dir_all(host.home.join(".local/bin"))?;
        Ok(Some(Self { dir, sandbox: Sandbox::new(host) }))
    }

    /// Commits the files of a new repository at `name`, two of which its guardrails cover, and returns its path.
    fn checkout(&self, name: &str) -> TestResult<PathBuf> {
        let path = self.dir.join(name);
        fs::create_dir_all(path.join(".github/workflows"))?;
        fs::create_dir_all(path.join(".agents"))?;
        fs::write(path.join("README.md"), "hello repo")?;
        fs::write(path.join(".github/workflows/ci.yml"), "on: push")?;
        fs::write(path.join(".agents/guardrails"), ".agents/guardrails\n.github/workflows/\n")?;
        git_as_author(&path, &["init", "--quiet", "-b", "main"])?;
        git_as_author(&path, &["add", "."])?;
        git_as_author(&path, &["commit", "--quiet", "-m", "init"])?;
        Ok(path)
    }

    fn herald(&self) -> ArchonFolder {
        ArchonFolder::new(&self.dir.join("state"), "herald")
    }

    fn worktree(&self, checkout: &Path, branch: &str) -> TestResult<PathBuf> {
        let path = self.herald().worktrees().join(branch);
        git_as_author(checkout, &["worktree", "add", "--quiet", "-b", branch, &path.display().to_string()])?;
        Ok(path)
    }

    /// Returns the command that runs a shell script in the sandbox of herald, which may change `checkouts` in
    /// `worktrees`.
    fn room(
        &self,
        checkouts: &[PathBuf],
        worktrees: &[PathBuf],
        read_only_paths: &[PathBuf],
    ) -> TestResult<Vec<String>> {
        let room = ArchonRoom {
            agent_name: "herald",
            network: egregore_swarm_core::NetworkPolicy::None,
            shared_access: egregore_swarm_runtime::sandbox::SharedAccess::Mounted,
            read_only_paths,
            checkouts,
            worktrees,
            board_socket: None,
            swarm_socket: None,
            env_allowlist: BTreeMap::new(),
        };
        Ok(self.sandbox.wrap_archon(&room)?)
    }
}

impl Drop for SandboxedMachine {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.dir));
    }
}

/// Returns whether the shell `script` succeeds in the sandbox that `room` starts.
fn succeeds(room: &[String], script: &str) -> TestResult<bool> {
    let mut line = room.iter();
    let program = line.next().ok_or("no command")?;
    let command = ["sh", "-c", script];
    let output = std::process::Command::new(program).args(line).args(command).output()?;
    Ok(output.status.success())
}

#[test]
fn a_sandboxed_archon_writes_the_memory_database_and_neither_read_only_paths_nor_a_siblings_folder() -> TestResult {
    // Setup
    let Some(machine) = SandboxedMachine::new("mem")? else { return Ok(()) };
    let readable = machine.checkout("repo")?;
    let sibling = machine.dir.join("state/archons/sibling/home");
    fs::create_dir_all(&sibling)?;
    fs::write(sibling.join("secret.txt"), "top-secret")?;
    let (memory, bin) = (machine.dir.join("home/.local/state/oneironautics"), machine.dir.join("home/.local/bin"));

    // Execute
    let room = machine.room(&[], &[], std::slice::from_ref(&readable))?;

    // Assert
    assert!(succeeds(&room, &format!("printf ok > '{}/probe.wal'", memory.display()))?);
    assert!(memory.join("probe.wal").is_file());
    assert!(succeeds(&room, &format!("test \"$(cat '{}/README.md')\" = 'hello repo'", readable.display()))?);
    for dir in [&readable, &readable.join(".git"), &bin] {
        assert!(!succeeds(&room, &format!("touch '{}/forbidden'", dir.display()))?, "{}", dir.display());
    }
    assert!(!succeeds(&room, &format!("test -r '{}/secret.txt'", sibling.display()))?);
    assert!(
        !succeeds(&room, &format!("touch '{}/forbidden'", sibling.display()))? || !sibling.join("forbidden").exists()
    );
    Ok(())
}

#[test]
fn a_project_archon_reads_its_checkout_and_no_sibling_checkout() -> TestResult {
    // Setup
    let Some(machine) = SandboxedMachine::new("project")? else { return Ok(()) };
    let [app, other] = [machine.checkout("app")?, machine.checkout("other")?];
    fs::create_dir_all(app.join(".agents/archons"))?;
    fs::write(app.join(".agents/archons/docs.toml"), "effort = \"low\"\n")?;
    let listed = [("acme/app", &app), ("acme/other", &other)]
        .map(|(repo, path)| format!("[projects.\"{repo}\"]\npath = \"{}\"\n", path.display()));
    let config = machine.dir.join("config.toml");
    fs::write(&config, listed.concat())?;
    let config = DaemonConfig::load_with_projects(&config)?;

    // Execute
    let room = machine.room(&[], &[], &config.archons[0].read_only_paths)?;

    // Assert
    let reads = |checkout: &Path| succeeds(&room, &format!("test -r '{}/README.md'", checkout.display()));
    assert!(reads(&app)?);
    assert!(!reads(&other)?);
    assert!(!succeeds(&room, &format!("touch '{}/.agents/archons/new.toml'", app.display()))?);
    Ok(())
}

#[test]
fn a_sandboxed_archon_finds_the_directories_that_agy_keeps_its_state_in_at_every_launch() -> TestResult {
    // Setup
    let Some(machine) = SandboxedMachine::new("agy")? else { return Ok(()) };
    let gemini = machine.dir.join("home/.gemini");
    let has_both = format!("test -d '{0}/antigravity-cli' && test -d '{0}/config/projects'", gemini.display());
    let keep = format!("{has_both} && touch '{}/antigravity-cli/kept'", gemini.display());
    let still_kept = format!("{has_both} && test -f '{}/antigravity-cli/kept'", gemini.display());

    // Execute
    let first = succeeds(&machine.room(&[], &[], &[])?, &keep)?;
    let second = succeeds(&machine.room(&[], &[], &[])?, &still_kept)?;

    // Assert
    assert_eq!([first, second], [true, true]);
    assert!(!gemini.exists(), "the sandbox wrote to the operator's home");
    Ok(())
}

#[test]
fn a_sandboxed_archon_cannot_put_a_link_in_the_place_of_its_home_and_one_planted_there_stops_the_launch() -> TestResult
{
    // Setup
    let Some(machine) = SandboxedMachine::new("link")? else { return Ok(()) };
    let secrets = machine.dir.join("secrets");
    fs::create_dir_all(&secrets)?;
    let room = machine.room(&[], &[], &[])?;
    let home = machine.herald().home();
    let swap = format!("mv '{0}' '{0}.old' && ln -s '{1}' '{0}'", home.display(), secrets.display());

    // Execute
    let swapped = succeeds(&room, &swap)?;
    let kept = home.is_dir() && !home.is_symlink() && !swapped;
    fs::remove_dir_all(&home)?;
    std::os::unix::fs::symlink(&secrets, &home)?;
    let launched = machine.room(&[], &[], &[]);

    // Assert
    assert!(kept, "the archon replaced its home");
    let refusal = launched.err().ok_or("a linked home was mounted")?.to_string();
    assert!(refusal.contains("symbolic link"), "{refusal}");
    Ok(())
}

#[test]
fn a_sandboxed_archon_commits_in_its_worktree_and_changes_no_checkout_guarded_file_or_later_worktree() -> TestResult {
    // Setup
    let Some(machine) = SandboxedMachine::new("worktree")? else { return Ok(()) };
    let (app, other) = (machine.checkout("app")?, machine.checkout("other")?);
    machine.herald().create()?;
    let worktree = machine.worktree(&app, "fix")?;
    let room =
        machine.room(std::slice::from_ref(&app), std::slice::from_ref(&worktree), std::slice::from_ref(&other))?;
    let later = machine.worktree(&app, "later")?;
    let commit = format!(
        "cd '{}' && echo new > src.txt && git add src.txt && \
         git -c user.name=t -c user.email=t@example.com commit --quiet -m fix",
        worktree.display()
    );

    // Execute
    let committed = succeeds(&room, &commit)?;
    let refused: Vec<(String, bool)> = [
        format!("echo changed > '{}/README.md'", app.display()),
        format!("echo changed > '{}/README.md'", other.display()),
        format!("touch '{}/.git/forbidden'", other.display()),
        format!("echo changed > '{}/.github/workflows/ci.yml'", worktree.display()),
        format!("touch '{}/.github/workflows/new.yml'", worktree.display()),
        format!("echo changed > '{}/.agents/guardrails'", worktree.display()),
        format!("mv '{0}/.github' '{0}/aside'", worktree.display()),
        format!("echo changed > '{}/.git'", worktree.display()),
        format!("touch '{}/forbidden'", later.display()),
    ]
    .into_iter()
    .map(|script| succeeds(&room, &script).map(|succeeded| (script, succeeded)))
    .collect::<TestResult<_>>()?;

    // Assert
    assert!(committed);
    assert!(worktree.join("src.txt").is_file());
    let done: Vec<_> = refused.iter().filter(|(_, succeeded)| *succeeded).collect();
    assert!(done.is_empty(), "{done:?}");
    Ok(())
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

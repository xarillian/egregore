//! `egregore status`: shows daemon state, harness/role slots, running agents, queue order, and open PRs.

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use egregore_client::{
    rpc_agent_activity, rpc_held_messages, rpc_is_harness_in_cooldown, rpc_is_model_in_cooldown, rpc_list_archons,
    rpc_swarm_snapshot,
};
use egregore_contracts::xdg::resolve_swarm_socket_path;
use egregore_contracts::{
    ActivityMark, AgentReadings, Cooldown, HeldMessage, RepoId, SwarmRuntimeState, swarm_capnp as sc,
};
use egregore_factory_rules::daemon_log::StructuredDaemonLog;
use egregore_factory_rules::error::Result;
use egregore_factory_workflows::daemon::{DaemonDeps, InMemoryMirrorStore, OwnedProject, ProjectHandle};
use egregore_factory_workflows::status::collect_status;
use egregore_factory_workflows::time::regina_hour;
use egregore_swarm_core::InMemorySwarmState;
use egregore_swarm_runtime::daemon_log::StructuredLogWriter;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use egregore_swarm_server::{ArchonSwarmBackend as _, SwarmStoreBackend};
use egregore_swarm_store::SwarmStore;

use crate::credentials::daemon_build;
use crate::divining_adapter::DiviningSpecStore;
use crate::projects::{ProjectScopeArgs, chosen_projects};
use crate::rpc::call_if_live;
use crate::wiring::{
    build_readonly_herdr_launcher, decision_model, load_daemon_config_with_valid_archons, now_epoch_secs, open_ledger,
    open_projects, resolve_ledger_path,
};

#[derive(Args)]
pub(crate) struct StatusArgs {
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`).
    #[arg(long)]
    config: Option<PathBuf>,
    #[command(flatten)]
    scope: ProjectScopeArgs,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

/// Queries live swarm state from `swarm.sock` when a daemon is running, falling back to an empty in-memory state.
struct RpcOrMemorySwarmState {
    socket: Option<PathBuf>,
    fallback: InMemorySwarmState,
}

impl RpcOrMemorySwarmState {
    fn open() -> Self {
        Self { socket: resolve_swarm_socket_path().ok().filter(|p| p.exists()), fallback: InMemorySwarmState::new() }
    }

    fn query<T>(&self, op: impl AsyncFnOnce(sc::swarm_service::Client) -> Result<T>) -> Option<T> {
        call_if_live(self.socket.as_ref()?, op).ok().flatten()
    }
}

impl SwarmRuntimeState for RpcOrMemorySwarmState {
    fn load_agent_activity(&self) -> Result<Vec<ActivityMark>> {
        if let Some(marks) = self.query(|svc| async move { rpc_agent_activity(&svc).await }) {
            return Ok(marks);
        }
        self.fallback.load_agent_activity()
    }

    fn save_agent_activity(&self, marks: &[ActivityMark]) -> Result<()> {
        self.fallback.save_agent_activity(marks)
    }

    fn agent_readings(&self) -> Result<AgentReadings> {
        self.fallback.agent_readings()
    }

    fn replace_held_messages(&self, repo: &RepoId, held: &[HeldMessage], at_epoch_secs: u64) -> Result<()> {
        self.fallback.replace_held_messages(repo, held, at_epoch_secs)
    }

    fn held_messages(&self, repo: &RepoId) -> Result<Vec<(HeldMessage, u64)>> {
        let key = repo.to_string();
        if let Some(held) = self.query(move |svc| async move { rpc_held_messages(&svc, &key).await }) {
            return Ok(held);
        }
        self.fallback.held_messages(repo)
    }

    fn is_harness_in_cooldown(&self, harness: &str, now_epoch_secs: u64) -> Result<bool> {
        let h = harness.to_owned();
        if let Some(c) =
            self.query(move |svc| async move { rpc_is_harness_in_cooldown(&svc, &h, now_epoch_secs).await })
        {
            return Ok(c);
        }
        self.fallback.is_harness_in_cooldown(harness, now_epoch_secs)
    }

    fn set_harness_cooldown(&self, harness: &str, until_epoch_secs: u64) -> Result<()> {
        self.fallback.set_harness_cooldown(harness, until_epoch_secs)
    }

    fn is_model_in_cooldown(&self, harness: &str, model: &str, now_epoch_secs: u64) -> Result<bool> {
        let (h, m) = (harness.to_owned(), model.to_owned());
        if let Some(c) =
            self.query(move |svc| async move { rpc_is_model_in_cooldown(&svc, &h, &m, now_epoch_secs).await })
        {
            return Ok(c);
        }
        self.fallback.is_model_in_cooldown(harness, model, now_epoch_secs)
    }

    fn set_model_cooldown(&self, harness: &str, model: &str, until_epoch_secs: u64) -> Result<()> {
        self.fallback.set_model_cooldown(harness, model, until_epoch_secs)
    }

    fn cooldowns(&self, now_epoch_secs: u64) -> Result<Vec<Cooldown>> {
        if let Some(snapshot) = self.query(|svc| async move { rpc_swarm_snapshot(&svc).await }) {
            return Ok(snapshot.cooldowns);
        }
        self.fallback.cooldowns(now_epoch_secs)
    }

    fn end_cooldowns(&self, harness: &str, ended_at_epoch_secs: u64) -> Result<Vec<Cooldown>> {
        self.fallback.end_cooldowns(harness, ended_at_epoch_secs)
    }

    fn set_cooldown_unless_ended(&self, cooldown: &Cooldown, limited_at_epoch_secs: u64) -> Result<bool> {
        self.fallback.set_cooldown_unless_ended(cooldown, limited_at_epoch_secs)
    }

    fn set_aeon_limit(&self, terminal: &str, harness: Option<&str>, until_epoch_secs: u64) -> Result<()> {
        self.fallback.set_aeon_limit(terminal, harness, until_epoch_secs)
    }

    fn launch_stop(&self, now_epoch_secs: u64) -> Result<Option<u64>> {
        self.fallback.launch_stop(now_epoch_secs)
    }

    fn set_launch_stop(&self, until_epoch_secs: Option<u64>) -> Result<()> {
        self.fallback.set_launch_stop(until_epoch_secs)
    }

    fn memory_limit_since(&self) -> Result<Option<u64>> {
        if let Some(snapshot) = self.query(|svc| async move { rpc_swarm_snapshot(&svc).await }) {
            return Ok(snapshot.memory_limit_since);
        }
        self.fallback.memory_limit_since()
    }
}

pub(crate) fn handle_status(args: &StatusArgs) -> Result<ExitCode> {
    let daemon_cfg = load_daemon_config_with_valid_archons(args.config.as_deref())?;
    let scope = args.scope.scope()?;
    let owned = open_projects(&chosen_projects(&daemon_cfg, &scope)?, &daemon_cfg, args.ledger.as_deref())?;
    let ledger_path = resolve_ledger_path(args.ledger.as_deref())?;
    let ledger = open_ledger(Some(&ledger_path))?;
    let runtime_state = RpcOrMemorySwarmState::open();
    let mirrors = InMemoryMirrorStore::new();
    let specs = DiviningSpecStore::open(&ledger_path)?;
    let handles: Vec<ProjectHandle<'_>> = owned.iter().map(OwnedProject::handle).collect();
    let worktrees = LocalWorktreeManager;
    let launcher = build_readonly_herdr_launcher();
    let writer = StructuredLogWriter::console_only(io::stderr());
    let log = StructuredDaemonLog::new(&writer);
    let judge = decision_model(None, args.config.as_deref());
    let deps = DaemonDeps {
        worktrees: &worktrees,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &runtime_state,
        mirrors: &mirrors,
        specs: &specs,
        board: &specs,
        log: &log,
        decision_model: &judge,
        review: None,
        archons: None,
        machine_templates: None,
    };

    let now = now_epoch_secs();
    let mut status = collect_status(&daemon_cfg, &handles, &deps, regina_hour(now), now)?;
    match daemon_build().and_then(|build| build.map_or(Ok(None), |build| build.newer_binary())) {
        Ok(newer) => status.newer_daemon_binary = newer,
        Err(err) => writeln!(io::stderr().lock(), "warning: cannot tell which build the daemon runs: {err}")?,
    }
    let mut out = io::stdout().lock();
    for line in status.lines() {
        writeln!(out, "{line}")?;
    }
    let persistent = runtime_state
        .query(|svc| async move { rpc_list_archons(&svc).await })
        .or_else(|| {
            SwarmStore::open(&ledger_path).ok().and_then(|store| SwarmStoreBackend::new(store).list_archons(now).ok())
        })
        .unwrap_or_default();
    write_archons(&mut out, &persistent)?;
    Ok(ExitCode::SUCCESS)
}

fn write_archons(out: &mut impl io::Write, persistent: &[egregore_swarm_core::ArchonSummary]) -> io::Result<()> {
    if persistent.is_empty() {
        return Ok(());
    }
    writeln!(out, "\nArchons:")?;
    for agent in persistent {
        let last = if agent.last_batch_outcome.is_empty() { "none" } else { agent.last_batch_outcome.as_str() };
        writeln!(
            out,
            "  {:<16} ({}, {}) queue={}/{} wakes={} refused={} tokens={} last={}",
            agent.name,
            agent.lifecycle,
            agent.state,
            agent.queued_waking,
            agent.queued_passive,
            agent.wakes_today,
            agent.refused_wakes_today,
            agent.last_context_tokens,
            last
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use egregore_swarm_core::ArchonSummary;

    use super::write_archons;

    #[test]
    fn write_archons_prints_nothing_when_empty_and_formats_rows_otherwise() {
        // Setup
        let agents = vec![
            ArchonSummary {
                name: "aeon".to_owned(),
                lifecycle: "resident".to_owned(),
                state: "awake".to_owned(),
                queued_waking: 0,
                queued_passive: 0,
                wakes_today: 3,
                refused_wakes_today: 0,
                last_context_tokens: 1200,
                next_wake_at: None,
                last_batch_outcome: String::new(),
            },
            ArchonSummary {
                name: "herald".to_owned(),
                lifecycle: "on_demand".to_owned(),
                state: "sleeping".to_owned(),
                queued_waking: 2,
                queued_passive: 1,
                wakes_today: 5,
                refused_wakes_today: 1,
                last_context_tokens: 4500,
                next_wake_at: None,
                last_batch_outcome: "completed".to_owned(),
            },
        ];
        let mut empty_buf = Vec::new();
        let mut filled_buf = Vec::new();

        // Execute
        write_archons(&mut empty_buf, &[]).expect("empty");
        write_archons(&mut filled_buf, &agents).expect("filled");

        // Assert
        assert!(empty_buf.is_empty());
        let rendered = String::from_utf8(filled_buf).expect("utf8");
        assert!(rendered.contains("Archons:\n"), "{rendered}");
        assert!(
            rendered.contains("aeon             (resident, awake) queue=0/0 wakes=3 refused=0 tokens=1200 last=none")
        );
        assert!(
            rendered.contains(
                "herald           (on_demand, sleeping) queue=2/1 wakes=5 refused=1 tokens=4500 last=completed"
            )
        );
    }
}

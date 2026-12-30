//! `egregore archon`: manage archons (long-lived persistent agents), durable mailboxes, alarms,
//! briefings, muted peers, manual wakes, interactive attach, and log tailing over
//! `EGREGORE_SWARM_SOCKET` or `swarm.sock`.

use std::collections::BTreeMap;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, ExitCode};
use std::time::Duration;

use clap::{Args, Subcommand, ValueEnum};
use egregore_client::{
    rpc_cancel_alarm, rpc_clear_briefing, rpc_close_mailbox_item, rpc_complete_attach, rpc_enqueue_mailbox_item,
    rpc_list_alarms, rpc_list_archons, rpc_prepare_attach, rpc_recent_logs, rpc_schedule_alarm, rpc_set_briefing,
    rpc_set_mute, rpc_trigger_wake,
};
use egregore_contracts::swarm_capnp as sc;
use egregore_contracts::xdg::{
    BOARD_SOCKET_ENV, SWARM_SOCKET_ENV, agent_socket_path, agent_swarm_socket_path, resolve_swarm_socket_path,
};
use egregore_contracts::{ARCHON_ENV, Error, LogBlock, LogRecord, Result};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::roles::Role;
use egregore_factory_rules::environment::AgentEnvironment;
use egregore_factory_rules::persistent::ArchonConfig;
use egregore_factory_rules::ports::{ArchonWorktree, LedgerStore as _};
use egregore_harness_core::environment::Compaction;
use egregore_harness_env::identity::{AgentIdentityConfig, AttributionCheck, wrap_with_identity};
use egregore_swarm_core::{
    ArchonSummary, ItemClosure, MailboxPriority, MuteAction, PeerRole, RpcEnqueueOutcome, RpcMailboxItemRequest,
};
use egregore_swarm_runtime::agent_slice::Shares;
use egregore_swarm_runtime::sandbox::SandboxHost;
use egregore_swarm_server::{ArchonSwarmBackend as _, SwarmStoreBackend};
use egregore_swarm_store::SwarmStore;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde::Serialize;

use crate::OutputFormat;
use crate::archon_room::{ArchonLaunch, archon_launch};
use crate::rpc::call_if_live;
use crate::wiring::{
    agent_identity, load_optional_daemon_config_with_valid_archons, now_epoch_secs, open_ledger, resolve_ledger_path,
};

const TAIL_POLL_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Subcommand)]
pub(crate) enum AgentAction {
    /// List configured and registered archons (long-lived persistent agents) with mailbox and wake counts.
    List(AgentListArgs),
    /// Show detailed mailbox items, alarms, pacing, muted peers, briefings, and recent wake batches for one archon.
    Status(AgentStatusArgs),
    /// Enqueue a durable mailbox item for an archon.
    Enqueue(AgentEnqueueArgs),
    /// Close a mailbox item as answered with a logged summary (for non-divining sources).
    Answer(AgentCloseArgs),
    /// Close a mailbox item as dismissed with a logged reason without replying.
    Dismiss(AgentCloseArgs),
    /// Manage expiring operator briefings injected into an archon's wake envelope.
    Brief(AgentBriefArgs),
    /// Manage an archon's muted peer list.
    Mute(AgentMuteArgs),
    /// Force an immediate manual wake for an archon.
    Wake(AgentWakeArgs),
    /// Schedule, list, or cancel one-shot wake alarms for an archon.
    Alarm(AgentAlarmArgs),
    /// Pause an `on_demand` worker and attach interactively to its session.
    Attach(AgentAttachArgs),
    /// Stream recent or live log lines mentioning one archon.
    Tail(AgentTailArgs),
}

#[derive(Args)]
pub(crate) struct AgentListArgs {
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
    #[arg(long)]
    ledger: Option<PathBuf>,
}

#[derive(Args)]
pub(crate) struct AgentStatusArgs {
    /// Persistent agent name.
    name: String,
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
    #[arg(long)]
    ledger: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum EnqueuePriorityArg {
    Waking,
    Passive,
}

#[derive(Clone, Copy, ValueEnum)]
enum PeerRoleArg {
    Operator,
    Archon,
    Servitor,
    Bridge,
    System,
}

#[derive(Args)]
pub(crate) struct AgentEnqueueArgs {
    /// Target archon name.
    name: String,
    /// Origin system name (for example `divining`, `factory`, `sensor`).
    #[arg(long)]
    source: String,
    /// Deduplication key scoped to `(agent, source, dedupe_key)`.
    #[arg(long)]
    dedupe_key: String,
    /// Wake priority class (`waking` or `passive`).
    #[arg(long, value_enum, default_value_t = EnqueuePriorityArg::Waking)]
    priority: EnqueuePriorityArg,
    /// Sender peer identifier used for muted-peer and pairwise pacing checks.
    #[arg(long)]
    peer: Option<String>,
    /// Sender role (`operator`, `archon`, `servitor`, `bridge`, `system`).
    #[arg(long, value_enum)]
    peer_role: Option<PeerRoleArg>,
    /// Optional thread identifier for pairwise pacing and reply correlation.
    #[arg(long)]
    thread: Option<String>,
    /// Explicit CLI command showing the agent how to answer this item.
    #[arg(long)]
    reply_channel: Option<String>,
    /// Short subject line for the item.
    #[arg(long, default_value = "")]
    title: String,
    /// Body text, or `-` to read from standard input.
    body: String,
}

#[derive(Args)]
pub(crate) struct AgentCloseArgs {
    /// Mailbox item ID (`mbx-...`).
    item_id: String,
    /// Short reason recorded alongside the disposition in `archon_action_ledger`.
    reason: String,
    /// Explicit persistent agent name (optional when running over an agent's own `EGREGORE_SWARM_SOCKET`).
    #[arg(long)]
    agent: Option<String>,
}

#[derive(Args)]
pub(crate) struct AgentBriefArgs {
    /// Persistent agent name.
    name: String,
    #[command(subcommand)]
    action: BriefAction,
    #[arg(long)]
    ledger: Option<PathBuf>,
}

#[derive(Subcommand)]
enum BriefAction {
    /// Create or replace a keyed briefing.
    Set {
        key: String,
        /// Optional expiration date in `YYYY-MM-DD` (UTC end of day).
        #[arg(long)]
        until: Option<String>,
        text: String,
    },
    /// List active briefings for the agent.
    List,
    /// Remove a keyed briefing.
    Clear { key: String },
}

#[derive(Args)]
pub(crate) struct AgentMuteArgs {
    /// Archon name.
    name: String,
    #[command(subcommand)]
    action: MuteSubcommand,
    #[arg(long)]
    ledger: Option<PathBuf>,
}

#[derive(Subcommand)]
enum MuteSubcommand {
    /// Mute wakes from `peer_id`.
    Add {
        peer_id: String,
        #[arg(default_value = "")]
        reason: String,
    },
    /// Unmute `peer_id`.
    Remove { peer_id: String },
    /// List muted peers.
    List,
}

#[derive(Args)]
pub(crate) struct AgentWakeArgs {
    /// Persistent agent name.
    name: String,
    /// Optional reason included in the `[egregore-wake]` envelope.
    #[arg(default_value = "manual wake")]
    reason: String,
}

#[derive(Args)]
pub(crate) struct AgentAlarmArgs {
    #[command(subcommand)]
    action: AlarmSubcommand,
    /// Persistent agent name (optional when running over an agent's own `EGREGORE_SWARM_SOCKET`).
    #[arg(long)]
    agent: Option<String>,
    #[arg(long)]
    ledger: Option<PathBuf>,
}

#[derive(Subcommand)]
enum AlarmSubcommand {
    /// Schedule a one-shot wake alarm after a relative delay (`--in 48h`) or at a timestamp (`--at`).
    Set {
        /// Relative delay such as `30m`, `48h`, `7d`, or `90s`.
        #[arg(long = "in", value_name = "DURATION", conflicts_with = "at")]
        delay: Option<String>,
        /// Absolute UTC RFC 3339 timestamp (`2026-12-26T14:00:00Z`) or Unix epoch seconds.
        #[arg(long, conflicts_with = "delay")]
        at: Option<String>,
        /// Reason delivered back to the agent in `[egregore-wake]` when the alarm fires.
        reason: String,
    },
    /// List pending alarms for the agent.
    List,
    /// Cancel a pending alarm by ID (`alm-...`).
    Cancel { alarm_id: String },
}

#[derive(Args)]
pub(crate) struct AgentAttachArgs {
    /// Persistent agent name.
    name: String,
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`).
    #[arg(long)]
    config: Option<PathBuf>,
}

#[derive(Args)]
pub(crate) struct AgentTailArgs {
    /// Persistent agent name.
    name: String,
    /// Print at most this many matching recent log lines before following.
    #[arg(long, default_value_t = 50)]
    limit: usize,
    /// Continue printing new matching records until the daemon stops.
    #[arg(long)]
    follow: bool,
}

pub(crate) fn handle_agent(action: AgentAction) -> Result<ExitCode> {
    match action {
        AgentAction::List(args) => handle_list(&args),
        AgentAction::Status(args) => handle_status(&args),
        AgentAction::Enqueue(args) => handle_enqueue(args),
        AgentAction::Answer(args) => handle_close(args, ItemClosure::Answered),
        AgentAction::Dismiss(args) => handle_close(args, ItemClosure::Dismissed),
        AgentAction::Brief(args) => handle_brief(args),
        AgentAction::Mute(args) => handle_mute(args),
        AgentAction::Wake(args) => handle_wake(&args),
        AgentAction::Alarm(args) => handle_alarm(args),
        AgentAction::Attach(args) => handle_attach(&args),
        AgentAction::Tail(args) => handle_tail(&args),
    }
}

#[derive(Serialize)]
struct AgentSummaryJson<'a> {
    name: &'a str,
    lifecycle: &'a str,
    state: &'a str,
    queued_waking: u32,
    queued_passive: u32,
    next_wake_at: Option<u64>,
    last_context_tokens: u64,
    wakes_today: u32,
    refused_wakes_today: u32,
    last_batch_outcome: &'a str,
}

fn handle_list(args: &AgentListArgs) -> Result<ExitCode> {
    let swarm = resolve_swarm_socket_path()?;
    let live =
        call_if_live::<sc::swarm_service::Client, _>(
            &swarm,
            |service| async move { rpc_list_archons(&service).await },
        )?;
    let summaries = match live {
        Some(agents) => agents,
        None => {
            let store = open_swarm_store(args.ledger.as_deref())?;
            SwarmStoreBackend::new(store).list_archons(now_epoch_secs())?
        }
    };

    let mut out = io::stdout().lock();
    match args.format {
        OutputFormat::Json => {
            let rows: Vec<AgentSummaryJson<'_>> = summaries
                .iter()
                .map(|a| AgentSummaryJson {
                    name: &a.name,
                    lifecycle: &a.lifecycle,
                    state: &a.state,
                    queued_waking: a.queued_waking,
                    queued_passive: a.queued_passive,
                    next_wake_at: a.next_wake_at,
                    last_context_tokens: a.last_context_tokens,
                    wakes_today: a.wakes_today,
                    refused_wakes_today: a.refused_wakes_today,
                    last_batch_outcome: &a.last_batch_outcome,
                })
                .collect();
            let json = serde_json::to_string_pretty(&rows).map_err(|err| Error::Validation(err.to_string()))?;
            writeln!(out, "{json}")?;
        }
        OutputFormat::Text => {
            if summaries.is_empty() {
                writeln!(out, "No archons registered.")?;
            } else {
                for row in &summaries {
                    writeln!(out, "{}", format_summary_line(row))?;
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn format_summary_line(row: &ArchonSummary) -> String {
    let batch = if row.last_batch_outcome.is_empty() { "none" } else { row.last_batch_outcome.as_str() };
    format!(
        "{:<16} {:<10} {:<10} queue={}/{} wakes={} refused={} tokens={} last={}",
        row.name,
        row.lifecycle,
        row.state,
        row.queued_waking,
        row.queued_passive,
        row.wakes_today,
        row.refused_wakes_today,
        row.last_context_tokens,
        batch
    )
}

struct ArchonStatusSnapshot {
    agent: egregore_swarm_core::ArchonRecord,
    pending: Vec<egregore_swarm_core::MailboxItem>,
    pacing: Vec<egregore_swarm_core::PacingRecord>,
    muted: Vec<egregore_swarm_core::MutedPeer>,
    briefings: Vec<egregore_swarm_core::AgentBriefing>,
    alarms: Vec<egregore_swarm_core::AgentAlarm>,
    batches: Vec<egregore_swarm_core::WakeBatchRecord>,
}

fn handle_status(args: &AgentStatusArgs) -> Result<ExitCode> {
    let store = open_swarm_store(args.ledger.as_deref())?;
    let Some(agent) = store.get_agent(&args.name)? else {
        writeln!(io::stderr().lock(), "Archon `{}` is not registered.", args.name)?;
        return Ok(ExitCode::FAILURE);
    };
    if agent.retired_at.is_some() {
        writeln!(io::stderr().lock(), "Archon `{}` is retired, because no config defines it any more.", args.name)?;
        return Ok(ExitCode::FAILURE);
    }
    let now = now_epoch_secs();
    let snapshot = ArchonStatusSnapshot {
        agent,
        pending: store.list_pending_items(&args.name)?,
        pacing: store.list_pacing(&args.name)?,
        muted: store.list_muted_peers(&args.name)?,
        briefings: store.list_active_briefings(&args.name, now)?,
        alarms: store.list_pending_alarms(&args.name)?,
        batches: store.recent_batches(&args.name, 5)?,
    };

    let mut out = io::stdout().lock();
    match args.format {
        OutputFormat::Json => write_status_json(&mut out, &snapshot)?,
        OutputFormat::Text => write_status_text(&mut out, &snapshot)?,
    }
    Ok(ExitCode::SUCCESS)
}

fn write_status_json(out: &mut impl io::Write, snap: &ArchonStatusSnapshot) -> Result<()> {
    let agent = &snap.agent;
    let payload = serde_json::json!({
        "name": agent.name,
        "lifecycle": agent.lifecycle.as_str(),
        "state": agent.state.as_str(),
        "terminal_address": agent.terminal_address,
        "active_session_id": agent.active_session_id,
        "session_harness": agent.session_harness,
        "session_model": agent.session_model,
        "last_context_tokens": agent.last_context_tokens,
        "has_handoff_note": agent.handoff_note.is_some(),
        "refused_wakes_today": agent.refused_wakes_today,
        "pending_items": snap.pending.len(),
        "pending_alarms": snap.alarms.iter().map(|a| serde_json::json!({
            "id": a.id,
            "fire_at": a.fire_at,
            "reason": a.reason,
            "created_by": a.created_by,
        })).collect::<Vec<_>>(),
        "pacing_entries": snap.pacing.len(),
        "muted_peers": snap.muted.iter().map(|m| &m.peer_id).collect::<Vec<_>>(),
        "active_briefings": snap.briefings.iter().map(|b| &b.brief_key).collect::<Vec<_>>(),
        "recent_batches": snap.batches.iter().map(|b| serde_json::json!({
            "batch_id": b.batch_id,
            "trigger": b.trigger_kind.as_str(),
            "outcome": b.outcome.as_str(),
            "answered": b.answered_count,
            "dismissed": b.dismissed_count,
            "untouched": b.untouched_count,
        })).collect::<Vec<_>>(),
    });
    let json = serde_json::to_string_pretty(&payload).map_err(|err| Error::Validation(err.to_string()))?;
    writeln!(out, "{json}")?;
    Ok(())
}

fn write_status_text(out: &mut impl io::Write, snap: &ArchonStatusSnapshot) -> io::Result<()> {
    let agent = &snap.agent;
    writeln!(out, "Archon: {} ({}, {})", agent.name, agent.lifecycle, agent.state)?;
    if let Some(session) = &agent.active_session_id {
        writeln!(out, "Session: {session}")?;
    }
    if let Some(terminal) = &agent.terminal_address {
        writeln!(out, "Terminal: {terminal}")?;
    }
    writeln!(
        out,
        "Context tokens: {} | Refused wakes today: {} | Handoff note: {}",
        agent.last_context_tokens,
        agent.refused_wakes_today,
        if agent.handoff_note.is_some() { "present" } else { "none" }
    )?;
    writeln!(out, "\nPending mailbox items ({}):", snap.pending.len())?;
    for item in &snap.pending {
        writeln!(out, "  - [{}] ({}, {}) {}", item.id, item.priority.as_str(), item.source, item.title)?;
    }
    writeln!(out, "\nActive briefings ({}):", snap.briefings.len())?;
    for brief in &snap.briefings {
        writeln!(out, "  - {}: {}", brief.brief_key, brief.body)?;
    }
    writeln!(out, "\nPending alarms ({}):", snap.alarms.len())?;
    for alarm in &snap.alarms {
        writeln!(out, "  - [{}] at {}: {}", alarm.id, alarm.fire_at, alarm.reason)?;
    }
    writeln!(out, "\nMuted peers ({}):", snap.muted.len())?;
    for peer in &snap.muted {
        writeln!(out, "  - {} ({})", peer.peer_id, peer.reason)?;
    }
    writeln!(out, "\nPacing entries ({}):", snap.pacing.len())?;
    for entry in &snap.pacing {
        writeln!(
            out,
            "  - {} on {} (replies={}, next_wake_at={})",
            entry.peer_id, entry.thread_id, entry.consecutive_replies, entry.next_wake_at
        )?;
    }
    writeln!(out, "\nRecent wake batches ({}):", snap.batches.len())?;
    for batch in &snap.batches {
        writeln!(
            out,
            "  - {} [{}] {} (answered={}, dismissed={}, untouched={})",
            batch.batch_id,
            batch.trigger_kind,
            batch.outcome.as_str(),
            batch.answered_count,
            batch.dismissed_count,
            batch.untouched_count
        )?;
    }
    Ok(())
}

fn handle_enqueue(args: AgentEnqueueArgs) -> Result<ExitCode> {
    let body = if args.body == "-" {
        let mut buf = String::new();
        io::stdin().read_to_string(&mut buf)?;
        buf
    } else {
        args.body
    };
    let priority = match args.priority {
        EnqueuePriorityArg::Waking => MailboxPriority::Waking,
        EnqueuePriorityArg::Passive => MailboxPriority::Passive,
    };
    let peer_role = args.peer_role.map(|r| match r {
        PeerRoleArg::Operator => PeerRole::Operator,
        PeerRoleArg::Archon => PeerRole::Archon,
        PeerRoleArg::Servitor => PeerRole::Servitor,
        PeerRoleArg::Bridge => PeerRole::Bridge,
        PeerRoleArg::System => PeerRole::System,
    });
    let req = RpcMailboxItemRequest {
        agent_name: args.name,
        source: args.source,
        dedupe_key: args.dedupe_key,
        priority,
        peer_id: args.peer,
        peer_role,
        thread_id: args.thread,
        reply_channel: args.reply_channel,
        title: args.title,
        body,
        payload_json: "{}".to_owned(),
        arrived_at: now_epoch_secs(),
    };
    let swarm = resolve_swarm_socket_path()?;
    let result = call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
        rpc_enqueue_mailbox_item(&service, &req).await
    })?;
    let Some((outcome, item_id)) = result else {
        writeln!(io::stderr().lock(), "No daemon is running.")?;
        return Ok(ExitCode::FAILURE);
    };
    let mut out = io::stdout().lock();
    match outcome {
        RpcEnqueueOutcome::Queued => {
            writeln!(out, "Queued {item_id}")?;
            Ok(ExitCode::SUCCESS)
        }
        RpcEnqueueOutcome::Deduplicated => {
            writeln!(out, "Deduplicated {item_id}")?;
            Ok(ExitCode::SUCCESS)
        }
        RpcEnqueueOutcome::UnknownAgent => {
            writeln!(io::stderr().lock(), "Unknown persistent agent.")?;
            Ok(ExitCode::FAILURE)
        }
    }
}

fn handle_close(args: AgentCloseArgs, closure: ItemClosure) -> Result<ExitCode> {
    let swarm = resolve_swarm_socket_path()?;
    let agent = args.agent.unwrap_or_default();
    let item_id = args.item_id;
    let reason = args.reason;
    let done = call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
        rpc_close_mailbox_item(&service, &agent, &item_id, closure, &reason).await
    })?;
    if done.is_none() {
        writeln!(io::stderr().lock(), "No daemon is running.")?;
        return Ok(ExitCode::FAILURE);
    }
    writeln!(io::stdout().lock(), "Marked item as {}.", closure.as_str())?;
    Ok(ExitCode::SUCCESS)
}

fn handle_brief(args: AgentBriefArgs) -> Result<ExitCode> {
    let swarm = resolve_swarm_socket_path()?;
    match args.action {
        BriefAction::Set { key, until, text } => {
            let expires_at = until.as_deref().map(parse_until_date).transpose()?;
            let agent = args.name.clone();
            let k = key.clone();
            let body = text.clone();
            let live = call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
                rpc_set_briefing(&service, &agent, &k, &body, expires_at).await
            })?;
            if live.is_none() {
                let store = open_swarm_store(args.ledger.as_deref())?;
                SwarmStoreBackend::new(store).set_briefing(&args.name, &key, &text, expires_at, now_epoch_secs())?;
            }
            writeln!(io::stdout().lock(), "Set briefing `{key}` for `{}`.", args.name)?;
        }
        BriefAction::Clear { key } => {
            let agent = args.name.clone();
            let k = key.clone();
            let live = call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
                rpc_clear_briefing(&service, &agent, &k).await
            })?;
            if live.is_none() {
                let store = open_swarm_store(args.ledger.as_deref())?;
                SwarmStoreBackend::new(store).clear_briefing(&args.name, &key)?;
            }
            writeln!(io::stdout().lock(), "Cleared briefing `{key}` for `{}`.", args.name)?;
        }
        BriefAction::List => {
            let store = open_swarm_store(args.ledger.as_deref())?;
            let briefings = store.list_active_briefings(&args.name, now_epoch_secs())?;
            let mut out = io::stdout().lock();
            if briefings.is_empty() {
                writeln!(out, "No active briefings for `{}`.", args.name)?;
            } else {
                for brief in briefings {
                    writeln!(out, "{}: {}", brief.brief_key, brief.body)?;
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn handle_mute(args: AgentMuteArgs) -> Result<ExitCode> {
    let swarm = resolve_swarm_socket_path()?;
    match args.action {
        MuteSubcommand::Add { peer_id, reason } => {
            let agent = args.name.clone();
            let peer = peer_id.clone();
            let r = reason.clone();
            let live = call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
                rpc_set_mute(&service, &agent, &peer, MuteAction::Mute, &r).await
            })?;
            if live.is_none() {
                let store = open_swarm_store(args.ledger.as_deref())?;
                SwarmStoreBackend::new(store).set_mute(
                    &args.name,
                    &peer_id,
                    MuteAction::Mute,
                    &reason,
                    now_epoch_secs(),
                )?;
            }
            writeln!(io::stdout().lock(), "Muted `{peer_id}` for `{}`.", args.name)?;
        }
        MuteSubcommand::Remove { peer_id } => {
            let agent = args.name.clone();
            let peer = peer_id.clone();
            let live = call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
                rpc_set_mute(&service, &agent, &peer, MuteAction::Unmute, "").await
            })?;
            if live.is_none() {
                let store = open_swarm_store(args.ledger.as_deref())?;
                SwarmStoreBackend::new(store).set_mute(
                    &args.name,
                    &peer_id,
                    MuteAction::Unmute,
                    "",
                    now_epoch_secs(),
                )?;
            }
            writeln!(io::stdout().lock(), "Unmuted `{peer_id}` for `{}`.", args.name)?;
        }
        MuteSubcommand::List => {
            let store = open_swarm_store(args.ledger.as_deref())?;
            let peers = store.list_muted_peers(&args.name)?;
            let mut out = io::stdout().lock();
            if peers.is_empty() {
                writeln!(out, "No muted peers for `{}`.", args.name)?;
            } else {
                for peer in peers {
                    writeln!(out, "{} ({})", peer.peer_id, peer.reason)?;
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn handle_wake(args: &AgentWakeArgs) -> Result<ExitCode> {
    let swarm = resolve_swarm_socket_path()?;
    let agent = args.name.clone();
    let reason = args.reason.clone();
    let done = call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
        rpc_trigger_wake(&service, &agent, &reason).await
    })?;
    if done.is_none() {
        writeln!(io::stderr().lock(), "No daemon is running.")?;
        return Ok(ExitCode::FAILURE);
    }
    writeln!(io::stdout().lock(), "Triggered wake for `{}`.", args.name)?;
    Ok(ExitCode::SUCCESS)
}

fn handle_alarm(args: AgentAlarmArgs) -> Result<ExitCode> {
    let swarm = resolve_swarm_socket_path()?;
    let agent_name = args.agent.unwrap_or_default();
    let now = now_epoch_secs();
    match args.action {
        AlarmSubcommand::Set { delay, at, reason } => {
            let fire_at = parse_alarm_time(delay.as_deref(), at.as_deref(), now)?;
            let agent = agent_name.clone();
            let reason_rpc = reason.clone();
            let live = call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
                rpc_schedule_alarm(&service, &agent, fire_at, &reason_rpc).await
            })?;
            let alarm = match live {
                Some(alarm) => alarm,
                None => {
                    if agent_name.trim().is_empty() {
                        writeln!(io::stderr().lock(), "No daemon is running (pass --agent <name> for offline mode).")?;
                        return Ok(ExitCode::FAILURE);
                    }
                    let store = open_swarm_store(args.ledger.as_deref())?;
                    SwarmStoreBackend::new(store).schedule_alarm(&agent_name, fire_at, &reason, "operator", now)?
                }
            };
            writeln!(
                io::stdout().lock(),
                "Scheduled alarm {} for `{}` at {}.",
                alarm.id,
                alarm.agent_name,
                alarm.fire_at
            )?;
        }
        AlarmSubcommand::List => {
            let agent = agent_name.clone();
            let live = call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
                rpc_list_alarms(&service, &agent).await
            })?;
            let alarms = match live {
                Some(alarms) => alarms,
                None => {
                    if agent_name.trim().is_empty() {
                        writeln!(io::stderr().lock(), "No daemon is running (pass --agent <name> for offline mode).")?;
                        return Ok(ExitCode::FAILURE);
                    }
                    let store = open_swarm_store(args.ledger.as_deref())?;
                    SwarmStoreBackend::new(store).list_alarms(&agent_name)?
                }
            };
            let mut out = io::stdout().lock();
            if alarms.is_empty() {
                writeln!(out, "No pending alarms.")?;
            } else {
                for alarm in alarms {
                    writeln!(out, "{} at {} (by {}): {}", alarm.id, alarm.fire_at, alarm.created_by, alarm.reason)?;
                }
            }
        }
        AlarmSubcommand::Cancel { alarm_id } => {
            let agent = agent_name.clone();
            let id_rpc = alarm_id.clone();
            let live = call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
                rpc_cancel_alarm(&service, &agent, &id_rpc).await
            })?;
            let cancelled = match live {
                Some(cancelled) => cancelled,
                None => {
                    if agent_name.trim().is_empty() {
                        writeln!(io::stderr().lock(), "No daemon is running (pass --agent <name> for offline mode).")?;
                        return Ok(ExitCode::FAILURE);
                    }
                    let store = open_swarm_store(args.ledger.as_deref())?;
                    SwarmStoreBackend::new(store).cancel_alarm(&agent_name, &alarm_id)?
                }
            };
            if cancelled {
                writeln!(io::stdout().lock(), "Cancelled alarm {alarm_id}.")?;
            } else {
                writeln!(io::stdout().lock(), "No pending alarm matched {alarm_id}.")?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn parse_alarm_time(delay: Option<&str>, at: Option<&str>, now_secs: u64) -> Result<u64> {
    match (delay, at) {
        (Some(raw), None) => Ok(now_secs.saturating_add(parse_relative_duration(raw)?)),
        (None, Some(raw)) => parse_absolute_timestamp(raw),
        (None, None) => Err(Error::Validation("specify either `--in <duration>` or `--at <timestamp>`".to_owned())),
        (Some(_), Some(_)) => Err(Error::Validation("specify only one of `--in` or `--at`".to_owned())),
    }
}

fn parse_relative_duration(raw: &str) -> Result<u64> {
    let trimmed = raw.trim();
    if trimmed.len() < 2 {
        return Err(Error::Validation(format!("invalid duration `{raw}` (expected e.g. `30m`, `48h`, `7d`, `90s`)")));
    }
    let (digits, unit) = trimmed.split_at(trimmed.len() - 1);
    let value: u64 = digits.parse().map_err(|err| {
        Error::Validation(format!("invalid duration `{raw}` ({err}; expected e.g. `30m`, `48h`, `7d`, `90s`)"))
    })?;
    if value == 0 {
        return Err(Error::Validation("alarm delay must be greater than zero".to_owned()));
    }
    let multiplier = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        _ => {
            return Err(Error::Validation(format!(
                "unsupported duration unit `{unit}` in `{raw}` (expected `s`, `m`, `h`, or `d`)"
            )));
        }
    };
    value.checked_mul(multiplier).ok_or_else(|| Error::Validation(format!("duration `{raw}` overflows seconds")))
}

fn parse_absolute_timestamp(raw: &str) -> Result<u64> {
    let trimmed = raw.trim();
    if let Ok(epoch) = trimmed.parse::<u64>() {
        return Ok(epoch);
    }
    let ts: Timestamp = trimmed.parse().map_err(|err| {
        Error::Validation(format!("invalid --at timestamp `{raw}` (expected RFC 3339 or Unix epoch): {err}"))
    })?;
    u64::try_from(ts.as_second())
        .map_err(|err| Error::Validation(format!("--at timestamp `{raw}` precedes Unix epoch: {err}")))
}

fn handle_attach(args: &AgentAttachArgs) -> Result<ExitCode> {
    let swarm = resolve_swarm_socket_path()?;
    let daemon_cfg = load_optional_daemon_config_with_valid_archons(args.config.as_deref())?;
    let agent_cfg = daemon_cfg.as_ref().and_then(|cfg| cfg.archons.iter().find(|a| a.name == args.name));
    // An archon without a config would resume outside its sandbox.
    if agent_cfg.is_none() && args.name != Role::Aeon.as_str() {
        return Err(Error::Config(format!(
            "no config defines an archon `{}`, so there is no sandbox to resume it in",
            args.name
        )));
    }
    let agent = args.name.clone();
    let prep = call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
        rpc_prepare_attach(&service, &agent).await
    })?;
    let Some(prep) = prep else {
        writeln!(io::stderr().lock(), "No daemon is running.")?;
        return Ok(ExitCode::FAILURE);
    };

    let archon = match daemon_cfg.as_ref().zip(agent_cfg) {
        Some((config, archon)) => {
            Some(AttachedArchon { config, archon, identity: agent_identity(config, args.config.as_deref())? })
        }
        None => None,
    };
    let resume_result = run_interactive_resume(&args.name, &prep.harness, &prep.session_id, archon.as_ref());
    let agent_done = args.name.clone();
    drop(call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
        rpc_complete_attach(&service, &agent_done).await
    }));
    resume_result?;
    Ok(ExitCode::SUCCESS)
}

/// A configured archon, and who its tools act as.
struct AttachedArchon<'a> {
    config: &'a DaemonConfig,
    archon: &'a ArchonConfig,
    identity: AgentIdentityConfig,
}

fn run_interactive_resume(
    agent_name: &str,
    harness: &str,
    session_id: &str,
    archon: Option<&AttachedArchon<'_>>,
) -> Result<()> {
    let mut sandbox_host = SandboxHost::for_machine()?;
    // No daemon may have run since the last reboot, so the slice may not have its limits yet.
    if let Some(AttachedArchon { config, .. }) = archon
        && let Some(reason) = sandbox_host.limit_agents(Shares::of_machine(config))
    {
        writeln!(io::stderr().lock(), "{agent_name} runs without CPU and memory limits, because {reason}")?;
    }
    let worktrees = if archon.is_some() { open_ledger(None)?.archon_worktrees()? } else { Vec::new() };
    let (argv, cwd, env) = build_attach_command(agent_name, harness, session_id, archon, &sandbox_host, &worktrees)?;
    let (program, rest) =
        argv.split_first().ok_or_else(|| Error::Config("interactive attach command is empty".to_owned()))?;
    let status = Process::new(program).args(rest).current_dir(&cwd).envs(&env).status()?;
    if !status.success() {
        return Err(Error::Config(format!("interactive attach `{program}` exited with {status}")));
    }
    Ok(())
}

/// Builds the command that resumes `session_id` of `agent_name` in this terminal, its directory, and its environment. A
/// configured archon runs in the sandbox and as the identity that a woken one has. The aeon has none, so it gets only its sockets.
fn build_attach_command(
    agent_name: &str,
    harness: &str,
    session_id: &str,
    archon: Option<&AttachedArchon<'_>>,
    sandbox_host: &SandboxHost,
    worktrees: &[ArchonWorktree],
) -> Result<(Vec<String>, PathBuf, BTreeMap<String, String>)> {
    if session_id.trim().is_empty() {
        return Err(Error::Config("agent has no active session ID to resume yet".to_owned()));
    }
    let Some(AttachedArchon { config, archon, identity }) = archon else {
        let env = BTreeMap::from([
            (BOARD_SOCKET_ENV.to_owned(), agent_socket_path(agent_name)?.display().to_string()),
            (SWARM_SOCKET_ENV.to_owned(), agent_swarm_socket_path(agent_name)?.display().to_string()),
            (ARCHON_ENV.to_owned(), agent_name.to_owned()),
        ]);
        return Ok((resume_command(harness, session_id, None)?, std::env::current_dir()?, env));
    };
    let ArchonLaunch { scope, sandbox, folder } = archon_launch(config, archon, sandbox_host, worktrees)?;
    let environment = AgentEnvironment::for_archon(&archon.name, &config.agents).to_environment_bundle();
    let attribution = AttributionCheck::for_setting(environment.declared.model_attribution())?;
    let resumed = resume_command(harness, session_id, Some(&folder.sessions()))?;
    let resumed = wrap_with_identity(resumed, identity, &attribution)?;
    Ok(([scope, sandbox, resumed].concat(), folder.workspace(), BTreeMap::new()))
}

/// Returns the command that resumes `session_id` in `harness`. A configured archon keeps its sessions in `session_dir`.
///
/// Its resumed session compacts only at the model's window, as a woken one does, so that the user's own setting cannot
/// compact it before its handoff. The pi session loads no extension that compacts it.
fn resume_command(harness: &str, session_id: &str, session_dir: Option<&Path>) -> Result<Vec<String>> {
    let compaction = session_dir.map(|_| Compaction::AtModelWindow);
    match harness {
        "claude" | "" => {
            let mut cmd = vec!["claude".to_owned(), "--resume".to_owned(), session_id.to_owned()];
            cmd.extend(compaction.into_iter().flat_map(|c| ["--autocompact".to_owned(), c.claude_autocompact()]));
            Ok(cmd)
        }
        "antigravity" => {
            let env = compaction.into_iter().flat_map(|c| ["env".to_owned(), c.agy_override()]);
            Ok(env.chain(["agy".to_owned(), "--resume".to_owned(), session_id.to_owned()]).collect())
        }
        "pi" => {
            let mut cmd = vec!["pi".to_owned()];
            if let Some(dir) = session_dir {
                cmd.extend(["--session-dir".to_owned(), dir.display().to_string()]);
            }
            cmd.extend(["--session".to_owned(), session_id.to_owned()]);
            Ok(cmd)
        }
        other => Err(Error::Config(format!("cannot attach interactively to unsupported harness `{other}`"))),
    }
}

fn handle_tail(args: &AgentTailArgs) -> Result<ExitCode> {
    let swarm = resolve_swarm_socket_path()?;
    let name = args.name.clone();
    let limit = args.limit;
    let follow = args.follow;
    let read = call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
        let records = rpc_recent_logs(&service, 0, u32::MAX).await?;
        let matched: Vec<&LogRecord> = records.iter().filter(|r| matches_agent(r, &name)).collect();
        print_records(matched.iter().skip(matched.len().saturating_sub(limit)).copied())?;
        if follow {
            let mut after = records.iter().map(|r| r.seq).fold(0, u64::max);
            loop {
                tokio::time::sleep(TAIL_POLL_INTERVAL).await;
                let Ok(more) = rpc_recent_logs(&service, after, u32::MAX).await else {
                    writeln!(io::stdout().lock(), "The daemon stopped.")?;
                    break;
                };
                print_records(more.iter().filter(|r| matches_agent(r, &name)))?;
                after = more.iter().map(|r| r.seq).fold(after, u64::max);
            }
        }
        Ok(())
    })?;
    if read.is_none() {
        writeln!(io::stderr().lock(), "No daemon is running.")?;
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}

fn matches_agent(record: &LogRecord, name: &str) -> bool {
    if record.block != LogBlock::None {
        return false;
    }
    record.text.contains(name) || record.sentences.iter().any(|s| s.contains(name))
}

fn print_records<'a>(records: impl Iterator<Item = &'a LogRecord>) -> io::Result<()> {
    let mut out = io::stdout().lock();
    for record in records {
        let body = if record.sentences.is_empty() { record.text.clone() } else { record.sentences.join(" ") };
        writeln!(out, "{} {} {body}", record.timestamp, record.verb)?;
    }
    Ok(())
}

fn open_swarm_store(ledger_path: Option<&Path>) -> Result<SwarmStore> {
    let path = resolve_ledger_path(ledger_path)?;
    SwarmStore::open(&path)
}

fn parse_until_date(raw: &str) -> Result<u64> {
    let date: Date = raw
        .parse()
        .map_err(|err| Error::Validation(format!("invalid --until date `{raw}` (expected YYYY-MM-DD): {err}")))?;
    let dt = date.at(23, 59, 59, 0);
    let ts = TimeZone::UTC
        .to_timestamp(dt)
        .map_err(|err| Error::Validation(format!("invalid UTC timestamp for `{raw}`: {err}")))?;
    u64::try_from(ts.as_second())
        .map_err(|err| Error::Validation(format!("--until date `{raw}` precedes Unix epoch: {err}")))
}

#[cfg(test)]
mod tests {
    use egregore_contracts::{LogBlock, LogRecord, LogTone};
    use egregore_swarm_core::ArchonSummary;

    use super::{build_attach_command, format_summary_line, matches_agent, parse_alarm_time, parse_until_date};

    #[test]
    fn parse_alarm_time_accepts_relative_durations_and_timestamps_and_rejects_bad_input() {
        // Execute & Assert
        assert_eq!(parse_alarm_time(Some("30m"), None, 1_000).expect("30m"), 2_800);
        assert_eq!(parse_alarm_time(Some("48h"), None, 1_000).expect("48h"), 173_800);
        assert_eq!(parse_alarm_time(Some("2d"), None, 1_000).expect("2d"), 173_800);
        assert_eq!(parse_alarm_time(Some("15s"), None, 1_000).expect("15s"), 1_015);
        assert_eq!(parse_alarm_time(None, Some("1798243199"), 1_000).expect("epoch"), 1_798_243_199);
        assert_eq!(parse_alarm_time(None, Some("2026-12-25T23:59:59Z"), 1_000).expect("rfc3339"), 1_798_243_199);
        assert!(parse_alarm_time(Some("0h"), None, 1_000).is_err());
        assert!(parse_alarm_time(Some("5w"), None, 1_000).is_err());
        assert!(parse_alarm_time(None, None, 1_000).is_err());
    }

    #[test]
    fn parse_until_date_accepts_iso_date_at_end_of_utc_day_and_rejects_malformed() {
        // Setup & Execute
        let valid = parse_until_date("2026-12-25").expect("valid date");
        let invalid = parse_until_date("25/12/2026");

        // Assert
        assert_eq!(valid, 1_798_243_199);
        assert!(invalid.is_err());
    }

    #[test]
    fn format_summary_line_and_matches_agent_and_resume_validation_behave_as_expected() {
        // Setup
        let summary = ArchonSummary {
            name: "herald".to_owned(),
            lifecycle: "on_demand".to_owned(),
            state: "warm_idle".to_owned(),
            queued_waking: 2,
            queued_passive: 1,
            next_wake_at: None,
            last_context_tokens: 12_000,
            wakes_today: 4,
            refused_wakes_today: 1,
            last_batch_outcome: "completed".to_owned(),
        };
        let matching_text = LogRecord {
            seq: 1,
            timestamp: "t".to_owned(),
            verb: "agent-wake".to_owned(),
            text: "herald woke".to_owned(),
            sentences: Vec::new(),
            tone: LogTone::Quiet,
            block: LogBlock::None,
            next_pass: None,
        };
        let matching_sentence =
            LogRecord { text: String::new(), sentences: vec!["herald held".to_owned()], ..matching_text.clone() };
        let non_matching = LogRecord { text: "other agent".to_owned(), ..matching_text.clone() };
        let block_record = LogRecord { block: LogBlock::PassStart, ..matching_text.clone() };

        // Execute
        let line = format_summary_line(&summary);
        let dir = std::env::temp_dir().join(format!("egregore-attach-test-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        let host = egregore_swarm_runtime::sandbox::SandboxHost {
            bwrap: Some(std::path::PathBuf::from("/usr/bin/bwrap")),
            systemd_run: None,
            slice_shares: egregore_swarm_runtime::agent_slice::Shares::default(),
            home: dir.join("home"),
            runtime_dir: Some(dir.join("run")),
            state_dir: dir.join("state"),
            memory_dir: dir.join("memory"),
            broker_socket: dir.join("run/broker.sock"),
            read_only: Vec::new(),
            writable: Vec::new(),
            locked: Vec::new(),
            masked: Vec::new(),
        };
        let cfg =
            egregore_factory_rules::daemon::DaemonConfig::parse("[archons.herald]\ncpu_share = 0.05\n").expect("cfg");
        let identity = super::AgentIdentityConfig::Untouched;
        let herald = super::AttachedArchon { config: &cfg, archon: &cfg.archons[0], identity };
        let herald = Some(&herald);
        let [claude, agy] = ["claude", "antigravity"].map(|harness| {
            let (argv, _, _) =
                build_attach_command("herald", harness, "sess-1", herald, &host, &[]).expect("configured attach");
            argv
        });
        let empty_resume = build_attach_command("herald", "claude", "", None, &host, &[]);
        let bad_harness = build_attach_command("herald", "unknown", "sess-1", None, &host, &[]);
        let (pi_argv, pi_cwd, _) =
            build_attach_command("herald", "pi", "sess-1", herald, &host, &[]).expect("pi attach");
        let whole = egregore_factory_rules::share::CpuShare::new(1.0).expect("a share");
        let limited = egregore_swarm_runtime::sandbox::SandboxHost {
            systemd_run: Some(std::path::PathBuf::from("/usr/bin/systemd-run")),
            slice_shares: egregore_swarm_runtime::agent_slice::Shares { cpu: Some(whole), memory: None },
            ..host.clone()
        };
        let (scoped_argv, _, _) =
            build_attach_command("herald", "pi", "sess-1", herald, &limited, &[]).expect("scoped attach");
        let (aeon_argv, _, aeon_env) =
            build_attach_command("aeon", "pi", "sess-1", None, &limited, &[]).expect("aeon attach");

        // Assert
        assert!(line.contains("herald") && line.contains("queue=2/1") && line.contains("last=completed"), "{line}");
        assert!(matches_agent(&matching_text, "herald"));
        assert!(matches_agent(&matching_sentence, "herald"));
        assert!(!matches_agent(&non_matching, "herald"));
        assert!(claude.windows(2).any(|w| w == ["--autocompact", "1000000"]), "{claude:?}");
        assert!(agy.iter().any(|w| w == "AGY_CLI_AUTO_COMPACT_OVERRIDE=100%"), "{agy:?}");
        assert_eq!(scoped_argv[0], "/usr/bin/systemd-run");
        assert!(scoped_argv.join(" ").contains(" -- /usr/bin/bwrap "), "{scoped_argv:?}");
        assert!(!matches_agent(&block_record, "herald"));
        assert!(empty_resume.is_err());
        assert!(bad_harness.is_err());
        assert_eq!(pi_argv[0], "/usr/bin/bwrap");
        assert!(
            pi_argv
                .windows(2)
                .any(|w| w == ["--session-dir", &dir.join("state/archons/herald/sessions").display().to_string()])
        );
        assert!(pi_argv.windows(2).any(|w| w == ["--session", "sess-1"]));
        assert!(!pi_argv.iter().any(|arg| arg == "CARGO_BUILD_JOBS"), "{pi_argv:?}");
        let jobs = |share| egregore_swarm_runtime::agent_slice::build_jobs(share).expect("jobs").to_string();
        let own = jobs(egregore_factory_rules::share::CpuShare::new(0.05).expect("a share"));
        assert!(scoped_argv.windows(3).any(|w| w == ["--setenv", "CARGO_BUILD_JOBS", &own]), "{scoped_argv:?}");
        assert_eq!(aeon_argv, ["pi", "--session", "sess-1"]);
        assert!(pi_argv.windows(3).any(|w| w == ["--setenv", "EGREGORE_ARCHON", "herald"]), "{pi_argv:?}");
        assert_eq!(aeon_env.get("EGREGORE_ARCHON").map(String::as_str), Some("aeon"));
        assert_eq!(pi_cwd, dir.join("state/archons/herald/workspace"));
        drop(std::fs::remove_dir_all(&dir));
    }
}

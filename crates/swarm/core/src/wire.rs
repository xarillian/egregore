//! Conversions between `swarm` types and the generated `swarm_capnp` builders and readers.

use std::collections::BTreeMap;
use std::path::PathBuf;

use egregore_contracts::swarm_capnp as sc;
use egregore_contracts::wire::{list_len, write_list};
use egregore_contracts::{
    ActivityMark, AgentCounts, Cooldown, DaemonPollingState, HeldMessage, LogBlock, LogRecord, LogTone, PollingUndo,
    PressureSpan, TerminalActivity, TerminalInfo, UsageLimit,
};

use crate::{
    AgentAlarm, AlarmStatus, ArchonActivity, ArchonChange, ArchonChangeKind, ArchonMail, ArchonSession, ArchonState,
    ArchonSummary, ArchonWake, BatchOutcome, ItemClosure, MailboxPriority, PeerRole, RpcEnqueueOutcome,
    RpcMailboxItemRequest, TriggerKind,
};

pub fn to_capnp_polling(state: DaemonPollingState) -> sc::PollingState {
    match state {
        DaemonPollingState::Polling => sc::PollingState::Polling,
        DaemonPollingState::Paused => sc::PollingState::Paused,
        DaemonPollingState::Stopped => sc::PollingState::Stopped,
    }
}

pub fn from_capnp_polling(state: sc::PollingState) -> DaemonPollingState {
    match state {
        sc::PollingState::Polling => DaemonPollingState::Polling,
        sc::PollingState::Paused => DaemonPollingState::Paused,
        sc::PollingState::Stopped => DaemonPollingState::Stopped,
    }
}

pub fn to_capnp_tone(tone: LogTone) -> sc::LogTone {
    match tone {
        LogTone::Plain => sc::LogTone::Plain,
        LogTone::Quiet => sc::LogTone::Quiet,
        LogTone::Warning => sc::LogTone::Warning,
    }
}

pub fn from_capnp_tone(tone: sc::LogTone) -> LogTone {
    match tone {
        sc::LogTone::Plain => LogTone::Plain,
        sc::LogTone::Quiet => LogTone::Quiet,
        sc::LogTone::Warning => LogTone::Warning,
    }
}

pub fn to_capnp_block(block: LogBlock) -> sc::LogBlock {
    match block {
        LogBlock::None => sc::LogBlock::None,
        LogBlock::PassStart => sc::LogBlock::PassStart,
        LogBlock::PassEnd => sc::LogBlock::PassEnd,
    }
}

pub fn from_capnp_block(block: sc::LogBlock) -> LogBlock {
    match block {
        sc::LogBlock::None => LogBlock::None,
        sc::LogBlock::PassStart => LogBlock::PassStart,
        sc::LogBlock::PassEnd => LogBlock::PassEnd,
    }
}

pub fn write_log_record(mut builder: sc::log_record::Builder<'_>, rec: &LogRecord) {
    builder.reborrow().init_seq().set_value(rec.seq);
    builder.set_timestamp(&rec.timestamp);
    builder.set_verb(&rec.verb);
    builder.set_text(&rec.text);
    let mut sentences = builder.reborrow().init_sentences(list_len(rec.sentences.len()));
    for (i, sentence) in (0..).zip(&rec.sentences) {
        sentences.set(i, sentence);
    }
    builder.set_tone(to_capnp_tone(rec.tone));
    builder.set_block(to_capnp_block(rec.block));
    if let Some(next_pass) = &rec.next_pass {
        builder.set_has_next_pass(true);
        builder.set_next_pass(next_pass);
    } else {
        builder.set_has_next_pass(false);
    }
}

/// Reads a [`LogRecord`] from `reader`.
///
/// # Errors
///
/// Returns an error if a field is unreadable, not valid UTF-8, or holds a value outside the schema.
pub fn read_log_record(reader: sc::log_record::Reader<'_>) -> capnp::Result<LogRecord> {
    let seq = reader.get_seq()?.get_value();
    let timestamp = reader.get_timestamp()?.to_string()?;
    let verb = reader.get_verb()?.to_string()?;
    let text = reader.get_text()?.to_string()?;
    let sentences = reader.get_sentences()?.iter().map(|item| Ok(item?.to_string()?)).collect::<capnp::Result<_>>()?;
    let tone = from_capnp_tone(reader.get_tone()?);
    let block = from_capnp_block(reader.get_block()?);
    let next_pass = if reader.get_has_next_pass() { Some(reader.get_next_pass()?.to_string()?) } else { None };
    Ok(LogRecord { seq, timestamp, verb, text, sentences, tone, block, next_pass })
}

pub fn write_terminal(mut builder: sc::terminal_snapshot::Builder<'_>, t: &TerminalInfo) {
    builder.set_address(&t.address);
    if let Some(name) = &t.name {
        builder.set_has_name(true);
        builder.set_name(name);
    }
    builder.set_cwd(t.cwd.to_string_lossy().as_ref());
    builder.set_status_state(&t.status_state);
    let mut labels = builder.reborrow().init_labels(list_len(t.labels.len()));
    for (i, (k, v)) in (0..).zip(&t.labels) {
        let mut kv = labels.reborrow().get(i);
        kv.set_key(k);
        kv.set_value(v);
    }
    if let Some(started) = t.activity.started_at_epoch_secs {
        builder.set_has_started_at(true);
        builder.set_started_at(started);
    }
    if let Some(since) = t.activity.status_since_epoch_secs {
        builder.set_has_status_since(true);
        builder.set_status_since(since);
    }
    if let Some(msg) = &t.activity.status_message {
        builder.set_has_status_message(true);
        builder.set_status_message(msg);
    }
    if let Some(fg) = &t.activity.foreground {
        builder.set_has_foreground(true);
        builder.set_foreground(fg);
    }
    if let Some(limit) = &t.activity.usage_limit {
        builder.set_has_usage_limit(true);
        builder.set_usage_limit_text(&limit.notice);
        if let Some(resets) = limit.resets_at {
            builder.set_has_usage_limit_resets_at(true);
            builder.set_usage_limit_resets_at(resets);
        }
    }
}

/// Reads a [`TerminalInfo`] from `reader`.
///
/// # Errors
///
/// Returns an error if a field is unreadable or not valid UTF-8.
pub fn read_terminal(reader: sc::terminal_snapshot::Reader<'_>) -> capnp::Result<TerminalInfo> {
    let address = reader.get_address()?.to_string()?;
    let name = if reader.get_has_name() { Some(reader.get_name()?.to_string()?) } else { None };
    let cwd = PathBuf::from(reader.get_cwd()?.to_string()?);
    let status_state = reader.get_status_state()?.to_string()?;
    let labels = reader
        .get_labels()?
        .iter()
        .map(|kv| Ok((kv.get_key()?.to_string()?, kv.get_value()?.to_string()?)))
        .collect::<capnp::Result<BTreeMap<_, _>>>()?;
    let started_at_epoch_secs = reader.get_has_started_at().then_some(reader.get_started_at());
    let status_since_epoch_secs = reader.get_has_status_since().then_some(reader.get_status_since());
    let status_message =
        if reader.get_has_status_message() { Some(reader.get_status_message()?.to_string()?) } else { None };
    let foreground = if reader.get_has_foreground() { Some(reader.get_foreground()?.to_string()?) } else { None };
    let usage_limit = if reader.get_has_usage_limit() {
        Some(UsageLimit {
            notice: reader.get_usage_limit_text()?.to_string()?,
            resets_at: reader.get_has_usage_limit_resets_at().then_some(reader.get_usage_limit_resets_at()),
        })
    } else {
        None
    };
    Ok(TerminalInfo {
        address,
        name,
        cwd,
        status_state,
        labels,
        activity: TerminalActivity {
            started_at_epoch_secs,
            status_since_epoch_secs,
            status_message,
            foreground,
            usage_limit,
        },
    })
}

pub fn write_activity_mark(mut builder: sc::activity_mark_record::Builder<'_>, mark: &ActivityMark) {
    builder.set_terminal(&mark.terminal);
    builder.set_state(&mark.state);
    if let Some(msg) = &mark.status_message {
        builder.set_has_status_message(true);
        builder.set_status_message(msg);
    }
    if let Some(fg) = &mark.foreground {
        builder.set_has_foreground(true);
        builder.set_foreground(fg);
    }
    builder.set_since(mark.since);
    write_list(builder.init_pressure(list_len(mark.pressure.len())), &mark.pressure, write_pressure_span);
}

fn write_pressure_span(mut builder: sc::pressure_span_record::Builder<'_>, span: &PressureSpan) {
    builder.set_from(span.from);
    builder.set_until(span.until);
}

/// Reads an [`ActivityMark`] from `reader`.
///
/// # Errors
///
/// Returns an error if a field is unreadable or not valid UTF-8.
pub fn read_activity_mark(reader: sc::activity_mark_record::Reader<'_>) -> capnp::Result<ActivityMark> {
    let status_message =
        if reader.get_has_status_message() { Some(reader.get_status_message()?.to_string()?) } else { None };
    let foreground = if reader.get_has_foreground() { Some(reader.get_foreground()?.to_string()?) } else { None };
    Ok(ActivityMark {
        terminal: reader.get_terminal()?.to_string()?,
        state: reader.get_state()?.to_string()?,
        status_message,
        foreground,
        since: reader.get_since(),
        pressure: reader.get_pressure()?.iter().map(read_pressure_span).collect(),
    })
}

fn read_pressure_span(reader: sc::pressure_span_record::Reader<'_>) -> PressureSpan {
    PressureSpan { from: reader.get_from(), until: reader.get_until() }
}

pub fn write_held_message(mut builder: sc::held_message_record::Builder<'_>, msg: &HeldMessage, held_at: u64) {
    builder.set_terminal(&msg.terminal);
    builder.set_about(&msg.about);
    builder.set_reason(&msg.reason);
    builder.set_held_at(held_at);
}

/// Reads a [`HeldMessage`] and when it was held from `reader`.
///
/// # Errors
///
/// Returns an error if a field is unreadable or not valid UTF-8.
pub fn read_held_message(reader: sc::held_message_record::Reader<'_>) -> capnp::Result<(HeldMessage, u64)> {
    Ok((
        HeldMessage {
            terminal: reader.get_terminal()?.to_string()?,
            about: reader.get_about()?.to_string()?,
            reason: reader.get_reason()?.to_string()?,
        },
        reader.get_held_at(),
    ))
}

pub fn write_cooldown(mut builder: sc::cooldown::Builder<'_>, cooldown: &Cooldown) {
    builder.set_harness(&cooldown.harness);
    if let Some(model) = &cooldown.model {
        builder.set_has_model(true);
        builder.set_model(model);
    }
    builder.set_until(cooldown.until);
}

/// Reads a [`Cooldown`] from `reader`.
///
/// # Errors
///
/// Returns an error if a field is unreadable or not valid UTF-8.
pub fn read_cooldown(reader: sc::cooldown::Reader<'_>) -> capnp::Result<Cooldown> {
    let model = if reader.get_has_model() { Some(reader.get_model()?.to_string()?) } else { None };
    Ok(Cooldown { harness: reader.get_harness()?.to_string()?, model, until: reader.get_until() })
}

pub fn write_agent_counts(mut builder: sc::agent_counts::Builder<'_>, counts: &AgentCounts) {
    builder.set_working(u32::try_from(counts.working).unwrap_or(u32::MAX));
    builder.set_waiting(u32::try_from(counts.waiting).unwrap_or(u32::MAX));
    builder.set_aeon(&counts.aeon);
    builder.set_stopping(u32::try_from(counts.stopping).unwrap_or(u32::MAX));
    builder.set_stopped(u32::try_from(counts.stopped).unwrap_or(u32::MAX));
}

/// Reads an [`AgentCounts`] from `reader`.
///
/// # Errors
///
/// Returns an error if a field is unreadable or not valid UTF-8.
pub fn read_agent_counts(reader: sc::agent_counts::Reader<'_>) -> capnp::Result<AgentCounts> {
    Ok(AgentCounts {
        working: usize::try_from(reader.get_working()).unwrap_or(usize::MAX),
        waiting: usize::try_from(reader.get_waiting()).unwrap_or(usize::MAX),
        aeon: reader.get_aeon()?.to_string()?,
        stopping: usize::try_from(reader.get_stopping()).unwrap_or(usize::MAX),
        stopped: usize::try_from(reader.get_stopped()).unwrap_or(usize::MAX),
    })
}

pub fn write_polling_undo(mut builder: sc::polling_undo::Builder<'_>, undo: &PollingUndo) {
    builder.set_id(undo.id);
    builder.set_from(to_capnp_polling(undo.from));
    builder.set_to(to_capnp_polling(undo.to));
    builder.set_undo_until_ms(undo.undo_until_ms);
    builder.set_undo_ms(undo.undo_ms);
}

/// Reads a [`PollingUndo`] from `reader`.
///
/// # Errors
///
/// Returns an error if a state is not in the schema.
pub fn read_polling_undo(reader: sc::polling_undo::Reader<'_>) -> capnp::Result<PollingUndo> {
    Ok(PollingUndo {
        id: reader.get_id(),
        from: from_capnp_polling(reader.get_from()?),
        to: from_capnp_polling(reader.get_to()?),
        undo_until_ms: reader.get_undo_until_ms(),
        undo_ms: reader.get_undo_ms(),
    })
}

pub const fn to_capnp_priority(priority: MailboxPriority) -> sc::MailboxPriority {
    match priority {
        MailboxPriority::Waking => sc::MailboxPriority::Waking,
        MailboxPriority::Passive => sc::MailboxPriority::Passive,
    }
}

pub const fn from_capnp_priority(priority: sc::MailboxPriority) -> MailboxPriority {
    match priority {
        sc::MailboxPriority::Waking => MailboxPriority::Waking,
        sc::MailboxPriority::Passive => MailboxPriority::Passive,
    }
}

pub const fn to_capnp_enqueue_outcome(outcome: RpcEnqueueOutcome) -> sc::EnqueueOutcome {
    match outcome {
        RpcEnqueueOutcome::Queued => sc::EnqueueOutcome::Queued,
        RpcEnqueueOutcome::Deduplicated => sc::EnqueueOutcome::Deduplicated,
        RpcEnqueueOutcome::UnknownAgent => sc::EnqueueOutcome::UnknownAgent,
    }
}

pub const fn from_capnp_enqueue_outcome(outcome: sc::EnqueueOutcome) -> RpcEnqueueOutcome {
    match outcome {
        sc::EnqueueOutcome::Queued => RpcEnqueueOutcome::Queued,
        sc::EnqueueOutcome::Deduplicated => RpcEnqueueOutcome::Deduplicated,
        sc::EnqueueOutcome::UnknownAgent => RpcEnqueueOutcome::UnknownAgent,
    }
}

pub const fn to_capnp_closure(closure: ItemClosure) -> sc::ItemClosure {
    match closure {
        ItemClosure::Answered => sc::ItemClosure::Answered,
        ItemClosure::Dismissed => sc::ItemClosure::Dismissed,
    }
}

pub const fn from_capnp_closure(closure: sc::ItemClosure) -> ItemClosure {
    match closure {
        sc::ItemClosure::Answered => ItemClosure::Answered,
        sc::ItemClosure::Dismissed => ItemClosure::Dismissed,
    }
}

pub fn write_mailbox_item_request(mut builder: sc::mailbox_item_request::Builder<'_>, req: &RpcMailboxItemRequest) {
    builder.set_agent_name(&req.agent_name);
    builder.set_source(&req.source);
    builder.set_dedupe_key(&req.dedupe_key);
    builder.set_priority(to_capnp_priority(req.priority));
    builder.set_peer_id(req.peer_id.as_deref().unwrap_or(""));
    builder.set_peer_role(req.peer_role.map_or("", PeerRole::as_str));
    builder.set_thread_id(req.thread_id.as_deref().unwrap_or(""));
    builder.set_reply_channel(req.reply_channel.as_deref().unwrap_or(""));
    builder.set_title(&req.title);
    builder.set_body(&req.body);
    builder.set_payload_json(&req.payload_json);
    builder.set_arrived_at(req.arrived_at);
}

/// Reads an [`RpcMailboxItemRequest`] from `reader`.
///
/// # Errors
///
/// Returns an error if a field is unreadable, not valid UTF-8, or holds a value outside the schema.
pub fn read_mailbox_item_request(reader: sc::mailbox_item_request::Reader<'_>) -> capnp::Result<RpcMailboxItemRequest> {
    let opt = |raw: &str| (!raw.trim().is_empty()).then(|| raw.to_owned());
    let peer_role_raw = reader.get_peer_role()?.to_str()?;
    Ok(RpcMailboxItemRequest {
        agent_name: reader.get_agent_name()?.to_string()?,
        source: reader.get_source()?.to_string()?,
        dedupe_key: reader.get_dedupe_key()?.to_string()?,
        priority: from_capnp_priority(reader.get_priority()?),
        peer_id: opt(reader.get_peer_id()?.to_str()?),
        peer_role: (!peer_role_raw.trim().is_empty()).then(|| PeerRole::parse_lossy(peer_role_raw)),
        thread_id: opt(reader.get_thread_id()?.to_str()?),
        reply_channel: opt(reader.get_reply_channel()?.to_str()?),
        title: reader.get_title()?.to_string()?,
        body: reader.get_body()?.to_string()?,
        payload_json: reader.get_payload_json()?.to_string()?,
        arrived_at: reader.get_arrived_at(),
    })
}

pub fn write_archon_summary(mut builder: sc::archon_summary::Builder<'_>, summary: &ArchonSummary) {
    builder.set_name(&summary.name);
    builder.set_lifecycle(&summary.lifecycle);
    builder.set_state(&summary.state);
    builder.set_queued_waking(summary.queued_waking);
    builder.set_queued_passive(summary.queued_passive);
    if let Some(next_wake) = summary.next_wake_at {
        builder.set_has_next_wake_at(true);
        builder.set_next_wake_at(next_wake);
    } else {
        builder.set_has_next_wake_at(false);
    }
    builder.set_last_context_tokens(summary.last_context_tokens);
    builder.set_wakes_today(summary.wakes_today);
    builder.set_refused_wakes_today(summary.refused_wakes_today);
    builder.set_last_batch_outcome(&summary.last_batch_outcome);
}

/// Reads an [`ArchonSummary`] from `reader`.
///
/// # Errors
///
/// Returns an error if a field is unreadable or not valid UTF-8.
pub fn read_archon_summary(reader: sc::archon_summary::Reader<'_>) -> capnp::Result<ArchonSummary> {
    Ok(ArchonSummary {
        name: reader.get_name()?.to_string()?,
        lifecycle: reader.get_lifecycle()?.to_string()?,
        state: reader.get_state()?.to_string()?,
        queued_waking: reader.get_queued_waking(),
        queued_passive: reader.get_queued_passive(),
        next_wake_at: reader.get_has_next_wake_at().then_some(reader.get_next_wake_at()),
        last_context_tokens: reader.get_last_context_tokens(),
        wakes_today: reader.get_wakes_today(),
        refused_wakes_today: reader.get_refused_wakes_today(),
        last_batch_outcome: reader.get_last_batch_outcome()?.to_string()?,
    })
}

pub fn write_archon_alarm(mut builder: sc::archon_alarm_record::Builder<'_>, alarm: &AgentAlarm) {
    builder.set_id(&alarm.id);
    builder.set_agent_name(&alarm.agent_name);
    builder.set_fire_at(alarm.fire_at);
    builder.set_reason(&alarm.reason);
    builder.set_created_by(&alarm.created_by);
    builder.set_status(alarm.status.as_str());
    builder.set_created_at(alarm.created_at);
}

/// Reads an [`AgentAlarm`] from `reader`.
///
/// # Errors
///
/// Returns an error if a field is unreadable or not valid UTF-8, or if the status is not an alarm status.
pub fn read_archon_alarm(reader: sc::archon_alarm_record::Reader<'_>) -> capnp::Result<AgentAlarm> {
    let status_raw = reader.get_status()?.to_str()?;
    let status = AlarmStatus::parse(status_raw).map_err(|err| capnp::Error::failed(err.to_string()))?;
    Ok(AgentAlarm {
        id: reader.get_id()?.to_string()?,
        agent_name: reader.get_agent_name()?.to_string()?,
        fire_at: reader.get_fire_at(),
        reason: reader.get_reason()?.to_string()?,
        created_by: reader.get_created_by()?.to_string()?,
        status,
        created_at: reader.get_created_at(),
    })
}

pub fn write_archon_activity(mut builder: sc::archon_activity::Builder<'_>, activity: &ArchonActivity) {
    builder.set_name(&activity.name);
    builder.set_state(activity.state.as_str());
    builder.set_has_session(activity.session == ArchonSession::Kept);
    if let Some(at) = activity.next_wake_at {
        builder.set_has_next_wake_at(true);
        builder.set_next_wake_at(at);
    }
    let mut mail = builder.reborrow().init_mail(list_len(activity.mail.len()));
    for (i, item) in (0..).zip(&activity.mail) {
        write_archon_mail(mail.reborrow().get(i), item);
    }
    let mut wakes = builder.init_wakes(list_len(activity.wakes.len()));
    for (i, wake) in (0..).zip(&activity.wakes) {
        write_archon_wake(wakes.reborrow().get(i), wake);
    }
}

/// Reads an [`ArchonActivity`] from `reader`.
///
/// # Errors
///
/// Returns an error if a field is unreadable or not valid UTF-8, or if a state, trigger, or outcome is unknown.
pub fn read_archon_activity(reader: sc::archon_activity::Reader<'_>) -> capnp::Result<ArchonActivity> {
    Ok(ArchonActivity {
        name: reader.get_name()?.to_string()?,
        state: ArchonState::parse(reader.get_state()?.to_str()?).map_err(capnp::Error::from)?,
        session: if reader.get_has_session() { ArchonSession::Kept } else { ArchonSession::Missing },
        next_wake_at: reader.get_has_next_wake_at().then_some(reader.get_next_wake_at()),
        mail: reader.get_mail()?.iter().map(read_archon_mail).collect::<capnp::Result<_>>()?,
        wakes: reader.get_wakes()?.iter().map(read_archon_wake).collect::<capnp::Result<_>>()?,
    })
}

fn write_archon_mail(mut builder: sc::archon_mail::Builder<'_>, item: &ArchonMail) {
    builder.set_id(&item.id);
    builder.set_title(&item.title);
    builder.set_body(&item.body);
    builder.set_from_role(item.from_role.map_or("", PeerRole::as_str));
    builder.set_from_id(item.from_id.as_deref().unwrap_or(""));
    builder.set_source(&item.source);
    builder.set_arrived_at(item.arrived_at);
}

fn read_archon_mail(reader: sc::archon_mail::Reader<'_>) -> capnp::Result<ArchonMail> {
    let from_role = reader.get_from_role()?.to_str()?;
    let from_id = reader.get_from_id()?.to_string()?;
    Ok(ArchonMail {
        id: reader.get_id()?.to_string()?,
        title: reader.get_title()?.to_string()?,
        body: reader.get_body()?.to_string()?,
        from_role: (!from_role.is_empty()).then(|| PeerRole::parse_lossy(from_role)),
        from_id: (!from_id.is_empty()).then_some(from_id),
        source: reader.get_source()?.to_string()?,
        arrived_at: reader.get_arrived_at(),
    })
}

fn write_archon_wake(mut builder: sc::archon_wake::Builder<'_>, wake: &ArchonWake) {
    builder.set_fired_at(wake.fired_at);
    builder.set_trigger(wake.trigger.as_str());
    builder.set_outcome(wake.outcome.as_str());
    builder.set_tokens(wake.tokens);
}

fn read_archon_wake(reader: sc::archon_wake::Reader<'_>) -> capnp::Result<ArchonWake> {
    Ok(ArchonWake {
        fired_at: reader.get_fired_at(),
        trigger: TriggerKind::parse(reader.get_trigger()?.to_str()?).map_err(capnp::Error::from)?,
        outcome: BatchOutcome::parse(reader.get_outcome()?.to_str()?).map_err(capnp::Error::from)?,
        tokens: reader.get_tokens(),
    })
}

pub fn write_archon_change(mut builder: sc::archon_change::Builder<'_>, change: &ArchonChange) {
    builder.set_id(change.id);
    builder.set_kind(match change.kind {
        ArchonChangeKind::Wake => sc::ArchonChangeKind::Wake,
        ArchonChangeKind::Message => sc::ArchonChangeKind::Message,
        ArchonChangeKind::Dismiss => sc::ArchonChangeKind::Dismiss,
    });
    builder.set_agent(&change.agent);
    builder.set_undo_until_ms(change.undo_until_ms);
    builder.set_undo_ms(change.undo_ms);
}

/// Reads an [`ArchonChange`] from `reader`.
///
/// # Errors
///
/// Returns an error if the agent is not valid UTF-8 or the kind is not in the schema.
pub fn read_archon_change(reader: sc::archon_change::Reader<'_>) -> capnp::Result<ArchonChange> {
    Ok(ArchonChange {
        id: reader.get_id(),
        kind: match reader.get_kind()? {
            sc::ArchonChangeKind::Wake => ArchonChangeKind::Wake,
            sc::ArchonChangeKind::Message => ArchonChangeKind::Message,
            sc::ArchonChangeKind::Dismiss => ArchonChangeKind::Dismiss,
        },
        agent: reader.get_agent()?.to_string()?,
        undo_until_ms: reader.get_undo_until_ms(),
        undo_ms: reader.get_undo_ms(),
    })
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;
    use proptest::sample::select;

    use super::*;
    use crate::state::tests::POLLING_STATES;

    fn usage_limit() -> impl Strategy<Value = UsageLimit> {
        (any::<String>(), any::<Option<u64>>()).prop_map(|(notice, resets_at)| UsageLimit { notice, resets_at })
    }

    fn activity() -> impl Strategy<Value = TerminalActivity> {
        (
            any::<Option<u64>>(),
            any::<Option<u64>>(),
            any::<Option<String>>(),
            any::<Option<String>>(),
            prop::option::of(usage_limit()),
        )
            .prop_map(
                |(started_at_epoch_secs, status_since_epoch_secs, status_message, foreground, usage_limit)| {
                    TerminalActivity {
                        started_at_epoch_secs,
                        status_since_epoch_secs,
                        status_message,
                        foreground,
                        usage_limit,
                    }
                },
            )
    }

    fn terminal() -> impl Strategy<Value = TerminalInfo> {
        (
            any::<String>(),
            any::<Option<String>>(),
            any::<String>(),
            any::<String>(),
            prop::collection::btree_map(any::<String>(), any::<String>(), 0..4),
            activity(),
        )
            .prop_map(|(address, name, cwd, status_state, labels, activity)| TerminalInfo {
                address,
                name,
                cwd: PathBuf::from(cwd),
                status_state,
                labels,
                activity,
            })
    }

    fn log_record() -> impl Strategy<Value = LogRecord> {
        (
            any::<u64>(),
            any::<[String; 3]>(),
            prop::collection::vec(any::<String>(), 0..4),
            prop::sample::select(vec![LogTone::Plain, LogTone::Quiet, LogTone::Warning]),
            prop::sample::select(vec![LogBlock::None, LogBlock::PassStart, LogBlock::PassEnd]),
            any::<Option<String>>(),
        )
            .prop_map(|(seq, [timestamp, verb, text], sentences, tone, block, next_pass)| LogRecord {
                seq,
                timestamp,
                verb,
                text,
                sentences,
                tone,
                block,
                next_pass,
            })
    }

    /// Writes `$sent` with `$write` into a new message and returns what `$read` reads back.
    macro_rules! over_the_wire {
        (($($sent:expr),+), $write:ident, $read:ident) => {{
            let mut message = capnp::message::Builder::new_default();
            $write(message.init_root(), $($sent),+);
            $read(message.get_root_as_reader().expect("root")).expect("read back")
        }};
    }

    /// Optional text that the wire can hold: blank text reads back as `None`.
    fn optional_text() -> impl Strategy<Value = Option<String>> {
        prop::option::of("[a-z#/ ]{0,8}[a-z]")
    }

    fn mailbox_item() -> impl Strategy<Value = RpcMailboxItemRequest> {
        use PeerRole::{Aeon, Archon, Bridge, Operator, Servitor, System, Unknown};
        let roles = vec![Operator, Servitor, Aeon, Archon, Bridge, System, Unknown];
        (
            any::<[String; 6]>(),
            prop::sample::select(vec![MailboxPriority::Waking, MailboxPriority::Passive]),
            (optional_text(), prop::option::of(prop::sample::select(roles)), optional_text(), optional_text()),
            any::<u64>(),
        )
            .prop_map(
                |(
                    [agent_name, source, dedupe_key, title, body, payload_json],
                    priority,
                    (peer_id, peer_role, thread_id, reply_channel),
                    arrived_at,
                )| RpcMailboxItemRequest {
                    agent_name,
                    source,
                    dedupe_key,
                    priority,
                    peer_id,
                    peer_role,
                    thread_id,
                    reply_channel,
                    title,
                    body,
                    payload_json,
                    arrived_at,
                },
            )
    }

    fn archon_summary() -> impl Strategy<Value = ArchonSummary> {
        (any::<[String; 4]>(), any::<[u32; 4]>(), any::<Option<u64>>(), any::<u64>()).prop_map(
            |(
                [name, lifecycle, state, last_batch_outcome],
                [queued_waking, queued_passive, wakes_today, refused_wakes_today],
                next_wake_at,
                last_context_tokens,
            )| ArchonSummary {
                name,
                lifecycle,
                state,
                queued_waking,
                queued_passive,
                next_wake_at,
                last_context_tokens,
                wakes_today,
                refused_wakes_today,
                last_batch_outcome,
            },
        )
    }

    fn alarm() -> impl Strategy<Value = AgentAlarm> {
        let statuses = vec![AlarmStatus::Pending, AlarmStatus::Fired, AlarmStatus::Cancelled];
        (any::<[String; 4]>(), any::<[u64; 2]>(), prop::sample::select(statuses)).prop_map(
            |([id, agent_name, reason, created_by], [fire_at, created_at], status)| AgentAlarm {
                id,
                agent_name,
                fire_at,
                reason,
                created_by,
                status,
                created_at,
            },
        )
    }

    fn archon_mail() -> impl Strategy<Value = ArchonMail> {
        let roles = vec![PeerRole::Operator, PeerRole::Aeon, PeerRole::Archon, PeerRole::System, PeerRole::Unknown];
        (any::<[String; 4]>(), prop::option::of(select(roles)), prop::option::of(".+"), any::<u64>()).prop_map(
            |([id, title, body, source], from_role, from_id, arrived_at)| ArchonMail {
                id,
                title,
                body,
                from_role,
                from_id,
                source,
                arrived_at,
            },
        )
    }

    fn archon_wake() -> impl Strategy<Value = ArchonWake> {
        let triggers = vec![
            TriggerKind::Mailbox,
            TriggerKind::Schedule,
            TriggerKind::Alarm,
            TriggerKind::Manual,
            TriggerKind::Retry,
            TriggerKind::Reoffer,
        ];
        let outcomes = vec![
            BatchOutcome::Running,
            BatchOutcome::Completed,
            BatchOutcome::Failed,
            BatchOutcome::RateLimited,
            BatchOutcome::Silent,
        ];
        (any::<[u64; 2]>(), select(triggers), select(outcomes))
            .prop_map(|([fired_at, tokens], trigger, outcome)| ArchonWake { fired_at, trigger, outcome, tokens })
    }

    fn archon_activity() -> impl Strategy<Value = ArchonActivity> {
        let states = vec![
            ArchonState::Sleeping,
            ArchonState::Starting,
            ArchonState::Working,
            ArchonState::WarmIdle,
            ArchonState::Attached,
            ArchonState::Error,
        ];
        (
            any::<String>(),
            select(states),
            select(vec![ArchonSession::Kept, ArchonSession::Missing]),
            any::<Option<u64>>(),
            prop::collection::vec(archon_mail(), 0..4),
            prop::collection::vec(archon_wake(), 0..4),
        )
            .prop_map(|(name, state, session, next_wake_at, mail, wakes)| ArchonActivity {
                name,
                state,
                session,
                next_wake_at,
                mail,
                wakes,
            })
    }

    proptest! {
        #[test]
        fn the_activity_of_an_archon_survives_the_wire(sent in archon_activity()) {
            // Setup / Execute
            let received = over_the_wire!((&sent), write_archon_activity, read_archon_activity);

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_change_of_an_archon_survives_the_wire(
            [id, undo_until_ms, undo_ms] in any::<[u64; 3]>(),
            kind in select(vec![ArchonChangeKind::Wake, ArchonChangeKind::Message, ArchonChangeKind::Dismiss]),
            agent in any::<String>(),
        ) {
            // Setup
            let sent = ArchonChange { id, kind, agent, undo_until_ms, undo_ms };

            // Execute
            let received = over_the_wire!((&sent), write_archon_change, read_archon_change);

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_mailbox_item_request_survives_the_wire(sent in mailbox_item()) {
            // Setup / Execute
            let received = over_the_wire!((&sent), write_mailbox_item_request, read_mailbox_item_request);

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn an_archon_summary_survives_the_wire(sent in archon_summary()) {
            // Setup / Execute
            let received = over_the_wire!((&sent), write_archon_summary, read_archon_summary);

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn an_alarm_survives_the_wire(sent in alarm()) {
            // Setup / Execute
            let received = over_the_wire!((&sent), write_archon_alarm, read_archon_alarm);

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_cooldown_survives_the_wire(
            harness in any::<String>(),
            model in any::<Option<String>>(),
            until in any::<u64>(),
        ) {
            // Setup
            let sent = Cooldown { harness, model, until };

            // Execute
            let received = over_the_wire!((&sent), write_cooldown, read_cooldown);

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn an_activity_mark_survives_the_wire(
            [terminal, state] in any::<[String; 2]>(),
            status_message in any::<Option<String>>(),
            foreground in any::<Option<String>>(),
            since in any::<u64>(),
            spans in prop::collection::vec(any::<(u64, u64)>(), 0..4),
        ) {
            // Setup
            let pressure = spans.into_iter().map(|(from, until)| PressureSpan { from, until }).collect();
            let sent = ActivityMark { terminal, state, status_message, foreground, since, pressure };

            // Execute
            let received = over_the_wire!((&sent), write_activity_mark, read_activity_mark);

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_held_message_and_when_it_was_held_survive_the_wire(
            [terminal, about, reason] in any::<[String; 3]>(),
            held_at in any::<u64>(),
        ) {
            // Setup
            let sent = HeldMessage { terminal, about, reason };

            // Execute
            let received = over_the_wire!((&sent, held_at), write_held_message, read_held_message);

            // Assert
            prop_assert_eq!(received, (sent, held_at));
        }

        #[test]
        fn agent_counts_survive_the_wire(counts in any::<[u32; 4]>(), aeon in any::<String>()) {
            // Setup
            let [working, waiting, stopping, stopped] = counts.map(|raw| usize::try_from(raw).expect("u32 fits usize"));
            let sent = AgentCounts { working, waiting, aeon, stopping, stopped };

            // Execute
            let received = over_the_wire!((&sent), write_agent_counts, read_agent_counts);

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_polling_undo_survives_the_wire(
            times in any::<[u64; 3]>(),
            (from, to) in (select(&POLLING_STATES[..]), select(&POLLING_STATES[..])),
        ) {
            // Setup
            let [id, undo_until_ms, undo_ms] = times;
            let sent = PollingUndo { id, from, to, undo_until_ms, undo_ms };

            // Execute
            let received = over_the_wire!((&sent), write_polling_undo, read_polling_undo);

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_terminal_survives_the_wire(sent in terminal()) {
            // Setup
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_terminal(message.init_root(), &sent);
            let received = read_terminal(message.get_root_as_reader().expect("root")).expect("terminal");

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_log_record_survives_the_wire(sent in log_record()) {
            // Setup
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_log_record(message.init_root(), &sent);
            let received = read_log_record(message.get_root_as_reader().expect("root")).expect("log record");

            // Assert
            prop_assert_eq!(received, sent);
        }
    }

    #[test]
    fn every_polling_state_enqueue_outcome_and_closure_survives_the_wire() {
        // Setup
        let outcomes = [RpcEnqueueOutcome::Queued, RpcEnqueueOutcome::Deduplicated, RpcEnqueueOutcome::UnknownAgent];
        let closures = [ItemClosure::Answered, ItemClosure::Dismissed];

        // Execute
        let read_states = POLLING_STATES.map(|state| from_capnp_polling(to_capnp_polling(state)));
        let read_outcomes = outcomes.map(|outcome| from_capnp_enqueue_outcome(to_capnp_enqueue_outcome(outcome)));
        let read_closures = closures.map(|closure| from_capnp_closure(to_capnp_closure(closure)));

        // Assert
        assert_eq!(read_states, POLLING_STATES);
        assert_eq!(read_outcomes, outcomes);
        assert_eq!(read_closures, closures);
    }
}

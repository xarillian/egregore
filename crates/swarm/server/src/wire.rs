//! Wire conversion helpers between Rust contracts and generated `swarm_capnp` structs.

use std::collections::BTreeMap;
use std::path::PathBuf;

use egregore_contracts::swarm_capnp as sc;
use egregore_contracts::{
    ActivityMark, AgentCounts, Cooldown, DaemonPollingState, HeldMessage, LogBlock, LogRecord, LogTone,
    TerminalActivity, TerminalInfo, UsageLimit,
};
use egregore_swarm_core::{AgentAlarm, AlarmStatus, ItemClosure, MailboxPriority, PeerRole};

use crate::persistent::{PersistentAgentSummary, RpcEnqueueOutcome, RpcMailboxItemRequest};

/// Returns `len` as the length of a Cap'n Proto list, which counts in `u32`.
pub(crate) fn list_len(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

pub(crate) fn to_capnp_polling(state: DaemonPollingState) -> sc::PollingState {
    match state {
        DaemonPollingState::Polling => sc::PollingState::Polling,
        DaemonPollingState::Paused => sc::PollingState::Paused,
    }
}

pub(crate) fn from_capnp_polling(state: sc::PollingState) -> DaemonPollingState {
    match state {
        sc::PollingState::Polling => DaemonPollingState::Polling,
        sc::PollingState::Paused => DaemonPollingState::Paused,
    }
}

pub(crate) fn to_capnp_tone(tone: LogTone) -> sc::LogTone {
    match tone {
        LogTone::Plain => sc::LogTone::Plain,
        LogTone::Quiet => sc::LogTone::Quiet,
        LogTone::Warning => sc::LogTone::Warning,
    }
}

pub(crate) fn from_capnp_tone(tone: sc::LogTone) -> LogTone {
    match tone {
        sc::LogTone::Plain => LogTone::Plain,
        sc::LogTone::Quiet => LogTone::Quiet,
        sc::LogTone::Warning => LogTone::Warning,
    }
}

pub(crate) fn to_capnp_block(block: LogBlock) -> sc::LogBlock {
    match block {
        LogBlock::None => sc::LogBlock::None,
        LogBlock::PassStart => sc::LogBlock::PassStart,
        LogBlock::PassEnd => sc::LogBlock::PassEnd,
    }
}

pub(crate) fn from_capnp_block(block: sc::LogBlock) -> LogBlock {
    match block {
        sc::LogBlock::None => LogBlock::None,
        sc::LogBlock::PassStart => LogBlock::PassStart,
        sc::LogBlock::PassEnd => LogBlock::PassEnd,
    }
}

pub(crate) fn write_log_record(mut builder: sc::log_record::Builder<'_>, rec: &LogRecord) {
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

pub(crate) fn read_log_record(reader: sc::log_record::Reader<'_>) -> capnp::Result<LogRecord> {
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

pub(crate) fn write_terminal(mut builder: sc::terminal_snapshot::Builder<'_>, t: &TerminalInfo) {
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

pub(crate) fn read_terminal(reader: sc::terminal_snapshot::Reader<'_>) -> capnp::Result<TerminalInfo> {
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

pub(crate) fn write_activity_mark(mut builder: sc::activity_mark_record::Builder<'_>, mark: &ActivityMark) {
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
}

pub(crate) fn read_activity_mark(reader: sc::activity_mark_record::Reader<'_>) -> capnp::Result<ActivityMark> {
    let status_message =
        if reader.get_has_status_message() { Some(reader.get_status_message()?.to_string()?) } else { None };
    let foreground = if reader.get_has_foreground() { Some(reader.get_foreground()?.to_string()?) } else { None };
    Ok(ActivityMark {
        terminal: reader.get_terminal()?.to_string()?,
        state: reader.get_state()?.to_string()?,
        status_message,
        foreground,
        since: reader.get_since(),
    })
}

pub(crate) fn write_held_message(mut builder: sc::held_message_record::Builder<'_>, msg: &HeldMessage, held_at: u64) {
    builder.set_terminal(&msg.terminal);
    builder.set_about(&msg.about);
    builder.set_reason(&msg.reason);
    builder.set_held_at(held_at);
}

pub(crate) fn read_held_message(reader: sc::held_message_record::Reader<'_>) -> capnp::Result<(HeldMessage, u64)> {
    Ok((
        HeldMessage {
            terminal: reader.get_terminal()?.to_string()?,
            about: reader.get_about()?.to_string()?,
            reason: reader.get_reason()?.to_string()?,
        },
        reader.get_held_at(),
    ))
}

pub(crate) fn write_cooldown(mut builder: sc::cooldown::Builder<'_>, cooldown: &Cooldown) {
    builder.set_harness(&cooldown.harness);
    if let Some(model) = &cooldown.model {
        builder.set_has_model(true);
        builder.set_model(model);
    }
    builder.set_until(cooldown.until);
}

pub(crate) fn read_cooldown(reader: sc::cooldown::Reader<'_>) -> capnp::Result<Cooldown> {
    let model = if reader.get_has_model() { Some(reader.get_model()?.to_string()?) } else { None };
    Ok(Cooldown { harness: reader.get_harness()?.to_string()?, model, until: reader.get_until() })
}

pub(crate) fn write_agent_counts(mut builder: sc::agent_counts::Builder<'_>, counts: &AgentCounts) {
    builder.set_working(u32::try_from(counts.working).unwrap_or(u32::MAX));
    builder.set_waiting(u32::try_from(counts.waiting).unwrap_or(u32::MAX));
    builder.set_aeon(&counts.aeon);
}

pub(crate) fn read_agent_counts(reader: sc::agent_counts::Reader<'_>) -> capnp::Result<AgentCounts> {
    Ok(AgentCounts {
        working: usize::try_from(reader.get_working()).unwrap_or(usize::MAX),
        waiting: usize::try_from(reader.get_waiting()).unwrap_or(usize::MAX),
        aeon: reader.get_aeon()?.to_string()?,
    })
}

pub(crate) const fn to_capnp_priority(priority: MailboxPriority) -> sc::MailboxPriority {
    match priority {
        MailboxPriority::Waking => sc::MailboxPriority::Waking,
        MailboxPriority::Passive => sc::MailboxPriority::Passive,
    }
}

pub(crate) const fn from_capnp_priority(priority: sc::MailboxPriority) -> MailboxPriority {
    match priority {
        sc::MailboxPriority::Waking => MailboxPriority::Waking,
        sc::MailboxPriority::Passive => MailboxPriority::Passive,
    }
}

pub(crate) const fn to_capnp_enqueue_outcome(outcome: RpcEnqueueOutcome) -> sc::EnqueueOutcome {
    match outcome {
        RpcEnqueueOutcome::Queued => sc::EnqueueOutcome::Queued,
        RpcEnqueueOutcome::Deduplicated => sc::EnqueueOutcome::Deduplicated,
        RpcEnqueueOutcome::UnknownAgent => sc::EnqueueOutcome::UnknownAgent,
    }
}

pub(crate) const fn from_capnp_enqueue_outcome(outcome: sc::EnqueueOutcome) -> RpcEnqueueOutcome {
    match outcome {
        sc::EnqueueOutcome::Queued => RpcEnqueueOutcome::Queued,
        sc::EnqueueOutcome::Deduplicated => RpcEnqueueOutcome::Deduplicated,
        sc::EnqueueOutcome::UnknownAgent => RpcEnqueueOutcome::UnknownAgent,
    }
}

pub(crate) const fn to_capnp_closure(closure: ItemClosure) -> sc::ItemClosure {
    match closure {
        ItemClosure::Answered => sc::ItemClosure::Answered,
        ItemClosure::Declined => sc::ItemClosure::Declined,
        ItemClosure::Abstained => sc::ItemClosure::Abstained,
    }
}

pub(crate) const fn from_capnp_closure(closure: sc::ItemClosure) -> ItemClosure {
    match closure {
        sc::ItemClosure::Answered => ItemClosure::Answered,
        sc::ItemClosure::Declined => ItemClosure::Declined,
        sc::ItemClosure::Abstained => ItemClosure::Abstained,
    }
}

pub(crate) fn write_mailbox_item_request(
    mut builder: sc::mailbox_item_request::Builder<'_>,
    req: &RpcMailboxItemRequest,
) {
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

pub(crate) fn read_mailbox_item_request(
    reader: sc::mailbox_item_request::Reader<'_>,
) -> capnp::Result<RpcMailboxItemRequest> {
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

pub(crate) fn write_persistent_summary(
    mut builder: sc::persistent_agent_summary::Builder<'_>,
    summary: &PersistentAgentSummary,
) {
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

pub(crate) fn read_persistent_summary(
    reader: sc::persistent_agent_summary::Reader<'_>,
) -> capnp::Result<PersistentAgentSummary> {
    Ok(PersistentAgentSummary {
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

pub(crate) fn write_agent_alarm(mut builder: sc::agent_alarm_record::Builder<'_>, alarm: &AgentAlarm) {
    builder.set_id(&alarm.id);
    builder.set_agent_name(&alarm.agent_name);
    builder.set_fire_at(alarm.fire_at);
    builder.set_reason(&alarm.reason);
    builder.set_created_by(&alarm.created_by);
    builder.set_status(alarm.status.as_str());
    builder.set_created_at(alarm.created_at);
}

pub(crate) fn read_agent_alarm(reader: sc::agent_alarm_record::Reader<'_>) -> capnp::Result<AgentAlarm> {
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

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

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

    proptest! {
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
}

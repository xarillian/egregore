#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! SQLite WAL persistence layer for `swarm` persistent-agent tables in `egregore.db`:
//! agent state, durable mailboxes, wake batch receipts, schedules, self-scheduled alarms,
//! pairwise pacing, quiet lists, operator briefings, and the outbound action ledger.

mod agents;
mod batches;
mod mailbox;
mod policy;
mod schema;

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use egregore_contracts::xdg::xdg_path;
use egregore_contracts::{Error, Result};
use rusqlite::Connection;

pub use agents::{SessionBinding, TurnCompletionUpdate};
pub use batches::{FinishWakeBatch, NewWakeBatch};
pub use mailbox::{EnqueueResult, NewMailboxItem, PendingMailboxCounts, ReofferCountUpdate};
pub use policy::NewActionEntry;

/// Persistent SQLite store backing durable `swarm` tables in `egregore.db`.
pub struct SwarmStore {
    pub(crate) conn: Connection,
}

impl fmt::Debug for SwarmStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SwarmStore").finish_non_exhaustive()
    }
}

impl SwarmStore {
    /// Opens or initializes `egregore.db` (`swarm` tables) at `path` in WAL mode with foreign keys enabled.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if parent directories cannot be created or [`Error::Database`] on SQLite failure.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).map_err(|err| db_err(&err))?;
        schema::init_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Opens an in-memory `swarm` database for tests.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(|err| db_err(&err))?;
        schema::init_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Returns the default XDG path (`$XDG_DATA_HOME/egregore/egregore.db`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if both `XDG_DATA_HOME` and `HOME` are unset.
    pub fn default_path() -> Result<PathBuf> {
        xdg_path("XDG_DATA_HOME", &[".local", "share"], "egregore.db", "the egregore database")
    }

    pub(crate) fn next_prefixed_id(&self, table: &str, prefix: &str) -> Result<String> {
        let sql = match table {
            "agent_mailbox" => "SELECT COALESCE(MAX(rowid), 0) + 1 FROM agent_mailbox",
            "agent_wake_batches" => "SELECT COALESCE(MAX(rowid), 0) + 1 FROM agent_wake_batches",
            "agent_briefings" => "SELECT COALESCE(MAX(rowid), 0) + 1 FROM agent_briefings",
            "agent_action_ledger" => "SELECT COALESCE(MAX(rowid), 0) + 1 FROM agent_action_ledger",
            "agent_alarms" => "SELECT COALESCE(MAX(rowid), 0) + 1 FROM agent_alarms",
            other => return Err(Error::Database(format!("unsupported ID table `{other}`"))),
        };
        let next: i64 = self.conn.query_row(sql, [], |r| r.get(0)).map_err(|err| db_err(&err))?;
        Ok(format!("{prefix}-{next}"))
    }
}

pub(crate) fn db_err(err: &rusqlite::Error) -> Error {
    Error::Database(err.to_string())
}

pub(crate) fn to_i64(value: u64, field: &str) -> Result<i64> {
    i64::try_from(value).map_err(|err| Error::Validation(format!("{field} out of i64 range: {err}")))
}

pub(crate) fn to_u64(value: i64, field: &str) -> Result<u64> {
    u64::try_from(value).map_err(|err| Error::Database(format!("negative or invalid {field}: {err}")))
}

pub(crate) fn to_u32(value: i64, field: &str) -> Result<u32> {
    u32::try_from(value).map_err(|err| Error::Database(format!("negative or out-of-range {field}: {err}")))
}

#[cfg(test)]
mod tests {
    use egregore_swarm_core::{
        ActionStatus, AgentLifecycle, AgentScheduleState, BatchOutcome, ItemClosure, MailboxPriority, MailboxStatus,
        PacingRecord, PeerRole, PersistentAgentState, TriggerKind,
    };

    use super::{
        EnqueueResult, FinishWakeBatch, NewActionEntry, NewMailboxItem, NewWakeBatch, PendingMailboxCounts,
        ReofferCountUpdate, SessionBinding, SwarmStore, TurnCompletionUpdate,
    };

    fn sample_mailbox_item(dedupe_key: &str, priority: MailboxPriority, arrived_at: u64) -> NewMailboxItem {
        NewMailboxItem {
            agent_name: "delvetown".to_owned(),
            source: "divining".to_owned(),
            dedupe_key: dedupe_key.to_owned(),
            priority,
            peer_id: Some("xarillian".to_owned()),
            peer_role: Some(PeerRole::Operator),
            thread_id: Some("thr-42".to_owned()),
            reply_channel: Some("egregore divine reply thr-42 \"...\"".to_owned()),
            title: "Check status".to_owned(),
            body: "How is Delvetown?".to_owned(),
            payload_json: "{}".to_owned(),
            arrived_at,
            next_eligible_at: arrived_at,
        }
    }

    #[test]
    fn initializes_swarm_v1_migration_and_persists_agent_lifecycle_transitions() {
        // Setup
        let store = SwarmStore::open_in_memory().expect("open store");

        // Execute
        let created = store.ensure_agent("delvetown", AgentLifecycle::OnDemand, 1_000).expect("ensure");
        store.set_agent_state("delvetown", PersistentAgentState::Working, Some(1_100), 1_100).expect("working");
        store
            .update_session(
                "delvetown",
                &SessionBinding {
                    terminal_address: None,
                    session_id: Some("sess-1".to_owned()),
                    harness: Some("claude".to_owned()),
                    model: Some("sonnet".to_owned()),
                    updated_at: 1_105,
                },
            )
            .expect("session");
        let failures = store.record_agent_failure("delvetown", 1_150).expect("failure");
        let refused_day1_a = store.record_refused_wake("delvetown", "2026-12-19", 1_160).expect("refused 1");
        let refused_day1_b = store.record_refused_wake("delvetown", "2026-12-19", 1_170).expect("refused 2");
        let refused_day2 = store.record_refused_wake("delvetown", "2026-12-20", 1_180).expect("refused day2");
        store
            .record_turn_completion(
                "delvetown",
                &TurnCompletionUpdate {
                    state: PersistentAgentState::WarmIdle,
                    last_context_tokens: 42_000,
                    turn_ended_at: 1_200,
                    idle_until: Some(4_200),
                },
            )
            .expect("turn complete");
        store
            .save_handoff_note("delvetown", "Checked latency trends; discarded: flaky bench.", Some("sess-1"), 1_210)
            .expect("handoff note");
        let final_row = store.get_agent("delvetown").expect("get").expect("present");
        let version: i64 = store
            .conn
            .query_row("SELECT version FROM schema_migrations WHERE component = 'swarm'", [], |r| r.get(0))
            .expect("migration");

        // Assert
        assert_eq!(version, 1);
        assert_eq!(created.state, PersistentAgentState::Sleeping);
        assert_eq!(failures, 1);
        assert_eq!((refused_day1_a, refused_day1_b, refused_day2), (1, 2, 1));
        assert_eq!(final_row.state, PersistentAgentState::WarmIdle);
        assert_eq!(final_row.active_session_id.as_deref(), Some("sess-1"));
        assert_eq!(final_row.last_context_tokens, 42_000);
        assert_eq!(final_row.handoff_note.as_deref(), Some("Checked latency trends; discarded: flaky bench."));
        assert_eq!(final_row.handoff_session_id.as_deref(), Some("sess-1"));
        assert_eq!(final_row.idle_until, Some(4_200));
        assert_eq!(final_row.consecutive_failures, 0);
        assert_eq!(store.list_agents().expect("list").len(), 1);
    }

    #[test]
    fn mailbox_deduplicates_claims_closes_releases_untouched_and_expires_stale_items() {
        // Setup
        let store = SwarmStore::open_in_memory().expect("open store");
        let first =
            store.enqueue_item(&sample_mailbox_item("msg-1", MailboxPriority::Waking, 1_000)).expect("enqueue first");
        let dup =
            store.enqueue_item(&sample_mailbox_item("msg-1", MailboxPriority::Waking, 1_005)).expect("enqueue dup");
        let second =
            store.enqueue_item(&sample_mailbox_item("msg-2", MailboxPriority::Waking, 1_010)).expect("enqueue second");
        let passive =
            store.enqueue_item(&sample_mailbox_item("msg-3", MailboxPriority::Passive, 500)).expect("enqueue passive");
        let EnqueueResult::Queued { item_id: id1 } = first else { panic!("expected queued") };
        let EnqueueResult::Queued { item_id: id2 } = second else { panic!("expected queued") };
        let EnqueueResult::Queued { item_id: id3 } = passive else { panic!("expected queued") };

        // Execute
        let counts_before = store.count_pending_by_priority("delvetown").expect("counts");
        let batch = store
            .start_batch(&NewWakeBatch {
                agent_name: "delvetown".to_owned(),
                trigger_kind: TriggerKind::Mailbox,
                fired_at: 1_500,
                attempt: 1,
            })
            .expect("start batch");
        let claimed = store.claim_items_for_batch(&[id1.clone(), id2.clone()], &batch.batch_id).expect("claim");
        let closed = store.close_item("delvetown", &id1, ItemClosure::Declined, "off-topic", 1_520).expect("decline");
        let released = store
            .release_untouched_batch_items(&batch.batch_id, 4_200, ReofferCountUpdate::Increment)
            .expect("release");
        let finished = store
            .finish_batch(
                &batch.batch_id,
                &FinishWakeBatch {
                    finished_at: 1_530,
                    outcome: BatchOutcome::Completed,
                    answered_count: 0,
                    declined_count: 1,
                    abstained_count: 0,
                    untouched_count: released,
                    input_tokens: 1_000,
                    cache_read_tokens: 700,
                    output_tokens: 150,
                    cost_microusd: 40,
                    error_text: None,
                },
            )
            .expect("finish");
        let expired = store.expire_stale_pending_items(900, 20_000).expect("expire");
        let id2_after = store.get_mailbox_item(&id2).expect("get id2").expect("present");
        let id3_after = store.get_mailbox_item(&id3).expect("get id3").expect("present");

        // Assert
        assert_eq!(dup, EnqueueResult::Deduplicated { item_id: id1.clone() });
        assert_eq!(counts_before, PendingMailboxCounts { waking: 2, passive: 1 });
        assert_eq!(claimed, 2);
        assert_eq!(closed.status, MailboxStatus::Declined);
        assert_eq!(released, 1);
        assert_eq!(id2_after.status, MailboxStatus::Pending);
        assert_eq!(id2_after.next_eligible_at, 4_200);
        assert_eq!(id2_after.reoffer_count, 1);
        assert_eq!(finished.declined_count, 1);
        assert_eq!(finished.untouched_count, 1);
        assert_eq!(expired, 1);
        assert_eq!(id3_after.status, MailboxStatus::Expired);
        assert_eq!(store.count_wakes_since("delvetown", 1_000).expect("wakes"), 1);
        assert_eq!(store.count_reoffers_since("delvetown", 1_000).expect("reoffers"), 0);
        assert_eq!(store.list_items_for_batch(&batch.batch_id).expect("batch items").len(), 2);
        assert_eq!(store.recent_batches("delvetown", 5).expect("recent").len(), 1);
    }

    #[test]
    fn schedules_pacing_quiet_list_briefings_and_action_ledger_round_trip() {
        // Setup
        let store = SwarmStore::open_in_memory().expect("open store");
        let schedule = AgentScheduleState {
            agent_name: "delvetown".to_owned(),
            launched_at: 1_000,
            last_fired_at: Some(4_600),
            last_boundary: 4_600,
            next_due_at: Some(8_200),
        };
        let pacing = PacingRecord {
            agent_name: "delvetown".to_owned(),
            peer_id: "peer-1".to_owned(),
            thread_id: "thr-1".to_owned(),
            consecutive_replies: 2,
            last_reply_at: 5_000,
            next_wake_at: 7_400,
        };

        // Execute
        store.upsert_schedule(&schedule).expect("upsert schedule");
        store.upsert_pacing(&pacing).expect("upsert pacing");
        store.add_quiet_peer("delvetown", "bot-9", "noisy loop", 5_100).expect("add quiet");
        let brief_a = store.set_briefing("delvetown", "focus", "stay concise", Some(6_000), 5_200).expect("brief a");
        store.set_briefing("delvetown", "permanent", "always verify", None, 5_200).expect("brief b");
        store
            .record_action(&NewActionEntry {
                agent_name: "delvetown",
                batch_id: Some("batch-1"),
                action_kind: "board_reply",
                target_ref: "thr-1",
                status: ActionStatus::Verified,
                detail_json: "{}",
                created_at: 5_300,
            })
            .expect("write action");
        store
            .record_action(&NewActionEntry {
                agent_name: "delvetown",
                batch_id: Some("batch-1"),
                action_kind: "mailbox_declined",
                target_ref: "mbx-9",
                status: ActionStatus::Recorded,
                detail_json: "{}",
                created_at: 5_310,
            })
            .expect("decline action");

        let active_at_5500 = store.list_active_briefings("delvetown", 5_500).expect("active 5500");
        let active_at_6000 = store.list_active_briefings("delvetown", 6_000).expect("active 6000");
        let quiet_before_remove = store.list_quiet_peers("delvetown").expect("quiet before remove");
        let writes = store.count_writes_since("delvetown", 5_000).expect("writes");
        let writes_future = store.count_writes_since("delvetown", 9_000).expect("writes future");
        let removed_quiet = store.remove_quiet_peer("delvetown", "bot-9").expect("remove quiet");
        let cleared_brief = store.clear_briefing("delvetown", "permanent").expect("clear brief");
        let bad_brief_key = store.set_briefing("delvetown", "  ", "body", None, 5_200);
        let bad_brief_body = store.set_briefing("delvetown", "k", "   ", None, 5_200);
        let default_db = SwarmStore::default_path().expect("default path");

        // Assert
        assert_eq!(default_db.file_name().and_then(|n| n.to_str()), Some("egregore.db"));
        assert_eq!(quiet_before_remove.len(), 1);
        assert_eq!(quiet_before_remove[0].peer_id, "bot-9");
        assert!(bad_brief_key.is_err());
        assert!(bad_brief_body.is_err());
        assert_eq!(writes_future, 0);
        assert_eq!(store.get_schedule("delvetown").expect("get schedule"), Some(schedule));
        assert_eq!(store.get_pacing("delvetown", "peer-1", "thr-1").expect("get pacing"), Some(pacing));
        assert_eq!(store.list_pacing("delvetown").expect("list pacing").len(), 1);
        assert_eq!(brief_a.brief_key, "focus");
        assert_eq!(active_at_5500.len(), 2);
        assert_eq!(active_at_6000.len(), 1);
        assert_eq!(writes, 1, "declines do not count toward outbound write cap");
        assert_eq!(store.list_recent_actions("delvetown", 5).expect("actions").len(), 2);
        assert!(removed_quiet);
        assert!(store.list_quiet_peers("delvetown").expect("quiet empty").is_empty());
        assert!(cleared_brief);
        assert!(store.list_pending_alarms("delvetown").expect("alarms").is_empty());
    }

    #[test]
    fn alarms_schedule_list_cancel_fire_and_enforce_per_agent_pending_cap() {
        // Setup
        let store = SwarmStore::open_in_memory().expect("open store");
        let empty_reason = store.schedule_alarm("stitch", 2_000, "   ", "stitch", 1_000);

        // Execute
        let first = store.schedule_alarm("stitch", 3_000, "check PR #12", "stitch", 1_000).expect("first");
        let second = store.schedule_alarm("stitch", 2_000, "check CI status", "stitch", 1_005).expect("second");
        let pending_before = store.list_pending_alarms("stitch").expect("pending before");
        let wrong_owner_cancel = store.cancel_alarm("other", &first.id).expect("wrong owner");
        let cancelled = store.cancel_alarm("stitch", &first.id).expect("cancel");
        let fired = store.mark_alarms_fired(std::slice::from_ref(&second.id)).expect("fire");
        let pending_after = store.list_pending_alarms("stitch").expect("pending after");

        for i in 0..SwarmStore::MAX_PENDING_ALARMS_PER_AGENT {
            drop(
                store
                    .schedule_alarm("stitch", 10_000 + u64::try_from(i).expect("idx"), "follow up", "stitch", 5_000)
                    .expect("within cap"),
            );
        }
        let over_cap = store.schedule_alarm("stitch", 20_000, "one too many", "stitch", 5_000);

        // Assert
        assert!(empty_reason.is_err());
        assert_eq!(pending_before.len(), 2);
        assert_eq!(pending_before[0].id, second.id, "pending alarms order soonest first");
        assert!(!wrong_owner_cancel);
        assert!(cancelled);
        assert_eq!(fired, 1);
        assert!(pending_after.is_empty());
        assert!(over_cap.is_err());
    }
}

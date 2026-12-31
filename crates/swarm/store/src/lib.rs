#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! SQLite WAL persistence layer for `swarm` archon (long-lived persistent agent) tables in `egregore.db`:
//! archon state, durable mailboxes, wake batch receipts, schedules, self-scheduled alarms,
//! pairwise pacing, muted peers, operator briefings, and the outbound action ledger.

mod agents;
mod batches;
mod mailbox;
mod policy;
mod schema;

use std::fmt;
use std::fs;
use std::path::Path;

use egregore_contracts::{Error, Result};
use rusqlite::{Connection, Transaction, TransactionBehavior};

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
}

/// Returns the next ID of `table`. Takes the transaction that writes the row, so that no other connection takes the ID.
pub(crate) fn next_prefixed_id(tx: &Transaction<'_>, table: &str, prefix: &str) -> Result<String> {
    let sql = match table {
        "archon_mailbox" => "SELECT COALESCE(MAX(rowid), 0) + 1 FROM archon_mailbox",
        "archon_wake_batches" => "SELECT COALESCE(MAX(rowid), 0) + 1 FROM archon_wake_batches",
        "archon_briefings" => "SELECT COALESCE(MAX(rowid), 0) + 1 FROM archon_briefings",
        "archon_action_ledger" => "SELECT COALESCE(MAX(rowid), 0) + 1 FROM archon_action_ledger",
        "archon_alarms" => "SELECT COALESCE(MAX(rowid), 0) + 1 FROM archon_alarms",
        other => return Err(Error::Database(format!("unsupported ID table `{other}`"))),
    };
    let next: i64 = tx.query_row(sql, [], |r| r.get(0)).map_err(|err| db_err(&err))?;
    Ok(format!("{prefix}-{next}"))
}

pub(crate) fn db_err(err: &rusqlite::Error) -> Error {
    Error::Database(err.to_string())
}

/// Begins a transaction that holds the write lock from its start, so no other connection writes between what it reads
/// and what it writes.
pub(crate) fn write_transaction(conn: &Connection) -> Result<Transaction<'_>> {
    Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(|err| db_err(&err))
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
        ActionStatus, AgentLifecycle, AgentScheduleState, ArchonState, BatchOutcome, ItemClosure, MailboxPriority,
        MailboxStatus, PacingRecord, PeerRole, TriggerKind, WakeSource, WakeStart,
    };
    use egregore_test_support::TempDatabase;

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
    fn two_connections_that_write_at_the_same_moment_each_get_an_id_of_their_own() {
        // Setup
        let path = TempDatabase::new("two-writers").expect("database");
        let stores = ["left", "right"].map(|writer| (writer, SwarmStore::open(&path).expect("open")));
        let start = std::sync::Barrier::new(stores.len());
        let write_all = |writer: &str, store: &SwarmStore| {
            start.wait();
            for round in 0..100_u64 {
                let key = format!("{writer}-{round}");
                let queued = store.enqueue_item(&sample_mailbox_item(&key, MailboxPriority::Waking, round))?;
                let EnqueueResult::Queued { item_id } = queued else { panic!("{key} is new") };
                store.close_item("delvetown", &item_id, ItemClosure::Answered, "replied", round)?;
                store.schedule_alarm("delvetown", round, "look again", SwarmStore::DAEMON, round)?;
                store.set_briefing("delvetown", &key, "stay concise", None, round)?;
                store.start_batch(&NewWakeBatch {
                    agent_name: "delvetown".to_owned(),
                    trigger_kind: TriggerKind::Mailbox,
                    source: WakeSource::Exempt,
                    fired_at: round,
                    attempt: 1,
                })?;
            }
            egregore_contracts::Result::Ok(())
        };

        // Execute
        let written = std::thread::scope(|scope| {
            stores
                .map(|(writer, store)| scope.spawn(move || write_all(writer, &store)))
                .map(|writes| writes.join().expect("the writer ends"))
        });

        // Assert
        assert_eq!(written.map(|result| result.map_err(|err| err.to_string())), [Ok(()), Ok(())]);
    }

    #[test]
    fn an_item_that_is_already_queued_waits_for_no_other_writer() {
        // Setup
        let path = TempDatabase::new("held-writer").expect("database");
        let [store, other] = [(); 2].map(|()| SwarmStore::open(&path).expect("open"));
        let item = sample_mailbox_item("msg-1", MailboxPriority::Waking, 1_000);
        let queued = store.enqueue_item(&item).expect("enqueue");
        let writing = super::write_transaction(&other.conn).expect("lock");

        // Execute
        let again = store.enqueue_item(&item);
        drop(writing);

        // Assert
        let EnqueueResult::Queued { item_id } = queued else { panic!("the item is new") };
        assert_eq!(again.expect("a read"), EnqueueResult::Deduplicated { item_id });
    }

    #[test]
    fn initializes_swarm_v1_migration_and_persists_agent_lifecycle_transitions() {
        // Setup
        let store = SwarmStore::open_in_memory().expect("open store");

        // Execute
        let created = store.ensure_agent("delvetown", AgentLifecycle::OnDemand, 1_000).expect("ensure");
        store.set_agent_state("delvetown", ArchonState::Working, Some(1_100), 1_100).expect("working");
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
                    state: ArchonState::Sleeping,
                    last_context_tokens: 42_000,
                    turn_ended_at: 1_200,
                },
            )
            .expect("turn complete");
        let final_row = store.get_agent("delvetown").expect("get").expect("present");
        let version: i64 = store
            .conn
            .query_row("SELECT MAX(version) FROM schema_migrations WHERE component = 'swarm'", [], |r| r.get(0))
            .expect("migration");

        // Assert
        assert_eq!(version, 4);
        assert_eq!(created.state, ArchonState::Sleeping);
        assert_eq!(failures, 1);
        assert_eq!((refused_day1_a, refused_day1_b, refused_day2), (1, 2, 1));
        assert_eq!(final_row.state, ArchonState::Sleeping);
        assert_eq!(final_row.active_session_id.as_deref(), Some("sess-1"));
        assert_eq!(final_row.last_context_tokens, 42_000);
        assert_eq!(final_row.last_turn_ended_at, Some(1_200));
        assert_eq!(final_row.consecutive_failures, 0);
        assert_eq!(store.list_agents().expect("list").len(), 1);
    }

    #[test]
    fn an_upgrade_from_version_2_forgets_each_archons_session_once() {
        // Setup
        let path = TempDatabase::new("swarm-v3").expect("database");
        let bind = |store: &SwarmStore, session: &str| {
            let binding = SessionBinding {
                terminal_address: None,
                session_id: Some(session.to_owned()),
                harness: None,
                model: None,
                updated_at: 1_005,
            };
            store.update_session("delvetown", &binding)
        };
        let session =
            |store: &SwarmStore| store.get_agent("delvetown").expect("get").expect("present").active_session_id;
        let before = SwarmStore::open(&path).expect("open");
        drop(before.ensure_agent("delvetown", AgentLifecycle::OnDemand, 1_000).expect("ensure"));
        bind(&before, "sess-old").expect("session");
        let version_3 = "DELETE FROM schema_migrations WHERE component = 'swarm' AND version = 3";
        assert_eq!(before.conn.execute(version_3, []).expect("downgrade"), 1);
        drop(before);

        // Execute
        let upgraded = SwarmStore::open(&path).expect("upgrade");
        let after_upgrade = session(&upgraded);
        bind(&upgraded, "sess-new").expect("session");
        drop(upgraded);
        let reopened = SwarmStore::open(&path).expect("reopen");

        // Assert
        assert_eq!(after_upgrade, None);
        assert_eq!(session(&reopened).as_deref(), Some("sess-new"));
    }

    #[test]
    fn an_upgrade_from_version_3_puts_warm_and_attached_archons_to_rest_and_keeps_their_sessions() {
        // Setup
        let path = TempDatabase::new("swarm-v4").expect("database");
        let version_3 = SwarmStore::open(&path).expect("open");
        version_3
            .conn
            .execute_batch(
                "DELETE FROM schema_migrations WHERE component = 'swarm' AND version = 4;
                 DROP TABLE archons;
                 CREATE TABLE archons (
                     name TEXT PRIMARY KEY, lifecycle TEXT NOT NULL, state TEXT NOT NULL, terminal_address TEXT,
                     active_session_id TEXT, session_harness TEXT, session_model TEXT,
                     last_context_tokens INTEGER NOT NULL DEFAULT 0, handoff_note TEXT, handoff_session_id TEXT,
                     last_wake_at INTEGER, last_turn_ended_at INTEGER, idle_until INTEGER,
                     consecutive_failures INTEGER NOT NULL DEFAULT 0, refused_wakes_today INTEGER NOT NULL DEFAULT 0,
                     refused_day_utc TEXT, updated_at INTEGER NOT NULL, retired_at INTEGER
                 );
                 INSERT INTO archons (name, lifecycle, state, active_session_id, handoff_note, updated_at) VALUES
                     ('attached', 'on_demand', 'attached', 'sess-a', NULL, 1000),
                     ('failed', 'on_demand', 'error', 'sess-f', NULL, 1000),
                     ('warm', 'on_demand', 'warm_idle', 'sess-w', 'Thread 7 is open.', 1000);",
            )
            .expect("version 3");
        drop(version_3);

        // Execute
        let upgraded = SwarmStore::open(&path).expect("upgrade");

        // Assert
        let rows = upgraded.list_agents().expect("list");
        let archons: Vec<_> =
            rows.iter().map(|row| (row.name.as_str(), row.state, row.active_session_id.as_deref())).collect();
        let expected = [
            ("attached", ArchonState::Sleeping, Some("sess-a")),
            ("failed", ArchonState::Error, Some("sess-f")),
            ("warm", ArchonState::Sleeping, Some("sess-w")),
        ];
        assert_eq!(archons, expected);
    }

    #[test]
    fn a_wake_keeps_what_the_terminal_had_counted_when_it_was_sent() {
        // Setup
        let store = SwarmStore::open_in_memory().expect("open store");
        let batch = store
            .start_batch(&NewWakeBatch {
                agent_name: "herald".to_owned(),
                trigger_kind: TriggerKind::Mailbox,
                source: WakeSource::Exempt,
                fired_at: 1_000,
                attempt: 1,
            })
            .expect("batch");
        let start = WakeStart { turns: 4, cost_microusd: 8_736 };

        // Execute
        store.record_wake_start(&batch.batch_id, Some(start)).expect("start");

        // Assert
        let in_a_wake = store.archons_in_a_wake().expect("read");
        assert_eq!(in_a_wake.iter().map(String::as_str).collect::<Vec<_>>(), ["herald"]);
        let stored = store.get_batch(&batch.batch_id).expect("read").expect("present");
        assert_eq!((batch.start, stored.start), (None, Some(start)));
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
                source: WakeSource::OtherAgent,
                fired_at: 1_500,
                attempt: 1,
            })
            .expect("start batch");
        let claimed = store.claim_items_for_batch(&[id1.clone(), id2.clone()], &batch.batch_id).expect("claim");
        let closed = store.close_item("delvetown", &id1, ItemClosure::Dismissed, "off-topic", 1_520).expect("dismiss");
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
                    dismissed_count: 1,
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
        assert_eq!(closed.status, MailboxStatus::Dismissed);
        assert_eq!(released, 1);
        assert_eq!(id2_after.status, MailboxStatus::Pending);
        assert_eq!(id2_after.next_eligible_at, 4_200);
        assert_eq!(id2_after.reoffer_count, 1);
        assert_eq!(finished.dismissed_count, 1);
        assert_eq!(finished.untouched_count, 1);
        assert_eq!(expired, 1);
        assert_eq!(id3_after.status, MailboxStatus::Expired);
        assert_eq!(store.count_wakes_since("delvetown", 1_000).expect("wakes"), 1);
        assert_eq!(store.count_agent_wakes_since("delvetown", 1_000).expect("agent wakes"), 1);
        assert_eq!(store.count_reoffers_since("delvetown", 1_000).expect("reoffers"), 0);
        assert_eq!(store.list_items_for_batch(&batch.batch_id).expect("batch items").len(), 2);
        assert_eq!(store.recent_batches("delvetown", 5).expect("recent").len(), 1);
    }

    #[test]
    fn requeued_items_leave_their_batch_and_wait_until_the_later_of_both_times() {
        for (released_until, waits_until) in [(1_000, 5_000), (9_000, 9_000)] {
            // Setup: a batch with an item about a pull request and one from the board, released until `released_until`.
            let store = SwarmStore::open_in_memory().expect("open store");
            let ids = ["pull_request", "divining"].map(|source| {
                let item = sample_mailbox_item(source, MailboxPriority::Waking, 1_000);
                let queued = store.enqueue_item(&NewMailboxItem { source: source.to_owned(), ..item });
                let EnqueueResult::Queued { item_id } = queued.expect("enqueue") else { panic!("expected queued") };
                item_id
            });
            let batch = NewWakeBatch {
                agent_name: "delvetown".to_owned(),
                trigger_kind: TriggerKind::Mailbox,
                source: WakeSource::Exempt,
                fired_at: 1_500,
                attempt: 1,
            };
            let batch_id = store.start_batch(&batch).expect("start batch").batch_id;
            store.claim_items_for_batch(&ids, &batch_id).expect("claim");
            store
                .release_untouched_batch_items(&batch_id, released_until, ReofferCountUpdate::Increment)
                .expect("release");

            // Execute
            store.requeue_items_from("pull_request", &batch_id, 5_000).expect("requeue");

            // Assert
            let after = ids.map(|id| {
                let item = store.get_mailbox_item(&id).expect("get").expect("present");
                (item.batch_id, item.next_eligible_at)
            });
            assert_eq!(after, [(None, waits_until), (Some(batch_id), released_until)]);
        }
    }

    #[test]
    fn open_threads_are_those_of_the_pending_and_claimed_items_from_one_source() {
        // Setup
        let store = SwarmStore::open_in_memory().expect("open store");
        let about = |source: &str, thread: &str| {
            let item = sample_mailbox_item(thread, MailboxPriority::Waking, 1_000);
            let (source, thread_id) = (source.to_owned(), Some(thread.to_owned()));
            let queued = store.enqueue_item(&NewMailboxItem { source, thread_id, ..item }).expect("enqueue");
            let EnqueueResult::Queued { item_id } = queued else { panic!("expected queued") };
            item_id
        };
        drop(about("pull_request", "acme/app#1"));
        let claimed = about("pull_request", "acme/app#2");
        let closed = about("pull_request", "acme/app#3");
        drop(about("divining", "thr-42"));
        let batch = NewWakeBatch {
            agent_name: "delvetown".to_owned(),
            trigger_kind: TriggerKind::Mailbox,
            source: WakeSource::Exempt,
            fired_at: 1_500,
            attempt: 1,
        };
        let batch_id = store.start_batch(&batch).expect("start batch").batch_id;
        store.claim_items_for_batch(&[claimed], &batch_id).expect("claim");
        drop(store.close_item("delvetown", &closed, ItemClosure::Dismissed, "done", 1_520).expect("close"));

        // Execute
        let mut open = store.open_threads_from("pull_request").expect("open threads");
        open.sort();

        // Assert
        assert_eq!(open, ["acme/app#1", "acme/app#2"]);
    }

    #[test]
    fn a_retired_archon_leaves_the_list_and_loses_its_schedule_until_it_is_registered_again() {
        // Setup
        let store = SwarmStore::open_in_memory().expect("open store");
        let schedule = |name: &str| AgentScheduleState {
            agent_name: name.to_owned(),
            launched_at: 1_000,
            last_fired_at: None,
            last_boundary: 0,
            next_due_at: Some(4_600),
        };
        for name in ["herald", "scribe"] {
            drop(store.ensure_agent(name, AgentLifecycle::OnDemand, 1_000).expect("archon"));
            store.upsert_schedule(&schedule(name)).expect("schedule");
        }
        let listed = || store.list_agents().expect("list").into_iter().map(|row| row.name).collect::<Vec<_>>();

        // Execute
        store.retire_archon("herald", 2_000).expect("retire");
        let (retired, left) = (store.get_agent("herald").expect("read").expect("row"), listed());
        let schedules = ["herald", "scribe"].map(|name| store.get_schedule(name).expect("schedule"));
        drop(store.ensure_agent("herald", AgentLifecycle::OnDemand, 3_000).expect("again"));

        // Assert
        assert_eq!((retired.retired_at, left), (Some(2_000), vec!["scribe".to_owned()]));
        assert_eq!(schedules, [None, Some(schedule("scribe"))]);
        assert_eq!(listed(), ["herald", "scribe"]);
    }

    #[test]
    fn schedules_pacing_muted_peers_briefings_and_action_ledger_round_trip() {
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
        store.add_muted_peer("delvetown", "bot-9", "noisy loop", 5_100).expect("add muted");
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
                action_kind: "mailbox_dismissed",
                target_ref: "mbx-9",
                status: ActionStatus::Recorded,
                detail_json: "{}",
                created_at: 5_310,
            })
            .expect("decline action");

        let active_at_5500 = store.list_active_briefings("delvetown", 5_500).expect("active 5500");
        let active_at_6000 = store.list_active_briefings("delvetown", 6_000).expect("active 6000");
        let muted_before_remove = store.list_muted_peers("delvetown").expect("muted before remove");
        let removed_muted = store.remove_muted_peer("delvetown", "bot-9").expect("remove muted");
        let cleared_brief = store.clear_briefing("delvetown", "permanent").expect("clear brief");
        let bad_brief_key = store.set_briefing("delvetown", "  ", "body", None, 5_200);
        let bad_brief_body = store.set_briefing("delvetown", "k", "   ", None, 5_200);

        // Assert
        assert_eq!(muted_before_remove.len(), 1);
        assert_eq!(muted_before_remove[0].peer_id, "bot-9");
        assert!(bad_brief_key.is_err());
        assert!(bad_brief_body.is_err());
        assert_eq!(store.get_schedule("delvetown").expect("get schedule"), Some(schedule));
        assert_eq!(store.get_pacing("delvetown", "peer-1", "thr-1").expect("get pacing"), Some(pacing));
        assert_eq!(store.list_pacing("delvetown").expect("list pacing").len(), 1);
        assert_eq!(brief_a.brief_key, "focus");
        assert_eq!(active_at_5500.len(), 2);
        assert_eq!(active_at_6000.len(), 1);
        assert_eq!(store.list_recent_actions("delvetown", 5).expect("actions").len(), 2);
        assert!(removed_muted);
        assert!(store.list_muted_peers("delvetown").expect("muted empty").is_empty());
        assert!(cleared_brief);
        assert!(store.list_pending_alarms("delvetown").expect("alarms").is_empty());
    }

    #[test]
    fn alarms_schedule_list_cancel_fire_and_enforce_per_agent_pending_cap() {
        // Setup
        let store = SwarmStore::open_in_memory().expect("open store");
        let empty_reason = store.schedule_alarm("watcher", 2_000, "   ", "watcher", 1_000);

        // Execute
        let first = store.schedule_alarm("watcher", 3_000, "check PR #12", "watcher", 1_000).expect("first");
        let second = store.schedule_alarm("watcher", 2_000, "check CI status", "watcher", 1_005).expect("second");
        let pending_before = store.list_pending_alarms("watcher").expect("pending before");
        let wrong_owner_cancel = store.cancel_alarm("other", &first.id).expect("wrong owner");
        let cancelled = store.cancel_alarm("watcher", &first.id).expect("cancel");
        let fired = store.mark_alarms_fired(std::slice::from_ref(&second.id)).expect("fire");
        let pending_after = store.list_pending_alarms("watcher").expect("pending after");

        for i in 0..SwarmStore::MAX_PENDING_ALARMS_PER_AGENT {
            drop(
                store
                    .schedule_alarm("watcher", 10_000 + u64::try_from(i).expect("idx"), "follow up", "watcher", 5_000)
                    .expect("within cap"),
            );
        }
        let over_cap = store.schedule_alarm("watcher", 20_000, "one too many", "watcher", 5_000);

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

    #[test]
    fn open_on_disk_state_updates_wake_counts_validation_and_briefing_removal() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-swarm-store-test-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        let db_path = dir.join("nested").join("egregore.db");

        // Execute
        let store = SwarmStore::open(&db_path).expect("open on disk creating parent dirs");

        drop(store.ensure_agent("alpha", AgentLifecycle::OnDemand, 1_000).expect("alpha"));
        store.set_agent_state("alpha", ArchonState::Working, Some(1_100), 1_100).expect("working");
        let alpha_working = store.get_agent("alpha").expect("get alpha").expect("present");
        store.set_agent_state("alpha", ArchonState::Sleeping, None, 1_200).expect("at rest");
        let alpha_at_rest = store.get_agent("alpha").expect("get alpha at rest").expect("present");

        let zero_wakes = store.count_wakes_since("alpha", 0).expect("zero wakes");
        drop(
            store
                .start_batch(&NewWakeBatch {
                    agent_name: "alpha".to_owned(),
                    trigger_kind: TriggerKind::Mailbox,
                    source: WakeSource::OtherAgent,
                    fired_at: 1_100,
                    attempt: 1,
                })
                .expect("b1"),
        );
        drop(
            store
                .start_batch(&NewWakeBatch {
                    agent_name: "alpha".to_owned(),
                    trigger_kind: TriggerKind::Schedule,
                    source: WakeSource::Exempt,
                    fired_at: 1_300,
                    attempt: 1,
                })
                .expect("b2"),
        );
        let all_wakes = store.count_wakes_since("alpha", 1_000).expect("all wakes");
        let agent_wakes = store.count_agent_wakes_since("alpha", 1_000).expect("agent wakes");
        let recent_wakes = store.count_wakes_since("alpha", 1_200).expect("recent wakes");
        let future_wakes = store.count_wakes_since("alpha", 2_000).expect("future wakes");

        let base_item = NewMailboxItem {
            agent_name: "alpha".to_owned(),
            source: "divining".to_owned(),
            dedupe_key: "k1".to_owned(),
            priority: MailboxPriority::Waking,
            peer_id: None,
            peer_role: None,
            thread_id: None,
            reply_channel: None,
            title: "t".to_owned(),
            body: "b".to_owned(),
            payload_json: "{}".to_owned(),
            arrived_at: 1_000,
            next_eligible_at: 1_000,
        };
        let empty_agent = store.enqueue_item(&NewMailboxItem { agent_name: " ".to_owned(), ..base_item.clone() });
        let empty_source = store.enqueue_item(&NewMailboxItem { source: String::new(), ..base_item.clone() });
        let empty_dedupe = store.enqueue_item(&NewMailboxItem { dedupe_key: "  ".to_owned(), ..base_item });

        let missing_brief = store.clear_briefing("alpha", "missing").expect("clear missing");
        drop(store.set_briefing("alpha", "focus", "ship it", None, 1_000).expect("set brief"));
        let removed_brief = store.clear_briefing("alpha", "focus").expect("clear existing");
        let remaining_briefs = store.list_active_briefings("alpha", 1_100).expect("active briefs");

        // Assert
        assert!(db_path.is_file());
        assert_eq!(alpha_working.state, ArchonState::Working);
        assert_eq!(alpha_working.last_wake_at, Some(1_100));
        assert_eq!(alpha_at_rest.state, ArchonState::Sleeping);
        assert_eq!(alpha_at_rest.last_wake_at, Some(1_100), "omitting wake_at preserves prior last_wake_at");
        assert_eq!(zero_wakes, 0);
        assert_eq!(all_wakes, 2);
        assert_eq!(agent_wakes, 1);
        assert_eq!(recent_wakes, 1);
        assert_eq!(future_wakes, 0);
        assert!(empty_agent.is_err());
        assert!(empty_source.is_err());
        assert!(empty_dedupe.is_err());
        assert!(!missing_brief);
        assert!(removed_brief);
        assert!(remaining_briefs.is_empty());

        let fail_1 = store.record_agent_failure("alpha", 1_600).expect("fail 1");
        let fail_2 = store.record_agent_failure("alpha", 1_610).expect("fail 2");
        store
            .update_session(
                "alpha",
                &SessionBinding {
                    terminal_address: None,
                    session_id: Some("sess-clear".to_owned()),
                    harness: Some("claude".to_owned()),
                    model: Some("sonnet".to_owned()),
                    updated_at: 1_620,
                },
            )
            .expect("bind session");
        store.clear_active_session("alpha", 1_630).expect("clear session");
        let alpha_cleared = store.get_agent("alpha").expect("get cleared").expect("present");
        drop(
            store
                .start_batch(&NewWakeBatch {
                    agent_name: "alpha".to_owned(),
                    trigger_kind: TriggerKind::Reoffer,
                    source: WakeSource::Exempt,
                    fired_at: 1_640,
                    attempt: 1,
                })
                .expect("reoffer batch"),
        );
        let reoffers = store.count_reoffers_since("alpha", 1_000).expect("reoffers");
        drop(
            store
                .enqueue_item(&NewMailboxItem {
                    agent_name: "alpha".to_owned(),
                    source: "divining".to_owned(),
                    dedupe_key: "pending-check".to_owned(),
                    priority: MailboxPriority::Waking,
                    peer_id: None,
                    peer_role: None,
                    thread_id: None,
                    reply_channel: None,
                    title: "Pending".to_owned(),
                    body: "Body".to_owned(),
                    payload_json: "{}".to_owned(),
                    arrived_at: 1_650,
                    next_eligible_at: 1_650,
                })
                .expect("enqueue pending"),
        );
        let pending_alpha = store.list_pending_items("alpha").expect("list pending");
        let unmuted_missing = store.remove_muted_peer("alpha", "never-muted").expect("unmute missing");

        assert_eq!(fail_1, 1);
        assert_eq!(fail_2, 2);
        assert_eq!(alpha_cleared.active_session_id, None);
        assert_eq!(reoffers, 1);
        assert_eq!(pending_alpha.len(), 1);
        assert!(!unmuted_missing);

        drop(store);
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn v1_database_gains_wake_source_column_as_exempt_and_reopens_cleanly() {
        // Setup: build a swarm v1 table layout without `wake_source`.
        let dir = std::env::temp_dir().join(format!("egregore-swarm-v1-upgrade-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).expect("dir");
        let db_path = dir.join("egregore.db");
        {
            let conn = rusqlite::Connection::open(&db_path).expect("open v1");
            conn.execute_batch(
                "CREATE TABLE schema_migrations (
                    component TEXT NOT NULL,
                    version INTEGER NOT NULL,
                    applied_at INTEGER NOT NULL,
                    PRIMARY KEY (component, version)
                );
                CREATE TABLE archon_wake_batches (
                    batch_id TEXT PRIMARY KEY,
                    agent_name TEXT NOT NULL,
                    trigger_kind TEXT NOT NULL CHECK (trigger_kind IN ('mailbox', 'schedule', 'alarm', 'manual', 'retry', 'reoffer')),
                    fired_at INTEGER NOT NULL,
                    finished_at INTEGER,
                    outcome TEXT NOT NULL CHECK (outcome IN ('running', 'completed', 'failed', 'rate_limited', 'silent')),
                    attempt INTEGER NOT NULL DEFAULT 1,
                    answered_count INTEGER NOT NULL DEFAULT 0,
                    dismissed_count INTEGER NOT NULL DEFAULT 0,
                    untouched_count INTEGER NOT NULL DEFAULT 0,
                    input_tokens INTEGER NOT NULL DEFAULT 0,
                    cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                    output_tokens INTEGER NOT NULL DEFAULT 0,
                    cost_microusd INTEGER NOT NULL DEFAULT 0,
                    error_text TEXT
                );
                INSERT INTO schema_migrations (component, version, applied_at) VALUES ('swarm', 1, 0);
                INSERT INTO archon_wake_batches (batch_id, agent_name, trigger_kind, fired_at, outcome, attempt)
                VALUES ('batch-old', 'herald', 'mailbox', 1000, 'completed', 1);",
            )
            .expect("seed v1");
        }

        // Execute: open twice to verify migration is idempotent.
        let store1 = SwarmStore::open(&db_path).expect("upgrade open");
        let upgraded = store1.get_batch("batch-old").expect("get old").expect("present");
        let agent_count = store1.count_agent_wakes_since("herald", 0).expect("agent count");
        let all_count = store1.count_wakes_since("herald", 0).expect("all count");
        let version: i64 = store1
            .conn
            .query_row("SELECT MAX(version) FROM schema_migrations WHERE component = 'swarm'", [], |r| r.get(0))
            .expect("version");
        drop(store1);
        let store2 = SwarmStore::open(&db_path).expect("second open");
        let still_there = store2.get_batch("batch-old").expect("get again").expect("present");

        // Assert
        assert_eq!(version, 4);
        assert_eq!(upgraded.source, WakeSource::Exempt);
        assert_eq!(still_there.source, WakeSource::Exempt);
        assert_eq!(agent_count, 0);
        assert_eq!(all_count, 1);
        drop(std::fs::remove_dir_all(&dir));
    }

    /// Queues `item` in a store of its own, and returns both with the id.
    fn store_with(item: &NewMailboxItem) -> (SwarmStore, String) {
        let store = SwarmStore::open_in_memory().expect("open");
        let EnqueueResult::Queued { item_id } = store.enqueue_item(item).expect("enqueue") else {
            panic!("the item is new");
        };
        (store, item_id)
    }

    #[test]
    fn a_dismissal_and_its_undo_change_one_item_and_one_entry_of_the_ledger() {
        // Setup
        let (store, id) = store_with(&sample_mailbox_item("msg-1", MailboxPriority::Waking, 1_000));
        let pending = || store.list_pending_items("delvetown").expect("items").len();
        let dismissals = || {
            let actions = store.list_recent_actions("delvetown", 9).expect("ledger");
            actions.into_iter().map(|action| (action.action_kind, action.target_ref)).collect::<Vec<_>>()
        };

        // Execute
        let of_another = store.dismiss_pending_item("herald", &id, "read", 2_000).expect("dismiss");
        let of_none = [(); 2].map(|()| store.reopen_item("delvetown", &id).expect("reopen"));
        let untouched = (pending(), dismissals());
        let dismissed = [(); 2].map(|()| store.dismiss_pending_item("delvetown", &id, "read", 2_000).expect("dismiss"));
        let after_dismissal = (pending(), dismissals());
        let reopened = [(); 2].map(|()| store.reopen_item("delvetown", &id).expect("reopen"));

        // Assert
        assert_eq!((of_another, of_none, untouched), (false, [false; 2], (1, Vec::new())));
        assert_eq!((dismissed, after_dismissal), ([true, false], (0, vec![("mailbox_dismissed".to_owned(), id)])));
        assert_eq!((reopened, pending(), dismissals()), ([true, false], 1, Vec::new()));
    }

    #[test]
    fn only_an_item_that_no_turn_can_get_yet_is_deleted_also_when_it_is_dismissed() {
        for is_dismissed in [false, true] {
            // Setup
            let held = NewMailboxItem {
                next_eligible_at: 1_005,
                ..sample_mailbox_item("msg-1", MailboxPriority::Waking, 1_000)
            };
            let (store, id) = store_with(&held);
            if is_dismissed {
                assert!(store.dismiss_pending_item("delvetown", &id, "read", 1_001).expect("dismiss"));
            }

            // Execute
            let deleted = [("delvetown", 1_005), ("herald", 1_004), ("delvetown", 1_004), ("delvetown", 1_004)]
                .map(|(agent, now)| store.delete_held_item(agent, &id, now).expect("delete"));

            // Assert
            assert_eq!(deleted, [false, false, true, false]);
            assert_eq!(store.list_recent_items("delvetown", 9).expect("items").len(), 0);
        }
    }
}

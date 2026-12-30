//! Learns feed weights from the attention log and applies them, at most once a day.

use std::collections::BTreeMap;

use egregore_contracts::error::Result;
use egregore_contracts::ids::{Cursor, Seq, ThreadId};
use egregore_divining_domain::{ActiveRankWeights, AuthorRole, EngagementKind};
use egregore_divining_rank::{AttendedThread, LearnedWeights, learn_weights};
use rusqlite::params;

use crate::attention::ATTENTION_RETENTION_SECS;
use crate::{DbResult, DiviningStore, to_u64, write_transaction};

/// How long after one learning pass the next one is due.
const LEARNING_INTERVAL_SECS: u64 = 24 * 60 * 60;
/// How many of the newest events one pass learns from, not counting feed impressions, which teach nothing and would
/// crowd out the rest.
const LEARNING_WINDOW: u32 = 2_000;

impl DiviningStore {
    /// Runs a learning pass if a day has passed since the last one, and returns the weights it made active. A pass reads
    /// only events newer than the ones behind the active weights, so no event counts toward two steps. Returns `None`
    /// when no pass is due or the events suggest no change.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure, or a validation error if stored fields are
    /// malformed.
    pub fn learn_from_attention(&self, now_epoch_secs: u64) -> Result<Option<ActiveRankWeights>> {
        // Take the write lock before the due check, so two processes cannot both run the same pass.
        let tx = write_transaction(&self.conn)?;
        let active = self.active_weights()?;
        // A `learned_at` more than a day ahead means the clock ran fast and was set right. Do not wait for it.
        if now_epoch_secs.abs_diff(active.learned_at) < LEARNING_INTERVAL_SECS {
            return Ok(None);
        }
        let latest = self.latest_attention_seq()?;
        let activated = if let Some(learned) = self.learn_from_new_events(&active, now_epoch_secs)? {
            self.activate_learned_weights(&learned, latest, now_epoch_secs)?;
            Some(self.active_weights()?)
        } else {
            // `based_on_seq` stays where it is, so the next pass reads these events again.
            self.record_learning_pass(now_epoch_secs)?;
            None
        };
        tx.commit().db()?;
        Ok(activated)
    }

    /// Learns from the events that arrived after the ones behind `active`.
    fn learn_from_new_events(&self, active: &ActiveRankWeights, now_epoch_secs: u64) -> Result<Option<LearnedWeights>> {
        // Skips and dwell samples older than this are pruned, and opens and replies are not. Learning from the older
        // rows that remain would make the operator look keener than they were.
        let oldest = now_epoch_secs.saturating_sub(ATTENTION_RETENTION_SECS);
        let after = active.based_on_seq.value().max(self.learning_window_start()?.value());
        let mut events = self.read_attention_since(Cursor::new(after), 0)?;
        events.retain(|event| event.created_at >= oldest);

        let mut threads = BTreeMap::new();
        for id in events.iter().filter_map(|event| event.thread_id.as_ref()) {
            if !threads.contains_key(id)
                && let Some(summary) = self.get_thread_summary(id)?
            {
                let others_wrote_at = self.others_wrote_at(id)?;
                threads.insert(id.clone(), AttendedThread { summary, others_wrote_at });
            }
        }
        learn_weights(&active.weights, &events, &threads)
    }

    /// Returns when anyone but the operator wrote a message in thread `id`.
    fn others_wrote_at(&self, id: &ThreadId) -> Result<Vec<u64>> {
        let mut stmt =
            self.conn.prepare("SELECT created_at FROM messages WHERE thread_id = ?1 AND author_role <> ?2").db()?;
        let written = stmt
            .query_map([id.as_str(), AuthorRole::Operator.as_str()], |r| r.get::<_, i64>(0))
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        written.into_iter().map(|at| to_u64(at, "created_at")).collect()
    }

    /// Returns the sequence number that the newest [`LEARNING_WINDOW`] events other than feed impressions come after.
    fn learning_window_start(&self) -> Result<Seq> {
        let start: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MIN(seq) - 1, 0) FROM
                     (SELECT seq FROM attention_log WHERE kind <> ?1 ORDER BY seq DESC LIMIT ?2)",
                params![EngagementKind::FeedImpression.as_str(), LEARNING_WINDOW],
                |r| r.get(0),
            )
            .db()?;
        Ok(Seq::new(to_u64(start, "attention_log.seq")?))
    }
}

#[cfg(test)]
mod tests {
    use egregore_contracts::ids::{BoardId, ThreadId};
    use egregore_divining_domain::{
        AuthorRole, EngagementKind, NewEngagementEvent, NewReply, NewThread, RankWeights, Urgency,
    };

    use super::LEARNING_INTERVAL_SECS as DAY;
    use crate::DiviningStore;
    use crate::attention::ATTENTION_RETENTION_SECS;
    use crate::tests::new_database;

    const NOW: u64 = 10 * DAY;

    /// Returns the urgent thread it posts on `store`'s board.
    fn urgent_thread(store: &DiviningStore) -> ThreadId {
        let thread = store
            .post_thread(&NewThread {
                tags: Vec::new(),
                id: None,
                board_id: BoardId::parse("general").expect("board"),
                author_id: "alice".to_owned(),
                author_role: AuthorRole::Servitor,
                title: "Urgent fix".to_owned(),
                body: "Needs review".to_owned(),
                urgency: Urgency::Urgent,
                parent_ref: None,
                attachments: Vec::new(),
                created_at: NOW - 1_000,
            })
            .expect("post");
        thread.summary.id
    }

    fn board_with_an_urgent_thread() -> (DiviningStore, ThreadId) {
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = urgent_thread(&store);
        (store, thread)
    }

    fn reply_times(store: &DiviningStore, thread: &ThreadId, times: usize) {
        reply_times_at(store, thread, times, NOW - 900);
    }

    fn reply_times_at(store: &DiviningStore, thread: &ThreadId, times: usize, at: u64) {
        let reply = NewEngagementEvent {
            kind: EngagementKind::ReplySent,
            thread_id: Some(thread.clone()),
            board_id: None,
            dwell_ms: 0,
            metadata_json: "{}".to_owned(),
            created_at: at,
        };
        store.record_engagement(&vec![reply; times]).expect("record");
    }

    fn urgent_weight(store: &DiviningStore) -> f64 {
        store.active_weights().expect("weights").weights.urgency_urgent
    }

    #[test]
    fn an_answer_is_timed_from_the_last_message_the_operator_did_not_write() {
        // Setup
        let answered_at = NOW + 20_000;
        let half_life_after = |message_by: AuthorRole| {
            let store = DiviningStore::open_in_memory().expect("store");
            for _ in 0..5 {
                let thread = urgent_thread(&store);
                let message = NewReply {
                    id: None,
                    thread_id: thread.clone(),
                    parent_message_id: None,
                    author_id: "writer".to_owned(),
                    author_role: message_by,
                    body: "Any news?".to_owned(),
                    created_at: answered_at - 60,
                };
                store.add_reply(&message).expect("reply");
                reply_times_at(&store, &thread, 1, answered_at);
            }
            store.learn_from_attention(answered_at).expect("learn").expect("new weights").weights.recency_half_life_secs
        };
        let (store, _) = board_with_an_urgent_thread();
        let before = store.active_weights().expect("weights").weights.recency_half_life_secs;

        // Execute
        let to_a_servitor = half_life_after(AuthorRole::Servitor);
        let after_the_operators_own = half_life_after(AuthorRole::Operator);

        // Assert
        assert!(to_a_servitor < before, "{to_a_servitor}");
        assert!(after_the_operators_own > before, "{after_the_operators_own}");
    }

    #[test]
    fn answering_urgent_threads_raises_the_active_urgent_weight() {
        // Setup
        let (store, thread) = board_with_an_urgent_thread();
        reply_times(&store, &thread, 5);

        // Execute
        let learned = store.learn_from_attention(NOW).expect("learn").expect("new weights");

        // Assert
        let rows: (i64, i64) = store
            .conn
            .query_row("SELECT COUNT(*), SUM(active) FROM rank_weights", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .expect("count");
        assert!(learned.weights.urgency_urgent > RankWeights::default().urgency_urgent);
        assert!(learned.rationale.contains("urgency_urgent"), "{}", learned.rationale);
        assert_eq!((learned.based_on_seq.value(), learned.activated_at, learned.learned_at), (5, NOW, NOW));
        assert_eq!(store.active_weights().expect("weights"), learned);
        assert_eq!(rows, (2, 1));
    }

    #[test]
    fn reopening_the_database_within_a_day_of_a_step_takes_no_other_step() {
        // Setup
        let path = new_database("learning-restart");
        let store = DiviningStore::open(&path).expect("open");
        let thread = urgent_thread(&store);
        reply_times(&store, &thread, 5);
        let first = store.learn_from_attention(NOW).expect("learn").expect("new weights");
        drop(store);

        // Execute
        let restarted = [NOW + 1, NOW + DAY - 1].map(|now| {
            let store = DiviningStore::open(&path).expect("reopen");
            reply_times(&store, &thread, 5);
            let learned = store.learn_from_attention(now).expect("learn");
            (learned, store.active_weights().expect("weights"))
        });
        let a_day_later = DiviningStore::open(&path).expect("reopen").learn_from_attention(NOW + DAY).expect("learn");

        // Assert
        for (learned, active) in restarted {
            assert_eq!((learned, active), (None, first.clone()));
        }
        let second = a_day_later.expect("new weights");
        assert_eq!(second.weights.urgency_urgent, (first.weights.urgency_urgent * 110.0).round() / 100.0);
    }

    #[test]
    fn events_behind_the_active_weights_never_count_again() {
        // Setup
        let (store, thread) = board_with_an_urgent_thread();
        reply_times(&store, &thread, 5);
        let first = store.learn_from_attention(NOW).expect("learn").expect("new weights");

        // Execute
        let later: Vec<_> = (1..=8).map(|day| store.learn_from_attention(NOW + day * DAY).expect("learn")).collect();

        // Assert
        assert_eq!(later, vec![None; 8]);
        assert_eq!(urgent_weight(&store), first.weights.urgency_urgent);
    }

    #[test]
    fn events_too_few_for_a_step_carry_over_to_the_next_pass() {
        // Setup
        let (store, thread) = board_with_an_urgent_thread();
        reply_times(&store, &thread, 3);
        let first = store.learn_from_attention(NOW).expect("learn");

        // Execute
        reply_times(&store, &thread, 2);
        let second = store.learn_from_attention(NOW + DAY).expect("learn again");

        // Assert
        assert_eq!(first, None);
        assert_eq!(second.expect("new weights").based_on_seq.value(), 5);
    }

    #[test]
    fn a_pass_that_learns_nothing_delays_the_next_one_by_a_day() {
        // Setup
        let (store, thread) = board_with_an_urgent_thread();
        store.learn_from_attention(NOW).expect("learn from nothing");
        reply_times(&store, &thread, 5);

        // Execute
        let too_soon = store.learn_from_attention(NOW + DAY - 1).expect("learn");
        let due = store.learn_from_attention(NOW + DAY).expect("learn");

        // Assert
        assert_eq!(too_soon, None);
        assert!(due.is_some());
    }

    #[test]
    fn feed_impressions_do_not_push_replies_out_of_the_learning_window() {
        // Setup
        let (store, thread) = board_with_an_urgent_thread();
        reply_times(&store, &thread, 5);
        let drawn = NewEngagementEvent {
            kind: EngagementKind::FeedImpression,
            thread_id: Some(thread),
            board_id: None,
            dwell_ms: 0,
            metadata_json: "{}".to_owned(),
            created_at: NOW - 800,
        };
        store.record_engagement(&vec![drawn; 2_000]).expect("record");

        // Execute
        let learned = store.learn_from_attention(NOW).expect("learn");

        // Assert
        assert!(learned.is_some());
    }

    #[test]
    fn a_clock_set_back_more_than_a_day_does_not_hold_learning_back() {
        // Setup
        let (store, thread) = board_with_an_urgent_thread();
        store.learn_from_attention(NOW + 30 * DAY).expect("learn while the clock ran fast");
        reply_times(&store, &thread, 5);

        // Execute
        let learned = store.learn_from_attention(NOW).expect("learn after the clock was set right");

        // Assert
        assert!(learned.is_some());
    }

    #[test]
    fn events_from_before_the_retention_period_teach_nothing() {
        // Setup
        let [late, in_time] = [board_with_an_urgent_thread(), board_with_an_urgent_thread()].map(|(store, thread)| {
            reply_times(&store, &thread, 5);
            store
        });
        let recorded_at = NOW - 900;

        // Execute
        let too_late = late.learn_from_attention(recorded_at + 1 + ATTENTION_RETENTION_SECS).expect("learn late");
        let just_in_time = in_time.learn_from_attention(recorded_at + ATTENTION_RETENTION_SECS).expect("learn in time");

        // Assert
        assert_eq!(too_late, None);
        assert!(just_in_time.is_some());
    }
}

#[cfg(test)]
mod properties {
    use egregore_divining_domain::{EngagementKind, NewEngagementEvent};
    use proptest::prelude::*;

    use super::LEARNING_INTERVAL_SECS as DAY;
    use crate::DiviningStore;

    /// How long after the last call the next one comes, and how many replies arrive in between.
    fn calls() -> impl Strategy<Value = Vec<(u64, usize)>> {
        prop::collection::vec((0..2 * DAY, 0_usize..8), 1..30)
    }

    proptest! {
        #[test]
        fn steps_are_always_at_least_a_day_apart(calls in calls()) {
            // Setup
            let store = DiviningStore::open_in_memory().expect("store");
            let mut now = 10 * DAY;
            let mut steps = Vec::new();

            // Execute
            for (wait, replies) in calls {
                now += wait;
                let reply = NewEngagementEvent {
                    kind: EngagementKind::ReplySent,
                    thread_id: None,
                    board_id: None,
                    dwell_ms: 0,
                    metadata_json: "{}".to_owned(),
                    created_at: now,
                };
                store.record_engagement(&vec![reply; replies]).expect("record");
                if let Some(learned) = store.learn_from_attention(now).expect("learn") {
                    steps.push(learned.activated_at);
                }
            }

            // Assert
            prop_assert!(steps.windows(2).all(|pair| pair[1] - pair[0] >= DAY), "{steps:?}");
        }
    }
}

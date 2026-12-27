//! Learns feed weights from the attention log and proposes them to the operator.

use std::collections::BTreeMap;

use egregore_contracts::error::Result;
use egregore_contracts::ids::{Cursor, Seq, ThreadId};
use egregore_divining_domain::{AuthorRole, WeightProposal};
use egregore_divining_rank::{AttendedThread, learn_weights};

use crate::attention::ATTENTION_RETENTION_SECS;
use crate::{DbResult, DiviningStore, to_u64};

/// The proposer that learned weights are listed under.
const PROPOSER: &str = "divining";
/// How many of the newest events one pass learns from.
const LEARNING_WINDOW: u64 = 2_000;

impl DiviningStore {
    /// Proposes weights learned from the recent attention log, once for each stretch of new events. Returns `None` when
    /// nothing happened since the last proposal or the events suggest no change.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure, or a validation error if stored fields are
    /// malformed.
    pub fn learn_from_attention(&self, now_epoch_secs: u64) -> Result<Option<WeightProposal>> {
        let latest = self.latest_attention_seq()?;
        if latest <= self.latest_learned_seq()? {
            return Ok(None);
        }
        // Skips and dwell samples older than this are pruned, and opens and replies are not. Learning from the older
        // rows that remain would make the operator look keener than they were.
        let oldest = now_epoch_secs.saturating_sub(ATTENTION_RETENTION_SECS);
        let window = Cursor::new(latest.value().saturating_sub(LEARNING_WINDOW));
        let mut events = self.read_attention_since(window, 0)?;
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

        let Some(learned) = learn_weights(&self.active_weights()?.weights, &events, &threads)? else {
            return Ok(None);
        };
        self.propose_weights(PROPOSER, &learned.weights, &learned.rationale, latest, now_epoch_secs).map(Some)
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

    /// Returns the newest attention event that any proposal already took into account.
    fn latest_learned_seq(&self) -> Result<Seq> {
        let seq = self
            .conn
            .query_row("SELECT COALESCE(MAX(based_on_seq), 0) FROM weight_proposals", [], |r| r.get(0))
            .db()?;
        Ok(Seq::new(to_u64(seq, "based_on_seq")?))
    }
}

#[cfg(test)]
mod tests {
    use egregore_contracts::ids::{BoardId, ThreadId};
    use egregore_divining_domain::{
        AuthorRole, EngagementKind, NewEngagementEvent, NewReply, NewThread, ProposalStatus, Urgency,
    };

    use crate::DiviningStore;
    use crate::attention::ATTENTION_RETENTION_SECS;

    const NOW: u64 = 2_000;

    /// Returns a store and the urgent thread on its board.
    fn board_with_an_urgent_thread() -> (DiviningStore, ThreadId) {
        let store = DiviningStore::open_in_memory().expect("store");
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
                created_at: 1_000,
            })
            .expect("post");
        (store, thread.summary.id)
    }

    fn reply_times(store: &DiviningStore, thread: &ThreadId, times: usize) {
        reply_times_at(store, thread, times, 1_100);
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

    #[test]
    fn answering_urgent_threads_proposes_a_higher_urgent_weight_and_leaves_the_feed_as_it_is() {
        // Setup
        let (store, thread) = board_with_an_urgent_thread();
        let before = store.active_weights().expect("weights");
        reply_times(&store, &thread, 5);

        // Execute
        let proposal = store.learn_from_attention(NOW).expect("learn").expect("a proposal");

        // Assert
        assert!(proposal.weights.urgency_urgent > before.weights.urgency_urgent);
        assert_eq!((proposal.proposer_id.as_str(), proposal.status), ("divining", ProposalStatus::Pending));
        assert_eq!(proposal.based_on_seq.value(), 5);
        assert_eq!(store.active_weights().expect("weights"), before);
    }

    #[test]
    fn an_answer_is_timed_from_the_last_message_the_operator_did_not_write() {
        // Setup
        let answered_at = 20_000;
        let half_life_after = |message_by: AuthorRole| {
            let (store, thread) = board_with_an_urgent_thread();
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
            reply_times_at(&store, &thread, 5, answered_at);
            store.learn_from_attention(answered_at).expect("learn").expect("a proposal").weights.recency_half_life_secs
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
    fn the_same_events_are_proposed_once_and_new_ones_again() {
        // Setup
        let (store, thread) = board_with_an_urgent_thread();
        reply_times(&store, &thread, 5);
        store.learn_from_attention(NOW).expect("learn");

        // Execute
        let nothing_new = store.learn_from_attention(NOW).expect("learn again");
        reply_times(&store, &thread, 1);
        let one_more_reply = store.learn_from_attention(NOW).expect("learn from the new reply");

        // Assert
        assert_eq!(nothing_new, None);
        assert_eq!(one_more_reply.expect("a proposal").based_on_seq.value(), 6);
    }

    #[test]
    fn events_from_before_the_retention_period_teach_nothing() {
        // Setup
        let (store, thread) = board_with_an_urgent_thread();
        reply_times(&store, &thread, 5);

        // Execute
        let too_late = store.learn_from_attention(1_101 + ATTENTION_RETENTION_SECS).expect("learn late");
        let just_in_time = store.learn_from_attention(1_100 + ATTENTION_RETENTION_SECS).expect("learn in time");

        // Assert
        assert_eq!(too_late, None);
        assert!(just_in_time.is_some());
    }
}

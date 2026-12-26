//! Pairwise exponential reply pacing and deterministic cooldown release jitter.

use crate::persistent::WakePolicy;

/// Durable pacing state for one `(agent_name, peer_id, thread_id)` tuple.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PacingRecord {
    pub agent_name: String,
    pub peer_id: String,
    pub thread_id: String,
    pub consecutive_replies: u32,
    pub last_reply_at: u64,
    pub next_wake_at: u64,
}

/// Pure pairwise backoff calculator that prevents agent-to-agent reply storms.
#[derive(Debug, Clone, Copy, Default)]
pub struct PairwisePacer;

impl PairwisePacer {
    /// Returns whether the peer and thread are still inside their backoff window at `now_epoch_secs`.
    #[must_use]
    pub const fn is_paced(record: &PacingRecord, now_epoch_secs: u64) -> bool {
        now_epoch_secs < record.next_wake_at
    }

    /// Computes the next [`PacingRecord`] after the agent posts a reply to `(peer_id, thread_id)`.
    ///
    /// Consecutive replies double the wait (`base * 2^(n - 1)`), capped at `pairwise_reset_secs`.
    /// When at least `pairwise_reset_secs` have elapsed since `last_reply_at`, the counter resets to 1.
    #[must_use]
    pub fn record_reply(
        existing: Option<&PacingRecord>,
        agent_name: &str,
        peer_id: &str,
        thread_id: &str,
        policy: &WakePolicy,
        now_epoch_secs: u64,
    ) -> PacingRecord {
        let consecutive_replies = match existing {
            Some(prev) if now_epoch_secs.saturating_sub(prev.last_reply_at) < policy.pairwise_reset_secs => {
                prev.consecutive_replies.saturating_add(1)
            }
            Some(_) | None => 1,
        };
        let shift = consecutive_replies.saturating_sub(1);
        let multiplier = 1_u64.checked_shl(shift).unwrap_or(u64::MAX);
        let raw_delay = policy.pairwise_base_secs.saturating_mul(multiplier);
        let bounded_delay =
            if policy.pairwise_reset_secs == 0 { raw_delay } else { raw_delay.min(policy.pairwise_reset_secs) };
        PacingRecord {
            agent_name: agent_name.to_owned(),
            peer_id: peer_id.to_owned(),
            thread_id: thread_id.to_owned(),
            consecutive_replies,
            last_reply_at: now_epoch_secs,
            next_wake_at: now_epoch_secs.saturating_add(bounded_delay),
        }
    }

    /// Returns a stable per-agent release jitter in `0..30` seconds using 64-bit FNV-1a.
    #[must_use]
    pub fn deterministic_jitter_secs(agent_name: &str) -> u64 {
        const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
        const FNV_PRIME: u64 = 0x0100_0000_01b3;
        let mut hash = FNV_OFFSET_BASIS;
        for byte in agent_name.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        hash % 30
    }
}

#[cfg(test)]
mod tests {
    use super::PairwisePacer;
    use crate::persistent::WakePolicy;

    #[test]
    fn consecutive_replies_double_backoff_up_to_reset_cap_and_reset_after_quiet() {
        // Setup
        let policy = WakePolicy { pairwise_base_secs: 1_200, pairwise_reset_secs: 21_600, ..WakePolicy::default() };

        // Execute
        let first = PairwisePacer::record_reply(None, "delvetown", "peer-a", "thr-1", &policy, 10_000);
        let second = PairwisePacer::record_reply(Some(&first), "delvetown", "peer-a", "thr-1", &policy, 11_500);
        let third = PairwisePacer::record_reply(Some(&second), "delvetown", "peer-a", "thr-1", &policy, 14_000);
        let sixth = (0..3).fold(third.clone(), |acc, _| {
            PairwisePacer::record_reply(Some(&acc), "delvetown", "peer-a", "thr-1", &policy, acc.next_wake_at)
        });
        let after_quiet = PairwisePacer::record_reply(
            Some(&sixth),
            "delvetown",
            "peer-a",
            "thr-1",
            &policy,
            sixth.last_reply_at + policy.pairwise_reset_secs,
        );

        // Assert
        assert_eq!(first.consecutive_replies, 1);
        assert_eq!(first.next_wake_at, 10_000 + 1_200);
        assert!(PairwisePacer::is_paced(&first, 11_199));
        assert!(!PairwisePacer::is_paced(&first, 11_200));

        assert_eq!(second.consecutive_replies, 2);
        assert_eq!(second.next_wake_at, 11_500 + 2_400);

        assert_eq!(third.consecutive_replies, 3);
        assert_eq!(third.next_wake_at, 14_000 + 4_800);

        assert_eq!(sixth.consecutive_replies, 6);
        assert_eq!(sixth.next_wake_at - sixth.last_reply_at, policy.pairwise_reset_secs);

        assert_eq!(after_quiet.consecutive_replies, 1);
        assert_eq!(after_quiet.next_wake_at - after_quiet.last_reply_at, 1_200);
    }

    #[test]
    fn jitter_is_deterministic_and_bounded_below_thirty_seconds() {
        // Setup / Execute
        let a1 = PairwisePacer::deterministic_jitter_secs("delvetown");
        let a2 = PairwisePacer::deterministic_jitter_secs("delvetown");
        let b = PairwisePacer::deterministic_jitter_secs("gardener");
        let c = PairwisePacer::deterministic_jitter_secs("herald");

        // Assert
        assert_eq!(a1, a2);
        assert!(a1 < 30);
        assert!(b < 30);
        assert_ne!(a1, b);
        assert_eq!(c, 27);
    }
}

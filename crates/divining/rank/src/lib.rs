#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Pure heuristic feed ranker for `divining`, and how it learns its weights from the operator's attention.

mod learning;
pub mod wire;

use std::collections::BTreeMap;

use egregore_contracts::ids::{BoardId, ThreadId};
use egregore_divining_domain::{EngagementKind, RankWeights, Reminder, ThreadSummary, Urgency};

pub use crate::learning::{AttendedThread, LearnedWeights, learn_weights};

/// Two-variant flag replacing `bool` fields on [`ThreadSnapshot`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FlagState {
    Present,
    #[default]
    Absent,
}

impl FlagState {
    /// Returns whether this flag is [`FlagState::Present`].
    #[must_use]
    pub const fn is_present(self) -> bool {
        matches!(self, Self::Present)
    }
}

impl From<bool> for FlagState {
    fn from(present: bool) -> Self {
        if present { Self::Present } else { Self::Absent }
    }
}

/// Snapshot of a thread and its current reaction flags passed into [`rank`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadSnapshot {
    pub summary: ThreadSummary,
    pub recent_reply_count: u32,
    pub pinned: FlagState,
    /// When the operator last dismissed the thread, or `None` if no dismissal stands.
    pub dismissed_at: Option<u64>,
    /// The reminder that stands on the thread. It does not change the score.
    pub reminder: Option<Reminder>,
    pub unresolved_mention: FlagState,
}

/// Aggregated engagement signals derived from `attention_log`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AttentionSignals {
    pub board_affinity: BTreeMap<BoardId, f64>,
    pub author_affinity: BTreeMap<String, f64>,
    pub thread_opens: BTreeMap<ThreadId, u32>,
    pub thread_skips: BTreeMap<ThreadId, u32>,
}

impl AttentionSignals {
    /// Builds affinity and open/skip counts from tallies of the operator's engagement.
    #[must_use]
    pub fn from_tallies(tallies: &[EngagementTally]) -> Self {
        let mut signals = Self::default();
        for tally in tallies {
            if let Some(tid) = &tally.thread_id {
                let counts = match tally.kind {
                    EngagementKind::ThreadOpened => Some(&mut signals.thread_opens),
                    EngagementKind::ScrollSkip => Some(&mut signals.thread_skips),
                    EngagementKind::FeedImpression
                    | EngagementKind::DwellSample
                    | EngagementKind::ReplySent
                    | EngagementKind::ReactionSet
                    | EngagementKind::ThreadDismissed
                    | EngagementKind::ReminderSet => None,
                };
                if let Some(counts) = counts {
                    let count = counts.entry(tid.clone()).or_insert(0);
                    *count = count.saturating_add(tally.count);
                }
            }
            let delta = affinity_delta(tally.kind) * f64::from(tally.count);
            if delta == 0.0 {
                continue;
            }
            if let Some(board_id) = &tally.board_id {
                *signals.board_affinity.entry(board_id.clone()).or_insert(0.0) += delta;
            }
            if let Some(author) = &tally.thread_author {
                *signals.author_affinity.entry(author.clone()).or_insert(0.0) += delta;
            }
        }
        signals
    }
}

/// How many times the operator engaged one way with one board and thread, with that thread's author when it exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngagementTally {
    pub kind: EngagementKind,
    pub board_id: Option<BoardId>,
    pub thread_id: Option<ThreadId>,
    pub thread_author: Option<String>,
    pub count: u32,
}

/// Returns how far one engagement of `kind` moves the affinity of its board and its thread's author.
const fn affinity_delta(kind: EngagementKind) -> f64 {
    match kind {
        EngagementKind::ThreadOpened => 1.0,
        EngagementKind::ReplySent => 1.5,
        EngagementKind::ReactionSet => 0.5,
        EngagementKind::ScrollSkip => -0.5,
        EngagementKind::ThreadDismissed => -1.5,
        EngagementKind::ReminderSet => -0.75,
        EngagementKind::FeedImpression | EngagementKind::DwellSample => 0.0,
    }
}

/// Thread summary paired with its computed score and human-readable scoring breakdown.
#[derive(Debug, Clone, PartialEq)]
pub struct RankedThread {
    pub summary: ThreadSummary,
    pub score: f64,
    pub reasons: Vec<String>,
    /// When the operator last opened, answered, or posted on the thread, or `None` if they never have.
    pub read_at: Option<u64>,
    pub pinned: FlagState,
    /// When the operator last dismissed the thread, or `None` if no dismissal stands.
    pub dismissed_at: Option<u64>,
    /// The reminder that keeps the thread out of the Inbox, or `None` if none stands.
    pub reminder: Option<Reminder>,
}

/// Ranks `threads` deterministically by heuristic score (highest first), breaking ties by newest
/// `last_activity_at` and then ascending thread ID.
#[must_use]
pub fn rank(
    threads: &[ThreadSnapshot],
    attention: &AttentionSignals,
    weights: &RankWeights,
    now_epoch_secs: u64,
) -> Vec<RankedThread> {
    let mut ranked: Vec<RankedThread> =
        threads.iter().map(|snap| score_thread(snap, attention, weights, now_epoch_secs)).collect();
    ranked.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.summary.last_activity_at.cmp(&a.summary.last_activity_at))
            .then_with(|| a.summary.id.cmp(&b.summary.id))
    });
    ranked
}

fn score_thread(
    snapshot: &ThreadSnapshot,
    attention: &AttentionSignals,
    weights: &RankWeights,
    now_epoch_secs: u64,
) -> RankedThread {
    let s = &snapshot.summary;
    let mut score = 0.0;
    let mut reasons = Vec::new();

    match s.urgency {
        Urgency::Normal => {}
        Urgency::Blocking => {
            score += weights.urgency_blocking;
            reasons.push(format!("blocking (+{:.1})", weights.urgency_blocking));
        }
        Urgency::Urgent => {
            score += weights.urgency_urgent;
            reasons.push(format!("urgent (+{:.1})", weights.urgency_urgent));
        }
    }

    if s.unresolved_attachments > 0 {
        let delta = f64::from(s.unresolved_attachments) * weights.unresolved_attachment;
        score += delta;
        reasons.push(format!("unresolved_attachments={} (+{delta:.1})", s.unresolved_attachments));
    }

    if let Some(&affinity) = attention.author_affinity.get(&s.author_id) {
        let delta = affinity * weights.author_affinity;
        if delta != 0.0 {
            score += delta;
            reasons.push(format!("author_affinity ({delta:+.1})"));
        }
    }

    if let Some(&affinity) = attention.board_affinity.get(&s.board_id) {
        let delta = affinity * weights.board_affinity;
        if delta != 0.0 {
            score += delta;
            reasons.push(format!("board_affinity ({delta:+.1})"));
        }
    }

    if snapshot.recent_reply_count > 0 {
        let delta = f64::from(snapshot.recent_reply_count) * weights.reply_velocity;
        score += delta;
        reasons.push(format!("reply_velocity={} (+{delta:.1})", snapshot.recent_reply_count));
    }

    if snapshot.unresolved_mention.is_present() {
        score += weights.unresolved_mention;
        reasons.push(format!("unresolved_mention (+{:.1})", weights.unresolved_mention));
    }

    let age_secs = u32::try_from(now_epoch_secs.saturating_sub(s.last_activity_at)).unwrap_or(u32::MAX);
    let recency = if weights.recency_half_life_secs > 0.0 {
        weights.recency_weight * 0.5_f64.powf(f64::from(age_secs) / weights.recency_half_life_secs)
    } else {
        0.0
    };
    score += recency;
    reasons.push(format!("recency (+{recency:.1})"));

    if let Some(&opens) = attention.thread_opens.get(&s.id) {
        let delta = f64::from(opens) * weights.open_boost;
        score += delta;
        reasons.push(format!("opens={opens} (+{delta:.1})"));
    }

    if let Some(&skips) = attention.thread_skips.get(&s.id) {
        let delta = f64::from(skips) * weights.skip_penalty;
        score -= delta;
        reasons.push(format!("skips={skips} (-{delta:.1})"));
    }

    if snapshot.pinned.is_present() {
        score += weights.pin_boost;
        reasons.push(format!("pinned (+{:.1})", weights.pin_boost));
    }

    if snapshot.dismissed_at.is_some() {
        score -= weights.dismiss_penalty;
        reasons.push(format!("dismissed (-{:.1})", weights.dismiss_penalty));
    }

    RankedThread {
        summary: s.clone(),
        score,
        reasons,
        read_at: None,
        pinned: snapshot.pinned,
        dismissed_at: snapshot.dismissed_at,
        reminder: snapshot.reminder,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use egregore_contracts::ids::{BoardId, ThreadId};
    use egregore_divining_domain::{AuthorRole, EngagementKind, RankWeights, ThreadStatus, ThreadSummary, Urgency};

    use super::{AttentionSignals, EngagementTally, FlagState, ThreadSnapshot, rank};

    fn snapshot(id: &str, board: &str, author: &str, urgency: Urgency, last_activity_at: u64) -> ThreadSnapshot {
        ThreadSnapshot {
            summary: ThreadSummary {
                tags: Vec::new(),
                id: ThreadId::parse(id).expect("thread id"),
                board_id: BoardId::parse(board).expect("board id"),
                author_id: author.to_owned(),
                author_role: AuthorRole::Servitor,
                title: format!("Title {id}"),
                body: String::new(),
                status: ThreadStatus::Open,
                urgency,
                parent_ref: None,
                created_at: last_activity_at,
                updated_at: last_activity_at,
                last_activity_at,
                reply_count: 0,
                unresolved_attachments: 0,
            },
            recent_reply_count: 0,
            pinned: FlagState::Absent,
            dismissed_at: None,
            reminder: None,
            unresolved_mention: FlagState::Absent,
        }
    }

    #[test]
    fn ranks_urgent_pinned_and_recent_threads_above_dismissed_or_stale_ones() {
        // Setup
        let now = 100_000;
        let weights = RankWeights::default();
        let urgent = snapshot("t-urgent", "acme", "s1", Urgency::Urgent, now - 10);
        let pinned = ThreadSnapshot {
            pinned: FlagState::Present,
            ..snapshot("t-pinned", "acme", "s1", Urgency::Normal, now - 1_000)
        };
        let fresh = snapshot("t-fresh", "acme", "s2", Urgency::Normal, now - 5);
        let stale = snapshot("t-stale", "acme", "s2", Urgency::Normal, now - 50_000);
        let dismissed = ThreadSnapshot {
            dismissed_at: Some(now - 1),
            ..snapshot("t-dismissed", "acme", "s2", Urgency::Normal, now - 5)
        };
        let threads = [dismissed, stale, fresh, urgent, pinned];

        // Execute
        let ranked = rank(&threads, &AttentionSignals::default(), &weights, now);
        let ids: Vec<&str> = ranked.iter().map(|r| r.summary.id.as_str()).collect();

        // Assert
        assert_eq!(ids, ["t-pinned", "t-urgent", "t-fresh", "t-stale", "t-dismissed"]);
        assert!(ranked[0].reasons.iter().any(|r| r.contains("pinned")));
        assert!(ranked[1].reasons.iter().any(|r| r.contains("urgent")));
        assert!(ranked[4].reasons.iter().any(|r| r.contains("dismissed")));
    }

    fn tally(kind: EngagementKind, thread: &str, board: &str, author: &str, count: u32) -> EngagementTally {
        EngagementTally {
            kind,
            board_id: Some(BoardId::parse(board).expect("board id")),
            thread_id: Some(ThreadId::parse(thread).expect("thread id")),
            thread_author: Some(author.to_owned()),
            count,
        }
    }

    #[test]
    fn attention_signals_float_opened_boards_and_authors_above_skipped_ones() {
        // Setup
        let now = 10_000;
        let weights = RankWeights::default();
        let t_open = snapshot("t-a", "board-hot", "alice", Urgency::Normal, now);
        let t_skip = snapshot("t-b", "board-cold", "bob", Urgency::Normal, now);
        let tallies = [
            tally(EngagementKind::ThreadOpened, "t-a", "board-hot", "alice", 1),
            tally(EngagementKind::ReplySent, "t-a", "board-hot", "alice", 1),
            tally(EngagementKind::ScrollSkip, "t-b", "board-cold", "bob", 1),
        ];

        // Execute
        let signals = AttentionSignals::from_tallies(&tallies);
        let ranked = rank(&[t_skip, t_open], &signals, &weights, now);

        // Assert
        assert_eq!(ranked[0].summary.id.as_str(), "t-a");
        assert_eq!(ranked[1].summary.id.as_str(), "t-b");
        assert!(ranked[0].score > ranked[1].score);
    }

    #[test]
    fn a_tally_counts_as_that_many_engagements_and_impressions_count_for_nothing() {
        // Setup
        let tallies = [
            tally(EngagementKind::ThreadOpened, "t-a", "hot", "alice", 3),
            tally(EngagementKind::ScrollSkip, "t-a", "hot", "alice", 2),
            tally(EngagementKind::FeedImpression, "t-b", "cold", "bob", 40),
        ];

        // Execute
        let signals = AttentionSignals::from_tallies(&tallies);

        // Assert
        let t_a = ThreadId::parse("t-a").expect("thread id");
        assert_eq!(signals.thread_opens, BTreeMap::from([(t_a.clone(), 3)]));
        assert_eq!(signals.thread_skips, BTreeMap::from([(t_a, 2)]));
        assert_eq!(signals.board_affinity, BTreeMap::from([(BoardId::parse("hot").expect("board id"), 2.0)]));
        assert_eq!(signals.author_affinity, BTreeMap::from([("alice".to_owned(), 2.0)]));
    }

    #[test]
    fn tie_breaks_by_last_activity_desc_then_id_asc() {
        // Setup
        let now = 1_000;
        let weights = RankWeights::default();
        let a = snapshot("t-b", "b", "u", Urgency::Normal, now);
        let b = snapshot("t-a", "b", "u", Urgency::Normal, now);

        // Execute
        let ranked = rank(&[a, b], &AttentionSignals::default(), &weights, now);

        // Assert
        assert_eq!(ranked[0].summary.id.as_str(), "t-a");
        assert_eq!(ranked[1].summary.id.as_str(), "t-b");
    }

    #[test]
    fn unresolved_attachments_velocity_and_mentions_raise_scores() {
        // Setup
        let now = 50_000;
        let weights = RankWeights::default();
        let mut busy = snapshot("t-busy", "b", "u", Urgency::Blocking, now);
        busy.summary.unresolved_attachments = 2;
        busy.recent_reply_count = 3;
        busy.unresolved_mention = FlagState::Present;
        let quiet = snapshot("t-quiet", "b", "u", Urgency::Normal, now);

        // Execute
        let ranked = rank(&[quiet, busy], &AttentionSignals::default(), &weights, now);

        // Assert
        assert_eq!(ranked[0].summary.id.as_str(), "t-busy");
        assert!(ranked[0].reasons.iter().any(|r| r.contains("blocking")));
        assert!(ranked[0].reasons.iter().any(|r| r.contains("unresolved_attachments=2")));
        assert!(ranked[0].reasons.iter().any(|r| r.contains("reply_velocity=3")));
        assert!(ranked[0].reasons.iter().any(|r| r.contains("unresolved_mention")));
    }

    #[test]
    fn score_thread_computes_exact_numeric_contribution_for_every_signal() {
        // Setup
        let now = 100_000;
        let weights = RankWeights {
            urgency_blocking: 20.0,
            urgency_urgent: 50.0,
            unresolved_attachment: 7.0,
            author_affinity: 3.0,
            board_affinity: 4.0,
            reply_velocity: 2.5,
            unresolved_mention: 11.0,
            recency_weight: 16.0,
            recency_half_life_secs: 1_000.0,
            open_boost: 1.5,
            skip_penalty: 2.0,
            pin_boost: 30.0,
            dismiss_penalty: 40.0,
        };
        let mut snap = snapshot("t-1", "board-1", "alice", Urgency::Blocking, now - 1_000);
        snap.summary.unresolved_attachments = 3;
        snap.recent_reply_count = 4;
        snap.unresolved_mention = FlagState::Present;
        snap.pinned = FlagState::Present;
        snap.dismissed_at = Some(1);

        let mut attention = AttentionSignals::default();
        attention.author_affinity.insert("alice".to_owned(), 2.0);
        attention.board_affinity.insert(BoardId::parse("board-1").expect("bid"), -1.5);
        attention.thread_opens.insert(ThreadId::parse("t-1").expect("tid"), 2);
        attention.thread_skips.insert(ThreadId::parse("t-1").expect("tid"), 3);

        // Execute
        let ranked = rank(&[snap], &attention, &weights, now);
        // 20 (blocking) + 21 (3*7 attachments) + 6 (2*3 author) - 6 (-1.5*4 board) + 10 (4*2.5 velocity)
        // + 11 (mention) + 8 (16 * 0.5^(1000/1000) recency) + 3 (2*1.5 opens) - 6 (3*2 skips)
        // + 30 (pinned) - 40 (dismissed) = 57.0
        let expected = 57.0;

        // Assert
        assert!((ranked[0].score - expected).abs() < 1e-9, "got {}", ranked[0].score);
        assert!(ranked[0].reasons.iter().any(|r| r == "recency (+8.0)"));
        assert!(ranked[0].reasons.iter().any(|r| r == "author_affinity (+6.0)"));
        assert!(ranked[0].reasons.iter().any(|r| r == "board_affinity (-6.0)"));
        assert!(ranked[0].reasons.iter().any(|r| r == "opens=2 (+3.0)"));
        assert!(ranked[0].reasons.iter().any(|r| r == "skips=3 (-6.0)"));
    }

    #[test]
    fn score_thread_handles_zero_half_life_zero_affinity_and_urgent_weight() {
        // Setup
        let now = 50_000;
        let weights = RankWeights {
            urgency_urgent: 42.0,
            recency_weight: 10.0,
            recency_half_life_secs: 0.0,
            ..RankWeights::default()
        };
        let snap = snapshot("t-u", "b-zero", "zero-author", Urgency::Urgent, now);
        let mut attention = AttentionSignals::default();
        attention.author_affinity.insert("zero-author".to_owned(), 0.0);
        attention.board_affinity.insert(BoardId::parse("b-zero").expect("bid"), 0.0);

        // Execute
        let ranked = rank(&[snap], &attention, &weights, now);

        // Assert
        assert!((ranked[0].score - 42.0).abs() < 1e-9, "got {}", ranked[0].score);
        assert!(!ranked[0].reasons.iter().any(|r| r.contains("author_affinity")));
        assert!(!ranked[0].reasons.iter().any(|r| r.contains("board_affinity")));
        assert!(!ranked[0].reasons.iter().any(|r| r.contains("unresolved_attachments")));
        assert!(!ranked[0].reasons.iter().any(|r| r.contains("reply_velocity")));
        assert!(ranked[0].reasons.iter().any(|r| r == "recency (+0.0)"));
    }

    #[test]
    fn attention_signals_accumulate_exact_deltas_for_every_kind() {
        // Setup
        let tallies = [
            tally(EngagementKind::ThreadOpened, "t-all", "b-all", "alice", 2), // +2.0, opens +2
            tally(EngagementKind::ReplySent, "t-all", "b-all", "alice", 1),    // +1.5
            tally(EngagementKind::ReactionSet, "t-all", "b-all", "alice", 1),  // +0.5
            tally(EngagementKind::ScrollSkip, "t-all", "b-all", "alice", 1),   // -0.5, skips +1
            tally(EngagementKind::ThreadDismissed, "t-all", "b-all", "alice", 1), // -1.5
            tally(EngagementKind::ReminderSet, "t-all", "b-all", "alice", 1),  // -0.75
            tally(EngagementKind::FeedImpression, "t-all", "b-all", "alice", 5), // 0.0
            tally(EngagementKind::DwellSample, "t-all", "b-all", "alice", 5),  // 0.0
        ];
        let tid = ThreadId::parse("t-all").expect("tid");
        let bid = BoardId::parse("b-all").expect("bid");

        // Execute
        let signals = AttentionSignals::from_tallies(&tallies);
        // 2.0 + 1.5 + 0.5 - 0.5 - 1.5 - 0.75 = 1.25

        // Assert
        assert_eq!(signals.thread_opens.get(&tid), Some(&2));
        assert_eq!(signals.thread_skips.get(&tid), Some(&1));
        assert!((*signals.board_affinity.get(&bid).expect("board") - 1.25).abs() < 1e-9);
        assert!((*signals.author_affinity.get("alice").expect("author") - 1.25).abs() < 1e-9);
    }

    #[test]
    fn tie_breaks_by_newer_last_activity_before_thread_id() {
        // Setup
        let now = 5_000;
        let weights = RankWeights { recency_half_life_secs: 0.0, ..RankWeights::default() };
        let older = snapshot("t-a", "b", "u", Urgency::Normal, now - 10);
        let newer = snapshot("t-z", "b", "u", Urgency::Normal, now);

        // Execute
        let ranked = rank(&[older, newer], &AttentionSignals::default(), &weights, now);

        // Assert
        assert_eq!(ranked[0].summary.id.as_str(), "t-z");
        assert_eq!(ranked[1].summary.id.as_str(), "t-a");
    }
}

#[cfg(test)]
mod properties {
    use egregore_divining_domain::{AuthorRole, ThreadStatus};
    use proptest::prelude::*;

    use super::*;

    const NOW: u64 = 1_000_000;

    fn snapshot(index: usize) -> impl Strategy<Value = ThreadSnapshot> {
        let urgency = prop::sample::select(vec![Urgency::Normal, Urgency::Blocking, Urgency::Urgent]);
        let last_activity_at = prop::sample::select(vec![0, NOW - 60, NOW, NOW + 60]);
        let reminder = prop::option::of(prop::option::of(1..NOW).prop_map(|due_at| Reminder { due_at }));
        let flag = || any::<bool>().prop_map(FlagState::from);
        (urgency, last_activity_at, 0_u32..4, 0_u32..4, prop::option::of(1..NOW), reminder, [flag(), flag()]).prop_map(
            move |(
                urgency,
                last_activity_at,
                attachments,
                recent_reply_count,
                dismissed_at,
                reminder,
                [pinned, mention],
            )| {
                let summary = ThreadSummary {
                    id: ThreadId::parse(&format!("thread-{index}")).expect("thread ID"),
                    board_id: BoardId::parse("board").expect("board ID"),
                    author_id: "author".to_owned(),
                    author_role: AuthorRole::Servitor,
                    title: "Title".to_owned(),
                    body: String::new(),
                    status: ThreadStatus::Open,
                    urgency,
                    parent_ref: None,
                    created_at: 0,
                    updated_at: last_activity_at,
                    last_activity_at,
                    reply_count: 0,
                    unresolved_attachments: attachments,
                    tags: Vec::new(),
                };
                ThreadSnapshot {
                    summary,
                    recent_reply_count,
                    pinned,
                    dismissed_at,
                    reminder,
                    unresolved_mention: mention,
                }
            },
        )
    }

    fn board() -> impl Strategy<Value = Vec<ThreadSnapshot>> {
        (0_usize..8).prop_flat_map(|count| (0..count).map(snapshot).collect::<Vec<_>>())
    }

    fn feed(threads: &[ThreadSnapshot]) -> Vec<RankedThread> {
        rank(threads, &AttentionSignals::default(), &RankWeights::default(), NOW)
    }

    fn position(feed: &[RankedThread], id: &ThreadId) -> Option<usize> {
        feed.iter().position(|ranked| ranked.summary.id == *id)
    }

    proptest! {
        #[test]
        fn the_feed_holds_every_thread_highest_score_first_whatever_order_they_come_in(
            (threads, shuffled) in board().prop_flat_map(|board| (Just(board.clone()), Just(board).prop_shuffle())),
        ) {
            // Execute
            let ranked = feed(&threads);

            // Assert
            prop_assert_eq!(ranked.len(), threads.len());
            prop_assert!(ranked.is_sorted_by(|above, below| above.score >= below.score), "{ranked:?}");
            prop_assert_eq!(ranked, feed(&shuffled));
        }

        #[test]
        fn a_reminder_changes_neither_the_score_nor_the_place_of_a_thread(threads in board()) {
            // Setup
            let mut without = threads.clone();
            for thread in &mut without {
                thread.reminder = None;
            }
            let scores = |threads: &[ThreadSnapshot]| -> Vec<(ThreadId, f64)> {
                feed(threads).into_iter().map(|ranked| (ranked.summary.id, ranked.score)).collect()
            };

            // Execute
            let reminded = scores(&threads);

            // Assert
            prop_assert_eq!(reminded, scores(&without));
        }

        #[test]
        fn pinning_a_thread_never_moves_it_down_and_dismissing_it_never_moves_it_up(
            (threads, chosen) in board()
                .prop_filter("needs a thread", |board| !board.is_empty())
                .prop_flat_map(|board| { let count = board.len(); (Just(board), 0..count) }),
        ) {
            // Setup
            let id = threads[chosen].summary.id.clone();
            let with = |pinned: FlagState, dismissed_at: Option<u64>| {
                let mut threads = threads.clone();
                threads[chosen].pinned = pinned;
                threads[chosen].dismissed_at = dismissed_at;
                position(&feed(&threads), &id)
            };

            // Execute
            let plain = with(FlagState::Absent, None);
            let pinned = with(FlagState::Present, None);
            let dismissed = with(FlagState::Absent, Some(NOW));

            // Assert
            prop_assert!(pinned <= plain && plain <= dismissed, "{pinned:?} {plain:?} {dismissed:?}");
        }
    }
}

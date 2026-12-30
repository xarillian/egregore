//! Learns feed weights from what the operator opens, answers, skips, and dismisses.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use egregore_contracts::error::Result;
use egregore_contracts::ids::ThreadId;
use egregore_divining_domain::{EngagementEvent, EngagementKind, RankWeights, ThreadSummary, Urgency};

/// How many telling events it takes to learn anything.
const MIN_TELLING_EVENTS: usize = 5;
/// One pass moves a weight by a tenth, so a single odd day cannot reorder the feed.
const GROW: f64 = 1.1;
const SHRINK: f64 = 0.9;
/// How far apart the best and worst targets must score before the operator counts as having favourites.
const FAVOURITE_SPREAD: f64 = 2.0;
/// The smallest change worth making to a weight, and to the recency half-life in seconds.
const SMALLEST_CHANGE: f64 = 0.1;
const SMALLEST_HALF_LIFE_CHANGE: f64 = 60.0;

/// Weights learned from the attention log, with the rationale stored beside them.
#[derive(Debug, Clone, PartialEq)]
pub struct LearnedWeights {
    pub weights: RankWeights,
    pub rationale: String,
}

/// A thread the operator engaged with, and when others wrote in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttendedThread {
    pub summary: ThreadSummary,
    /// Epoch seconds of each message that someone other than the operator wrote.
    pub others_wrote_at: Vec<u64>,
}

impl AttendedThread {
    /// Returns since when the newest post or message by someone else had waited at `at`.
    fn waiting_since(&self, at: u64) -> u64 {
        let written = self.others_wrote_at.iter().copied().filter(|written| *written <= at);
        written.fold(self.summary.created_at, u64::max)
    }
}

/// Derives new weights from recent `events` and the `threads` they happened on. Returns `None` when there is too little
/// to learn from or nothing would change.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Validation`] if `current` or the learned weights are out of range.
pub fn learn_weights(
    current: &RankWeights,
    events: &[EngagementEvent],
    threads: &BTreeMap<ThreadId, AttendedThread>,
) -> Result<Option<LearnedWeights>> {
    current.validate()?;
    let telling: Vec<Engagement<'_>> = events
        .iter()
        .filter(|event| is_telling(event))
        .map(|event| Engagement { event, attended: event.thread_id.as_ref().and_then(|id| threads.get(id)) })
        .collect();
    if telling.len() < MIN_TELLING_EVENTS {
        return Ok(None);
    }

    let mut draft = Draft { weights: current.clone(), changes: Vec::new() };
    learn_urgency(&mut draft, &telling);
    learn_favourites(&mut draft, &telling);
    learn_habits(&mut draft, &telling);
    learn_recency(&mut draft, &telling);
    if draft.changes.is_empty() {
        return Ok(None);
    }
    draft.weights.validate()?;
    let rationale = format!("Learned from {} engagements: {}", telling.len(), draft.changes.join(", "));
    Ok(Some(LearnedWeights { weights: draft.weights, rationale }))
}

/// An event with the thread it happened on, when that thread still exists.
#[derive(Debug, Clone, Copy)]
struct Engagement<'a> {
    event: &'a EngagementEvent,
    attended: Option<&'a AttendedThread>,
}

impl<'a> Engagement<'a> {
    fn thread(&self) -> Option<&'a ThreadSummary> {
        self.attended.map(|attended| &attended.summary)
    }

    /// How much this engagement says the operator cared, below zero when they turned away.
    fn score(&self) -> f64 {
        match self.event.kind {
            EngagementKind::ThreadOpened => 1.0,
            EngagementKind::ReplySent => 2.0,
            EngagementKind::ReactionSet => 0.75,
            EngagementKind::DwellSample => (seconds(self.event.dwell_ms) / 10.0).min(2.0),
            EngagementKind::ScrollSkip => -0.5,
            EngagementKind::ThreadDismissed => -1.5,
            EngagementKind::ReminderSet => -0.75,
            EngagementKind::FeedImpression => 0.0,
        }
    }
}

/// Weights being adjusted, with a line for each change.
struct Draft {
    weights: RankWeights,
    changes: Vec<String>,
}

impl Draft {
    /// Multiplies one weight by `factor`, stopping at the end of `range` it moves toward, unless that moves it by less
    /// than `smallest`. A weight already past that end stays where it is.
    fn scale(
        &mut self,
        name: &str,
        weight: fn(&mut RankWeights) -> &mut f64,
        factor: f64,
        range: &RangeInclusive<f64>,
        smallest: f64,
    ) {
        let slot = weight(&mut self.weights);
        let before = *slot;
        let limited = (before * factor).clamp(range.start().min(before), range.end().max(before));
        let after = (limited * 100.0).round() / 100.0;
        if (after - before).abs() >= smallest {
            *slot = after;
            self.changes.push(format!("{name} {before:.2}->{after:.2}"));
        }
    }
}

/// Raises an urgency the operator mostly answers, and lowers one they mostly turn away from.
fn learn_urgency(draft: &mut Draft, telling: &[Engagement<'_>]) {
    if let Some(factor) = urgency_factor(telling, Urgency::Urgent) {
        draft.scale("urgency_urgent", |w| &mut w.urgency_urgent, factor, &(30.0..=120.0), SMALLEST_CHANGE);
    }
    if let Some(factor) = urgency_factor(telling, Urgency::Blocking) {
        draft.scale("urgency_blocking", |w| &mut w.urgency_blocking, factor, &(15.0..=80.0), SMALLEST_CHANGE);
    }
}

fn urgency_factor(telling: &[Engagement<'_>], urgency: Urgency) -> Option<f64> {
    let reactions: Vec<f64> = telling
        .iter()
        .filter(|e| e.event.kind != EngagementKind::DwellSample && e.thread().is_some_and(|t| t.urgency == urgency))
        .map(Engagement::score)
        .collect();
    if reactions.len() < 2 {
        return None;
    }
    let welcomed = share(reactions.iter().filter(|score| **score > 0.0).count(), reactions.len());
    if welcomed > 0.65 {
        Some(GROW)
    } else if welcomed < 0.35 {
        Some(SHRINK)
    } else {
        None
    }
}

/// Leans harder on boards and authors when the operator clearly prefers some over others.
fn learn_favourites(draft: &mut Draft, telling: &[Engagement<'_>]) {
    let has_favourite_board = has_favourites(telling, |e| {
        e.event.board_id.as_ref().or_else(|| e.thread().map(|t| &t.board_id)).map(|board| board.as_str().to_owned())
    });
    if has_favourite_board {
        draft.scale("board_affinity", |w| &mut w.board_affinity, GROW, &(0.5..=12.0), SMALLEST_CHANGE);
    }
    if has_favourites(telling, |e| e.thread().map(|t| t.author_id.clone())) {
        draft.scale("author_affinity", |w| &mut w.author_affinity, GROW, &(0.5..=12.0), SMALLEST_CHANGE);
    }
}

fn has_favourites(telling: &[Engagement<'_>], target: impl Fn(&Engagement<'_>) -> Option<String>) -> bool {
    let mut scores: BTreeMap<String, f64> = BTreeMap::new();
    for engagement in telling {
        if let Some(target) = target(engagement) {
            *scores.entry(target).or_insert(0.0) += engagement.score();
        }
    }
    let best = scores.values().copied().fold(f64::NEG_INFINITY, f64::max);
    let worst = scores.values().copied().fold(f64::INFINITY, f64::min);
    best - worst >= FAVOURITE_SPREAD
}

/// Strengthens the weight behind whatever the operator does most.
fn learn_habits(draft: &mut Draft, telling: &[Engagement<'_>]) {
    let share_of = |kinds: &[EngagementKind]| {
        share(telling.iter().filter(|e| kinds.contains(&e.event.kind)).count(), telling.len())
    };
    if share_of(&[EngagementKind::ScrollSkip]) > 0.45 {
        draft.scale("skip_penalty", |w| &mut w.skip_penalty, GROW, &(0.5..=8.0), SMALLEST_CHANGE);
    }
    if share_of(&[EngagementKind::ThreadOpened, EngagementKind::ReplySent]) > 0.60 {
        draft.scale("open_boost", |w| &mut w.open_boost, GROW, &(0.5..=8.0), SMALLEST_CHANGE);
    }
    if share_of(&[EngagementKind::ThreadDismissed]) > 0.25 {
        draft.scale("dismiss_penalty", |w| &mut w.dismiss_penalty, GROW, &(60.0..=200.0), SMALLEST_CHANGE);
    }
}

/// Favours fresh threads more when the operator answers within half an hour, and lets threads age slower when they
/// come back after four.
fn learn_recency(draft: &mut Draft, telling: &[Engagement<'_>]) {
    let half_life_range = 1_800.0..=86_400.0;
    let half_life: fn(&mut RankWeights) -> &mut f64 = |w| &mut w.recency_half_life_secs;
    match median_answer_delay_secs(telling) {
        Some(..1_800) => {
            draft.scale("recency_weight", |w| &mut w.recency_weight, GROW, &(5.0..=50.0), SMALLEST_CHANGE);
            draft.scale("recency_half_life_secs", half_life, SHRINK, &half_life_range, SMALLEST_HALF_LIFE_CHANGE);
        }
        Some(14_401..) => {
            draft.scale("recency_half_life_secs", half_life, GROW, &half_life_range, SMALLEST_HALF_LIFE_CHANGE);
        }
        _ => {}
    }
}

/// Returns the usual time from a message to the first time the operator opened or answered it. What the operator adds
/// later, with no message in between, is no answer.
fn median_answer_delay_secs(telling: &[Engagement<'_>]) -> Option<u64> {
    let mut first_answers: BTreeMap<(&ThreadId, u64), u64> = BTreeMap::new();
    let answers =
        telling.iter().filter(|e| matches!(e.event.kind, EngagementKind::ThreadOpened | EngagementKind::ReplySent));
    for (answer, attended) in answers.filter_map(|e| Some((e.event, e.attended?))) {
        let written = attended.waiting_since(answer.created_at);
        let delay = answer.created_at.saturating_sub(written);
        let first = first_answers.entry((&attended.summary.id, written)).or_insert(delay);
        *first = delay.min(*first);
    }
    let mut delays: Vec<u64> = first_answers.into_values().collect();
    if delays.len() < 3 {
        return None;
    }
    delays.sort_unstable();
    delays.get(delays.len() / 2).copied()
}

/// Whether `event` says anything about the operator's interest. Drawing a thread on screen does not.
fn is_telling(event: &EngagementEvent) -> bool {
    match event.kind {
        EngagementKind::FeedImpression => false,
        EngagementKind::DwellSample => event.dwell_ms > 0,
        EngagementKind::ScrollSkip
        | EngagementKind::ThreadOpened
        | EngagementKind::ReplySent
        | EngagementKind::ReactionSet
        | EngagementKind::ThreadDismissed
        | EngagementKind::ReminderSet => true,
    }
}

fn share(part: usize, whole: usize) -> f64 {
    count(part) / count(whole)
}

fn count(value: usize) -> f64 {
    f64::from(u32::try_from(value).unwrap_or(u32::MAX))
}

fn seconds(millis: u64) -> f64 {
    f64::from(u32::try_from(millis).unwrap_or(u32::MAX)) / 1_000.0
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use egregore_contracts::ids::{BoardId, Seq, ThreadId};
    use egregore_divining_domain::{
        AuthorRole, EngagementEvent, EngagementKind, RankWeights, ThreadStatus, ThreadSummary, Urgency,
    };

    use super::{AttendedThread, learn_weights};

    const POSTED: u64 = 1_000;

    fn thread(id: &str, author: &str, urgency: Urgency) -> (ThreadId, AttendedThread) {
        let id = ThreadId::parse(id).expect("id");
        let summary = ThreadSummary {
            id: id.clone(),
            board_id: BoardId::parse(&format!("{id}-board")).expect("board"),
            author_id: author.to_owned(),
            author_role: AuthorRole::Servitor,
            title: "Title".to_owned(),
            body: String::new(),
            status: ThreadStatus::Open,
            urgency,
            parent_ref: None,
            reply_count: 0,
            unresolved_attachments: 0,
            created_at: POSTED,
            updated_at: POSTED,
            last_activity_at: POSTED,
            tags: Vec::new(),
        };
        (id, AttendedThread { summary, others_wrote_at: Vec::new() })
    }

    const FIVE: [&str; 5] = ["t1", "t2", "t3", "t4", "t5"];

    /// Engagements on `thread`, each `delay` seconds after it was posted.
    fn engage(thread: &str, delay: u64, kinds: &[EngagementKind]) -> Vec<EngagementEvent> {
        kinds
            .iter()
            .map(|kind| EngagementEvent {
                seq: Seq::new(1),
                kind: *kind,
                thread_id: Some(ThreadId::parse(thread).expect("id")),
                board_id: None,
                dwell_ms: 0,
                metadata_json: "{}".to_owned(),
                created_at: POSTED + delay,
            })
            .collect()
    }

    fn changes(
        current: &RankWeights,
        events: &[EngagementEvent],
        threads: &BTreeMap<ThreadId, AttendedThread>,
    ) -> Option<String> {
        learn_weights(current, events, threads).expect("learn").map(|learned| learned.rationale)
    }

    #[test]
    fn answering_one_urgent_thread_and_dismissing_a_blocking_one_moves_each_weight_by_a_tenth() {
        // Setup
        let current = RankWeights::default();
        let (hot, mut attended) = thread("hot", "alice", Urgency::Urgent);
        attended.others_wrote_at = vec![POSTED + 1_000, POSTED + 2_000];
        let threads = BTreeMap::from([(hot, attended), thread("cold", "bob", Urgency::Blocking)]);
        let mut events = engage("hot", 60, &[EngagementKind::ThreadOpened]);
        events.extend(engage("hot", 1_060, &[EngagementKind::ReplySent]));
        events.extend(engage("hot", 2_060, &[EngagementKind::ThreadOpened]));
        events.extend(engage("cold", 60, &[EngagementKind::ThreadDismissed, EngagementKind::ThreadDismissed]));

        // Execute
        let learned = learn_weights(&current, &events, &threads).expect("learn").expect("new weights");

        // Assert
        let tenth_more = |weight: f64| (weight * 110.0).round() / 100.0;
        let tenth_less = |weight: f64| (weight * 90.0).round() / 100.0;
        let expected = RankWeights {
            urgency_urgent: tenth_more(current.urgency_urgent),
            urgency_blocking: tenth_less(current.urgency_blocking),
            board_affinity: tenth_more(current.board_affinity),
            author_affinity: tenth_more(current.author_affinity),
            dismiss_penalty: tenth_more(current.dismiss_penalty),
            recency_weight: tenth_more(current.recency_weight),
            recency_half_life_secs: tenth_less(current.recency_half_life_secs),
            ..current
        };
        assert_eq!(learned.weights, expected);
        assert!(learned.rationale.starts_with("Learned from 5 engagements: urgency_urgent 75.00->82.50"));
    }

    #[test]
    fn four_telling_events_teach_nothing_however_many_threads_were_drawn() {
        // Setup
        let threads = BTreeMap::from([thread("hot", "alice", Urgency::Urgent)]);
        let mut events = engage("hot", 60, &[EngagementKind::ReplySent; 4]);
        events.extend(engage("hot", 60, &[EngagementKind::FeedImpression, EngagementKind::DwellSample]));

        // Execute
        let learned = changes(&RankWeights::default(), &events, &threads);
        events.extend(engage("hot", 60, &[EngagementKind::ReplySent]));
        let one_more = changes(&RankWeights::default(), &events, &threads);

        // Assert
        assert_eq!(learned, None);
        assert!(one_more.is_some());
    }

    #[test]
    fn weights_at_their_limits_stay_where_they_are() {
        // Setup
        let at_limits = RankWeights {
            urgency_urgent: 120.0,
            open_boost: 8.0,
            recency_half_life_secs: 86_400.0,
            ..RankWeights::default()
        };
        let threads = BTreeMap::from([thread("hot", "alice", Urgency::Urgent)]);
        let events = engage("hot", 20_000, &[EngagementKind::ThreadOpened; 6]);

        // Execute
        let learned = changes(&at_limits, &events, &threads);

        // Assert
        assert_eq!(learned, None);
    }

    #[test]
    fn each_habit_strengthens_its_own_weight() {
        // Setup
        let threads = BTreeMap::from([thread("t", "alice", Urgency::Normal)]);
        let habits = [
            (EngagementKind::ScrollSkip, "skip_penalty"),
            (EngagementKind::ThreadDismissed, "dismiss_penalty"),
            (EngagementKind::ThreadOpened, "open_boost"),
        ];

        // Execute
        let learned = habits.map(|(kind, weight)| {
            let changed = changes(&RankWeights::default(), &engage("t", 7_200, &[kind; 5]), &threads);
            (weight, changed.expect("new weights"))
        });

        // Assert
        for (weight, rationale) in learned {
            assert!(rationale.starts_with(&format!("Learned from 5 engagements: {weight} ")), "{rationale}");
            assert_eq!(rationale.matches("->").count(), 1, "{rationale}");
        }
    }

    #[test]
    fn mixed_reactions_leave_every_weight_alone() {
        // Setup
        let threads = BTreeMap::from([thread("t", "alice", Urgency::Urgent)]);
        let events = engage(
            "t",
            7_200,
            &[
                EngagementKind::ThreadOpened,
                EngagementKind::ReactionSet,
                EngagementKind::ReactionSet,
                EngagementKind::ScrollSkip,
                EngagementKind::ScrollSkip,
                EngagementKind::ThreadDismissed,
            ],
        );

        // Execute
        let learned = changes(&RankWeights::default(), &events, &threads);

        // Assert
        assert_eq!(learned, None);
    }

    #[test]
    fn lingering_on_one_thread_makes_its_board_and_author_favourites() {
        // Setup
        let threads =
            BTreeMap::from([thread("read", "alice", Urgency::Normal), thread("seen", "bob", Urgency::Normal)]);
        let linger = |thread: &str, dwell_ms: u64| {
            let mut events = engage(thread, 60, &[EngagementKind::DwellSample; 3]);
            events.iter_mut().for_each(|event| event.dwell_ms = dwell_ms);
            events
        };

        // Execute
        let clear =
            changes(&RankWeights::default(), &[linger("read", 10_000), linger("seen", 1_000)].concat(), &threads);
        let slight =
            changes(&RankWeights::default(), &[linger("read", 5_000), linger("seen", 1_000)].concat(), &threads);

        // Assert
        let clear = clear.expect("new weights");
        assert!(clear.contains("board_affinity") && clear.contains("author_affinity"), "{clear}");
        assert_eq!(slight, None);
    }

    #[test]
    fn coming_back_hours_later_lets_threads_age_slower() {
        // Setup
        let threads = FIVE.map(|id| thread(id, "alice", Urgency::Normal)).into();
        let answers = |delay| FIVE.map(|id| engage(id, delay, &[EngagementKind::ReplySent])).concat();

        // Execute
        let [fast, steady, slow] = [1_799, 14_400, 14_401]
            .map(|delay| changes(&RankWeights::default(), &answers(delay), &threads).expect("new weights"));

        // Assert
        assert!(fast.contains("recency_weight") && fast.contains("recency_half_life_secs"), "{fast}");
        assert!(!steady.contains("recency"), "{steady}");
        assert!(slow.contains("recency_half_life_secs") && !slow.contains("recency_weight"), "{slow}");
    }

    #[test]
    fn a_habit_counts_only_once_it_passes_its_share() {
        // Setup
        let threads = BTreeMap::from([thread("t", "alice", Urgency::Normal)]);
        let shares = [
            (EngagementKind::ScrollSkip, 9, 11, "skip_penalty"),
            (EngagementKind::ThreadOpened, 3, 2, "open_boost"),
            (EngagementKind::ThreadDismissed, 2, 6, "dismiss_penalty"),
        ];
        let habit = |kind, times, others| {
            let mut events = engage("t", 7_200, &vec![kind; times]);
            events.extend(engage("t", 7_200, &vec![EngagementKind::ReactionSet; others]));
            changes(&RankWeights::default(), &events, &threads)
        };

        // Execute
        let learned = shares
            .map(|(kind, times, others, weight)| (weight, habit(kind, times, others), habit(kind, times + 1, others)));

        // Assert
        for (weight, at_its_share, past_it) in learned {
            assert_eq!(at_its_share, None, "{weight}");
            assert!(past_it.is_some_and(|rationale| rationale.contains(weight)), "{weight}");
        }
    }

    #[test]
    fn every_way_of_turning_away_from_urgent_threads_lowers_their_weight() {
        // Setup
        let threads = BTreeMap::from([thread("t", "alice", Urgency::Urgent)]);
        let turning_away = [EngagementKind::ScrollSkip, EngagementKind::ThreadDismissed, EngagementKind::ReminderSet];

        // Execute
        let learned = turning_away
            .map(|kind| changes(&RankWeights::default(), &engage("t", 60, &[kind; 5]), &threads).expect("new weights"));

        // Assert
        for rationale in learned {
            assert!(rationale.contains("urgency_urgent 75.00->67.50"), "{rationale}");
        }
    }

    #[test]
    fn an_urgency_moves_only_when_the_operator_clearly_leans_one_way() {
        // Setup
        let threads = BTreeMap::from([thread("t", "alice", Urgency::Urgent)]);
        let mix = |welcomed, skipped, dismissed, reminded| {
            let mut events = engage("t", 60, &vec![EngagementKind::ReactionSet; welcomed]);
            events.extend(engage("t", 60, &vec![EngagementKind::ScrollSkip; skipped]));
            events.extend(engage("t", 60, &vec![EngagementKind::ThreadDismissed; dismissed]));
            events.extend(engage("t", 60, &vec![EngagementKind::ReminderSet; reminded]));
            changes(&RankWeights::default(), &events, &threads)
        };

        // Execute
        let welcomed_65_percent = mix(13, 7, 0, 0);
        let welcomed_35_percent = mix(7, 4, 5, 4);

        // Assert
        assert_eq!(welcomed_65_percent, None);
        assert_eq!(welcomed_35_percent, None);
    }

    #[test]
    fn an_answer_is_as_late_as_the_newest_message_it_answers() {
        // Setup
        let threads = FIVE.map(|id| {
            let (id, mut attended) = thread(id, "alice", Urgency::Normal);
            attended.others_wrote_at = vec![POSTED + 30_000, POSTED + 90_000];
            attended.summary.last_activity_at = POSTED + 90_000;
            (id, attended)
        });
        let threads = BTreeMap::from(threads);
        let answers = |delay| {
            let replies = FIVE.map(|id| engage(id, delay, &[EngagementKind::ReplySent])).concat();
            changes(&RankWeights::default(), &replies, &threads)
        };

        // Execute
        let soon = answers(30_060).expect("a proposal");
        let late = answers(50_000).expect("a proposal");

        // Assert
        assert!(soon.contains("recency_half_life_secs 21600.00->19440.00"), "{soon}");
        assert!(late.contains("recency_half_life_secs 21600.00->23760.00"), "{late}");
    }

    #[test]
    fn the_usual_answer_delay_is_the_middle_one() {
        // Setup
        let threads = FIVE.map(|id| thread(id, "alice", Urgency::Normal)).into();
        let events: Vec<EngagementEvent> = FIVE
            .into_iter()
            .zip([20, 20_000, 10, 20_000, 20_000])
            .flat_map(|(id, delay)| engage(id, delay, &[EngagementKind::ReplySent]))
            .collect();

        // Execute
        let learned = changes(&RankWeights::default(), &events, &threads).expect("new weights");

        // Assert
        assert!(learned.contains("recency_half_life_secs 21600.00->23760.00"), "{learned}");
    }

    #[test]
    fn a_note_added_hours_after_a_prompt_answer_is_no_late_answer() {
        // Setup
        let threads = FIVE.map(|id| thread(id, "alice", Urgency::Normal)).into();
        let prompt = FIVE.map(|id| engage(id, 60, &[EngagementKind::ReplySent])).concat();
        let notes = FIVE.map(|id| engage(id, 18_000, &[EngagementKind::ReplySent; 2])).concat();

        // Execute
        let learned = changes(&RankWeights::default(), &[prompt, notes].concat(), &threads).expect("new weights");

        // Assert
        assert!(learned.contains("recency_half_life_secs 21600.00->19440.00"), "{learned}");
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;
    use egregore_contracts::ids::{BoardId, Seq};
    use egregore_divining_domain::{AuthorRole, ThreadStatus};

    const POSTED: u64 = 1_000_000;

    fn thread(id: &str, urgency: Urgency) -> (ThreadId, AttendedThread) {
        let id = ThreadId::parse(id).expect("thread ID");
        let summary = ThreadSummary {
            id: id.clone(),
            board_id: BoardId::parse("board").expect("board ID"),
            author_id: format!("{id}-author"),
            author_role: AuthorRole::Servitor,
            title: "Title".to_owned(),
            body: String::new(),
            status: ThreadStatus::Open,
            urgency,
            parent_ref: None,
            created_at: POSTED,
            updated_at: POSTED,
            last_activity_at: POSTED,
            reply_count: 0,
            unresolved_attachments: 0,
            tags: Vec::new(),
        };
        (id, AttendedThread { summary, others_wrote_at: Vec::new() })
    }

    fn threads() -> BTreeMap<ThreadId, AttendedThread> {
        BTreeMap::from([thread("urgent", Urgency::Urgent), thread("normal", Urgency::Normal)])
    }

    fn event(thread: &'static str, kind: EngagementKind, delay: u64) -> EngagementEvent {
        EngagementEvent {
            seq: Seq::new(1),
            kind,
            thread_id: Some(ThreadId::parse(thread).expect("thread ID")),
            board_id: None,
            dwell_ms: 0,
            metadata_json: "{}".to_owned(),
            created_at: POSTED + delay,
        }
    }

    fn events() -> impl Strategy<Value = Vec<EngagementEvent>> {
        let kind = prop::sample::select(vec![
            EngagementKind::ThreadOpened,
            EngagementKind::ReplySent,
            EngagementKind::ReactionSet,
            EngagementKind::ScrollSkip,
            EngagementKind::ThreadDismissed,
            EngagementKind::ReminderSet,
        ]);
        let event = (prop::sample::select(vec!["urgent", "normal"]), kind, 0_u64..20_000)
            .prop_map(|(thread, kind, delay)| event(thread, kind, delay));
        prop::collection::vec(event, 0..20)
    }

    proptest! {
        #[test]
        fn the_order_events_are_read_in_never_changes_what_is_learned(
            (events, shuffled) in events().prop_flat_map(|events| (Just(events.clone()), Just(events).prop_shuffle())),
        ) {
            // Setup
            let current = RankWeights::default();

            // Execute
            let learned = learn_weights(&current, &events, &threads()).expect("learn");
            let reordered = learn_weights(&current, &shuffled, &threads()).expect("learn");

            // Assert
            prop_assert_eq!(learned, reordered);
        }

        #[test]
        fn answering_urgent_threads_never_lowers_the_weight_of_urgency(urgency_urgent in 0.0..400.0_f64, answers in 5_usize..12) {
            // Setup
            let current = RankWeights { urgency_urgent, ..RankWeights::default() };
            let events = vec![event("urgent", EngagementKind::ReplySent, 60); answers];

            // Execute
            let learned = learn_weights(&current, &events, &threads()).expect("learn");

            // Assert
            let after = learned.map_or(urgency_urgent, |learned| learned.weights.urgency_urgent);
            prop_assert!(after >= urgency_urgent, "{urgency_urgent} fell to {after}");
        }
    }
}

//! Pure salience scoring and damped rank weight proposal logic for `oneironautics`.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::error::{Error, Result};

/// Kind of engagement event pulled from `divining` over `AttentionLogReader`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EngagementKind {
    FeedImpression,
    ScrollSkip,
    DwellSample,
    ThreadOpened,
    ReplySent,
    ReactionSet,
    ThreadDismissed,
    ThreadSnoozed,
}

impl EngagementKind {
    /// Returns the persisted lowercase tag for this engagement event.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FeedImpression => "feed_impression",
            Self::ScrollSkip => "scroll_skip",
            Self::DwellSample => "dwell_sample",
            Self::ThreadOpened => "thread_opened",
            Self::ReplySent => "reply_sent",
            Self::ReactionSet => "reaction_set",
            Self::ThreadDismissed => "thread_dismissed",
            Self::ThreadSnoozed => "thread_snoozed",
        }
    }

    /// Parses a persisted engagement event tag.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` does not match a known engagement event.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "feed_impression" => Ok(Self::FeedImpression),
            "scroll_skip" => Ok(Self::ScrollSkip),
            "dwell_sample" => Ok(Self::DwellSample),
            "thread_opened" => Ok(Self::ThreadOpened),
            "reply_sent" => Ok(Self::ReplySent),
            "reaction_set" => Ok(Self::ReactionSet),
            "thread_dismissed" => Ok(Self::ThreadDismissed),
            "thread_snoozed" => Ok(Self::ThreadSnoozed),
            other => Err(Error::Validation(format!("unknown engagement kind `{other}`"))),
        }
    }
}

/// Sequenced engagement event indexed in `memory.db`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttentionEvent {
    pub seq: u64,
    pub kind: EngagementKind,
    pub thread_id: Option<String>,
    pub board_id: Option<String>,
    pub dwell_ms: u64,
    pub metadata_json: String,
    pub created_at: u64,
}

/// Cached thread metadata associated with indexed attention events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttentionThread {
    pub thread_id: String,
    pub board_id: String,
    pub author_id: String,
    pub author_role: String,
    pub title: String,
    pub status: String,
    pub urgency: String,
    pub parent_ref: Option<String>,
    pub reply_count: u32,
    pub unresolved_attachments: u32,
    pub last_activity_at: u64,
}

/// Mirror of `divining`'s 14 heuristic feed ranking weights.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RankWeights {
    pub urgency_blocking: f64,
    pub urgency_urgent: f64,
    pub unresolved_attachment: f64,
    pub author_affinity: f64,
    pub board_affinity: f64,
    pub reply_velocity: f64,
    pub unresolved_mention: f64,
    pub recency_weight: f64,
    pub recency_half_life_secs: f64,
    pub open_boost: f64,
    pub skip_penalty: f64,
    pub pin_boost: f64,
    pub dismiss_penalty: f64,
    pub snooze_penalty: f64,
}

impl Default for RankWeights {
    fn default() -> Self {
        Self {
            urgency_blocking: 40.0,
            urgency_urgent: 75.0,
            unresolved_attachment: 25.0,
            author_affinity: 4.0,
            board_affinity: 3.0,
            reply_velocity: 2.5,
            unresolved_mention: 18.0,
            recency_weight: 20.0,
            recency_half_life_secs: 6.0 * 3600.0,
            open_boost: 2.0,
            skip_penalty: 1.5,
            pin_boost: 100.0,
            dismiss_penalty: 120.0,
            snooze_penalty: 60.0,
        }
    }
}

impl RankWeights {
    /// Checks that all weights are finite and `recency_half_life_secs` is strictly positive.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if any weight is non-finite or the half-life is non-positive.
    pub fn validate(&self) -> Result<()> {
        let values = [
            self.urgency_blocking,
            self.urgency_urgent,
            self.unresolved_attachment,
            self.author_affinity,
            self.board_affinity,
            self.reply_velocity,
            self.unresolved_mention,
            self.recency_weight,
            self.recency_half_life_secs,
            self.open_boost,
            self.skip_penalty,
            self.pin_boost,
            self.dismiss_penalty,
            self.snooze_penalty,
        ];
        if values.iter().any(|v| !v.is_finite()) {
            return Err(Error::Validation("rank weights must be finite numbers".to_owned()));
        }
        if self.recency_half_life_secs <= 0.0 {
            return Err(Error::Validation("recency_half_life_secs must be greater than zero".to_owned()));
        }
        Ok(())
    }
}

/// Aggregated engagement signal for a `(dimension, target)` pair.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SalienceSignal {
    pub dimension: String,
    pub target: String,
    pub opens: i64,
    pub replies: i64,
    pub reactions: i64,
    pub skips: i64,
    pub dismissals: i64,
    pub snoozes: i64,
    pub dwell_ms: i64,
    pub impressions: i64,
    pub score: f64,
    pub updated_at: String,
}

/// Tuning parameters controlling salience-to-weight proposals.
#[derive(Debug, Clone, PartialEq)]
pub struct SalienceConfig {
    pub min_actionable_events: usize,
    pub max_step_fraction: f64,
}

impl Default for SalienceConfig {
    fn default() -> Self {
        Self { min_actionable_events: 5, max_step_fraction: 0.20 }
    }
}

/// Candidate rank weight update produced by [`derive_weight_proposal`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProposedWeights {
    pub weights: RankWeights,
    pub rationale: String,
    pub changes: Vec<String>,
}

/// Aggregates engagement events into salience signals across `board`, `author`, `author_role`,
/// `urgency`, and `thread` dimensions.
#[must_use]
pub fn compute_salience(
    events: &[AttentionEvent],
    threads: &BTreeMap<String, AttentionThread>,
    updated_at: &str,
) -> Vec<SalienceSignal> {
    let mut acc: BTreeMap<(String, String), SalienceSignal> = BTreeMap::new();

    for event in events {
        let thread = event.thread_id.as_deref().and_then(|tid| threads.get(tid));
        let delta = event_score(event);

        if let Some(board_id) = event.board_id.as_deref().or_else(|| thread.map(|t| t.board_id.as_str())) {
            record_signal(&mut acc, "board", board_id, event, delta, updated_at);
        }
        if let Some(t) = thread {
            record_signal(&mut acc, "author", &t.author_id, event, delta, updated_at);
            record_signal(&mut acc, "author_role", &t.author_role, event, delta, updated_at);
            record_signal(&mut acc, "urgency", &t.urgency, event, delta, updated_at);
        }
        if let Some(tid) = event.thread_id.as_deref() {
            record_signal(&mut acc, "thread", tid, event, delta, updated_at);
        }
    }

    let mut out: Vec<SalienceSignal> = acc.into_values().collect();
    out.sort_by(|a, b| {
        a.dimension.cmp(&b.dimension).then_with(|| b.score.total_cmp(&a.score)).then_with(|| a.target.cmp(&b.target))
    });
    out
}

/// Derives a damped, clamped rank weight proposal from recent engagement history.
///
/// Returns `Ok(None)` when fewer than `config.min_actionable_events` actionable events are present
/// or when no weight changes meaningfully from `current`.
///
/// # Errors
///
/// Returns [`Error::Validation`] if `current` or the resulting weights fail validation.
pub fn derive_weight_proposal(
    current: &RankWeights,
    events: &[AttentionEvent],
    threads: &BTreeMap<String, AttentionThread>,
    signals: &[SalienceSignal],
    config: &SalienceConfig,
) -> Result<Option<ProposedWeights>> {
    current.validate()?;
    let actionable: Vec<&AttentionEvent> = events.iter().filter(|e| is_actionable(e)).collect();
    if actionable.len() < config.min_actionable_events {
        return Ok(None);
    }

    let step = config.max_step_fraction.clamp(0.0, 0.5);
    let mut next = current.clone();
    let mut changes = Vec::new();

    if let Some(ratio) = positive_ratio_for_urgency(signals, "urgent") {
        let updated = nudge_urgency(current.urgency_urgent, ratio, step, 30.0, 120.0);
        record_change(&mut next.urgency_urgent, updated, "urgency_urgent", 0.1, &mut changes);
    }
    if let Some(ratio) = positive_ratio_for_urgency(signals, "blocking") {
        let updated = nudge_urgency(current.urgency_blocking, ratio, step, 15.0, 80.0);
        record_change(&mut next.urgency_blocking, updated, "urgency_blocking", 0.1, &mut changes);
    }

    if has_affinity_spread(signals, "board") {
        let updated = round2((current.board_affinity * (1.0 + step * 0.5)).clamp(0.5, 12.0));
        record_change(&mut next.board_affinity, updated, "board_affinity", 0.1, &mut changes);
    }
    if has_affinity_spread(signals, "author") {
        let updated = round2((current.author_affinity * (1.0 + step * 0.5)).clamp(0.5, 12.0));
        record_change(&mut next.author_affinity, updated, "author_affinity", 0.1, &mut changes);
    }

    let total_actionable = usize_to_f64(actionable.len());
    let skips = actionable.iter().filter(|e| e.kind == EngagementKind::ScrollSkip).count();
    let opens_and_replies = actionable
        .iter()
        .filter(|e| matches!(e.kind, EngagementKind::ThreadOpened | EngagementKind::ReplySent))
        .count();
    let dismissals = actionable.iter().filter(|e| e.kind == EngagementKind::ThreadDismissed).count();
    let snoozes = actionable.iter().filter(|e| e.kind == EngagementKind::ThreadSnoozed).count();

    if usize_to_f64(skips) / total_actionable > 0.45 {
        let updated = round2((current.skip_penalty * (1.0 + step * 0.5)).clamp(0.5, 8.0));
        record_change(&mut next.skip_penalty, updated, "skip_penalty", 0.1, &mut changes);
    }
    if usize_to_f64(opens_and_replies) / total_actionable > 0.60 {
        let updated = round2((current.open_boost * (1.0 + step * 0.5)).clamp(0.5, 8.0));
        record_change(&mut next.open_boost, updated, "open_boost", 0.1, &mut changes);
    }
    if usize_to_f64(dismissals) / total_actionable > 0.25 {
        let updated = round2((current.dismiss_penalty * (1.0 + step * 0.5)).clamp(60.0, 200.0));
        record_change(&mut next.dismiss_penalty, updated, "dismiss_penalty", 0.1, &mut changes);
    }
    if usize_to_f64(snoozes) / total_actionable > 0.20 {
        let updated = round2((current.snooze_penalty * (1.0 + step * 0.5)).clamp(30.0, 120.0));
        record_change(&mut next.snooze_penalty, updated, "snooze_penalty", 0.1, &mut changes);
    }

    if let Some(median_age_secs) = median_engagement_age_secs(&actionable, threads) {
        if median_age_secs < 1_800 {
            let updated_recency = round2((current.recency_weight * (1.0 + step * 0.5)).clamp(5.0, 50.0));
            let updated_half_life =
                (current.recency_half_life_secs * (1.0 - step * 0.5)).clamp(1_800.0, 86_400.0).round();
            record_change(&mut next.recency_weight, updated_recency, "recency_weight", 0.1, &mut changes);
            record_change(
                &mut next.recency_half_life_secs,
                updated_half_life,
                "recency_half_life_secs",
                60.0,
                &mut changes,
            );
        } else if median_age_secs > 14_400 {
            let updated_half_life =
                (current.recency_half_life_secs * (1.0 + step * 0.5)).clamp(1_800.0, 86_400.0).round();
            record_change(
                &mut next.recency_half_life_secs,
                updated_half_life,
                "recency_half_life_secs",
                60.0,
                &mut changes,
            );
        }
    }

    if changes.is_empty() {
        return Ok(None);
    }
    next.validate()?;
    let rationale = format!("Salience review over {} actionable events: {}", actionable.len(), changes.join(", "));
    Ok(Some(ProposedWeights { weights: next, rationale, changes }))
}

fn event_score(event: &AttentionEvent) -> f64 {
    match event.kind {
        EngagementKind::ThreadOpened => 1.0,
        EngagementKind::ReplySent => 2.0,
        EngagementKind::ReactionSet => 0.75,
        EngagementKind::DwellSample => (u64_to_f64(event.dwell_ms) / 10_000.0).clamp(0.0, 2.0),
        EngagementKind::ScrollSkip => -0.5,
        EngagementKind::ThreadDismissed => -1.5,
        EngagementKind::ThreadSnoozed => -0.75,
        EngagementKind::FeedImpression => 0.0,
    }
}

fn record_signal(
    acc: &mut BTreeMap<(String, String), SalienceSignal>,
    dimension: &str,
    target: &str,
    event: &AttentionEvent,
    delta: f64,
    updated_at: &str,
) {
    if target.is_empty() {
        return;
    }
    let key = (dimension.to_owned(), target.to_owned());
    let entry = acc.entry(key).or_insert_with(|| SalienceSignal {
        dimension: dimension.to_owned(),
        target: target.to_owned(),
        opens: 0,
        replies: 0,
        reactions: 0,
        skips: 0,
        dismissals: 0,
        snoozes: 0,
        dwell_ms: 0,
        impressions: 0,
        score: 0.0,
        updated_at: updated_at.to_owned(),
    });
    match event.kind {
        EngagementKind::FeedImpression => entry.impressions = entry.impressions.saturating_add(1),
        EngagementKind::ScrollSkip => entry.skips = entry.skips.saturating_add(1),
        EngagementKind::DwellSample => {
            entry.dwell_ms = entry.dwell_ms.saturating_add(i64::try_from(event.dwell_ms).unwrap_or(i64::MAX));
        }
        EngagementKind::ThreadOpened => entry.opens = entry.opens.saturating_add(1),
        EngagementKind::ReplySent => entry.replies = entry.replies.saturating_add(1),
        EngagementKind::ReactionSet => entry.reactions = entry.reactions.saturating_add(1),
        EngagementKind::ThreadDismissed => entry.dismissals = entry.dismissals.saturating_add(1),
        EngagementKind::ThreadSnoozed => entry.snoozes = entry.snoozes.saturating_add(1),
    }
    entry.score += delta;
}

const fn is_actionable(event: &AttentionEvent) -> bool {
    match event.kind {
        EngagementKind::FeedImpression => false,
        EngagementKind::DwellSample => event.dwell_ms > 0,
        EngagementKind::ScrollSkip
        | EngagementKind::ThreadOpened
        | EngagementKind::ReplySent
        | EngagementKind::ReactionSet
        | EngagementKind::ThreadDismissed
        | EngagementKind::ThreadSnoozed => true,
    }
}

fn positive_ratio_for_urgency(signals: &[SalienceSignal], urgency: &str) -> Option<f64> {
    let sig = signals.iter().find(|s| s.dimension == "urgency" && s.target == urgency)?;
    let positive = sig.opens.saturating_add(sig.replies).saturating_add(sig.reactions);
    let negative = sig.skips.saturating_add(sig.dismissals).saturating_add(sig.snoozes);
    let total = positive.saturating_add(negative);
    if total < 2 {
        return None;
    }
    Some(i64_to_f64(positive) / i64_to_f64(total))
}

fn nudge_urgency(current: f64, positive_ratio: f64, step: f64, min: f64, max: f64) -> f64 {
    if positive_ratio > 0.65 {
        round2((current * (1.0 + step * 0.5)).clamp(min, max))
    } else if positive_ratio < 0.35 {
        round2((current * (1.0 - step * 0.5)).clamp(min, max))
    } else {
        current
    }
}

fn has_affinity_spread(signals: &[SalienceSignal], dimension: &str) -> bool {
    let mut scores = signals.iter().filter(|s| s.dimension == dimension).map(|s| s.score);
    let Some(first) = scores.next() else {
        return false;
    };
    let mut min_score = first;
    let mut max_score = first;
    let mut count = 1_usize;
    for score in scores {
        count += 1;
        min_score = min_score.min(score);
        max_score = max_score.max(score);
    }
    count >= 2 && (max_score - min_score) >= 2.0
}

fn median_engagement_age_secs(
    actionable: &[&AttentionEvent],
    threads: &BTreeMap<String, AttentionThread>,
) -> Option<u64> {
    let mut ages: Vec<u64> = actionable
        .iter()
        .filter(|e| matches!(e.kind, EngagementKind::ThreadOpened | EngagementKind::ReplySent))
        .filter_map(|e| {
            let tid = e.thread_id.as_deref()?;
            let thread = threads.get(tid)?;
            Some(e.created_at.saturating_sub(thread.last_activity_at))
        })
        .collect();
    if ages.len() < 3 {
        return None;
    }
    ages.sort_unstable();
    ages.get(ages.len() / 2).copied()
}

fn record_change(slot: &mut f64, candidate: f64, name: &str, min_delta: f64, changes: &mut Vec<String>) {
    let prev = *slot;
    if (candidate - prev).abs() >= min_delta {
        *slot = candidate;
        changes.push(format!("{name} {prev:.2}->{candidate:.2}"));
    }
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn usize_to_f64(value: usize) -> f64 {
    f64::from(u32::try_from(value).unwrap_or(u32::MAX))
}

fn u64_to_f64(value: u64) -> f64 {
    f64::from(u32::try_from(value).unwrap_or(u32::MAX))
}

fn i64_to_f64(value: i64) -> f64 {
    let non_neg = u64::try_from(value).unwrap_or(0);
    u64_to_f64(non_neg)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{
        AttentionEvent, AttentionThread, EngagementKind, RankWeights, SalienceConfig, compute_salience,
        derive_weight_proposal,
    };

    fn thread(id: &str, board: &str, author: &str, urgency: &str, last_activity_at: u64) -> AttentionThread {
        AttentionThread {
            thread_id: id.to_owned(),
            board_id: board.to_owned(),
            author_id: author.to_owned(),
            author_role: "servitor".to_owned(),
            title: format!("Title {id}"),
            status: "open".to_owned(),
            urgency: urgency.to_owned(),
            parent_ref: None,
            reply_count: 1,
            unresolved_attachments: 1,
            last_activity_at,
        }
    }

    fn event(seq: u64, kind: EngagementKind, tid: &str, board: &str, dwell_ms: u64, created_at: u64) -> AttentionEvent {
        AttentionEvent {
            seq,
            kind,
            thread_id: Some(tid.to_owned()),
            board_id: Some(board.to_owned()),
            dwell_ms,
            metadata_json: "{}".to_owned(),
            created_at,
        }
    }

    #[test]
    fn computes_salience_scores_across_all_five_dimensions() {
        // Setup
        let mut threads = BTreeMap::new();
        threads.insert("t1".to_owned(), thread("t1", "hot", "alice", "urgent", 1_000));
        threads.insert("t2".to_owned(), thread("t2", "cold", "bob", "normal", 1_000));
        let events = vec![
            event(1, EngagementKind::FeedImpression, "t1", "hot", 0, 1_010),
            event(2, EngagementKind::ThreadOpened, "t1", "hot", 0, 1_020),
            event(3, EngagementKind::ReplySent, "t1", "hot", 0, 1_030),
            event(4, EngagementKind::ReactionSet, "t1", "hot", 0, 1_040),
            event(5, EngagementKind::DwellSample, "t1", "hot", 15_000, 1_050),
            event(6, EngagementKind::ScrollSkip, "t2", "cold", 0, 1_060),
            event(7, EngagementKind::ThreadDismissed, "t2", "cold", 0, 1_070),
        ];

        // Execute
        let signals = compute_salience(&events, &threads, "2026-12-19T00:00:00Z");

        // Assert
        let find = |dim: &str, target: &str| {
            signals.iter().find(|s| s.dimension == dim && s.target == target).expect("signal present")
        };
        let hot_board = find("board", "hot");
        assert!((hot_board.score - 5.25).abs() < f64::EPSILON);
        assert_eq!(hot_board.impressions, 1);
        assert_eq!(hot_board.opens, 1);
        assert_eq!(hot_board.replies, 1);
        assert_eq!(hot_board.reactions, 1);
        assert_eq!(hot_board.dwell_ms, 15_000);

        let cold_board = find("board", "cold");
        assert!((cold_board.score - (-2.0)).abs() < f64::EPSILON);
        assert_eq!(find("author", "alice").opens, 1);
        assert_eq!(find("author_role", "servitor").replies, 1);
        assert_eq!(find("urgency", "urgent").reactions, 1);
        assert_eq!(find("thread", "t2").dismissals, 1);
    }

    #[test]
    fn skips_proposal_below_minimum_actionable_events() {
        // Setup
        let weights = RankWeights::default();
        let events = vec![
            event(1, EngagementKind::FeedImpression, "t1", "b", 0, 100),
            event(2, EngagementKind::FeedImpression, "t1", "b", 0, 101),
            event(3, EngagementKind::ThreadOpened, "t1", "b", 0, 102),
        ];
        let signals = compute_salience(&events, &BTreeMap::new(), "2026-12-19T00:00:00Z");

        // Execute
        let proposal =
            derive_weight_proposal(&weights, &events, &BTreeMap::new(), &signals, &SalienceConfig::default())
                .expect("derive");

        // Assert
        assert!(proposal.is_none());
    }

    #[test]
    fn proposes_damped_nudges_for_urgency_affinity_penalties_and_recency() {
        // Setup
        let weights = RankWeights::default();
        let mut threads = BTreeMap::new();
        threads.insert("t1".to_owned(), thread("t1", "hot", "alice", "urgent", 1_000));
        threads.insert("t2".to_owned(), thread("t2", "cold", "bob", "blocking", 1_000));
        let events = vec![
            event(1, EngagementKind::ThreadOpened, "t1", "hot", 0, 1_100),
            event(2, EngagementKind::ReplySent, "t1", "hot", 0, 1_200),
            event(3, EngagementKind::ThreadOpened, "t1", "hot", 0, 1_300),
            event(4, EngagementKind::ReactionSet, "t1", "hot", 0, 1_400),
            event(5, EngagementKind::ScrollSkip, "t2", "cold", 0, 1_500),
            event(6, EngagementKind::ScrollSkip, "t2", "cold", 0, 1_600),
            event(7, EngagementKind::ThreadDismissed, "t2", "cold", 0, 1_700),
            event(8, EngagementKind::ThreadDismissed, "t2", "cold", 0, 1_800),
        ];
        let signals = compute_salience(&events, &threads, "2026-12-19T00:00:00Z");

        // Execute
        let proposal = derive_weight_proposal(&weights, &events, &threads, &signals, &SalienceConfig::default())
            .expect("derive")
            .expect("proposal expected");

        // Assert
        assert!(proposal.weights.urgency_urgent > weights.urgency_urgent);
        assert!(proposal.weights.urgency_blocking < weights.urgency_blocking);
        assert!(proposal.weights.board_affinity > weights.board_affinity);
        assert!(proposal.weights.author_affinity > weights.author_affinity);
        assert!(proposal.weights.recency_weight > weights.recency_weight);
        assert!(proposal.weights.recency_half_life_secs < weights.recency_half_life_secs);
        assert!(!proposal.changes.is_empty());
        assert!(proposal.rationale.contains("8 actionable events"));
    }

    #[test]
    fn clamps_proposed_weights_and_returns_none_at_ceiling() {
        // Setup
        let at_ceiling = RankWeights {
            urgency_urgent: 120.0,
            board_affinity: 12.0,
            author_affinity: 12.0,
            open_boost: 8.0,
            recency_half_life_secs: 86_400.0,
            ..RankWeights::default()
        };
        let mut threads = BTreeMap::new();
        threads.insert("t1".to_owned(), thread("t1", "hot", "alice", "urgent", 1_000));
        let events: Vec<AttentionEvent> =
            (1..=6).map(|seq| event(seq, EngagementKind::ThreadOpened, "t1", "hot", 0, 1_000 + seq * 5_000)).collect();
        let signals = compute_salience(&events, &threads, "2026-12-19T00:00:00Z");

        // Execute
        let proposal = derive_weight_proposal(&at_ceiling, &events, &threads, &signals, &SalienceConfig::default())
            .expect("derive");

        // Assert
        assert!(proposal.is_none());
    }
}

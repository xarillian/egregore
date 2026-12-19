//! Log adapter converting typed factory [`DaemonEvent`]s into generic [`LogRecord`]s for `StructuredLog`.

use std::path::Path;

use egregore_contracts::error::Result;
use egregore_contracts::{LogBlock, LogRecord, LogTone, StructuredLog};

use crate::daemon_log::DaemonEvent;

/// Log port consumed by factory workflows.
pub trait DaemonLog {
    /// Writes `event` to the daemon log.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::error::Error::Io`] if writing fails.
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()>;

    /// Formats `epoch_secs` in the local time form that starts each log line.
    fn local_time(&self, epoch_secs: u64) -> String;

    /// Returns the path of the log file, or `None` when writing to the console alone.
    fn path(&self) -> Option<&Path>;
}

/// Adapts a generic [`StructuredLog`] (from `swarm/runtime`) into a factory [`DaemonLog`].
pub struct StructuredDaemonLog<'a> {
    inner: &'a dyn StructuredLog,
}

impl<'a> StructuredDaemonLog<'a> {
    /// Wraps `inner` to accept typed [`DaemonEvent`]s.
    #[must_use]
    pub const fn new(inner: &'a dyn StructuredLog) -> Self {
        Self { inner }
    }
}

impl std::fmt::Debug for StructuredDaemonLog<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StructuredDaemonLog").field("path", &self.inner.path()).finish()
    }
}

impl DaemonLog for StructuredDaemonLog<'_> {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        let sentences = event.sentences(&|secs| self.inner.local_time(secs));
        let (verb, tone) = verb_and_tone(event);
        let text = if let DaemonEvent::AwaitingMaintainer { issue, title, .. } = event {
            format!("{issue} {title}")
        } else if let DaemonEvent::StartupStep { outcome, .. } = event {
            (*outcome).to_owned()
        } else if let DaemonEvent::StartupWarning { warning } = event {
            (*warning).to_owned()
        } else {
            sentences.join(" ")
        };
        let (block, next_pass) = if matches!(event, DaemonEvent::PassStarted { .. }) {
            (LogBlock::PassStart, None)
        } else if let DaemonEvent::PassFinished { next_pass_at, .. } | DaemonEvent::PassFailed { next_pass_at, .. } =
            event
        {
            (LogBlock::PassEnd, next_pass_at.map(|secs| self.inner.local_time(secs)))
        } else {
            (LogBlock::None, None)
        };
        self.inner.emit(&LogRecord {
            seq: 0,
            timestamp: String::new(),
            verb: verb.to_owned(),
            text,
            sentences,
            tone,
            block,
            next_pass,
        })
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        self.inner.local_time(epoch_secs)
    }

    fn path(&self) -> Option<&Path> {
        self.inner.path()
    }
}

/// Converts a [`DaemonEvent`] into the short verb and visual tone used by the TUI log panel.
#[must_use]
pub const fn verb_and_tone(event: &DaemonEvent<'_>) -> (&'static str, LogTone) {
    match event {
        DaemonEvent::PullRequestMerged { .. } => ("merged", LogTone::Plain),
        DaemonEvent::AwaitingMaintainer { .. } => ("board", LogTone::Plain),
        DaemonEvent::StartupStep { .. } => ("started", LogTone::Quiet),
        DaemonEvent::StartupWarning { .. } => ("warning", LogTone::Warning),
        DaemonEvent::PrOpened { .. } => ("opened", LogTone::Plain),
        DaemonEvent::AgentLaunched { .. }
        | DaemonEvent::RepairLaunched { .. }
        | DaemonEvent::CommentsLaunched { .. }
        | DaemonEvent::ConflictLaunched { .. }
        | DaemonEvent::AeonLaunched { .. } => ("launched", LogTone::Plain),
        DaemonEvent::SpecHandedOver { .. }
        | DaemonEvent::SpecSubmitted { .. }
        | DaemonEvent::SpecReviewRequested { .. }
        | DaemonEvent::SpecReviewed { .. }
        | DaemonEvent::SpecHandoverBypassedReview { .. } => ("spec", LogTone::Plain),
        DaemonEvent::IssueResolved { .. } => ("resolved", LogTone::Plain),
        DaemonEvent::RepairMessaged { .. }
        | DaemonEvent::VerdictHandedOver { .. }
        | DaemonEvent::AgentNudged { .. }
        | DaemonEvent::StackedBaseMessaged { .. }
        | DaemonEvent::CommentsMessaged { .. }
        | DaemonEvent::BranchUpdateMessaged { .. }
        | DaemonEvent::ConflictMessaged { .. }
        | DaemonEvent::ReapprovalNotified { .. }
        | DaemonEvent::BoardEventRelayed { .. }
        | DaemonEvent::AeonWatchPrompted { .. } => ("told", LogTone::Plain),
        DaemonEvent::AgentStopped { .. } => ("stopped", LogTone::Plain),
        DaemonEvent::AgentPausedAtUsageLimit { .. }
        | DaemonEvent::HarnessRateLimited { .. }
        | DaemonEvent::AeonModelRateLimited { .. } => ("limit", LogTone::Plain),
        DaemonEvent::PullRequestBaseChanged { .. } | DaemonEvent::BranchUpdated { .. } => ("updated", LogTone::Plain),
        DaemonEvent::IssueClaimed { .. } => ("claimed", LogTone::Plain),
        DaemonEvent::IssueReleased { .. } => ("released", LogTone::Plain),
        DaemonEvent::IssueMoved { .. } => ("moved", LogTone::Plain),
        DaemonEvent::IssueTriaged { .. } | DaemonEvent::TriageChanged { .. } => ("triage", LogTone::Plain),
        DaemonEvent::IssueStageReverted { .. } => ("reverted", LogTone::Plain),
        DaemonEvent::CiChanged { .. } => ("ci", LogTone::Plain),
        DaemonEvent::DecisionAnsweredFromChannel { .. } => ("answered", LogTone::Plain),
        DaemonEvent::ManifestReloaded { .. } => ("config", LogTone::Plain),
        DaemonEvent::DaemonPaused => ("paused", LogTone::Plain),
        DaemonEvent::DaemonResumed => ("resumed", LogTone::Plain),
        DaemonEvent::PassStarted { .. } => ("pass", LogTone::Quiet),
        DaemonEvent::PassFinished { .. } => ("done", LogTone::Quiet),
        DaemonEvent::MessageHeld { .. } => ("held", LogTone::Quiet),
        DaemonEvent::TabNotNamed { .. } | DaemonEvent::TabNamed { .. } => ("tab", LogTone::Quiet),
        DaemonEvent::DependencyGraphRebuilt { .. } => ("graph", LogTone::Quiet),
        DaemonEvent::MergeDeferred { .. } => ("deferred", LogTone::Quiet),
        DaemonEvent::WorktreeRemoved { .. } => ("cleaned", LogTone::Quiet),
        DaemonEvent::IssueWaiting { .. } | DaemonEvent::LaunchWaiting { .. } => ("waiting", LogTone::Quiet),
        DaemonEvent::ProjectPaused { .. } => ("paused", LogTone::Quiet),
        DaemonEvent::IssueSkipped { .. }
        | DaemonEvent::CommentSkipped { .. }
        | DaemonEvent::ReconcilerSkipped { .. } => ("skipped", LogTone::Quiet),
        DaemonEvent::LabelChanged { .. } => ("label", LogTone::Quiet),
        DaemonEvent::IssueUnlisted { .. } => ("unlisted", LogTone::Quiet),
        DaemonEvent::PrHeadMoved { .. } => ("head", LogTone::Quiet),
        DaemonEvent::AgentStateChanged { .. } => ("agent", LogTone::Quiet),
        DaemonEvent::TriageRunsUnsupported { .. } => ("triage", LogTone::Quiet),
        DaemonEvent::StrataServerStopped { .. } | DaemonEvent::StrataServerLeftRunning { .. } => {
            ("strata", LogTone::Quiet)
        }
        DaemonEvent::PassFailed { .. }
        | DaemonEvent::TerminalCloseFailed { .. }
        | DaemonEvent::BoardEventUndelivered { .. }
        | DaemonEvent::WorktreeTeardownFailed { .. }
        | DaemonEvent::CallFailed { .. }
        | DaemonEvent::SourceFailed { .. }
        | DaemonEvent::TriageRunFailed { .. }
        | DaemonEvent::StrataServerStopFailed { .. }
        | DaemonEvent::AeonUnavailable { .. }
        | DaemonEvent::ManifestRefused { .. } => ("failed", LogTone::Warning),
        DaemonEvent::SpecBlocked { .. } => ("blocked", LogTone::Warning),
        DaemonEvent::RoleWithoutContext { .. } => ("context", LogTone::Warning),
    }
}

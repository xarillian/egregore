//! The interface's running log: one line per daemon event, including each item that starts waiting on the maintainer.

use egregore_domain::daemon_log::DaemonEvent;

use crate::keys::TO_POLL;
use crate::queue::Kind;

/// How a log line is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// An action the factory took, with its verb in bold.
    Plain,
    /// Routine bookkeeping, in Concrete.
    Quiet,
    /// Something that failed or needs a look, in Bauhaus Red.
    Warning,
    /// An item that now waits on the maintainer, as its kind's chip.
    Waiting(Kind),
}

/// One line of the running log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    /// Local time as `HH:MM`.
    pub time: String,
    pub verb: String,
    pub text: String,
    pub tone: Tone,
}

impl LogLine {
    /// Returns the line for `event`, whose sentences the daemon log already wrote at `time`.
    #[must_use]
    pub fn of_event(event: &DaemonEvent<'_>, sentences: &[String], time: &str) -> Self {
        let (verb, tone) = verb_and_tone(event);
        let text = if let DaemonEvent::AwaitingMaintainer { issue, title, .. } = event {
            format!("{issue} {title}")
        } else if let DaemonEvent::StartupStep { outcome, .. } = event {
            (*outcome).to_owned()
        } else if let DaemonEvent::StartupWarning { warning } = event {
            (*warning).to_owned()
        } else if let DaemonEvent::DaemonPaused = event {
            // The daemon log's sentence names `egregore daemon run`, which the interface's r key stands in for.
            TO_POLL.to_owned()
        } else {
            sentences.join(" ")
        };
        Self { time: clock(time), verb: verb.to_owned(), text, tone }
    }

    /// Returns a warning line, such as one the daemon loop wrote to its error stream, stamped `time`.
    #[must_use]
    pub fn warning(verb: &str, text: &str, time: &str) -> Self {
        Self { time: clock(time), verb: verb.to_owned(), text: text.to_owned(), tone: Tone::Warning }
    }

    /// Returns a startup step's line: its label as the verb and what it found.
    pub(crate) fn step(label: &str, text: &str, time: &str, tone: Tone) -> Self {
        Self { time: clock(time), verb: label.to_owned(), text: text.to_owned(), tone }
    }
}

/// Keeps `HH:MM` from an RFC 3339 time, or the text itself when it is already short.
fn clock(time: &str) -> String {
    time.get(11..16).filter(|hhmm| hhmm.as_bytes().get(2) == Some(&b':')).unwrap_or(time).to_owned()
}

fn verb_and_tone(event: &DaemonEvent<'_>) -> (&'static str, Tone) {
    match event {
        DaemonEvent::PullRequestMerged { .. } => ("merged", Tone::Plain),
        DaemonEvent::AwaitingMaintainer { ask, .. } => (ask.noun(), Tone::Waiting(Kind::from(*ask))),
        DaemonEvent::StartupStep { .. } => ("started", Tone::Quiet),
        DaemonEvent::StartupWarning { .. } => ("warning", Tone::Warning),
        DaemonEvent::PrOpened { .. } => ("opened", Tone::Plain),
        DaemonEvent::AgentLaunched { .. }
        | DaemonEvent::RepairLaunched { .. }
        | DaemonEvent::CommentsLaunched { .. }
        | DaemonEvent::ConflictLaunched { .. }
        | DaemonEvent::DemiurgeLaunched { .. } => ("launched", Tone::Plain),
        DaemonEvent::SpecHandedOver { .. }
        | DaemonEvent::SpecSubmitted { .. }
        | DaemonEvent::SpecReviewRequested { .. }
        | DaemonEvent::SpecReviewed { .. }
        | DaemonEvent::SpecHandoverBypassedReview { .. } => ("spec", Tone::Plain),
        DaemonEvent::IssueResolved { .. } => ("resolved", Tone::Plain),
        DaemonEvent::RepairMessaged { .. }
        | DaemonEvent::VerdictHandedOver { .. }
        | DaemonEvent::AgentNudged { .. }
        | DaemonEvent::StackedBaseMessaged { .. }
        | DaemonEvent::CommentsMessaged { .. }
        | DaemonEvent::BranchUpdateMessaged { .. }
        | DaemonEvent::ConflictMessaged { .. }
        | DaemonEvent::ReapprovalNotified { .. }
        | DaemonEvent::DemiurgeWatchPrompted { .. } => ("told", Tone::Plain),
        DaemonEvent::AgentStopped { .. } => ("stopped", Tone::Plain),
        DaemonEvent::AgentPausedAtUsageLimit { .. }
        | DaemonEvent::HarnessRateLimited { .. }
        | DaemonEvent::DemiurgeModelRateLimited { .. } => ("limit", Tone::Plain),
        DaemonEvent::PullRequestBaseChanged { .. } | DaemonEvent::BranchUpdated { .. } => ("updated", Tone::Plain),
        DaemonEvent::IssueClaimed { .. } => ("claimed", Tone::Plain),
        DaemonEvent::IssueReleased { .. } => ("released", Tone::Plain),
        DaemonEvent::IssueMoved { .. } => ("moved", Tone::Plain),
        DaemonEvent::IssueTriaged { .. } | DaemonEvent::TriageChanged { .. } => ("triage", Tone::Plain),
        DaemonEvent::IssueStageReverted { .. } => ("reverted", Tone::Plain),
        DaemonEvent::CiChanged { .. } => ("ci", Tone::Plain),
        DaemonEvent::DecisionAnsweredFromChannel { .. } => ("answered", Tone::Plain),
        DaemonEvent::ManifestReloaded { .. } => ("config", Tone::Plain),
        DaemonEvent::DaemonPaused { .. } => ("paused", Tone::Plain),
        DaemonEvent::DaemonResumed { .. } => ("resumed", Tone::Plain),
        DaemonEvent::PassStarted { .. } => ("pass", Tone::Quiet),
        DaemonEvent::PassFinished { .. } => ("done", Tone::Quiet),
        DaemonEvent::MessageHeld { .. } => ("held", Tone::Quiet),
        DaemonEvent::TabNotNamed { .. } | DaemonEvent::TabNamed { .. } => ("tab", Tone::Quiet),
        DaemonEvent::DependencyGraphRebuilt { .. } => ("graph", Tone::Quiet),
        DaemonEvent::MergeDeferred { .. } => ("deferred", Tone::Quiet),
        DaemonEvent::WorktreeRemoved { .. } => ("cleaned", Tone::Quiet),
        DaemonEvent::IssueWaiting { .. } | DaemonEvent::LaunchWaiting { .. } => ("waiting", Tone::Quiet),
        DaemonEvent::ProjectPaused { .. } => ("paused", Tone::Quiet),
        DaemonEvent::IssueSkipped { .. }
        | DaemonEvent::CommentSkipped { .. }
        | DaemonEvent::ReconcilerSkipped { .. } => ("skipped", Tone::Quiet),
        DaemonEvent::LabelChanged { .. } => ("label", Tone::Quiet),
        DaemonEvent::IssueUnlisted { .. } => ("unlisted", Tone::Quiet),
        DaemonEvent::PrHeadMoved { .. } => ("head", Tone::Quiet),
        DaemonEvent::AgentStateChanged { .. } => ("agent", Tone::Quiet),
        DaemonEvent::TriageRunsUnsupported { .. } => ("triage", Tone::Quiet),
        DaemonEvent::StrataServerStopped { .. } | DaemonEvent::StrataServerLeftRunning { .. } => {
            ("strata", Tone::Quiet)
        }
        DaemonEvent::PassFailed { .. }
        | DaemonEvent::TerminalCloseFailed { .. }
        | DaemonEvent::WorktreeTeardownFailed { .. }
        | DaemonEvent::CallFailed { .. }
        | DaemonEvent::SourceFailed { .. }
        | DaemonEvent::TriageRunFailed { .. }
        | DaemonEvent::StrataServerStopFailed { .. }
        | DaemonEvent::DemiurgeUnavailable { .. }
        | DaemonEvent::ManifestRefused { .. } => ("failed", Tone::Warning),
        DaemonEvent::SpecBlocked { .. } => ("blocked", Tone::Warning),
        DaemonEvent::RoleWithoutContext { .. } => ("context", Tone::Warning),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use egregore_domain::daemon_log::{DaemonEvent, MaintainerAsk};
    use egregore_domain::error::Error;
    use egregore_domain::ports::RepoId;

    use super::{LogLine, Tone};
    use crate::queue::Kind;

    #[test]
    fn an_approval_that_starts_waiting_is_a_line_in_its_kind_naming_the_issue() {
        // Setup
        let event = DaemonEvent::AwaitingMaintainer {
            ask: MaintainerAsk::Approval,
            repo: "acme/green",
            issue: "#461",
            title: "status as json",
        };

        // Execute
        let line = LogLine::of_event(&event, &["A long sentence.".to_owned()], "2026-12-13T16:42:07-06:00");

        // Assert
        assert_eq!(
            line,
            LogLine {
                time: "16:42".to_owned(),
                verb: "approval".to_owned(),
                text: "#461 status as json".to_owned(),
                tone: Tone::Waiting(Kind::Approval)
            }
        );
    }

    #[test]
    fn a_startup_step_shows_what_it_found_and_a_warning_reads_as_one() {
        // Setup
        let step = DaemonEvent::StartupStep { step: "ledger", outcome: "/l.db" };
        let warning = DaemonEvent::StartupWarning { warning: "no Discord token" };

        // Execute
        let step = LogLine::of_event(&step, &["Startup ledger: /l.db.".to_owned()], "16:42");
        let warning = LogLine::of_event(&warning, &["Startup warning: no Discord token".to_owned()], "16:42");

        // Assert
        assert_eq!((step.text.as_str(), step.tone), ("/l.db", Tone::Quiet));
        assert_eq!((warning.text.as_str(), warning.tone), ("no Discord token", Tone::Warning));
    }

    #[test]
    fn a_pass_start_is_a_quiet_line_stamped_with_its_local_clock_time() {
        // Setup
        let repo = RepoId::parse("acme/green").expect("repo");
        let event = DaemonEvent::PassStarted { projects: std::slice::from_ref(&repo) };

        // Execute
        let line = LogLine::of_event(&event, &["Pass started.".to_owned()], "2026-12-13T16:42:07-06:00");

        // Assert
        assert_eq!(
            line,
            LogLine {
                time: "16:42".to_owned(),
                verb: "pass".to_owned(),
                text: "Pass started.".to_owned(),
                tone: Tone::Quiet
            }
        );
    }

    #[test]
    fn a_failed_worktree_teardown_is_a_warning() {
        // Setup
        let error = Error::Config("teardown_cmd exited with status 1".to_owned());
        let event = DaemonEvent::WorktreeTeardownFailed { worktree: Path::new("/wt/issue-131"), error: &error };

        // Execute
        let line = LogLine::of_event(&event, &["Worktree teardown failed.".to_owned()], "16:42");

        // Assert
        assert_eq!((line.verb.as_str(), line.tone), ("failed", Tone::Warning));
    }

    #[test]
    fn a_pause_tells_the_maintainer_to_hit_r_not_to_run_a_command() {
        // Setup
        let sentences = ["Daemon paused (not polling). Run `egregore daemon run` to start polling.".to_owned()];

        // Execute
        let line = LogLine::of_event(&DaemonEvent::DaemonPaused, &sentences, "2026-12-16T21:02:00-06:00");

        // Assert
        assert_eq!((line.verb.as_str(), line.text.as_str()), ("paused", "hit r to begin polling"));
    }
}

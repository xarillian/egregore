//! What the ledger keeps of each [`DaemonEvent`]. The daemon log prints the committed row, so the two cannot disagree.

use egregore_contracts::{AEON_TERMINAL_NAME, LogTone};

use crate::adversarial_review::ClaimedChange;
use crate::daemon::comment_handover::{BranchWork, CommentBatch, SkipReason};
use crate::daemon::conflict_handover::ConflictRepair;
use crate::daemon::effect::PullRequestEvent;
use crate::daemon::mentions::MentionedWork;
use crate::daemon::reconciler::WaitingRepair;
use crate::daemon::roles::Role;
use crate::daemon::stall::{LabelledAgent, Work};
use crate::daemon::world::LabelSubject;
use crate::environment::missing_table_notice;
use crate::error::Result;
use crate::ports::{
    ChangeEntry, CommentTarget, IssueTransition, LabelChangeKind, MergeBasis, RepoId, StallOutcome, StateStore,
    UsageLimitObservation,
};
use crate::text::one_line;
use crate::triage::IssueTriageOutcome;
use crate::triage::review_rules::is_sent_back;

use super::{ChangeLine, DaemonEvent, DaemonLog, RefusedArchons};

/// `changes.field` of a call that failed.
const FAULT: &str = "fault";

/// How the ledger records an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recorded {
    Change(ChangeEntry),
    /// A call that failed, which stays one change until it works again.
    Fault {
        repo: Option<RepoId>,
        call: String,
        error: String,
    },
    /// Not about agent work, so only the log carries it.
    LogOnly(Notice),
}

/// A log line about the daemon itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub verb: &'static str,
    pub tone: LogTone,
    pub line: String,
}

/// Names what an event mentions only by address or by epoch seconds.
pub struct Wording<'a> {
    /// Returns the name of the agent in a terminal.
    pub agent_in: &'a dyn Fn(&str) -> String,
    pub local_time: &'a dyn Fn(u64) -> String,
}

impl std::fmt::Debug for Wording<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Wording").finish_non_exhaustive()
    }
}

/// Commits each event to the ledger, then logs the row it committed.
pub struct LedgerLog<'a> {
    ledger: &'a dyn StateStore,
    log: &'a dyn DaemonLog,
    at: u64,
}

impl std::fmt::Debug for LedgerLog<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LedgerLog").field("at", &self.at).finish_non_exhaustive()
    }
}

impl<'a> LedgerLog<'a> {
    /// Records events in `ledger` as of `at` (Unix epoch seconds) before they reach `log`.
    #[must_use]
    pub const fn new(ledger: &'a dyn StateStore, log: &'a dyn DaemonLog, at: u64) -> Self {
        Self { ledger, log, at }
    }
}

impl DaemonLog for LedgerLog<'_> {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        let name = |terminal: &str| {
            self.ledger.agent_in(terminal).ok().flatten().unwrap_or_else(|| format!("terminal {terminal}"))
        };
        event.store_usage_limit(self.ledger, self.at)?;
        let change = match event.recorded(&Wording { agent_in: &name, local_time: &|secs| self.log.local_time(secs) }) {
            Recorded::LogOnly(_) => return self.log.record(event),
            Recorded::Change(entry) => Some(self.ledger.record_change(&entry, self.at)?),
            // A ledger that cannot take the fault is often the fault, so the log still carries it.
            Recorded::Fault { repo, call, error } => {
                match self.ledger.record_fault(repo.as_ref(), &call, &error, self.at) {
                    Ok(change) => change,
                    Err(_) => return self.log.record(event),
                }
            }
        };
        change.map_or(Ok(()), |change| self.log.record(&DaemonEvent::Changed { change: &change }))
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        self.log.local_time(epoch_secs)
    }
}

impl Recorded {
    /// Returns the log line of what this holds, for a log that no ledger feeds.
    #[must_use]
    pub fn into_notice(self) -> Notice {
        match self {
            Self::LogOnly(notice) => notice,
            Self::Change(entry) => {
                Notice { verb: "changed", tone: LogTone::Plain, line: ChangeLine(&entry).to_string() }
            }
            Self::Fault { repo, call, error } => {
                let field = FAULT.to_owned();
                let entry = ChangeEntry { repo, subject: call, field, old: None, new: Some(error), reason: None };
                Notice { verb: FAULT, tone: LogTone::Warning, line: ChangeLine(&entry).to_string() }
            }
        }
    }
}

impl DaemonEvent<'_> {
    /// Returns the log line of this event, naming agents by terminal and times with `local_time`.
    #[must_use]
    pub fn notice(&self, local_time: &dyn Fn(u64) -> String) -> Notice {
        self.recorded(&Wording { agent_in: &|terminal| format!("terminal {terminal}"), local_time }).into_notice()
    }

    /// Stores the usage limit this event reports, if it reports one, in `ledger` as of `at` (Unix epoch seconds).
    ///
    /// # Errors
    ///
    /// Returns an error if the ledger cannot be written.
    pub fn store_usage_limit(&self, ledger: &dyn StateStore, at: u64) -> Result<()> {
        self.usage_limit().map_or(Ok(()), |limit| ledger.record_usage_limit(&limit, at))
    }

    /// Returns the usage limit this event reports. The reset time is the one the harness said, never the end of the
    /// cooldown egregore picks without one.
    fn usage_limit(&self) -> Option<UsageLimitObservation> {
        let (harness, resets_at) = if let Self::AgentPausedAtUsageLimit { pause, .. } = self {
            (pause.agent.harness.as_str(), pause.limit.resets_at)
        } else if let Self::AeonPausedAtUsageLimit { pause, .. } = self {
            (pause.harness.as_deref()?, pause.limit.resets_at)
        } else if let Self::HarnessRateLimited { harness, .. } | Self::AeonModelRateLimited { harness, .. } = self {
            (*harness, None)
        } else {
            return None;
        };
        Some(UsageLimitObservation { harness: harness.to_owned(), resets_at })
    }

    /// Returns how the ledger records this event.
    #[must_use]
    pub fn recorded(&self, wording: &Wording<'_>) -> Recorded {
        let Wording { agent_in, local_time } = *wording;
        let pr = |repo: &RepoId, number: u64, field: &str, new: String, reason: Option<String>| {
            change(repo, format!("PR {number}"), field, new, reason)
        };
        let told = |repo: &RepoId, number: u64, about: String, terminal: &str| {
            pr(repo, number, "told", agent_in(terminal), Some(about))
        };
        match self {
            Self::Changed { change } => {
                let failed = change.entry.field == FAULT && change.entry.new.is_some();
                let (verb, tone) = if failed { (FAULT, LogTone::Warning) } else { ("changed", LogTone::Plain) };
                notice(verb, tone, ChangeLine(&change.entry).to_string())
            }
            Self::PassStarted { projects } => notice("pass", LogTone::Quiet, describe_pass_start(projects)),
            Self::PassFinished { took_secs, .. } => {
                notice("pass", LogTone::Quiet, format!("Pass complete in {took_secs}s."))
            }
            Self::PassFailed { took_secs, .. } => {
                notice("pass", LogTone::Warning, format!("Pass failed in {took_secs}s."))
            }
            Self::StartupStep { step, outcome } => {
                notice("started", LogTone::Quiet, format!("Startup {step}: {outcome}."))
            }
            Self::StartupWarning { warning } => {
                notice("warning", LogTone::Warning, format!("Startup warning: {warning}"))
            }
            Self::AnswerNotApplied { thread, reason } => {
                let line = format!("Did not apply the operator's answer on {thread}: {reason}");
                notice("warning", LogTone::Warning, line)
            }
            Self::RoleWithoutContext { repo, role } => {
                notice("context", LogTone::Warning, describe_role_without_context(*repo, role))
            }
            Self::UnknownAgentState { address, state } => {
                let line = format!(
                    "Herdr reports terminal {address} in state `{state}`, which egregore does not know, so it counts \
                     the terminal as not busy."
                );
                notice("warning", LogTone::Warning, line)
            }
            Self::ManifestReloaded { repo, manifest } => {
                let line = format!("Reloaded the manifest of {repo} from {}.", manifest.display());
                notice("config", LogTone::Plain, line)
            }
            Self::ManifestRefused { repo, manifest, error } => {
                let manifest = manifest.display();
                let line = format!("Kept the last valid manifest of {repo}, because {manifest} is not valid: {error}");
                notice("config", LogTone::Warning, line)
            }
            Self::MachineConfigReloaded { config } => {
                notice("config", LogTone::Plain, format!("Reloaded the machine config from {}.", config.display()))
            }
            Self::MachineConfigRefused { config, error } => {
                let config = config.display();
                let line = format!("Kept the last valid machine config, because {config} cannot be applied: {error}");
                notice("config", LogTone::Warning, line)
            }
            Self::ProjectArchonsReloaded { repo, folder } => {
                let line = format!("Reloaded the archons of {repo} from {}.", folder.display());
                notice("config", LogTone::Plain, line)
            }
            Self::ProjectArchonsRefused { repo, error, archons } => {
                let line = match archons {
                    RefusedArchons::Kept => format!("Kept the last valid archons of {repo}, because {error}"),
                    RefusedArchons::Stopped => format!("Stopped the archons of {repo}, because {error}"),
                    RefusedArchons::NotStarted => format!("Started no archon of {repo}, because {error}"),
                };
                notice("config", LogTone::Warning, line)
            }
            Self::ManifestWarning { repo, warning } => {
                let line = format!("The changed manifest of {repo} needs attention: {warning}");
                notice("warning", LogTone::Warning, line)
            }
            Self::MachineConfigWarning { warning } => {
                let line = format!("The reloaded machine config needs attention: {warning}");
                notice("warning", LogTone::Warning, line)
            }
            Self::KeysReloaded => notice("config", LogTone::Plain, "Reloaded the keys.".to_owned()),
            Self::KeysRefused { error } => {
                let line = format!("Kept the keys in force, because the changed ones do not work: {error}");
                notice("config", LogTone::Warning, line)
            }
            Self::ProjectWaits { warning } => notice("warning", LogTone::Warning, (*warning).to_owned()),
            Self::ProjectConnected { repo } => {
                notice("config", LogTone::Plain, format!("Connected {repo}, which waited for a key."))
            }
            Self::TriageRunsUnsupported { repo } => {
                let line = format!("{repo} is on GitLab, where the daemon does not report failed triage runs.");
                notice("triage", LogTone::Quiet, line)
            }
            Self::DaemonPaused => {
                let line = "Daemon paused (not polling). Run `egregore daemon run` to start polling.";
                notice("paused", LogTone::Plain, line.to_owned())
            }
            Self::DaemonSetToStop => {
                let line = "Daemon stopped (not polling), and asks working agents to end their turns. Run `egregore \
                            daemon run` to continue them.";
                notice("stopped", LogTone::Plain, line.to_owned())
            }
            Self::DaemonResumed => notice("resumed", LogTone::Plain, "Daemon polling resumed.".to_owned()),
            Self::PollingStopped { until } => {
                let line = format!(
                    "Polling stopped, because every harness with slots is at its usage limit. No agents can start \
                     until {}.",
                    local_time(*until)
                );
                notice("limit", LogTone::Plain, line)
            }
            Self::PollingRestarted => {
                notice("limit", LogTone::Plain, "Polling started again after a usage limit.".to_owned())
            }
            Self::SpecSubmitted { repo, issue_id, episode, commit } => {
                let against = format!("claim episode {episode}, against {commit}");
                change(repo, issue_id.to_string(), "spec", "submitted".to_owned(), Some(against))
            }
            Self::SpecBlocked { repo, issue_id, reason } => {
                change(repo, issue_id.to_string(), "spec", "sent back".to_owned(), Some((*reason).to_owned()))
            }
            Self::SpecReviewRequested { repo, issue_id, terminal, .. } => {
                change(repo, issue_id.to_string(), "spec review", "asked".to_owned(), Some(agent_in(terminal)))
            }
            Self::SpecReviewed { repo, issue_id, outcome, reason, .. } => {
                let reason = reason.map(str::to_owned);
                change(repo, issue_id.to_string(), "spec review", outcome.as_str().to_owned(), reason)
            }
            Self::SpecSentToOperator { repo, issue_id } => {
                change(repo, issue_id.to_string(), "spec review", "with the operator".to_owned(), None)
            }
            Self::SpecDenialMessaged { denial, terminal } => {
                let about = format!("spec revision {} denied by {}", denial.revision, denial.ruling.by);
                change(&denial.repo, denial.issue_id.to_string(), "told", agent_in(terminal), Some(about))
            }
            Self::IssueResolved { repo, issue_id, .. } => {
                change(repo, issue_id.to_string(), "stage", "already solved".to_owned(), None)
            }
            Self::IssueClaimed { repo, issue_id, transition } => {
                change(repo, issue_id.to_string(), "stage", stage(transition), None)
            }
            Self::IssueReleased { repo, issue_id, removed } => {
                let removed = format!("removed {}", removed.join(", "));
                change(repo, issue_id.to_string(), "stage", "released".to_owned(), Some(removed))
            }
            Self::IssueMoved { repo, issue_id, pr_number, cause, transition } => {
                let why = match cause {
                    PullRequestEvent::ClosedUnmerged => "closed without merging",
                    PullRequestEvent::Reopened => "reopened",
                    PullRequestEvent::AwaitsReview => "waits for review",
                };
                let why = format!("PR {pr_number} {why}");
                change(repo, issue_id.to_string(), "stage", stage(transition), Some(why))
            }
            Self::IssueOffered { repo, issue_id, transition } => {
                let why = "the operator added it".to_owned();
                change(repo, issue_id.to_string(), "stage", stage(transition), Some(why))
            }
            Self::IssueStageReverted { repo, issue_id, actor, target } => {
                let why = format!("{actor} is not the maintainer");
                change(repo, issue_id.to_string(), "stage", target.as_str().to_owned(), Some(why))
            }
            Self::IssueSkipped { repo, issue_id, marked_ready_by } => Recorded::Fault {
                repo: Some((*repo).clone()),
                call: format!("pick up {issue_id}"),
                error: format!("{marked_ready_by}, not the maintainer, moved it to ready"),
            },
            Self::IssueTriaged { repo, issue_id, outcome, on_fail } => match outcome {
                IssueTriageOutcome::Ready => {
                    change(repo, issue_id.to_string(), "issue triage", "ready".to_owned(), None)
                }
                IssueTriageOutcome::NotReady(reasons) => {
                    let ending = if on_fail.is_silent() {
                        "not ready, left alone"
                    } else if on_fail.moves() {
                        "sent back"
                    } else {
                        "not ready, commented"
                    };
                    change(repo, issue_id.to_string(), "issue triage", ending.to_owned(), Some(reasons.join("; ")))
                }
                IssueTriageOutcome::Asked { thread, reasons } => {
                    let why = (!reasons.is_empty()).then(|| reasons.join("; "));
                    change(repo, issue_id.to_string(), "issue triage", format!("asked the operator in {thread}"), why)
                }
                IssueTriageOutcome::OutsideTriageStage(description) => {
                    let why = Some(description.clone());
                    change(repo, issue_id.to_string(), "issue triage", "not judged".to_owned(), why)
                }
            },
            Self::ReviewJudged { repo, pr_number, verdict } => {
                let outcome = if verdict.passed() {
                    "passed"
                } else if is_sent_back(verdict) {
                    "sent back"
                } else {
                    "held"
                };
                pr(repo, *pr_number, "review triage", outcome.to_owned(), Some(verdict.description.clone()))
            }
            Self::IssueUnlisted { repo, issue } => {
                change(repo, (*issue).to_owned(), "listing", "no longer listed".to_owned(), None)
            }
            Self::LabelChanged { repo, change: label } => {
                let subject = match &label.subject {
                    LabelSubject::Issue(issue) => issue.to_string(),
                    LabelSubject::PullRequest(number) => format!("PR {number}"),
                };
                let verb = match label.change {
                    LabelChangeKind::Added => "added",
                    LabelChangeKind::Removed => "removed",
                };
                let by = label.actor.as_ref().map(|actor| format!("by {actor}"));
                change(repo, subject, "label", format!("{} {verb}", label.label), by)
            }
            Self::AgentNudged { notice } => {
                let observation = &notice.observation;
                let why = notice.stall.describe(observation);
                agent_change(&observation.agent, agent_in, "watch", "nudged", why)
            }
            Self::AgentStopped { report } => {
                let observation = &report.observation;
                let why = report.stall.describe(observation);
                agent_change(&observation.agent, agent_in, "watch", "stopped", why)
            }
            Self::SessionNotResumed { agent, reason } => {
                agent_change(agent, agent_in, "stall", "session not resumed", one_line(reason))
            }
            Self::StallAsked { agent, thread } => {
                agent_change(agent, agent_in, "stall", "asked the operator", format!("on {thread}"))
            }
            Self::StallEnded { agent, outcome } => {
                let (event, why) = match outcome {
                    StallOutcome::Resumed => ("resumed", "the session goes on in a new terminal"),
                    StallOutcome::Replaced => ("replaced", "a new agent took the work over"),
                    StallOutcome::SentBack => ("sent back", "the operator sent the issue back"),
                    StallOutcome::Withdrawn => ("ended", "the work no longer needs the agent"),
                };
                agent_change(agent, agent_in, "stall", event, why.to_owned())
            }
            Self::ReviewMoved { id, event, why } => {
                let ClaimedChange { repo, issue, .. } = &id.change;
                let moved = format!("{} {event}", id.number);
                change(repo, issue.to_string(), "review", moved, Some(one_line(why)).filter(|why| !why.is_empty()))
            }
            Self::ReviewOutcomeMessaged { id, terminal } => {
                let ClaimedChange { repo, issue, .. } = &id.change;
                change(repo, issue.to_string(), "told", agent_in(terminal), Some(format!("review {} ended", id.number)))
            }
            Self::AgentAskedToStop { agent } => agent_change(
                agent,
                agent_in,
                "stop",
                "asked to end its turn",
                "its session and worktree stay".to_owned(),
            ),
            Self::AgentToldToContinue { agent } => {
                agent_change(agent, agent_in, "stop", "told to continue", "it was asked to stop".to_owned())
            }
            Self::AgentPausedAtUsageLimit { pause, cooldown_ends_at } => {
                let until = format!("{} usage limit, until {}", pause.agent.harness, local_time(*cooldown_ends_at));
                agent_change(&pause.agent, agent_in, "watch", "paused", until)
            }
            Self::AeonPausedAtUsageLimit { pause, cooldown_ends_at } => {
                let until = local_time(*cooldown_ends_at);
                let why = pause.harness.as_ref().map_or_else(
                    || format!("usage limit, until {until}, on an unknown harness, so none cools down"),
                    |harness| format!("{harness} usage limit, until {until}"),
                );
                daemon_change(AEON_TERMINAL_NAME.to_owned(), "watch", "paused".to_owned(), Some(why))
            }
            Self::CooldownEnded { harness } => {
                let by = "by the operator".to_owned();
                daemon_change((*harness).to_owned(), "cooldown", "ended".to_owned(), Some(by))
            }
            Self::RepairMessaged { repo, pr_number, terminal, workflow_name, failed_run_url } => {
                let run = if failed_run_url.is_empty() { String::new() } else { format!(" in {failed_run_url}") };
                told(repo, *pr_number, format!("{workflow_name} failed{run}"), terminal)
            }
            Self::ArchonMailed { archon, pr_number, purpose } => {
                pr(purpose.repo(), *pr_number, "told", format!("archon {archon}"), Some(purpose.describe()))
            }
            Self::RepairWaiting { repair } => {
                let WaitingRepair { workflow_name, failing_since_epoch_secs, starts_at, .. } = repair;
                let until = format!("waits until {}", local_time(*starts_at));
                let why = format!("{workflow_name} failing since {}", local_time(*failing_since_epoch_secs));
                pr(&repair.repo, repair.pr_number, "CI repair", until, Some(why))
            }
            Self::VerdictHandedOver { repo, pr_number, terminal, verdict } => {
                told(repo, *pr_number, format!("review triage is {}", verdict.describe()), terminal)
            }
            Self::SendBackHandedOver { repo, pr_number, terminal } => {
                told(repo, *pr_number, "the operator sent it back".to_owned(), terminal)
            }
            Self::StackedBaseMessaged { repo, pr_number, underneath, terminal, merged } => {
                let ending =
                    merged.map_or_else(|| "closed without merging".to_owned(), |sha| format!("merged as {sha}"));
                told(repo, *pr_number, format!("PR {underneath} underneath {ending}"), terminal)
            }
            Self::BranchUpdateMessaged { notice, terminal } => told(
                &notice.repo,
                notice.pr_number,
                format!("{} came in at {}", notice.default_branch, notice.new_head_sha),
                terminal,
            ),
            Self::ConflictMessaged { conflict, terminal } => {
                let ConflictRepair { default_branch, default_tip, attempt, .. } = conflict;
                let about = format!("conflicts with {default_branch} at {default_tip}, attempt {attempt}");
                told(&conflict.repo, conflict.pr_number, about, terminal)
            }
            Self::GuardedFilesBrought { conflict, paths } => {
                let ConflictRepair { default_branch, default_tip, .. } = conflict;
                let brought = format!("brought from {default_branch} at {default_tip}");
                pr(&conflict.repo, conflict.pr_number, "guarded files", brought, Some(paths.join(", ")))
            }
            Self::SandboxReplaced { conflict, terminal, paths } => {
                let why = format!("its sandbox does not mount {} read-only", paths.join(", "));
                pr(&conflict.repo, conflict.pr_number, "agent", format!("closed {}", agent_in(terminal)), Some(why))
            }
            Self::ArchonSandboxReplaced { conflict, archon, paths } => {
                let why = format!("its sandbox does not mount {} read-only", paths.join(", "));
                pr(
                    &conflict.repo,
                    conflict.pr_number,
                    "agent",
                    format!("closed the terminal of archon {archon}"),
                    Some(why),
                )
            }
            Self::CommentsMessaged { batch, terminal } => {
                change(&batch.repo, batch_subject(batch), "told", agent_in(terminal), Some(comment_links(batch)))
            }
            Self::CommentSkipped { repo, comment, reason } => {
                let why = match reason {
                    SkipReason::NoWriteAccess => format!("{} lacks write access", comment.author),
                    SkipReason::OwnComment => "the agent's own comment".to_owned(),
                    SkipReason::NotFactoryWork => "not the factory's work".to_owned(),
                    SkipReason::LintReport => "the lint report".to_owned(),
                };
                let subject = match comment.target {
                    CommentTarget::PullRequest(number) => format!("PR {number}"),
                    CommentTarget::Issue(number) => format!("#{number}"),
                };
                change(repo, subject, "comment", "skipped".to_owned(), Some(format!("{why}, {}", comment.url)))
            }
            Self::PullRequestBaseChanged { repo, pr_number, underneath, to, .. } => {
                pr(repo, *pr_number, "base", (*to).to_owned(), Some(format!("PR {underneath} merged")))
            }
            Self::PullRequestMerged { repo, pr_number, method, basis, .. } => {
                let basis = match basis {
                    MergeBasis::ReviewTriage => "review triage passed",
                    MergeBasis::MaintainerApproval => "the maintainer approved",
                };
                pr(repo, *pr_number, "merge", method.as_str().to_owned(), Some(basis.to_owned()))
            }
            Self::BranchUpdated { repo, pr_number, default_branch, default_tip, .. } => {
                pr(repo, *pr_number, "branch", format!("brought {default_branch} in at {default_tip}"), None)
            }
            Self::ReapprovalNotified { repo, pr_number, .. } => {
                pr(repo, *pr_number, "approval", "needed again".to_owned(), Some("the branch was updated".to_owned()))
            }
            Self::TriageRunFailed { repo, run, pr: failed, error, verdict } => {
                let error = error.map(|error| format!("{error}, ")).unwrap_or_default();
                let status = verdict.map(|verdict| format!(", though its status is {}", verdict.describe()));
                let why = format!("{error}{}{}", run.url, status.unwrap_or_default());
                pr(repo, failed.number, "review triage run", "failed".to_owned(), Some(why))
            }
            Self::WorktreeRemoved { repo, branch, reason } => {
                let why = reason.outcome().to_owned();
                change(repo, (*branch).to_owned(), "worktree", "removed".to_owned(), Some(why))
            }
            Self::LintHoldPosted { repo, pr_number, description } => {
                pr(repo, *pr_number, "lints", "put on the board".to_owned(), Some((*description).to_owned()))
            }
            Self::MentionNoticePosted { notice } => {
                let (field, new, why) = ("mention", "heard by no agent".to_owned(), Some(notice.text()));
                match &notice.work {
                    MentionedWork::Issue(repo, issue) => change(repo, issue.to_string(), field, new, why),
                    MentionedWork::PullRequest(repo, number) => pr(repo, *number, field, new, why),
                }
            }
            Self::ProjectPaused { repo, failed_run_url } => {
                let why = format!("default branch CI failed in {failed_run_url}");
                change(repo, "dispatch".to_owned(), "state", "paused".to_owned(), Some(why))
            }
            Self::HarnessRateLimited { harness, cooldown_ends_at, reason } => {
                let until = format!("until {}", local_time(*cooldown_ends_at));
                daemon_change((*harness).to_owned(), "rate limit", until, Some((*reason).to_owned()))
            }
            Self::AeonModelRateLimited { harness, model, cooldown_ends_at, reason } => {
                let until = format!("until {}", local_time(*cooldown_ends_at));
                daemon_change(format!("aeon {harness}/{model}"), "rate limit", until, Some((*reason).to_owned()))
            }
            Self::AeonLaunched { harness, model, effort, .. } => {
                let with = format!("{harness} {model} {effort}").trim_end().to_owned();
                daemon_change("aeon".to_owned(), "state", "launched".to_owned(), Some(with))
            }
            Self::LetterDelivered { repo, terminal, letter } => {
                let (subject, about) = (letter.subject.clone(), Some(letter.about.clone()));
                match repo {
                    Some(repo) => change(repo, subject, "told", agent_in(terminal), about),
                    None => daemon_change(subject, "told", AEON_TERMINAL_NAME.to_owned(), about),
                }
            }
            Self::AeonUnavailable { reason } => daemon_fault("launch aeon".to_owned(), reason),
            Self::WorktreeTeardownFailed { worktree, error } => {
                daemon_fault(format!("tear down {}", worktree.display()), error)
            }
            Self::TerminalCloseFailed { terminal, error } => {
                daemon_fault(format!("close {}", agent_in(&terminal.address)), error)
            }
            Self::CallFailed { repo, call, error } => {
                Recorded::Fault { repo: repo.cloned(), call: (*call).to_owned(), error: error.to_string() }
            }
            Self::ReconcilerSkipped { reconciler, repo, call, error } => {
                Recorded::Fault { repo: repo.cloned(), call: format!("{reconciler}: {call}"), error: error.to_string() }
            }
            Self::SourceFailed { repo, call, error } => {
                Recorded::Fault { repo: Some((*repo).clone()), call: (*call).to_owned(), error: (*error).to_owned() }
            }
        }
    }
}

/// Keeps `line` on one line when an error in it spans several.
fn notice(verb: &'static str, tone: LogTone, line: String) -> Recorded {
    let line = if line.contains('\n') { one_line(&line) } else { line };
    Recorded::LogOnly(Notice { verb, tone, line })
}

fn describe_pass_start(projects: &[RepoId]) -> String {
    if projects.is_empty() {
        return "Pass started with no projects to poll.".to_owned();
    }
    let names: Vec<String> = projects.iter().map(ToString::to_string).collect();
    format!("Pass started, polling {}.", names.join(", "))
}

fn describe_role_without_context(repo: Option<&RepoId>, role: &Role) -> String {
    match repo {
        Some(repo) => format!("{role} agents in {repo} get only the baseline: {}", missing_table_notice(role)),
        None => format!(
            "The {role} gets only the baseline: no project holds the daemon's directory. Add [agents.{role}] to the \
             machine config."
        ),
    }
}

fn change(repo: &RepoId, subject: String, field: &str, new: String, reason: Option<String>) -> Recorded {
    let repo = Some(repo.clone());
    Recorded::Change(ChangeEntry { repo, subject, field: field.to_owned(), old: None, new: Some(new), reason })
}

fn daemon_change(subject: String, field: &str, new: String, reason: Option<String>) -> Recorded {
    Recorded::Change(ChangeEntry { repo: None, subject, field: field.to_owned(), old: None, new: Some(new), reason })
}

fn daemon_fault(call: String, error: &dyn std::fmt::Display) -> Recorded {
    Recorded::Fault { repo: None, call, error: error.to_string() }
}

fn agent_change(
    agent: &LabelledAgent,
    agent_in: &dyn Fn(&str) -> String,
    field: &str,
    event: &str,
    why: String,
) -> Recorded {
    let work = match &agent.work {
        Work::Issue(issue) => issue.clone(),
        Work::PullRequest(number) => format!("PR {number}"),
    };
    let subject = Some(agent_in(&agent.terminal)).filter(|name| name.contains('/')).unwrap_or(work);
    change(&agent.repo, subject, field, event.to_owned(), Some(why))
}

fn stage(transition: &IssueTransition) -> String {
    match transition {
        IssueTransition::Labels { added, removed } if added.is_empty() => format!("removed {}", removed.join(", ")),
        IssueTransition::Labels { added, .. } => added.join(", "),
        IssueTransition::State { to } => to.clone(),
    }
}

fn batch_subject(batch: &CommentBatch) -> String {
    match &batch.work {
        BranchWork::Issue { pull_request: Some(number), .. } | BranchWork::PullRequest(number) => {
            format!("PR {number}")
        }
        BranchWork::Issue { issue, pull_request: None } => issue.to_string(),
    }
}

fn comment_links(batch: &CommentBatch) -> String {
    let links: Vec<&str> = batch.comments.iter().map(|comment| comment.url.as_str()).collect();
    links.join(", ")
}

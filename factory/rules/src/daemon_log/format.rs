use crate::config::TriageOnFail;
use crate::daemon::comment_handover::{CommentBatch, SkipReason};
use crate::daemon::conflict_handover::ConflictRepair;
use crate::daemon::effect::PullRequestEvent;
use crate::daemon::roles::Role;
use crate::daemon::world::{AgentStatusChange, LabelChange, LabelSubject, PrOpened};
use crate::environment::missing_table_notice;
use crate::ports::{ForgeComment, IssueId, IssueTransition, LabelChangeKind, RepoId};
use crate::triage::IssueTriageOutcome;

use super::*;

impl DaemonEvent<'_> {
    /// Returns the event as one line of text, writing each time in it with `local_time` from Unix epoch seconds.
    #[must_use]
    pub fn describe(&self, local_time: &dyn Fn(u64) -> String) -> String {
        self.sentences(local_time).join(" ")
    }

    /// Returns the event's sentences, each on one line. Only a pass end has more than one.
    #[must_use]
    pub fn sentences(&self, local_time: &dyn Fn(u64) -> String) -> Vec<String> {
        let text = match self {
            Self::PassStarted { projects } => describe_pass_start(projects),
            Self::PassFinished { tally, took_secs, next_pass_at, outlook } => {
                return pass_end_sentences(*tally, *took_secs, next_pass_at.map(local_time), outlook);
            }
            Self::PassFailed { took_secs, next_pass_at } => {
                describe_pass_failure(*took_secs, next_pass_at.map(local_time))
            }
            Self::AgentLaunched { repo, issue_id, title, priority, stage, agent } => format!(
                "Launched {}{} \"{title}\" ({}) {}.",
                launch_role(*stage),
                issue_ref(repo, issue_id),
                priority.name().unwrap_or("no priority"),
                describe_agent(agent)
            ),
            Self::SpecHandedOver { repo, issue_id, closed, agent } => {
                let closed = match closed {
                    [] => String::new(),
                    addresses => format!(", closing spec agent terminal {},", addresses.join(", ")),
                };
                format!(
                    "Handed the spec of {}{closed} to an implementing agent {}.",
                    issue_ref(repo, issue_id),
                    describe_agent(agent)
                )
            }
            Self::SpecSubmitted { repo, issue_id, episode, commit } => format!(
                "Spec submitted for {} in claim episode {episode}, written against {commit}.",
                issue_ref(repo, issue_id)
            ),
            Self::SpecBlocked { repo, issue_id, reason } => {
                format!("Spec agent sent {} back to under-specified: {reason}", issue_ref(repo, issue_id))
            }
            Self::IssueResolved { repo, issue_id, episode } => format!(
                "Closed {} as already solved (duplicate) in claim episode {episode}.",
                issue_ref(repo, issue_id)
            ),
            Self::RepairLaunched { repo, pr_number, failed_run_url, agent } => format!(
                "Repairing {repo} pull request #{pr_number}, whose CI failed in {failed_run_url}, {}.",
                describe_agent(agent)
            ),
            Self::RepairMessaged { repo, pr_number, terminal, workflow_name, failed_run_url } => {
                if failed_run_url.is_empty() {
                    format!("Told terminal {terminal} that {workflow_name} failed on {repo} pull request #{pr_number}.")
                } else {
                    format!(
                        "Told terminal {terminal} that {workflow_name} failed on {repo} pull request #{pr_number} in \
                         {failed_run_url}."
                    )
                }
            }
            Self::VerdictHandedOver { repo, pr_number, terminal, verdict } => format!(
                "Told terminal {terminal} that review triage on {repo} pull request #{pr_number} is now {}",
                verdict.describe()
            ),
            Self::MessageHeld { repo, held } => format!(
                "Held a message for terminal {} on {repo}: {}, because {}.",
                held.terminal, held.about, held.reason
            ),
            Self::AgentNudged { notice } => notice.summary(),
            Self::AgentStopped { report } => report.summary(&local_time(report.nudged_at)),
            Self::AgentPausedAtUsageLimit { pause, cooldown_ends_at } => {
                describe_usage_limit_pause(pause, *cooldown_ends_at, local_time)
            }
            Self::TabNotNamed { agent, reason } => {
                format!("Herdr tab of terminal {} ({}) is not named yet: {reason}.", agent.address, agent.name)
            }
            Self::TabNamed { address, name } => format!("Named the Herdr tab of terminal {address} {name}."),
            Self::DependencyGraphRebuilt { repo, drawing } => {
                format!("Rebuilt the {repo} dependency graph at {}.", drawing.display())
            }
            Self::PullRequestBaseChanged { repo, pr_number, underneath, from, to } => format!(
                "Moved {repo} pull request #{pr_number} from {from} onto {to} because pull request #{underneath} under \
                 it merged."
            ),
            Self::StackedBaseMessaged { repo, pr_number, underneath, terminal, merged } => {
                let ended =
                    merged.map_or_else(|| "closed without merging".to_owned(), |sha| format!("merged as {sha}"));
                format!(
                    "Told terminal {terminal} that {repo} pull request #{underneath} under pull request #{pr_number} {ended}."
                )
            }
            Self::CommentsMessaged { batch, terminal } => {
                format!("Handed {} to terminal {terminal}: {}.", describe_batch(batch), batch_links(batch))
            }
            Self::CommentsLaunched { batch, agent } => format!(
                "Handed {} to a new agent {}: {}.",
                describe_batch(batch),
                describe_agent(agent),
                batch_links(batch)
            ),
            Self::CommentSkipped { repo, comment, reason } => describe_skipped_comment(repo, comment, *reason),
            Self::PullRequestMerged { repo, pr_number, head_sha, method, basis, default_branch } => {
                let why = match basis {
                    MergeBasis::ReviewTriage => "because review triage passed on a head built on the tip of".to_owned(),
                    MergeBasis::MaintainerApproval => {
                        "on the maintainer's approval, with no passing review triage on a head built on the tip of"
                            .to_owned()
                    }
                };
                format!(
                    "Merged {repo} pull request #{pr_number} at {head_sha} by {} {why} {default_branch}.",
                    method.as_str()
                )
            }
            Self::BranchUpdated { repo, pr_number, head_sha, default_branch, default_tip } => format!(
                "Brought {default_branch} at {default_tip} into {repo} pull request #{pr_number} at {head_sha} because \
                 the pull request fell behind it. It merges once CI and review triage pass on its new head."
            ),
            Self::MergeDeferred { repo, pr_number, head_sha, step } => format!(
                "Left {repo} pull request #{pr_number} for the next pass because its branch moved past {head_sha} \
                 before the {}.",
                step.describe()
            ),
            Self::BranchUpdateMessaged { notice, terminal } => format!(
                "Told terminal {terminal} that {} came into {} pull request #{}, moving its head from {} to {}.",
                notice.default_branch, notice.repo, notice.pr_number, notice.old_head_sha, notice.new_head_sha
            ),
            Self::ConflictMessaged { conflict, terminal } => {
                format!("Told terminal {terminal} that {}.", describe_conflict(conflict))
            }
            Self::ConflictLaunched { conflict, agent } => {
                format!("Launched an agent {} because {}.", describe_agent(agent), describe_conflict(conflict))
            }
            Self::WorktreeRemoved { worktree, branch, reason, closed } => format!(
                "Removed worktree {} (branch {branch}) because {}, closing {}.",
                worktree.display(),
                reason.describe(),
                describe_closed_list(closed)
            ),
            Self::WorktreeTeardownFailed { worktree, error } => {
                format!("Could not tear down worktree {}: {error}. Removing it anyway.", worktree.display())
            }
            Self::TerminalCloseFailed { terminal, worktree, closed, error } => {
                let already = if closed.is_empty() {
                    String::new()
                } else {
                    format!(" Already closed: {}.", describe_closed_list(closed))
                };
                format!(
                    "Could not close {} in worktree {}: {error}. Leaving the worktree in place.{already}",
                    terminal.describe(),
                    worktree.display()
                )
            }
            Self::IssueClaimed { repo, issue_id, transition } => describe_claim(&issue_ref(repo, issue_id), transition),
            Self::IssueReleased { repo, issue_id, removed } => {
                format!("Released closed {}: removed {}.", issue_ref(repo, issue_id), removed.join(", "))
            }
            Self::IssueMoved { repo, issue_id, pr_number, cause, transition } => {
                describe_move(&issue_ref(repo, issue_id), *pr_number, *cause, transition)
            }
            Self::IssueTriaged { repo, issue_id, outcome, on_fail } => {
                describe_triage(&issue_ref(repo, issue_id), outcome, *on_fail)
            }
            Self::IssueWaiting { repo, issue_id, title, reason } => {
                format!("Waiting: {} \"{title}\": {reason}.", issue_ref(repo, issue_id))
            }
            Self::LaunchWaiting { repo, work, reason } => format!("Waiting: {work} on {repo}: {reason}."),
            Self::ProjectPaused { repo, failed_run_url } => {
                format!(
                    "Paused dispatch, merges, and branch updates in {repo} because its default branch CI failed in {failed_run_url}."
                )
            }
            Self::IssueSkipped { repo, issue_id, marked_ready_by } => format!(
                "Skipped {} because {marked_ready_by}, not the maintainer, moved it to ready.",
                issue_ref(repo, issue_id)
            ),
            Self::IssueStageReverted { repo, issue_id, actor, target } => format!(
                "Reverted {} to {} because {actor}, not the maintainer, moved it to ready.",
                issue_ref(repo, issue_id),
                target.as_str()
            ),
            Self::ReapprovalNotified { repo, pr_number, new_head_sha } => format!(
                "Commented on {repo} pull request #{pr_number} that {} needs a fresh maintainer approval after branch update.",
                short_sha(new_head_sha)
            ),
            Self::HarnessRateLimited { harness, cooldown_ends_at, reason } => {
                format!("Rate-limited {harness} until {}: {reason}", local_time(*cooldown_ends_at))
            }
            Self::BoardEventRelayed { agent, thread, about } => {
                format!("Told agent {agent} about {about} on board thread {thread}.")
            }
            Self::BoardEventUndelivered { agent, thread, about, error } => {
                format!("Could not tell agent {agent} about {about} on board thread {thread}: {error}")
            }
            Self::CallFailed { repo, call, error } => match repo {
                Some(repo) => format!("{call} failed for {repo}: {error}"),
                None => format!("{call} failed: {error}"),
            },
            Self::ReconcilerSkipped { reconciler, repo, call, error } => match repo {
                Some(repo) => format!("Skipping {reconciler} for {repo} this pass: {call} failed: {error}"),
                None => format!("Skipping {reconciler} this pass: {call} failed: {error}"),
            },
            Self::SourceFailed { repo, call, error } => {
                format!("Skipping {repo} ({call}) this pass: {error}")
            }
            Self::LabelChanged { repo, change } => describe_label_change(repo, change),
            Self::IssueUnlisted { repo, issue } => {
                format!("{} is no longer listed among open egregore issues.", issue_key_ref(repo, issue))
            }
            Self::PrOpened { opened } => describe_pr_opened(opened),
            Self::PrHeadMoved { moved } => format!(
                "Pull request #{} moved from {} to {}.",
                moved.pr_number,
                short_sha(&moved.from),
                short_sha(&moved.to)
            ),
            Self::CiChanged { repo, change, previous } => {
                let now = format!(
                    "CI on {repo} pull request #{} at {} is now {}",
                    change.pr_number,
                    short_sha(&change.head_sha),
                    change.current.describe()
                );
                match previous {
                    Some(previous) => format!("{now} (was {}).", previous.describe()),
                    None => format!("{now}."),
                }
            }
            Self::TriageChanged { repo, pr_number, verdict } => {
                format!("Review triage on {repo} pull request #{pr_number} is now {}", verdict.describe())
            }
            Self::AgentStateChanged { change } => describe_agent_change(change),
            Self::TriageRunFailed { repo, run, pr, error, verdict } => {
                describe_failed_triage_run(repo, run, pr, &local_time(run.created_at_epoch_secs), *error, *verdict)
            }
            Self::TriageRunsUnsupported { repo } => {
                format!("{repo} is on GitLab, where the daemon does not report failed triage runs.")
            }
            Self::AeonLaunched { address, harness, model, effort } => {
                let effort_note = if effort.is_empty() { String::new() } else { format!(", effort {effort}") };
                format!("Launched aeon in terminal {address} with {harness}, model {model}{effort_note}.")
            }
            Self::AeonModelRateLimited { harness, model, cooldown_ends_at, reason } => {
                format!("Rate-limited aeon model {harness}/{model} until {}: {reason}", local_time(*cooldown_ends_at))
            }
            Self::AeonPausedAtUsageLimit { pause, cooldown_ends_at } => {
                describe_aeon_pause(pause, *cooldown_ends_at, local_time)
            }
            Self::AeonUnavailable { reason } => format!("Could not launch aeon this pass: {reason}"),
            Self::RoleWithoutContext { repo, role } => describe_role_without_context(*repo, *role),
            Self::AeonWatchPrompted { address, watch } => {
                format!("Sent aeon terminal {address} watch prompt {watch}.")
            }
            Self::SpecReviewRequested { repo, issue_id, episode, terminal } => format!(
                "Asked aeon terminal {terminal} to review the spec of {} (episode {episode}).",
                issue_ref(repo, issue_id)
            ),
            Self::SpecReviewed { repo, issue_id, episode, outcome } => {
                format!("Aeon {} the spec of {} (episode {episode}).", outcome.as_str(), issue_ref(repo, issue_id))
            }
            Self::SpecHandoverBypassedReview { repo, issue_id, bypass } => {
                format!("Handed over {} without aeon spec review ({}).", issue_ref(repo, issue_id), bypass.describe())
            }
            Self::StartupStep { step, outcome } => format!("Startup {step}: {outcome}."),
            Self::StartupWarning { warning } => format!("Startup warning: {warning}"),
            Self::UnknownAgentState { address, state } => format!(
                "Herdr reports terminal {address} in state `{state}`, which egregore does not know, so it counts the \
                 terminal as not busy."
            ),
            Self::ManifestReloaded { repo, manifest } => {
                format!("Reloaded the manifest of {repo} from {}.", manifest.display())
            }
            Self::ManifestRefused { repo, manifest, error } => {
                format!("Kept the last valid manifest of {repo}, because {} is not valid: {error}", manifest.display())
            }
            Self::DaemonPaused => "Daemon paused (not polling). Run `egregore daemon run` to start polling.".to_owned(),
            Self::DaemonResumed => "Daemon polling resumed.".to_owned(),
            Self::PollingStopped { until } => format!(
                "Polling stopped, because every harness with slots is at its usage limit. No agents can start until {}.",
                local_time(*until)
            ),
            Self::PollingRestarted => "Polling started again after a usage limit.".to_owned(),
        };
        vec![one_line(&text)]
    }
}

impl QueueStep {
    const fn describe(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::BranchUpdate => "branch update",
        }
    }
}

impl ClosedTerminal {
    pub(super) fn describe(&self) -> String {
        let stage = self.stage.as_deref().map(|stage| format!("{stage} ")).unwrap_or_default();
        let sigil = self.sigil.as_deref().map(|sigil| format!(" ({sigil})")).unwrap_or_default();
        format!("{stage}agent terminal {}{sigil}", self.address)
    }
}

fn describe_closed_list(closed: &[ClosedTerminal]) -> String {
    match closed {
        [] => "no agent terminals".to_owned(),
        [only] => only.describe(),
        [init @ .., last] => {
            let init: Vec<String> = init.iter().map(ClosedTerminal::describe).collect();
            let separator = if init.len() > 1 { ", and " } else { " and " };
            format!("{}{separator}{}", init.join(", "), last.describe())
        }
    }
}

impl CleanupReason {
    const fn describe(self) -> &'static str {
        match self {
            Self::PullRequestMerged => "its pull request merged",
            Self::PullRequestClosed => "its pull request was closed",
            Self::IssueResolved => "its issue was closed as already solved",
        }
    }
}

fn describe_pass_start(projects: &[RepoId]) -> String {
    if projects.is_empty() {
        return "Pass started with no projects to poll.".to_owned();
    }
    let names: Vec<String> = projects.iter().map(ToString::to_string).collect();
    format!("Pass started, polling {}.", names.join(", "))
}

fn pass_end_sentences(
    tally: PassTally,
    took_secs: u64,
    next_pass_at: Option<String>,
    outlook: &[String],
) -> Vec<String> {
    let PassTally { launched, repaired, cleaned, paused, rate_limited, active } = tally;
    let counts = format!(
        "Pass complete in {took_secs}s: {launched} launched, {repaired} repaired, {cleaned} cleaned, {paused} paused \
         (default branch red), {rate_limited} rate-limited, {active} active."
    );
    let next = next_pass_at.map_or_else(|| "No next pass.".to_owned(), |at| format!("Next pass by {at}."));
    std::iter::once(counts).chain(outlook.iter().cloned()).chain([next]).map(|sentence| one_line(&sentence)).collect()
}

fn describe_pass_failure(took_secs: u64, next_pass_at: Option<String>) -> String {
    let next = next_pass_at.map_or_else(|| "Stopping.".to_owned(), |at| format!("Next pass by {at}."));
    format!("Pass failed in {took_secs}s. {next}")
}

const fn launch_role(stage: AgentStage) -> &'static str {
    match stage {
        AgentStage::Spec => "a spec agent for ",
        AgentStage::Implement | AgentStage::Repair => "",
    }
}

fn describe_agent(agent: &AgentTerminal) -> String {
    let AgentTerminal { address, name, harness, model, effort, branch } = agent;
    format!("in terminal {address} ({name}) with {harness}, model {model}, effort {effort}, on branch {branch}")
}

fn describe_batch(batch: &CommentBatch) -> String {
    let count = match batch.comments.len() {
        1 => "1 comment".to_owned(),
        n => format!("{n} comments"),
    };
    format!("{count} on {} {}", batch.repo, batch.work.describe())
}

fn batch_links(batch: &CommentBatch) -> String {
    let links: Vec<&str> = batch.comments.iter().map(|comment| comment.url.as_str()).collect();
    links.join(", ")
}

fn describe_conflict(conflict: &ConflictRepair) -> String {
    let ConflictRepair { repo, pr_number, default_branch, default_tip, attempt, .. } = conflict;
    format!("{repo} pull request #{pr_number} conflicts with {default_branch} at {default_tip} (attempt {attempt})")
}

fn describe_skipped_comment(repo: &RepoId, comment: &ForgeComment, reason: SkipReason) -> String {
    let skipped = format!("Skipped comment {} on {repo} {}", comment.url, comment.target);
    match reason {
        SkipReason::NoWriteAccess => format!("{skipped} by {}, who lacks write access.", comment.author),
        SkipReason::OwnComment => format!("{skipped} because it is the agent's own comment."),
        SkipReason::NotFactoryWork => format!("{skipped} because its work carries no fingerprint."),
    }
}

fn describe_claim(issue: &str, transition: &IssueTransition) -> String {
    match transition {
        IssueTransition::Labels { removed, added } => {
            format!("Relabelled {issue}: {}.", describe_labels(removed, added))
        }
        IssueTransition::State { to } => format!("Moved {issue} to {to}."),
    }
}

fn describe_move(issue: &str, pr_number: u64, cause: PullRequestEvent, transition: &IssueTransition) -> String {
    let event = match cause {
        PullRequestEvent::ClosedUnmerged => "closed without merging",
        PullRequestEvent::Reopened => "reopened",
        PullRequestEvent::AwaitsReview => "waits for review",
    };
    let because = format!("because pull request #{pr_number} {event}");
    match transition {
        IssueTransition::Labels { removed, added } => {
            format!("Relabelled {issue} {because}: {}.", describe_labels(removed, added))
        }
        IssueTransition::State { to } => format!("Moved {issue} to {to} {because}."),
    }
}

fn describe_triage(issue: &str, outcome: &IssueTriageOutcome, on_fail: TriageOnFail) -> String {
    match outcome {
        IssueTriageOutcome::Ready => format!("Issue triage passed {issue}."),
        IssueTriageOutcome::NotReady(reasons) => {
            let reasons = one_line(&reasons.join("; "));
            if on_fail.is_silent() {
                format!("Issue triage failed {issue} and changed nothing on it: {reasons}.")
            } else if on_fail.moves() {
                format!("Issue triage sent {issue} back to the maintainer: {reasons}.")
            } else {
                format!("Issue triage held {issue} where it is and commented: {reasons}.")
            }
        }
    }
}

fn describe_labels(removed: &[String], added: &[String]) -> String {
    let removed = format!("removed {}", removed.join(", "));
    if added.is_empty() { removed } else { format!("{removed}, added {}", added.join(", ")) }
}

/// Joins a GitHub or GitLab number to its repository as `owner/repo#12`, and a Linear identifier as `owner/repo OPS-7`.
fn issue_ref(repo: &RepoId, issue_id: &IssueId) -> String {
    issue_key_ref(repo, &issue_id.to_string())
}

/// Joins an issue's display form to its repository the way [`issue_ref`] does: only GitHub and GitLab forms start with
/// `#`.
fn issue_key_ref(repo: &RepoId, issue: &str) -> String {
    if issue.starts_with('#') { format!("{repo}{issue}") } else { format!("{repo} {issue}") }
}

fn describe_label_change(repo: &RepoId, change: &LabelChange) -> String {
    let subject = match &change.subject {
        LabelSubject::Issue(issue_id) => issue_ref(repo, issue_id),
        LabelSubject::PullRequest(number) => format!("{repo} pull request #{number}"),
    };
    let verb = match change.change {
        LabelChangeKind::Added => "added",
        LabelChangeKind::Removed => "removed",
    };
    let actor = change.actor.as_ref().map_or_else(String::new, |actor| format!(" by {actor}"));
    format!("{subject}: {} {verb}{actor}.", change.label)
}

fn describe_agent_change(change: &AgentStatusChange) -> String {
    let context: Vec<&str> = [change.stage.as_deref(), change.work.as_deref()].into_iter().flatten().collect();
    let context = if context.is_empty() { String::new() } else { format!(" ({})", context.join(", ")) };
    let agent = format!("Agent in terminal {}{context}", change.address);
    match (change.state.as_str(), change.message.as_deref()) {
        ("idle", _) => format!("{agent} went idle."),
        ("done", _) => format!("{agent} is done."),
        ("error", Some(message)) => format!("{agent} hit an error: {message}"),
        ("error", None) => format!("{agent} hit an error."),
        (state, _) => format!("{agent} is now {state}."),
    }
}

fn describe_aeon_pause(pause: &AeonPause, cooldown_ends_at: u64, local_time: &dyn Fn(u64) -> String) -> String {
    let until = local_time(cooldown_ends_at);
    let terminal = &pause.terminal;
    match (&pause.harness, pause.limit.resets_at) {
        (Some(harness), Some(_)) => {
            format!("Aeon in terminal {terminal} is paused at {harness}'s usage limit until {until}.")
        }
        (Some(harness), None) => format!(
            "Aeon in terminal {terminal} is paused at {harness}'s usage limit and shows no reset time, so {harness} \
             cools down until {until}."
        ),
        (None, _) => format!(
            "Aeon in terminal {terminal} is paused at its usage limit until {until}. Its harness is unknown, so none \
             cools down."
        ),
    }
}

fn describe_usage_limit_pause(
    pause: &UsageLimitPause,
    cooldown_ends_at: u64,
    local_time: &dyn Fn(u64) -> String,
) -> String {
    let agent = &pause.agent;
    let paused = format!(
        "Agent in terminal {} ({}, {}) is paused at {}'s usage limit",
        agent.terminal,
        agent.stage.as_str(),
        agent.work,
        agent.harness
    );
    match pause.limit.resets_at {
        Some(at) => format!("{paused} until {}.", local_time(at)),
        None => format!(
            "{paused} and shows no reset time, so {} cools down until {}.",
            agent.harness,
            local_time(cooldown_ends_at)
        ),
    }
}

fn describe_failed_triage_run(
    repo: &RepoId,
    run: &FailedTriageRun,
    pr: &OpenPullRequest,
    created_at: &str,
    error: Option<&str>,
    verdict: Option<&StatusVerdict>,
) -> String {
    let failed =
        format!("Review triage on {repo} pull request #{} failed in {} (created {created_at})", pr.number, run.url);
    let failed = match error {
        Some(error) => format!("{failed}: {}", one_line(error)),
        None => failed,
    };
    let stop = if failed.ends_with('.') { "" } else { "." };
    match verdict {
        Some(verdict) => format!(
            "{failed}{stop} The Review triage status on this head ({}) may not have taken full effect.",
            verdict.describe()
        ),
        None => format!("{failed}{stop}"),
    }
}

fn describe_pr_opened(opened: &PrOpened) -> String {
    let PrOpened { pr_number, head_ref, head_sha, issue } = opened;
    let head = short_sha(head_sha);
    match issue {
        Some(issue) => format!("Pull request #{pr_number} ({head_ref}) opened at {head} for #{issue}."),
        None => format!("Pull request #{pr_number} ({head_ref}) opened at {head}."),
    }
}

fn short_sha(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

fn describe_role_without_context(repo: Option<&RepoId>, role: Role) -> String {
    match repo {
        Some(repo) => format!("{role} agents in {repo} get only the baseline: {}", missing_table_notice(role)),
        None => format!(
            "The {role} gets only the baseline: no project holds the daemon's directory. Add [agents.{role}] to the \
             machine config."
        ),
    }
}

/// Keeps one event per line when an error or a harness reason spans several.
fn one_line(text: &str) -> String {
    text.lines().map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join(" ")
}

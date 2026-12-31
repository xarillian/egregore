//! What the stall watch tells a stalled agent, the daemon log, the issue, and `egregore status`.

use std::num::NonZeroU32;

use egregore_contracts::time::rfc3339_utc;

use super::{LabelledAgent, Observation, Stall, StallNotice, StallReport, StalledWork, Work};
use crate::ports::{AgentStage, OpenPullRequest, SessionStall, StallQuestion, StallRecord, StalledRun, StatusVerdict};
use crate::template::fill;
use crate::text::one_line;

/// Longest command or status, in characters, that a nudge, report, log line, or status line shows.
const SHOWN_CHARS: usize = 80;
/// Most characters of an agent's last message that the ledger keeps. The message goes into the command line of the next
/// agent, and Linux takes at most 128 KiB in one argument.
const MAX_MESSAGE_CHARS: usize = 8_000;

const NUDGE: &str = include_str!("prompts/nudge.md").trim_ascii_end();
const RESUME: &str = include_str!("prompts/resume.md").trim_ascii_end();
const NUDGE_NO_SPEC: &str = include_str!("prompts/nudge_no_spec.md").trim_ascii_end();
const NUDGE_NO_PULL_REQUEST: &str = include_str!("prompts/nudge_no_pull_request.md").trim_ascii_end();
const NUDGE_NO_REPORT: &str = include_str!("prompts/nudge_no_report.md").trim_ascii_end();
const NUDGE_RED_CI: &str = include_str!("prompts/nudge_red_ci.md").trim_ascii_end();
const NUDGE_SAME_STATUS: &str = include_str!("prompts/nudge_same_status.md").trim_ascii_end();

impl StallNotice {
    /// Returns the one-line nudge sent to the agent: its stage, what the daemon saw, its next step, and when the
    /// daemon stops it.
    #[must_use]
    pub fn nudge_message(&self) -> String {
        let Self { observation, stall, window_minutes } = self;
        fill(
            NUDGE,
            &[
                ("role", role(observation.agent.stage)),
                ("work", &work_ref(&observation.agent)),
                ("window_minutes", &window_minutes.to_string()),
                ("next_step", &next_step(observation, stall)),
                ("stall", &stall.describe(observation)),
                ("last_seen", &last_seen(observation, stall)),
            ],
        )
    }
}

impl StallReport {
    /// Returns the stall as the ledger keeps it, with the `last_message` the agent wrote.
    #[must_use]
    pub fn record(&self, last_message: Option<String>) -> StallRecord {
        let Self { observation, stall, .. } = self;
        let pull_request = observation.branch.as_ref().and_then(|branch| branch.pull_request.as_ref());
        let head =
            pull_request.map(|pr| &pr.head_sha).or_else(|| observation.branch.as_ref().map(|branch| &branch.head));
        StallRecord {
            reason: stall.describe(observation),
            next_step: next_step(observation, stall),
            report: self.report(),
            last_message: last_message.map(cut_message),
            head_sha: head.cloned(),
        }
    }

    /// Returns what the daemon saw of the agent and its branch as a Markdown list.
    #[must_use]
    pub fn report(&self) -> String {
        let Self { observation, stall, nudged_at } = self;
        let status =
            observation.status_message.as_deref().map_or_else(|| "none".to_owned(), |m| format!("\"{}\"", shorten(m)));
        let foreground =
            observation.foreground.as_deref().map_or_else(|| "none".to_owned(), |c| format!("`{}`", shorten(c)));
        let nudge_lead = format_duration(observation.observed_at.saturating_sub(*nudged_at));
        format!(
            "- **Stage:** {}\n\
             - **Stall:** {}\n\
             - **Last status message:** {status}\n\
             - **Foreground command:** {foreground}\n\
             - **Nudge:** sent {nudge_lead} before the stop\n\
             - **Last commit:** {}\n\
             - **Pull request:** {}",
            observation.agent.stage.as_str(),
            stall.describe(observation),
            branch_head(observation).unwrap_or_else(|| "none, no checkout".to_owned()),
            open_pull_request(observation).unwrap_or_else(|| "none".to_owned()),
        )
    }
}

/// Returns the message with which the session of `stalled` goes on: why the daemon closed its terminal, its next step,
/// and what its next stall does under `limit`, the `max_session_stalls` of the machine.
#[must_use]
pub fn resume_message(stalled: &StalledRun, limit: NonZeroU32) -> String {
    let next = u32::try_from(stalled.session_stalls.len()).unwrap_or(u32::MAX).saturating_add(1);
    let next_stall = if next >= limit.get() {
        "stops it and asks the operator how the work goes on"
    } else {
        "closes its terminal and resumes the session again"
    };
    fill(
        RESUME,
        &[("stall", &stalled.stall.reason), ("next_step", &stalled.stall.next_step), ("next_stall", next_stall)],
    )
}

/// Returns the Markdown comment the daemon leaves on the issue of `stalled` when the operator sends it back with `note`.
#[must_use]
pub fn send_back_comment(stalled: &StalledRun, note: &str) -> String {
    let note = if note.is_empty() { String::new() } else { format!("The operator wrote:\n\n{}\n\n", quote(note)) };
    format!(
        "Egregore stopped the {} on this issue because it kept stalling, and the operator sent the issue back.\n\n{}\n\n\
         {note}The issue is no longer claimed. It goes back to an agent once the maintainer marks it ready again.",
        role(stalled.run.stage),
        stalled.stall.report,
    )
}

/// Returns what a new agent gets to know of `stalled`: each stall of its session, why the session does not go on, and the
/// last message the agent wrote.
#[must_use]
pub fn earlier_agent_report(stalled: &StalledRun) -> String {
    let failure = stalled.resume_failure.as_ref();
    let failure =
        failure.map_or_else(String::new, |why| format!("\n\nThe session could not be resumed: {}.", one_line(why)));
    format!("{}{failure}\n\n{}", stall_list(stalled), last_words(stalled))
}

/// Returns the question that puts the work of `stalled` to the operator, with what each answer does.
pub(crate) fn stall_question(stalled: &StalledRun, work: StalledWork<'_>) -> StallQuestion {
    let StalledRun { run, session_stalls, unanswered_replacements, .. } = stalled;
    let agent = LabelledAgent::of_run(run);
    let what = if session_stalls.len() >= *unanswered_replacements {
        format!("The {} stalled {} in the same session.", role(run.stage), times(session_stalls.len()))
    } else {
        format!("{unanswered_replacements} agents in a row stalled on this work, and no session of theirs could go on.")
    };
    let (subject, second) = match work {
        StalledWork::Issue(_) => (
            "issue",
            "`Send it back` releases the issue, with this report and your note as a comment on it. It goes to an agent \
             again once you mark it ready.",
        ),
        StalledWork::PullRequest(_) => (
            "pull request",
            "`Leave it to me` keeps every agent off the pull request until its head changes or someone comments.",
        ),
    };
    StallQuestion {
        repo: run.repo.clone(),
        work: work.at_stage(run.stage),
        title: format!("Stalled agent on {}: {}", work_ref(&agent), work.title()),
        body: format!(
            "{what} Either the {subject} is not defined well enough, or the agent does not work as it should. No agent \
             works on it until you answer, and new comments on it wait too.\n\n\
             {}\n\n{}\n\n**When the daemon stopped it:**\n\n{}\n\n\
             **Answers:**\n\n\
             - `Start a new agent` continues from the branch and the uncommitted changes. The agent reads your note.\n\
             - {second} An answer in your own words does the same.",
            stall_list(stalled),
            last_words(stalled),
            stalled.stall.report,
        ),
    }
}

/// Lists the time and the reason of each stall of the session of `stalled`.
fn stall_list(stalled: &StalledRun) -> String {
    let line = |stall: &SessionStall| {
        let at = rfc3339_utc(stall.at).unwrap_or_else(|_| stall.at.to_string());
        format!("- {at}: {}", stall.reason)
    };
    let stalls: Vec<String> = stalled.session_stalls.iter().map(line).collect();
    format!("**Stalls:**\n\n{}", stalls.join("\n"))
}

/// Quotes the last message of the agent in `stalled`, or its last status where no message could be read.
fn last_words(stalled: &StalledRun) -> String {
    match (&stalled.stall.last_message, &stalled.run.status_message) {
        (Some(message), _) => format!("**The agent's last message:**\n\n{}", quote(message)),
        (None, Some(status)) => {
            format!("The agent's last message could not be read. Its last status was \"{}\".", shorten(status))
        }
        (None, None) => "The agent's last message could not be read.".to_owned(),
    }
}

fn quote(text: &str) -> String {
    let lines: Vec<String> = text.trim().lines().map(|line| format!("> {line}").trim_end().to_owned()).collect();
    lines.join("\n")
}

fn times(count: usize) -> String {
    if count == 1 { "once".to_owned() } else { format!("{count} times") }
}

impl Stall {
    /// Describes the stall as the daemon saw it, such as `idle 31m with no open pull request`. When memory pressure held
    /// the agent back, it adds the time that the duration leaves out.
    #[must_use]
    pub fn describe(&self, observation: &Observation) -> String {
        let seen = self.describe_quiet_time(observation);
        match observation.held_back_secs_since(observation.quiet_since) {
            0 => seen,
            held_back => format!("{seen}, not counting {} of memory pressure", format_duration(held_back)),
        }
    }

    fn describe_quiet_time(&self, observation: &Observation) -> String {
        let state = if observation.state.is_empty() { "stopped" } else { observation.state.as_str() };
        let quiet = format_duration(observation.quiet_secs());
        match self {
            Self::NoSpec { episode } => format!("{state} {quiet} with no spec submitted for claim episode {episode}"),
            Self::DeniedSpec { revision, .. } => {
                format!("{state} {quiet} with no new spec since revision {revision} was denied")
            }
            Self::NoPullRequest => format!("{state} {quiet} with no open pull request"),
            Self::NoReport { number } => format!("{state} {quiet} with no report for review {number}"),
            Self::RedCi { pr_number, head_sha } => {
                format!("{state} {quiet} while CI still fails on pull request #{pr_number} at {head_sha}")
            }
            Self::SameStatus => {
                let status = observation.status_message.as_deref().map_or_else(
                    || "with no status message".to_owned(),
                    |m| format!("on the same status \"{}\"", shorten(m)),
                );
                let foreground =
                    observation.foreground.as_deref().map(|c| format!(" in {}", shorten(c))).unwrap_or_default();
                format!("{state} {quiet} {status}{foreground}")
            }
        }
    }
}

/// Returns `text` on one line, cut to about 80 characters with `…` when it is longer.
#[must_use]
pub fn shorten(text: &str) -> String {
    let line = one_line(text);
    if line.chars().count() <= SHOWN_CHARS {
        return line;
    }
    let mut cut: String = line.chars().take(SHOWN_CHARS - 1).collect();
    cut.push('…');
    cut
}

/// Returns the end of an agent's `message` when it is longer than [`MAX_MESSAGE_CHARS`], and says so.
fn cut_message(message: String) -> String {
    let excess = message.chars().count().saturating_sub(MAX_MESSAGE_CHARS);
    if excess == 0 {
        return message;
    }
    let end: String = message.chars().skip(excess).collect();
    format!("[The first {excess} characters are left out.]\n\n{end}")
}

/// Formats `secs` as the largest two units that matter: `45s`, `31m`, `2h5m`, or `3d4h`.
#[must_use]
pub fn format_duration(secs: u64) -> String {
    let (days, hours, minutes) = (secs / 86_400, secs % 86_400 / 3600, secs % 3600 / 60);
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{secs}s"),
        (0, 0, m) => format!("{m}m"),
        (0, h, m) => format!("{h}h{m}m"),
        (d, h, _) => format!("{d}d{h}h"),
    }
}

/// Describes a pull request's head CI, `Review triage` verdict, and `Lints` status when one is posted, such as
/// `CI passed, review triage success: Pass, Lints success: Lints pass`.
#[must_use]
pub fn pull_request_state(pr: &OpenPullRequest) -> String {
    let triage = pr.review_triage.as_ref().map_or_else(|| "not posted".to_owned(), StatusVerdict::describe);
    let lints = pr.lints.as_ref().map_or_else(String::new, |status| format!(", Lints {}", status.verdict.describe()));
    format!("CI {}, review triage {triage}{lints}", pr.ci.describe())
}

const fn role(stage: AgentStage) -> &'static str {
    match stage {
        AgentStage::Spec => "spec agent",
        AgentStage::Implement => "implementing agent",
        AgentStage::Review => "reviewer",
        AgentStage::Repair => "CI repair agent",
    }
}

/// Joins the agent's work to its repository as `acme/app#21`, `acme/app OPS-7`, or `acme/app pull request #47`.
fn work_ref(agent: &LabelledAgent) -> String {
    match &agent.work {
        Work::Issue(issue) if issue.starts_with('#') => format!("{}{issue}", agent.repo),
        work @ (Work::Issue(_) | Work::PullRequest(_)) => format!("{} {work}", agent.repo),
    }
}

/// Names a resting agent's last status message and foreground command, which a working agent's stall already names.
fn last_seen(observation: &Observation, stall: &Stall) -> String {
    if *stall == Stall::SameStatus {
        return String::new();
    }
    let status = observation.status_message.as_deref().map(|m| format!(", last status \"{}\"", shorten(m)));
    let foreground = observation.foreground.as_deref().map(|c| format!(", foreground {}", shorten(c)));
    format!("{}{}", status.unwrap_or_default(), foreground.unwrap_or_default())
}

fn next_step(observation: &Observation, stall: &Stall) -> String {
    match stall {
        Stall::NoSpec { .. } | Stall::DeniedSpec { .. } => fill(NUDGE_NO_SPEC, &[("issue", issue_arg(observation))]),
        Stall::NoReport { .. } => fill(NUDGE_NO_REPORT, &[("issue", issue_arg(observation))]),
        Stall::NoPullRequest => NUDGE_NO_PULL_REQUEST.to_owned(),
        Stall::RedCi { head_sha, .. } => {
            let branch = observation
                .branch
                .as_ref()
                .map_or_else(|| "the pull request's branch".to_owned(), |b| format!("`{}`", b.name));
            fill(NUDGE_RED_CI, &[("head_sha", head_sha), ("branch", &branch)])
        }
        Stall::SameStatus => NUDGE_SAME_STATUS.to_owned(),
    }
}

/// Returns the agent's issue as a command takes it, or an empty string for an agent on a pull request.
fn issue_arg(observation: &Observation) -> &str {
    match &observation.agent.work {
        Work::Issue(issue) => issue.trim_start_matches('#'),
        Work::PullRequest(_) => "",
    }
}

/// Returns the agent's last commit and branch, such as `abc123 on egregore/issue-21`.
fn branch_head(observation: &Observation) -> Option<String> {
    observation.branch.as_ref().map(|branch| format!("{} on {}", branch.head, branch.name))
}

/// Returns the open pull request on the agent's branch with its CI and review triage state.
fn open_pull_request(observation: &Observation) -> Option<String> {
    let pr = observation.branch.as_ref()?.pull_request.as_ref()?;
    Some(format!("#{}, {}", pr.number, pull_request_state(pr)))
}

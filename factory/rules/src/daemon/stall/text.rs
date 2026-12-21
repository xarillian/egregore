//! What the stall watch tells a stalled agent, the daemon log, the issue, and `egregore status`.

use super::{LabelledAgent, Observation, Stall, StallNotice, StallReport, Work};
use crate::ports::{AgentStage, HeadCi, StatusVerdict};
use crate::template::fill;

/// Longest command or status, in characters, that a nudge, report, log line, or status line shows.
const SHOWN_CHARS: usize = 80;

const NUDGE: &str = include_str!("prompts/nudge.md").trim_ascii_end();
const NUDGE_NO_SPEC: &str = include_str!("prompts/nudge_no_spec.md").trim_ascii_end();
const NUDGE_NO_PULL_REQUEST: &str = include_str!("prompts/nudge_no_pull_request.md").trim_ascii_end();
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

    /// Returns the daemon log line for the nudge.
    #[must_use]
    pub fn summary(&self) -> String {
        let Self { observation, stall, .. } = self;
        format!(
            "Nudged {} {} on {}: {}.",
            role(observation.agent.stage),
            observation.agent.terminal,
            work_ref(&observation.agent),
            stall.describe(observation)
        )
    }
}

impl StallReport {
    /// Returns the daemon log line for the stop, naming the nudge time as `nudged_at` gives it.
    #[must_use]
    pub fn summary(&self, nudged_at: &str) -> String {
        let Self { observation, stall, .. } = self;
        let released = if observation.claimed_issue().is_some() { " and released the issue" } else { "" };
        format!(
            "Stopped {} {} on {}{released}: {}, nudged at {nudged_at}; {}; {}.",
            role(observation.agent.stage),
            observation.agent.terminal,
            work_ref(&observation.agent),
            stall.describe(observation),
            branch_head(observation).map_or_else(|| "no checkout".to_owned(), |head| format!("last commit {head}")),
            open_pull_request(observation)
                .map_or_else(|| "no pull request".to_owned(), |pr| format!("pull request {pr}")),
        )
    }

    /// Returns the Markdown comment the daemon leaves on the issue it releases.
    #[must_use]
    pub fn issue_comment(&self) -> String {
        let Self { observation, stall, nudged_at } = self;
        let status =
            observation.status_message.as_deref().map_or_else(|| "none".to_owned(), |m| format!("\"{}\"", shorten(m)));
        let foreground =
            observation.foreground.as_deref().map_or_else(|| "none".to_owned(), |c| format!("`{}`", shorten(c)));
        let nudge_lead = format_duration(observation.observed_at.saturating_sub(*nudged_at));
        format!(
            "Egregore stopped the {} on this issue: it stalled, and a nudge did not get it moving.\n\n\
             - **Stage:** {}\n\
             - **Stall:** {}\n\
             - **Last status message:** {status}\n\
             - **Foreground command:** {foreground}\n\
             - **Nudge:** sent {nudge_lead} before the stop\n\
             - **Last commit:** {}\n\
             - **Pull request:** {}\n\n\
             The issue is no longer claimed. It goes back to an agent once the maintainer marks it ready again.",
            role(observation.agent.stage),
            observation.agent.stage.as_str(),
            stall.describe(observation),
            branch_head(observation).unwrap_or_else(|| "none, no checkout".to_owned()),
            open_pull_request(observation).unwrap_or_else(|| "none".to_owned()),
        )
    }
}

impl Stall {
    /// Describes the stall as the daemon saw it, such as `idle 31m with no open pull request`.
    #[must_use]
    pub fn describe(&self, observation: &Observation) -> String {
        let state = if observation.state.is_empty() { "stopped" } else { observation.state.as_str() };
        let quiet = format_duration(observation.quiet_secs());
        match self {
            Self::NoSpec { episode } => format!("{state} {quiet} with no spec submitted for claim episode {episode}"),
            Self::NoPullRequest => format!("{state} {quiet} with no open pull request"),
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
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= SHOWN_CHARS {
        return line;
    }
    let mut cut: String = line.chars().take(SHOWN_CHARS - 1).collect();
    cut.push('…');
    cut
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

/// Describes a pull request's head CI and `Review triage` verdict, such as `CI passed, review triage success: Pass`.
#[must_use]
pub fn pull_request_state(ci: &HeadCi, review_triage: Option<&StatusVerdict>) -> String {
    let triage = review_triage.map_or_else(|| "not posted".to_owned(), StatusVerdict::describe);
    format!("CI {}, review triage {triage}", ci.describe())
}

const fn role(stage: AgentStage) -> &'static str {
    match stage {
        AgentStage::Spec => "spec agent",
        AgentStage::Implement => "implementing agent",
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
        Stall::NoSpec { .. } => {
            let issue = match &observation.agent.work {
                Work::Issue(issue) => issue.trim_start_matches('#'),
                Work::PullRequest(_) => "",
            };
            fill(NUDGE_NO_SPEC, &[("issue", issue)])
        }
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

/// Returns the agent's last commit and branch, such as `abc123 on egregore/issue-21`.
fn branch_head(observation: &Observation) -> Option<String> {
    observation.branch.as_ref().map(|branch| format!("{} on {}", branch.head, branch.name))
}

/// Returns the open pull request on the agent's branch with its CI and review triage state.
fn open_pull_request(observation: &Observation) -> Option<String> {
    let pr = observation.branch.as_ref()?.pull_request.as_ref()?;
    Some(format!("#{}, {}", pr.number, pull_request_state(&pr.ci, pr.review_triage.as_ref())))
}

//! What mods read of the daemon, with `daemon()`, `archons()`, `inbox()`, `thread(id)`, `waitingAnswers()`, `work()`,
//! `workItem(id)`, `graph(project)`, `mergedPullRequests(count)`, `workForOperator()`, `issueChanges()`,
//! `pullRequestChanges()`, `mentionNames()`, and `usage()`, and what they have it do, with `reply`, `answer`, `react`, `removeReaction`, `remind`, `removeReminder`,
//! `reactToWork`, `removeWorkReaction`, `undo`, `sendAgain`, `recordEngagement`, `setDaemon`, `wakeArchon`,
//! `openArchonTerminal`, `messageArchon`, `dismissMail`, `start`, `pause`, `resume`, `hold`, `release`, `addToQueue`,
//! `removeFromQueue`, `bringBackRemoved`, `approvePullRequest`, and `sendBackPullRequest`.
//! `queryMetrics`, `pickupChoices`, `countPassingPickup`, and `issuesOutsideQueue` read too, but resolve once like an
//! action, because no mod reads the same question again and again.
use crate::mods::to_host;
use egregore_contracts::{issue_control::IssueActionKind, pull_request_control::PullRequestAction};
use herdr_shell::HostValue;
use serde_json::{Value, json};

#[cfg(unix)]
mod actions;
#[cfg(all(test, unix))]
pub(crate) mod fake;
#[cfg(unix)]
mod json;
#[cfg_attr(not(unix), path = "daemon/unsupported.rs")]
mod last_reads;
#[cfg(unix)]
mod reader;

#[cfg(unix)]
pub(crate) use actions::rejection;
#[cfg(unix)]
pub(crate) use last_reads::{Failure, Update, is_polling, store};
pub(crate) use last_reads::{last, perform, want};
#[cfg(all(test, unix))]
pub(crate) use reader::rounds;
#[cfg(unix)]
pub(crate) use reader::{NOT_RUNNING, Socket};

/// What a mod has the daemon do, with the arguments it gave.
#[derive(Debug)]
pub(crate) enum Act {
    Reply { thread: String, body: String, parent: Option<String> },
    Answer { attachment: String, answer: Value },
    React { target: Value, reaction: String },
    RemoveReaction { thread: String, reaction: String },
    Remind { thread: String, when: String },
    RemoveReminder { thread: String },
    ReactToWork { work: Value, reaction: String },
    RemoveWorkReaction { work: String, reaction: String },
    Undo { id: String },
    SendAgain { id: String },
    RecordEngagement { events: Value },
    SetDaemon { state: String },
    WakeArchon { name: String },
    OpenArchonTerminal { name: String },
    MessageArchon { name: String, text: String },
    DismissMail { name: String, item: String },
    QueryMetrics { sql: String, since: Option<String>, project: Option<String> },
    StartIssue { id: String, options: Value },
    ChangeIssue { id: String, action: IssueActionKind },
    BringBackRemoved { project: String },
    ChangePullRequest { work: Value, action: PullRequestAction },
    IssuesOutsideQueue { query: String },
    PickupChoices { project: String },
    CountPassingPickup { project: String, pickup: Value },
}

impl Act {
    /// Returns why `egregore-ui check` rejects the act.
    pub(crate) fn refused_in_check(&self) -> &'static str {
        match self {
            Self::QueryMetrics { .. }
            | Self::PickupChoices { .. }
            | Self::CountPassingPickup { .. }
            | Self::IssuesOutsideQueue { .. } => "A check reads nothing from the daemon.",
            _ => "A check changes nothing in the daemon or on the board.",
        }
    }
}

/// Gets what the function of an [`Act`] resolves with, or why it rejects.
pub(crate) type Outcome = async_channel::Receiver<Result<Value, String>>;

/// Returns the outcome of an action that goes nowhere, for `reason`.
pub(crate) fn rejected(reason: impl Into<String>) -> Outcome {
    let (answer, outcome) = async_channel::bounded(1);
    // The new channel has room, and `outcome` keeps it open.
    drop(answer.try_send(Err(reason.into())));
    outcome
}

/// One function mods read the daemon with, and what it was asked for.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Key {
    State,
    Archons,
    // The reader reads the board's keys in this order, so that no other read delays the undo bar.
    Waiting,
    Inbox,
    Thread(String),
    Work,
    /// The work item of the issue with this id.
    WorkItem(String),
    /// The dependency graph of this project.
    Graph(String),
    /// This many of the newest merged pull requests.
    Merged(u32),
    ForOperator,
    IssueChanges,
    PullRequestChanges,
    MentionNames,
    Usage,
}

impl Key {
    /// Returns how many merged pull requests the key wants, or `None` for another key.
    fn merged_count(&self) -> Option<u32> {
        match self {
            Self::Merged(count) => Some(*count),
            _ => None,
        }
    }

    /// Returns the name of the mod function.
    pub(crate) fn function(&self) -> &'static str {
        match self {
            Self::State => "daemon",
            Self::Archons => "archons",
            Self::Inbox => "inbox",
            Self::Thread(_) => "thread",
            Self::Waiting => "waitingAnswers",
            Self::Work => "work",
            Self::WorkItem(_) => "workItem",
            Self::Graph(_) => "graph",
            Self::Merged(_) => "mergedPullRequests",
            Self::ForOperator => "workForOperator",
            Self::IssueChanges => "issueChanges",
            Self::PullRequestChanges => "pullRequestChanges",
            Self::MentionNames => "mentionNames",
            Self::Usage => "usage",
        }
    }

    /// Returns the field that holds what the daemon answered, or `None` when the answer is an object whose fields stand
    /// beside `running` and `error`.
    fn field(&self) -> Option<&'static str> {
        match self {
            Self::State | Self::Archons => None,
            Self::Inbox => Some("threads"),
            Self::Thread(_) => Some("thread"),
            Self::Waiting => Some("answers"),
            Self::Work => Some("issues"),
            Self::WorkItem(_) => Some("item"),
            Self::Graph(_) => Some("graph"),
            Self::Merged(_) => Some("pull_requests"),
            Self::ForOperator => Some("work"),
            Self::IssueChanges | Self::PullRequestChanges => Some("changes"),
            Self::MentionNames => Some("names"),
            Self::Usage => Some("harnesses"),
        }
    }

    /// Returns the answer before the daemon has given one.
    fn empty(&self) -> Value {
        match self {
            Self::State => json!({ "polling": null, "stopping": 0, "stopped": 0, "change": null }),
            Self::Archons => json!({ "archons": [], "changes": [] }),
            Self::Inbox
            | Self::Waiting
            | Self::Work
            | Self::Merged(_)
            | Self::ForOperator
            | Self::IssueChanges
            | Self::PullRequestChanges
            | Self::MentionNames
            | Self::Usage => json!([]),
            Self::Thread(_) | Self::WorkItem(_) | Self::Graph(_) => Value::Null,
        }
    }
}

/// Returns the answer for `key` without a value from the daemon: before the first read, or with why there is none.
pub(crate) fn unavailable(key: &Key, error: Option<&str>) -> HostValue {
    answer(key, HostValue::Bool(false), error, to_host(&key.empty()))
}

/// Returns what `key`'s function gives a mod.
fn answer(key: &Key, running: HostValue, error: Option<&str>, value: HostValue) -> HostValue {
    let error = error.map_or(HostValue::Null, |error| HostValue::Str(error.to_owned()));
    let mut fields = vec![("running".into(), running), ("error".into(), error)];
    match (key.field(), value) {
        (Some(field), value) => fields.push((field.into(), value)),
        (None, HostValue::Object(answered)) => fields.extend(answered),
        // The reader answers a key without a field with an object.
        (None, _) => {}
    }
    HostValue::Object(fields)
}

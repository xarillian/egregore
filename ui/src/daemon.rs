//! What mods read of the daemon: `daemon()`, `inbox()`, `thread(id)`, `work()`, `workItem(id)`, and `graph(project)`.
use crate::mods::to_host;
use herdr_shell::HostValue;
use serde_json::{Value, json};

#[cfg(all(test, unix))]
pub(crate) mod fake;
#[cfg(unix)]
mod json;
#[cfg_attr(not(unix), path = "daemon/unsupported.rs")]
mod last_reads;
#[cfg(unix)]
mod reader;

#[cfg(unix)]
pub(crate) use last_reads::{Failure, Update, store};
pub(crate) use last_reads::{last, want};

/// One function mods read the daemon with, and what it was asked for.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Key {
    State,
    Inbox,
    Thread(String),
    Work,
    /// The work item of the issue with this id.
    WorkItem(String),
    /// The dependency graph of this project.
    Graph(String),
}

impl Key {
    /// Returns the name of the mod function.
    pub(crate) fn function(&self) -> &'static str {
        match self {
            Self::State => "daemon",
            Self::Inbox => "inbox",
            Self::Thread(_) => "thread",
            Self::Work => "work",
            Self::WorkItem(_) => "workItem",
            Self::Graph(_) => "graph",
        }
    }

    /// Returns whether the daemon is read for this key only while a loaded copy asks for it.
    pub(crate) fn is_read_on_request(&self) -> bool {
        !matches!(self, Self::State | Self::Inbox)
    }

    /// Returns the field that holds what the daemon answered.
    fn field(&self) -> &'static str {
        match self {
            Self::State => "polling",
            Self::Inbox => "threads",
            Self::Thread(_) => "thread",
            Self::Work => "issues",
            Self::WorkItem(_) => "item",
            Self::Graph(_) => "graph",
        }
    }

    /// Returns the value of [`Key::field`] before the daemon has answered.
    fn empty(&self) -> Value {
        match self {
            Self::Inbox | Self::Work => json!([]),
            Self::State | Self::Thread(_) | Self::WorkItem(_) | Self::Graph(_) => Value::Null,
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
    HostValue::Object(vec![("running".into(), running), ("error".into(), error), (key.field().into(), value)])
}

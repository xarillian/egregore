//! The last value of each read, on the window's thread.
use super::{Act, Key, Outcome, actions::Action, answer, reader, rejected, unavailable};
use crate::mods::to_host;
use herdr_shell::HostValue;
use serde_json::Value;
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
};

/// Why a read has no value.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Failure {
    /// The daemon answered with this error.
    Refused(String),
    /// No daemon answered, for this reason.
    Unanswered(String),
}

impl Failure {
    pub(crate) fn reason(&self) -> &str {
        match self {
            Self::Refused(reason) | Self::Unanswered(reason) => reason,
        }
    }
}

/// What one read of the daemon found.
pub struct Update {
    pub(super) key: Key,
    pub(super) read: Result<Value, Failure>,
}

struct LastRead {
    /// The value of the last read that had one.
    value: Value,
    /// Why `value` is not current.
    failure: Option<Failure>,
}

#[derive(Default)]
struct Watched {
    reader: Option<Result<reader::Reader, String>>,
    reads: HashMap<Key, LastRead>,
}

impl Watched {
    /// Returns the reader, which the first read or action starts.
    fn reader(&mut self) -> Result<&reader::Reader, &String> {
        self.reader.get_or_insert_with(|| reader::start().inspect_err(|error| tracing::warn!("{error}"))).as_ref()
    }
}

thread_local! {
    static WATCHED: RefCell<Watched> = RefCell::new(Watched::default());
}

/// Returns the last read of `key` as mods get it. Later changes arrive as [`crate::mods::Request::DaemonRead`].
pub(crate) fn last(key: &Key) -> HostValue {
    WATCHED.with_borrow_mut(|watched| {
        if let Err(error) = watched.reader() {
            return unavailable(key, Some(error));
        }
        let Some(read) = watched.reads.get(key) else { return unavailable(key, None) };
        let error = read.failure.as_ref().map(Failure::reason);
        let running = HostValue::Bool(!matches!(read.failure, Some(Failure::Unanswered(_))));
        answer(key, running, error, to_host(&read.value))
    })
}

/// Whether the daemon polls, as far as a mod has read it.
pub(crate) fn is_polling() -> bool {
    WATCHED.with_borrow(|watched| {
        let state = watched.reads.get(&Key::State).filter(|state| state.failure.is_none());
        state.is_some_and(|state| state.value["polling"] == "polling")
    })
}

/// Queues `act` for the daemon, and returns where its answer arrives.
pub(crate) fn perform(act: Act) -> Outcome {
    let (answer, outcome) = async_channel::bounded(1);
    let queued = Action::try_from(act).and_then(|action| {
        WATCHED.with_borrow_mut(|watched| {
            let reader = watched.reader().map_err(Clone::clone)?;
            reader.queue(action, answer)
        })
    });
    match queued {
        Ok(()) => outcome,
        Err(reason) => rejected(reason),
    }
}

/// Reads `keys`, and nothing else, from now on. Does nothing before a mod has read the daemon.
pub(crate) fn want(keys: BTreeSet<Key>) {
    WATCHED.with_borrow(|watched| {
        if let Some(Ok(reader)) = &watched.reader {
            // Wake the reader for a new key only: it can drop one at its next read.
            reader.wanted.send_if_modified(|current| {
                let added = !keys.is_subset(current);
                *current = keys;
                added
            });
        }
    });
}

/// Keeps what a read found, and returns the name of the function whose answer changed: the reader sends no other read.
pub(crate) fn store(Update { key, read }: Update) -> &'static str {
    WATCHED.with_borrow_mut(|watched| {
        let (value, failure) = match read {
            Ok(value) => (value, None),
            Err(failure) => {
                (watched.reads.get(&key).map_or_else(|| key.empty(), |last| last.value.clone()), Some(failure))
            }
        };
        let function = key.function();
        watched.reads.insert(key, LastRead { value, failure });
        function
    })
}

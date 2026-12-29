//! The last value of each read, on the window's thread.
use super::{Key, answer, reader, unavailable};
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
    reader: Option<Result<reader::Wanted, String>>,
    reads: HashMap<Key, LastRead>,
}

thread_local! {
    static WATCHED: RefCell<Watched> = RefCell::new(Watched::default());
}

/// Returns the last read of `key` as mods get it. Later changes arrive as [`crate::mods::Request::DaemonRead`].
pub(crate) fn last(key: &Key) -> HostValue {
    WATCHED.with_borrow_mut(|watched| {
        // The first read starts the reader.
        let reader =
            watched.reader.get_or_insert_with(|| reader::start().inspect_err(|error| tracing::warn!("{error}")));
        if let Err(error) = reader {
            return unavailable(key, Some(error));
        }
        let Some(read) = watched.reads.get(key) else { return unavailable(key, None) };
        let error = read.failure.as_ref().map(|(Failure::Refused(error) | Failure::Unanswered(error))| error.as_str());
        let running = HostValue::Bool(!matches!(read.failure, Some(Failure::Unanswered(_))));
        answer(key, running, error, to_host(&read.value))
    })
}

/// Reads what `keys` name of the keys read on request, and no others of them, from now on. Does nothing before a mod
/// has read the daemon.
pub(crate) fn want(keys: BTreeSet<Key>) {
    WATCHED.with_borrow(|watched| {
        if let Some(Ok(wanted)) = &watched.reader {
            // Wake the reader for a new key only: it can drop one at its next read.
            wanted.send_if_modified(|current| {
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

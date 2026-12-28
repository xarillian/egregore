//! The daemon listens on Unix sockets, so elsewhere each function says that it cannot read it.
use super::{Key, unavailable};
use serde_json::Value;
use std::collections::BTreeSet;

pub(crate) fn last(key: &Key) -> Value {
    unavailable(key, Some("The daemon runs on Linux and macOS only."))
}

pub(crate) fn want(_ids: BTreeSet<String>) {}

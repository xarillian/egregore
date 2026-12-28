//! The daemon listens on Unix sockets, so elsewhere each function says that it cannot read it.
use super::{Key, unavailable};
use herdr_shell::HostValue;
use std::collections::BTreeSet;

pub(crate) fn last(key: &Key) -> HostValue {
    unavailable(key, Some("The daemon runs on Linux and macOS only."))
}

pub(crate) fn want(_ids: BTreeSet<String>) {}

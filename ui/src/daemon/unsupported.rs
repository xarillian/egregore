//! The daemon listens on Unix sockets, so elsewhere each function says that it cannot read it.
use super::{Act, Key, Outcome, rejected, unavailable};
use herdr_shell::HostValue;
use std::collections::BTreeSet;

const UNSUPPORTED: &str = "The daemon runs on Linux and macOS only.";

pub(crate) fn last(key: &Key) -> HostValue {
    unavailable(key, Some(UNSUPPORTED))
}

pub(crate) fn perform(_act: Act) -> Outcome {
    rejected(UNSUPPORTED)
}

pub(crate) fn want(_ids: BTreeSet<String>) {}

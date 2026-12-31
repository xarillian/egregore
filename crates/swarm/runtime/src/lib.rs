#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Process and host runtime adapters for `swarm`: Herdr terminals and panes, Strata local model servers, `agy` usage,
//! git, worktrees, merging a default branch that changed guarded files, Docker Compose projects, generic structured
//! logging, sleep inhibition, the secrets file and credential socket, the systemd slice that limits agents and
//! what an agent hears about its limits, `tokio::signal` shutdown handling, and build stamps.

pub mod agent_limits;
pub mod agent_slice;
mod agy;
pub mod agy_hooks;
pub mod agy_usage;
pub mod build_stamp;
pub mod daemon_log;
pub mod docker;
pub mod git;
pub mod guarded_merge;
pub mod herdr;
mod logged_command;
pub mod pi_catalog;
mod review_copy;
pub mod sandbox;
pub mod secrets;
pub mod shutdown;
pub mod sleep;
pub mod strata;
pub mod worktree;

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use egregore_contracts::error::{Error, Result};

pub(crate) use egregore_contracts::xdg_path;

/// Returns the folder dependency graph pages go in: `$XDG_STATE_HOME/egregore/graphs`, or
/// `~/.local/state/egregore/graphs` when it is unset.
///
/// # Errors
///
/// Returns [`Error::Config`] if neither `XDG_STATE_HOME` nor `HOME` is set.
pub fn dependency_graph_dir() -> Result<PathBuf> {
    xdg_path("XDG_STATE_HOME", &[".local", "state"], "graphs", "dependency graph pages")
}

/// Returns the folder of the private clones the daemon reads each project's review rules from:
/// `$XDG_STATE_HOME/egregore/review-rules`, or `~/.local/state/egregore/review-rules` when it is unset. No sandbox mounts
/// it.
///
/// # Errors
///
/// Returns [`Error::Config`] if neither `XDG_STATE_HOME` nor `HOME` is set.
pub fn review_rules_dir() -> Result<PathBuf> {
    xdg_path("XDG_STATE_HOME", &[".local", "state"], "review-rules", "the default branch's review rules")
}

/// Returns the folder that holds the copy of each commit under review: `$XDG_STATE_HOME/egregore/reviews`, or
/// `~/.local/state/egregore/reviews` when it is unset. The sandbox of a reviewer mounts only its own copy.
///
/// # Errors
///
/// Returns [`Error::Config`] if neither `XDG_STATE_HOME` nor `HOME` is set.
pub fn review_copies_dir() -> Result<PathBuf> {
    xdg_path("XDG_STATE_HOME", &[".local", "state"], "reviews", "the copies that reviewers read")
}

/// Percent-encodes a single URL path segment, leaving unreserved URI characters untouched.
pub(crate) fn encode_path_segment(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _res = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// Reads the JSON at `path`, or an empty object when there is no file.
pub(crate) fn read_json(path: &Path) -> Result<serde_json::Value> {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|err| Error::Config(format!("{} is not valid JSON: {err}", path.display()))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::Value::Object(serde_json::Map::new())),
        Err(err) => Err(err.into()),
    }
}

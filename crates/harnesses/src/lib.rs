#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Coding-agent harness adapters (`claude`, `antigravity`, `pi`): environment assembly, launch commands,
//! credential isolation and tool wrappers, hook payload parsing/replying, and usage-limit detection.

pub mod environment;
pub mod hooks;
pub mod identity;
pub mod launch;
pub mod tool_wrappers;
pub mod usage_limit;

use std::path::PathBuf;

use egregore_domain::error::{Error, Result};

/// Sets the context token limit at which every launched agent session compacts.
///
/// The maintainer chose 400,000 tokens on 2026-12-17. The pi extension in
/// `environment/pi_egregore_hooks.ts` defines the same constant.
pub(crate) const COMPACT_AT_TOKENS: u32 = 400_000;

/// Resolves `$<env_var>/egregore/<leaf>`, falling back to `$HOME/<fallback_under_home...>/egregore/<leaf>`.
pub(crate) fn xdg_path(env_var: &str, fallback_under_home: &[&str], leaf: &str, purpose: &str) -> Result<PathBuf> {
    if let Ok(xdg) = std::env::var(env_var)
        && !xdg.is_empty()
    {
        return Ok(PathBuf::from(xdg).join("egregore").join(leaf));
    }
    let home = std::env::var("HOME")
        .map_err(|err| Error::Config(format!("neither {env_var} nor HOME is set for {purpose}: {err}")))?;
    let mut path = PathBuf::from(home);
    for segment in fallback_under_home {
        path.push(segment);
    }
    Ok(path.join("egregore").join(leaf))
}

/// Quotes `text` as one POSIX shell word, so nothing in it runs as shell code.
pub(crate) fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(test)]
pub(crate) fn flag_value<'a>(flags: &'a [String], flag: &str) -> Option<&'a str> {
    flags.iter().position(|word| word == flag).and_then(|at| flags.get(at + 1)).map(String::as_str)
}

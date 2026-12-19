#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Coding-agent harness adapters (`claude`, `antigravity`, `pi`): environment assembly, launch commands,
//! credential isolation and tool wrappers, hook payload parsing/replying, and usage-limit detection.

pub mod environment;
pub mod hooks;
pub mod identity;
pub mod launch;
pub mod tool_wrappers;
pub mod usage_limit;

pub(crate) use egregore_contracts::xdg_path;

/// Sets the context token limit at which every launched agent session compacts.
///
/// The maintainer chose 400,000 tokens on 2026-12-17. The pi extension in
/// `environment/pi_egregore_hooks.ts` defines the same constant.
pub(crate) const COMPACT_AT_TOKENS: u32 = 400_000;

/// Quotes `text` as one POSIX shell word, so nothing in it runs as shell code.
pub(crate) fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(test)]
pub(crate) fn flag_value<'a>(flags: &'a [String], flag: &str) -> Option<&'a str> {
    flags.iter().position(|word| word == flag).and_then(|at| flags.get(at + 1)).map(String::as_str)
}

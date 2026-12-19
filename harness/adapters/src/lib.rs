#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Coding-agent harness adapters (`claude`, `antigravity`, `pi`): launch command builders, hook
//! payload extraction and response formatting, and transcript normalization.

pub mod hooks;
pub mod launch;
pub mod sessions;
pub mod transcript;

#[cfg(test)]
pub(crate) fn flag_value<'a>(flags: &'a [String], flag: &str) -> Option<&'a str> {
    flags.iter().position(|word| word == flag).and_then(|at| flags.get(at + 1)).map(String::as_str)
}

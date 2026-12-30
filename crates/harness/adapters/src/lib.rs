#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Coding-agent harness adapters (`claude`, `antigravity`, `pi`): launch command builders, hook
//! payload extraction and response formatting, transcript normalization, and decoders of usage limits.

pub mod allowance;
pub mod hooks;
pub mod launch;
pub mod stdio;
pub mod transcript;

#[cfg(test)]
pub(crate) fn flag_value<'a>(flags: &'a [String], flag: &str) -> Option<&'a str> {
    flags.iter().position(|word| word == flag).and_then(|at| flags.get(at + 1)).map(String::as_str)
}

#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Agent environment assembly, credential isolation and tool wrappers, guardrails, secret-guard
//! rules and scanner, shell output filtering, and usage-limit parsing.

pub mod environment;
pub mod guardrails;
pub mod identity;
pub mod output_filter;
pub mod secret_guard;
pub mod shared_units;
pub mod tool_wrappers;
pub mod usage_limit;

pub(crate) use egregore_contracts::xdg_path;
pub(crate) use egregore_harness_core::shell_quote;

#[cfg(test)]
pub(crate) fn flag_value<'a>(flags: &'a [String], flag: &str) -> Option<&'a str> {
    flags.iter().position(|word| word == flag).and_then(|at| flags.get(at + 1)).map(String::as_str)
}

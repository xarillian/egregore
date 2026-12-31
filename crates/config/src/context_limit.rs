//! The `context_limit` that each launch takes, and the values that its harness and model accept.

use std::ops::RangeInclusive;

use egregore_contracts::ContextLimit;

use crate::error::{Error, Result};
use crate::machine::{DaemonConfig, HarnessPoolEntry};
use crate::persistent::ArchonConfig;
use crate::roles::{Role, RoleSlotEntry, all_known_roles};

/// Claude Code 2.1.358 refuses `--autocompact 99999`.
const CLAUDE_LEAST: u64 = 100_000;
const LEAST: u64 = 50_000;
/// The maintainer set this maximum on 2026-12-28.
const MOST: u64 = 1_000_000;
/// Claude models whose context window is under [`MOST`], by the prefix of their names.
const CLAUDE_WINDOWS: [(&str, u64); 2] = [("claude-haiku-4-5", 200_000), ("claude-opus-4-5", 200_000)];

/// Returns the limits that `harness` accepts on `model`, as far as the names tell.
///
/// Only Claude models have a known context window here. pi reports its models' windows at launch, which
/// [`require_pi_window`] checks, and Antigravity reports none.
#[must_use]
pub fn accepted_limits(harness: &str, model: &str) -> RangeInclusive<u64> {
    if harness != "claude" {
        return LEAST..=MOST;
    }
    let model = without_window_tag(model);
    let window = CLAUDE_WINDOWS.iter().find(|(prefix, _)| model.starts_with(prefix)).map_or(MOST, |&(_, most)| most);
    CLAUDE_LEAST..=window
}

/// Returns a Claude model name without the `[1m]` that selects its long context window.
#[must_use]
pub fn without_window_tag(model: &str) -> &str {
    model.strip_suffix("[1m]").unwrap_or(model)
}

/// Refuses a written limit above `window`, the context window that pi reports for `model`, or under the least that pi
/// accepts.
///
/// # Errors
///
/// Returns [`crate::Error::Config`] naming the key, the model, and the range.
pub fn require_pi_window(limit: &ContextLimit, model: &str, window: u64) -> Result<()> {
    let accepted = accepted_limits("pi", model);
    limit.require_within(&launch_label("pi", model), *accepted.start()..=window.min(*accepted.end()))
}

/// Returns the limit that a launch takes: the `[[role_slots]]` entry's, else the archon's, else the harness's.
pub(crate) fn written_limit(
    slot: Option<&RoleSlotEntry>,
    archon: Option<&ArchonConfig>,
    harness: Option<&HarnessPoolEntry>,
) -> ContextLimit {
    let set = |tokens: Option<u64>, key: String| tokens.map(|tokens| ContextLimit::Set { tokens, key });
    slot.and_then(|slot| {
        let key = format!("context_limit of the [[role_slots]] entry for role {} on {}", slot.role, slot.harness);
        set(slot.context_limit, key)
    })
    .or_else(|| archon.and_then(|archon| set(archon.context_limit, archon_limit_key(archon))))
    .or_else(|| {
        harness.and_then(|harness| set(harness.context_limit, format!("harnesses.{}.context_limit", harness.name)))
    })
    .unwrap_or(ContextLimit::Default)
}

fn archon_limit_key(archon: &ArchonConfig) -> String {
    archon.path().map_or_else(
        || format!("archons.{}.context_limit", archon.name),
        |path| format!("context_limit of {}", path.display()),
    )
}

/// Checks each written limit against every harness and model that it reaches, whatever the hour.
pub(crate) fn validate_context_limits(config: &DaemonConfig) -> Result<()> {
    // Check a harness's limit even when no launch inherits it.
    for harness in &config.harnesses {
        require_harness_limit(harness)?;
    }
    for role in all_known_roles(config) {
        for (harness, model, limit) in launches(config, &role) {
            limit.require_within(&launch_label(&harness, &model), accepted_limits(&harness, &model))?;
        }
    }
    Ok(())
}

/// Refuses a `[harnesses.<name>]` limit that the harness accepts on no model. A `[[role_slots]]` override does not make
/// such a config load.
fn require_harness_limit(harness: &HarnessPoolEntry) -> Result<()> {
    let accepted = accepted_limits(&harness.name, "");
    match harness.context_limit {
        Some(tokens) if !accepted.contains(&tokens) => Err(Error::Config(format!(
            "harnesses.{name}.context_limit is {tokens}, but {name} accepts {} to {} context tokens. Change it to a \
             value in that range",
            accepted.start(),
            accepted.end(),
            name = harness.name
        ))),
        Some(_) | None => Ok(()),
    }
}

/// Returns the harness, model, and limit of every launch of `role`.
fn launches(config: &DaemonConfig, role: &Role) -> Vec<(String, String, ContextLimit)> {
    match role {
        Role::Aeon => config
            .aeon_chain()
            .into_iter()
            .map(|candidate| (candidate.harness, candidate.model, candidate.context_limit))
            .collect(),
        Role::Archon(name) => config
            .archon_chain(name)
            .into_iter()
            .map(|candidate| (candidate.harness, candidate.model, candidate.context_limit))
            .collect(),
        Role::Spec | Role::Implementation | Role::Reviewer => {
            config.role_pool(role).into_iter().map(|entry| (entry.harness, entry.model, entry.context_limit)).collect()
        }
    }
}

/// Returns `model on harness`, or the harness alone when the model is blank.
pub(crate) fn launch_label(harness: &str, model: &str) -> String {
    if model.trim().is_empty() { harness.to_owned() } else { format!("{model} on {harness}") }
}

#[cfg(test)]
mod tests;

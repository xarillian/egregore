//! What Egregore tells an agent about its limits: the section of the context each session starts with, and the message
//! after the system stopped one of the agent's processes because memory ran out.

use egregore_contracts::error::Result;
use egregore_harness_core::HarnessKind;
use egregore_swarm_core::ArchonSpec;

use crate::agent_slice::{ScopeLimits, Shares, online_cores};
use crate::sandbox::SandboxHost;
use crate::worker_pool::HANDOFF_WINDOW_PERCENT;

const AGENT_LIMITS: &str = include_str!("prompts/agent_limits.md");
const ARCHON_LIMITS: &str = include_str!("prompts/archon_limits.md");
const MEMORY_STOP: &str = include_str!("prompts/memory_stop.md");

/// The limits that only an archon has.
#[derive(Debug, Clone, Copy)]
pub struct ArchonLimits<'a> {
    /// The shares of the archon's own scope.
    pub shares: Shares,
    pub spec: &'a ArchonSpec,
    /// The harness of the candidate that runs the archon.
    pub harness: HarnessKind,
    /// The context limit, in tokens, of that candidate.
    pub context_limit: u64,
}

/// Returns the context section about the limits of an agent that starts on `host`: the CPU and memory limits when the
/// host limits agents, and for an `archon` its own shares and other limits. An agent with none of these gets `None`.
///
/// # Errors
///
/// Returns an error if the host limits agents and the cores or the installed memory cannot be read.
pub fn agent_limits_context(host: &SandboxHost, archon: Option<ArchonLimits<'_>>) -> Result<Option<String>> {
    let slice = host.systemd_run.as_ref().map(|_| host.slice_shares);
    let shared = slice.map(shared_limits).transpose()?;
    let own = archon.map(|archon| archon_limits(archon, slice)).transpose()?;
    let sections: Vec<String> = shared.into_iter().chain(own).collect();
    Ok((!sections.is_empty()).then(|| sections.join("\n\n")))
}

/// Returns the message to an agent whose scope had `stopped` processes stopped because memory ran out.
#[must_use]
pub fn memory_stop_message(stopped: u64) -> String {
    MEMORY_STOP.trim_end().replace("{{count}}", &stopped.to_string())
}

fn shared_limits(slice: Shares) -> Result<String> {
    let shared = ScopeLimits::of(slice)?;
    Ok(AGENT_LIMITS
        .trim_end()
        .replace("{{cores}}", &amount(shared.cores))
        .replace("{{machine_cores}}", &online_cores()?.to_string())
        .replace("{{memory_gib}}", &amount(shared.memory_gib)))
}

/// Returns the limits of one archon. `slice` holds the shares of all agents, on a host that limits them.
fn archon_limits(archon: ArchonLimits<'_>, slice: Option<Shares>) -> Result<String> {
    let budget = &archon.spec.budget;
    let own_scope = slice.map(|slice| own_scope_line(archon.shares, slice)).transpose()?.flatten();
    let spend = budget.max_budget_usd.map(|usd| format!("- Spend for one turn: ${usd}\n"));
    Ok(ARCHON_LIMITS
        .trim_end()
        .replace("{{own_scope}}", own_scope.as_deref().unwrap_or(""))
        .replace("{{wakes_per_day}}", &cap(budget.max_wakes_per_day))
        .replace("{{writes_per_hour}}", &cap(budget.max_writes_per_hour))
        .replace("{{turn_secs}}", &budget.max_turn_secs.to_string())
        .replace("{{spend}}", spend.as_deref().unwrap_or(""))
        .replace("{{context_limit}}", &archon.context_limit.to_string())
        .replace("{{window_share}}", &window_share(archon.harness)))
}

/// Returns the clause about the handoff that comes before the limit on a smaller model. agy reports no context window,
/// so its archon hands off at the limit alone.
fn window_share(harness: HarnessKind) -> String {
    match harness {
        HarnessKind::Claude | HarnessKind::Pi => {
            format!(", or {HANDOFF_WINDOW_PERCENT}% of the model's context window if that is lower")
        }
        HarnessKind::Antigravity => String::new(),
    }
}

/// Returns the line about the limits of an archon's own scope, or `None` when it has no share of its own.
fn own_scope_line(own: Shares, slice: Shares) -> Result<Option<String>> {
    if own == Shares::default() {
        return Ok(None);
    }
    let limits = ScopeLimits::of(own.within(slice))?;
    let cores = own.cpu.map(|_| format!("{} CPU cores", amount(limits.cores)));
    let memory = own.memory.map(|_| format!("{} GiB of memory", amount(limits.memory_gib)));
    let parts: Vec<String> = cores.into_iter().chain(memory).collect();
    Ok(Some(format!("- Your own scope, within the shared limit: at most {}\n", parts.join(" and "))))
}

/// A budget limit of 0 is no limit.
fn cap(limit: u32) -> String {
    if limit == 0 { "no cap".to_owned() } else { limit.to_string() }
}

/// Returns `value` to one decimal place, without a trailing `.0`.
fn amount(value: f64) -> String {
    format!("{value:.1}").trim_end_matches(".0").to_owned()
}

#[cfg(test)]
mod tests;

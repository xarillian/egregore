//! The `UsageViewer` capability: how much of each harness's allowance is used, when its cooldowns end, and what each
//! role wrote on it in the last week.

use capnp::capability::Rc;
use egregore_contracts::Result;
use egregore_contracts::SwarmRuntimeState as _;
use egregore_contracts::factory_capnp as fc;
use egregore_contracts::usage::{HarnessUsage, RoleTokens};
use egregore_contracts::wire::usage::write_usage;
use egregore_contracts::wire::{list_len, write_list};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::roles::Role;
use egregore_harness_core::HarnessKind;
use egregore_swarm_core::InMemorySwarmState;
use oneironautics::role::archon_of;
use oneironautics::usage::RoleOutput;

use crate::live_machine::Live;
use crate::wiring::now_epoch_secs;

/// The role of every configured archon in [`RoleTokens`], which also names the archon.
const ARCHON: &str = "archon";

/// The role that the memory log gives an implementing agent.
const LOGGED_IMPLEMENTATION: &str = "implement";

/// Where `UsageViewer` reads from. All of it is in memory, because the window calls every 2 seconds.
#[derive(Clone)]
pub(crate) struct UsageSources {
    pub(crate) config: Live<DaemonConfig>,
    pub(crate) state: InMemorySwarmState,
    /// What each role wrote in the last week, as `UsageWatcher` last read it.
    pub(crate) output: Live<Vec<RoleOutput>>,
}

/// Returns a `UsageViewer` that reads `sources`.
pub(crate) fn usage_viewer_client(sources: UsageSources) -> fc::usage_viewer::Client {
    capnp_rpc::new_client(UsageViewerServer { sources })
}

struct UsageViewerServer {
    sources: UsageSources,
}

impl fc::usage_viewer::Server for UsageViewerServer {
    async fn usage(
        self: Rc<Self>,
        _params: fc::usage_viewer::UsageParams,
        mut results: fc::usage_viewer::UsageResults,
    ) -> capnp::Result<()> {
        let harnesses = self.sources.harnesses(now_epoch_secs())?;
        write_list(results.get().init_harnesses(list_len(harnesses.len())), &harnesses, write_usage);
        Ok(())
    }
}

impl UsageSources {
    /// Returns each harness that a role may run on or that wrote something in the last week, in the order of
    /// [`HarnessKind::ALL`].
    fn harnesses(&self, now: u64) -> Result<Vec<HarnessUsage>> {
        let config = self.config.current();
        let output = self.output.current();
        let cooldowns = self.state.cooldowns(now)?;
        let mut usages = Vec::new();
        for harness in HarnessKind::ALL.map(HarnessKind::as_str) {
            let tokens = role_tokens(&configured_roles(&config, harness), &output, harness);
            if tokens.is_empty() {
                continue;
            }
            usages.push(HarnessUsage {
                id: harness.to_owned(),
                limits: self.state.allowance(harness, now)?,
                cooldowns: cooldowns.iter().filter(|cooldown| cooldown.harness == harness).cloned().collect(),
                tokens,
            });
        }
        Ok(usages)
    }
}

/// Returns the roles and archons that `config` may run on `harness`, whatever the hour.
pub(crate) fn configured_roles(config: &DaemonConfig, harness: &str) -> Vec<Role> {
    let archons = config.archons.iter().map(|archon| Role::Archon(archon.name.clone()));
    let runs = |role: &Role| match role {
        Role::Spec | Role::Implementation => config.role_pool(role).iter().any(|entry| entry.harness == harness),
        Role::Aeon => config.aeon_chain().iter().any(|candidate| candidate.harness == harness),
        Role::Archon(name) => config.archon_chain(name).iter().any(|candidate| candidate.harness == harness),
    };
    Role::ALL.into_iter().chain(archons).filter(runs).collect()
}

/// Returns what each role wrote on `harness`: first the `configured` roles that wrote nothing, then the rest of
/// `output` in its order.
fn role_tokens(configured: &[Role], output: &[RoleOutput], harness: &str) -> Vec<RoleTokens> {
    let wrote: Vec<RoleTokens> =
        output.iter().filter(|output| output.harness == harness).map(tokens_of_output).collect();
    let silent = configured
        .iter()
        .map(tokens_of_role)
        .filter(|tokens| !wrote.iter().any(|wrote| (&wrote.role, &wrote.archon) == (&tokens.role, &tokens.archon)));
    silent.chain(wrote.iter().cloned()).collect()
}

fn tokens_of_role(role: &Role) -> RoleTokens {
    let (role, archon) = match role {
        Role::Archon(name) => (ARCHON, Some(name.clone())),
        Role::Spec | Role::Implementation | Role::Aeon => (role.as_str(), None),
    };
    RoleTokens { role: role.to_owned(), archon, output: 0 }
}

fn tokens_of_output(output: &RoleOutput) -> RoleTokens {
    let archon = archon_of(&output.role);
    let role = match output.role.as_str() {
        LOGGED_IMPLEMENTATION => Role::Implementation.as_str(),
        _ if archon.is_some() => ARCHON,
        logged => logged,
    };
    RoleTokens { role: role.to_owned(), archon: archon.map(str::to_owned), output: output.output_tokens }
}

#[cfg(test)]
mod tests;

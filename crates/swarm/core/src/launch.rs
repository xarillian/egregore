//! Converts decoupled [`AgentLaunchSpec`] and [`AeonLaunchSpec`] requests into `crates/harness/core` launch specs.

use egregore_contracts::{AeonLaunchSpec, AgentLaunchSpec, EnvironmentBundle, Error, Result};
use egregore_harness_core::environment::{CodeIntelligence, EnvironmentSpec, Subagents, ToolRestrictions};
use egregore_harness_core::launch::{LaunchSpec, PromptDelivery};
use egregore_harness_core::{HarnessKind, HookEvent};

/// Returns the hook events an agent launched under `profile_label` runs. The aeon works in the operator's own checkout,
/// so it runs none of the hooks meant for a task branch.
#[must_use]
pub fn hook_events(profile_label: &str) -> Vec<HookEvent> {
    if profile_label == "aeon" {
        vec![HookEvent::Secrets, HookEvent::Filter]
    } else {
        vec![HookEvent::Start, HookEvent::Guard, HookEvent::Secrets, HookEvent::Filter, HookEvent::Stop]
    }
}

/// Converts an [`EnvironmentBundle`] into a `crates/harness/core` [`EnvironmentSpec`].
#[must_use]
pub fn to_environment_spec(bundle: &EnvironmentBundle) -> EnvironmentSpec {
    let subagents = if bundle.profile_label == "aeon" { Subagents::Herdr } else { Subagents::Unavailable };
    let code_intelligence =
        if bundle.include_code_intelligence { CodeIntelligence::Enabled } else { CodeIntelligence::Disabled };
    EnvironmentSpec {
        scope_label: bundle.scope_label.clone(),
        profile_label: bundle.profile_label.clone(),
        repo_root: bundle.repo_root.clone(),
        declared: bundle.declared.clone(),
        baseline_skills: bundle.baseline_skills.clone(),
        hook_events: hook_events(&bundle.profile_label),
        removed_tools: ToolRestrictions {
            claude: bundle.claude_disallowed_tools.clone(),
            pi: bundle.pi_excluded_tools.clone(),
        },
        code_intelligence,
        subagents,
    }
}

/// Converts an [`AgentLaunchSpec`] into a domain-free harness [`LaunchSpec`].
///
/// # Errors
///
/// Returns [`Error::Validation`] if `spec.harness` is not a supported harness name.
pub fn agent_to_launch_spec(spec: &AgentLaunchSpec) -> Result<LaunchSpec> {
    Ok(LaunchSpec {
        harness: harness_named(&spec.harness)?,
        model: spec.model.clone(),
        effort: spec.effort.clone(),
        mode: None,
        heading: spec.heading.clone(),
        cwd: spec.worktree.clone(),
        prompt: PromptDelivery::InitialMessage(spec.prompt.clone()),
        environment: to_environment_spec(&spec.environment),
    })
}

/// Converts an [`AeonLaunchSpec`] into a domain-free harness [`LaunchSpec`].
///
/// # Errors
///
/// Returns [`Error::Validation`] if `spec.harness` is not a supported harness name.
pub fn aeon_to_launch_spec(spec: &AeonLaunchSpec) -> Result<LaunchSpec> {
    Ok(LaunchSpec {
        harness: harness_named(&spec.harness)?,
        model: spec.model.clone(),
        effort: spec.effort.clone(),
        mode: spec.mode.clone(),
        heading: spec.heading.clone(),
        cwd: spec.cwd.clone(),
        prompt: PromptDelivery::SystemContext(spec.prompt.clone()),
        environment: to_environment_spec(&spec.environment),
    })
}

fn harness_named(name: &str) -> Result<HarnessKind> {
    HarnessKind::named(name).ok_or_else(|| Error::Validation(format!("unsupported harness `{name}`")))
}

#[cfg(test)]
mod tests {
    use egregore_contracts::EnvironmentBundle;
    use egregore_contracts::declared_env::DeclaredEnvironment;
    use egregore_harness_core::HookEvent;
    use egregore_harness_core::environment::Subagents;

    use super::{hook_events, to_environment_spec};

    #[test]
    fn only_the_aeon_is_told_how_to_start_subagents_in_herdr() {
        // Setup
        let bundle = |profile: &str| EnvironmentBundle {
            scope_label: "acme__app".to_owned(),
            profile_label: profile.to_owned(),
            repo_root: None,
            declared: DeclaredEnvironment::default(),
            baseline_skills: Vec::new(),
            include_code_intelligence: false,
            claude_disallowed_tools: Vec::new(),
            pi_excluded_tools: Vec::new(),
        };

        // Execute
        let subagents = ["aeon", "implementation"].map(|profile| to_environment_spec(&bundle(profile)).subagents);

        // Assert
        assert_eq!(subagents, [Subagents::Herdr, Subagents::Unavailable]);
    }

    #[test]
    fn the_aeon_runs_none_of_the_task_branch_hooks_that_servitors_run() {
        // Setup
        let task_branch_hooks = [HookEvent::Start, HookEvent::Guard, HookEvent::Stop];

        // Execute
        let [aeon, implementation] = ["aeon", "implementation"].map(hook_events);

        // Assert
        assert_eq!(aeon, [HookEvent::Secrets, HookEvent::Filter]);
        assert!(aeon.iter().chain(&task_branch_hooks).all(|event| implementation.contains(event)));
    }
}

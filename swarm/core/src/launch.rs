//! Converts decoupled [`AgentLaunchSpec`] and [`AeonLaunchSpec`] requests into `harness/core` launch specs.

use egregore_contracts::{AeonLaunchSpec, AgentLaunchSpec, EnvironmentBundle, Error, Result};
use egregore_harness_core::environment::{CodeIntelligence, EnvironmentSpec, Subagents, ToolRestrictions};
use egregore_harness_core::launch::{LaunchSpec, PromptDelivery, Resume};
use egregore_harness_core::{HarnessKind, HookEvent};

/// Converts an [`EnvironmentBundle`] into a `harness/core` [`EnvironmentSpec`].
#[must_use]
pub fn to_environment_spec(bundle: &EnvironmentBundle) -> EnvironmentSpec {
    let (hook_events, subagents) = if bundle.profile_label == "aeon" {
        (vec![HookEvent::Secrets, HookEvent::Filter], Subagents::Herdr)
    } else {
        let events = vec![HookEvent::Start, HookEvent::Guard, HookEvent::Secrets, HookEvent::Filter, HookEvent::Stop];
        (events, Subagents::Unavailable)
    };
    let code_intelligence =
        if bundle.include_code_intelligence { CodeIntelligence::Enabled } else { CodeIntelligence::Disabled };
    EnvironmentSpec {
        scope_label: bundle.scope_label.clone(),
        profile_label: bundle.profile_label.clone(),
        repo_root: bundle.repo_root.clone(),
        declared: bundle.declared.clone(),
        baseline_skills: bundle.baseline_skills.clone(),
        hook_events,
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
    let harness = HarnessKind::named(&spec.harness)
        .ok_or_else(|| Error::Validation(format!("unsupported harness `{}`", spec.harness)))?;
    Ok(LaunchSpec {
        harness,
        model: spec.model.clone(),
        effort: spec.effort.clone(),
        mode: None,
        heading: spec.heading.clone(),
        cwd: spec.worktree.clone(),
        prompt: PromptDelivery::InitialMessage(spec.prompt.clone()),
        environment: to_environment_spec(&spec.environment),
        resume: Resume::New,
    })
}

/// Converts an [`AeonLaunchSpec`] into a domain-free harness [`LaunchSpec`].
///
/// # Errors
///
/// Returns [`Error::Validation`] if `spec.harness` is not a supported harness name.
pub fn aeon_to_launch_spec(spec: &AeonLaunchSpec) -> Result<LaunchSpec> {
    let harness = HarnessKind::named(&spec.harness)
        .ok_or_else(|| Error::Validation(format!("unsupported harness `{}`", spec.harness)))?;
    Ok(LaunchSpec {
        harness,
        model: spec.model.clone(),
        effort: spec.effort.clone(),
        mode: spec.mode.clone(),
        heading: spec.heading.clone(),
        cwd: spec.cwd.clone(),
        prompt: PromptDelivery::SystemContext(spec.prompt.clone()),
        environment: to_environment_spec(&spec.environment),
        resume: Resume::New,
    })
}

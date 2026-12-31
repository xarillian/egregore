//! Converts decoupled [`AgentLaunchSpec`] and [`AeonLaunchSpec`] requests into `crates/harness/core` launch specs.

use egregore_contracts::{
    AeonLaunchSpec, AgentLaunchSpec, EnvironmentBundle, Error, HookProfile, Result, SubagentAccess,
};
use egregore_harness_core::environment::{CodeIntelligence, CompactAt, EnvironmentSpec, Subagents, ToolRestrictions};
use egregore_harness_core::launch::{LaunchSpec, StartupNetwork};
use egregore_harness_core::{HarnessKind, HookEvent};

/// Returns the hook events an agent launched with `profile` runs.
#[must_use]
pub fn hook_events(profile: HookProfile) -> Vec<HookEvent> {
    match profile {
        HookProfile::Aeon => vec![HookEvent::Secrets, HookEvent::Filter],
        HookProfile::Archon | HookProfile::Reviewer => vec![HookEvent::Start, HookEvent::Secrets, HookEvent::Filter],
        HookProfile::TaskBranch => {
            vec![HookEvent::Start, HookEvent::Guard, HookEvent::Secrets, HookEvent::Filter, HookEvent::Stop]
        }
    }
}

/// Converts an [`EnvironmentBundle`] into a `crates/harness/core` [`EnvironmentSpec`].
#[must_use]
pub fn to_environment_spec(bundle: &EnvironmentBundle, compaction: CompactAt) -> EnvironmentSpec {
    let subagents = match bundle.subagent_access {
        SubagentAccess::Herdr => Subagents::Herdr,
        SubagentAccess::Unavailable => Subagents::Unavailable,
    };
    let code_intelligence =
        if bundle.include_code_intelligence { CodeIntelligence::Enabled } else { CodeIntelligence::Disabled };
    EnvironmentSpec {
        scope_label: bundle.scope_label.clone(),
        profile_label: bundle.profile_label.clone(),
        repo_root: bundle.repo_root.clone(),
        declared: bundle.declared.clone(),
        baseline_skills: bundle.baseline_skills.clone(),
        hook_events: hook_events(bundle.hook_profile),
        removed_tools: ToolRestrictions {
            claude: bundle.claude_disallowed_tools.clone(),
            pi: bundle.pi_excluded_tools.clone(),
        },
        code_intelligence,
        subagents,
        compaction,
        // The launch site knows the host, so it fills this in.
        limits: None,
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
        system_context: None,
        first_message: Some(spec.prompt.clone()),
        resume_session_id: spec.resume.as_ref().map(|session| session.session_id.clone()),
        session_dir: None,
        startup_network: StartupNetwork::Standard,
        environment: to_environment_spec(&spec.environment, CompactAt(spec.context_limit.tokens())),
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
        system_context: Some(spec.prompt.clone()),
        first_message: None,
        resume_session_id: None,
        session_dir: None,
        startup_network: StartupNetwork::Standard,
        environment: to_environment_spec(&spec.environment, CompactAt(spec.context_limit.tokens())),
    })
}

fn harness_named(name: &str) -> Result<HarnessKind> {
    HarnessKind::named(name).ok_or_else(|| Error::Validation(format!("unsupported harness `{name}`")))
}

#[cfg(test)]
mod tests {
    use egregore_contracts::declared_env::DeclaredEnvironment;
    use egregore_contracts::{EnvironmentBundle, HookProfile, SubagentAccess};
    use egregore_harness_core::HookEvent;
    use egregore_harness_core::environment::{CompactAt, Subagents};

    use super::{hook_events, to_environment_spec};

    #[test]
    fn subagent_access_controls_herdr_instructions_independently_of_profile_label() {
        // Setup
        let bundle = |subagent_access: SubagentAccess| EnvironmentBundle {
            scope_label: "acme__app".to_owned(),
            profile_label: "custom".to_owned(),
            repo_root: None,
            declared: DeclaredEnvironment::default(),
            baseline_skills: Vec::new(),
            include_code_intelligence: false,
            hook_profile: HookProfile::Archon,
            subagent_access,
            claude_disallowed_tools: Vec::new(),
            pi_excluded_tools: Vec::new(),
        };

        // Execute
        let subagents = [SubagentAccess::Herdr, SubagentAccess::Unavailable]
            .map(|access| to_environment_spec(&bundle(access), CompactAt(400_000)).subagents);

        // Assert
        assert_eq!(subagents, [Subagents::Herdr, Subagents::Unavailable]);
    }

    #[test]
    fn only_a_task_branch_has_the_guard_and_stop_gates_and_the_aeon_also_goes_without_start() {
        // Execute
        let [aeon, archon, task] = [HookProfile::Aeon, HookProfile::Archon, HookProfile::TaskBranch].map(hook_events);

        // Assert
        assert_eq!(aeon, [HookEvent::Secrets, HookEvent::Filter]);
        assert_eq!(archon, [HookEvent::Start, HookEvent::Secrets, HookEvent::Filter]);
        let task_branch_hooks = [HookEvent::Guard, HookEvent::Stop];
        assert!(archon.iter().chain(&task_branch_hooks).all(|event| task.contains(event)));
    }
}

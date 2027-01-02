//! `egregore diagnose`: checks configuration, credentials, secret scanner, merge rule, and local models.

use std::env;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use clap::Args;

use egregore_contracts::ContextLimit;
use egregore_factory_forge::github::GitHubAppTokenProvider;
use egregore_factory_rules::app_permissions::AppGrant;
use egregore_factory_rules::archon_checks::CheckedArchons;
use egregore_factory_rules::config::{ManifestDefaults, ProjectConfig, TrackerKind};
use egregore_factory_rules::daemon::roles::Role;
use egregore_factory_rules::daemon::{DaemonConfig, Identity};
use egregore_factory_rules::environment::{
    ANTIGRAVITY_HOOKS, AgentEnvironment, AgentsConfig, RoleEnvironment, layered_table,
};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{CodeForge, RepoId};
use egregore_factory_rules::secrets::Secret;
use egregore_factory_rules::share::{CpuShare, MemoryShare};
use egregore_factory_workflows::ci_parity::check_ci_parity;
use egregore_factory_workflows::diagnose::{
    AgentIdentityCheck, AgentLimits, AgyHooks, AntigravityHooksFile, CheckStatus, DoctorFinding, LinearIdentityMode,
    check_adversarial_review, check_aeon_config, check_agent_identity, check_agent_limits, check_agy_hooks,
    check_antigravity_hooks_file, check_app_permissions, check_archons, check_compose_networks, check_decision_models,
    check_git_version, check_github_token, check_issue_statuses, check_secret_scanner, check_secrets, check_strata,
    check_templates, check_worktree_stacks, run_doctor,
};
use egregore_factory_workflows::merge_rule::StatusPoster;
use egregore_harness_adapters::loaded_hooks::{AntigravityHooks, HookListing};
use egregore_harness_core::environment::{CompactAt, existing_manifest_path};
use egregore_harness_env::environment::{Machine, read_antigravity_hooks};
use egregore_harness_env::secret_guard::BetterleaksScanner;
use egregore_swarm_core::launch::to_environment_spec;
use egregore_swarm_runtime::agent_slice::{AGENTS_SLICE, Limits, probe, runs_inside};
use egregore_swarm_runtime::agy_hooks::{agy_listing, agy_version};
use egregore_swarm_runtime::docker::compose_projects;
use egregore_swarm_runtime::sandbox::on_path;
use egregore_swarm_runtime::strata::{mem_available_gib, probe_models};
use egregore_swarm_runtime::worktree::managed_worktrees_dir;

use super::config::show::read;
use super::hook::checks_ci_must_repeat;
use super::scratch::Scratch;
use crate::credentials::{daemon_is_serving, secret, secrets_file};
use crate::github_token::{NO_GITHUB_TOKEN, github_token_source};
use crate::projects::machine_agents_at;
use crate::wiring::{
    build_forge_with_machine, daemon_config_path, github_adapter, load_optional_daemon_config, manifest_defaults,
    template_scope,
};

#[derive(Args)]
pub(crate) struct DiagnoseArgs {
    /// Repository slug (`owner/repo`) whose triage environment and merge rule to check. Skips those checks when unset.
    #[arg(long)]
    repo: Option<String>,
    /// Target repository checkout path.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`) whose local decision models to check.
    #[arg(long)]
    config: Option<PathBuf>,
}

pub(crate) fn handle_diagnose(args: &DiagnoseArgs) -> Result<ExitCode> {
    let (defaults, unread_defaults) = match manifest_defaults(args.config.as_deref()) {
        Ok(defaults) => (defaults, None),
        Err(err) => {
            let failed =
                DoctorFinding { check: "defaults".to_owned(), status: CheckStatus::Fail, detail: err.to_string() };
            (ManifestDefaults::default(), Some(failed))
        }
    };
    let project_config = ProjectConfig::load_layered(&args.repo_path, &defaults).ok();
    let machine_cfg_res = load_optional_daemon_config(args.config.as_deref());
    let machine_cfg = machine_cfg_res.as_ref().ok().and_then(Option::as_ref);
    let forge = diagnose_forge(args.repo.as_deref(), project_config.as_ref(), machine_cfg);
    let forge_ref = match &forge {
        Ok(forge) => Ok(forge.as_ref()),
        Err(reason) => Err(reason.as_str()),
    };
    let no_agents = AgentsConfig::new();
    let machine_agents = match machine_cfg {
        Some(cfg) => &machine_agents_at(cfg, &args.repo_path)?,
        None => &no_agents,
    };
    let mut findings =
        run_doctor(&args.repo_path, forge_ref, machine_agents, &defaults, StatusPoster::of_machine(machine_cfg));
    findings.extend(unread_defaults);
    let identity = machine_cfg.map_or(Identity::Operator, DaemonConfig::identity);
    let file = secrets_file().map_err(|err| err.to_string());
    let serving = daemon_is_serving().map_err(|err| err.to_string());
    findings.push(check_secrets(
        file.as_ref().map(Option::as_deref).map_err(String::as_str),
        serving.as_ref().copied().map_err(String::as_str),
    ));
    let github_app_check = validate_github_app_for_diagnose(machine_cfg, identity);
    let token_source = match &github_app_check {
        Ok(Some(detail)) => Ok(format!("[github_app] ({detail})")),
        Ok(None) | Err(_) => match github_token_source() {
            Ok(Some(source)) => Ok(source.to_string()),
            Ok(None) => Err(NO_GITHUB_TOKEN.to_owned()),
            Err(err) => Err(err.to_string()),
        },
    };
    findings.push(check_github_token(token_source.as_deref().map_err(String::as_str)));
    let app_grant = diagnose_app_grant(&machine_cfg_res);
    findings.push(check_app_permissions(app_grant.as_ref().map(Option::as_ref).map_err(String::as_str)));
    findings.push(check_secret_scanner(BetterleaksScanner.probe()));
    let git = git_version();
    findings.push(check_git_version(git.as_deref().map_err(String::as_str)));
    findings.push(diagnose_agent_limits(machine_cfg));
    findings.push(diagnose_agy_hooks());
    let manifest_agents = project_config.as_ref().map_or(&no_agents, |cfg| &cfg.agents);
    findings.extend(diagnose_antigravity_hooks_files(&args.repo_path, machine_agents, manifest_agents));
    findings.extend(diagnose_compose(&args.repo_path));
    if let Some(cfg) = project_config.as_ref() {
        findings.extend(diagnose_templates(&args.repo_path, cfg));
    }
    findings
        .extend(project_config.as_ref().zip(machine_cfg).map(|(cfg, machine)| check_adversarial_review(cfg, machine)));
    if let Some(cfg) = project_config.as_ref() {
        findings.push(diagnose_agent_identity(cfg, forge_ref, identity, github_app_check));
    }
    findings.extend(diagnose_archons(args.config.as_deref())?);
    findings.extend(diagnose_decision_models(&machine_cfg_res, project_config.as_ref()));
    if let Some(cfg) = project_config.as_ref().filter(|cfg| cfg.tracker.kind == TrackerKind::GitHub) {
        let statuses = diagnose_issue_statuses(args.repo.as_deref(), machine_cfg);
        findings.push(check_issue_statuses(statuses.as_deref().map_err(String::as_str), cfg.tracker.backlog()));
    }
    let guard_cmd = project_config.as_ref().and_then(|cfg| cfg.guard_cmd.as_deref());
    findings.extend(check_ci_parity(&args.repo_path, &checks_ci_must_repeat(), guard_cmd));
    report(&findings)
}

/// Returns what `git --version` prints, or why it could not run.
fn git_version() -> std::result::Result<String, String> {
    let output = Command::new("git").arg("--version").output().map_err(|err| err.to_string())?;
    if !output.status.success() {
        return Err(format!("`git --version` exited with {}", output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Prints one line per finding and fails when any finding failed.
fn report(findings: &[DoctorFinding]) -> Result<ExitCode> {
    let mut out = io::stdout().lock();
    for finding in findings {
        writeln!(out, "{finding}")?;
    }
    Ok(if diagnose_passes(findings) { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

pub(crate) fn diagnose_passes(findings: &[DoctorFinding]) -> bool {
    findings.iter().all(|finding| finding.status != CheckStatus::Fail)
}

fn diagnose_agent_identity(
    cfg: &ProjectConfig,
    forge: std::result::Result<&dyn CodeForge, &str>,
    identity: Identity,
    github_app: std::result::Result<Option<String>, String>,
) -> DoctorFinding {
    let linear_auth = if cfg.tracker.kind == TrackerKind::Linear {
        linear_identity_mode(identity)
    } else {
        Ok(LinearIdentityMode::Unconfigured)
    };
    match linear_auth {
        Ok(linear_auth) => check_agent_identity(cfg, forge, &AgentIdentityCheck { identity, github_app, linear_auth }),
        Err(err) => DoctorFinding {
            check: "agent-identity".to_owned(),
            status: CheckStatus::Fail,
            detail: format!("cannot read the Linear credentials: {err}"),
        },
    }
}

/// Returns which Linear credential `identity` would act with, looked up without minting anything.
fn linear_identity_mode(identity: Identity) -> Result<LinearIdentityMode> {
    let present = |wanted: Secret| secret(wanted).map(|value| value.is_some());
    let app =
        identity == Identity::Servitor && present(Secret::LinearClientId)? && present(Secret::LinearClientSecret)?;
    if app {
        return Ok(LinearIdentityMode::OAuthClientCredentials);
    }
    if present(Secret::LinearApiKey)? {
        return Ok(LinearIdentityMode::PersonalApiKey);
    }
    Ok(LinearIdentityMode::Unconfigured)
}

fn validate_github_app_for_diagnose(
    machine: Option<&DaemonConfig>,
    identity: Identity,
) -> std::result::Result<Option<String>, String> {
    let Some(app_cfg) = machine.and_then(|cfg| cfg.github_app.as_ref()).filter(|_| identity == Identity::Servitor)
    else {
        return Ok(None);
    };
    GitHubAppTokenProvider::from_config(app_cfg)
        .map(|_| Some(format!("app {}, installation {}", app_cfg.app_id, app_cfg.installation_id)))
        .map_err(|err| err.to_string())
}

/// Asks GitHub what the installation in `[github_app]` was granted, whichever identity agents act with. Returns `None`
/// when the machine has no such table.
fn diagnose_app_grant(machine: &Result<Option<DaemonConfig>>) -> std::result::Result<Option<AppGrant>, String> {
    let machine = machine.as_ref().map_err(ToString::to_string)?;
    let Some(app_cfg) = machine.as_ref().and_then(|cfg| cfg.github_app.as_ref()) else {
        return Ok(None);
    };
    GitHubAppTokenProvider::from_config(app_cfg)
        .and_then(|provider| provider.grant())
        .map(Some)
        .map_err(|err| err.to_string())
}

fn diagnose_decision_models(
    machine_res: &Result<Option<DaemonConfig>>,
    project: Option<&ProjectConfig>,
) -> Vec<DoctorFinding> {
    let search_path = env::var_os("PATH");
    let backend = project.map(|cfg| cfg.classifier.backend);
    match machine_res {
        Ok(machine) => {
            let mut findings = check_decision_models(
                Ok(machine.as_ref().and_then(|m| m.decision.as_ref())),
                backend,
                search_path.as_deref(),
            );
            findings.extend(check_aeon_config(Ok(machine.as_ref())));
            findings.extend(diagnose_strata(machine.as_ref(), search_path.as_deref()));
            findings
        }
        Err(err) => check_decision_models(Err(&err.to_string()), backend, search_path.as_deref()),
    }
}

/// Probes whether agents can be limited, without changing any limit.
fn diagnose_agent_limits(machine: Option<&DaemonConfig>) -> DoctorFinding {
    match probe(AGENTS_SLICE) {
        Limits::Available(_) => check_agent_limits(AgentLimits::Shared {
            cpu: machine.map_or_else(CpuShare::default, |cfg| cfg.cpu_share),
            memory: machine.map_or_else(MemoryShare::default, |cfg| cfg.memory_share),
        }),
        Limits::Unavailable(_) if runs_inside(AGENTS_SLICE) => check_agent_limits(AgentLimits::Inside(AGENTS_SLICE)),
        Limits::Unavailable(reason) => check_agent_limits(AgentLimits::Unavailable(&reason)),
        Limits::Unsupported => check_agent_limits(AgentLimits::MacOs),
    }
}

/// Asks the installed `agy` which hooks it loads when it starts as an implementation agent does.
fn diagnose_agy_hooks() -> DoctorFinding {
    let Some(agy) = on_path("agy") else {
        return check_agy_hooks(None, AgyHooks::NotInstalled);
    };
    let version = agy_version(&agy);
    let listing = list_agy_hooks().unwrap_or_else(|err| HookListing::Refused(err.into_reason()));
    let hooks = match &listing {
        HookListing::Loaded => AgyHooks::Loaded,
        HookListing::NotLoaded(reason) => AgyHooks::NotLoaded(reason),
        HookListing::Refused(error) => AgyHooks::Refused(error),
    };
    check_agy_hooks(version.as_deref(), hooks)
}

/// Returns what `agy` lists in a new environment, or an error when egregore cannot build one. The environment goes in a
/// temporary directory, since a sandbox mounts the state directory read-only.
fn list_agy_hooks() -> Result<HookListing> {
    let scratch = Scratch::create("agy-hooks")?;
    let machine = Machine::from_env()?.with_state_home(scratch.path());
    let agent = AgentEnvironment {
        role: Role::Implementation,
        repo: None,
        repo_root: None,
        declared: RoleEnvironment::default(),
    };
    let spec = to_environment_spec(&agent.to_environment_bundle(), CompactAt(ContextLimit::Default.tokens()));
    let hooks = AntigravityHooks::prepare(&spec, &machine)?;
    Ok(agy_listing(&hooks).unwrap_or_else(|err| HookListing::NotLoaded(err.into_reason())))
}

/// Checks the hooks file of the operator and of each role that sets one, as a launch on Antigravity does before it starts
/// `agy`. An archon takes its table from the machine config alone and serves no repository.
fn diagnose_antigravity_hooks_files(
    repo_path: &Path,
    machine_agents: &AgentsConfig,
    manifest_agents: &AgentsConfig,
) -> Vec<DoctorFinding> {
    let machine = match Machine::from_env() {
        Ok(machine) => machine,
        Err(err) => {
            let reason = err.into_reason();
            return vec![check_antigravity_hooks_file(ANTIGRAVITY_HOOKS, AntigravityHooksFile::Missing(&reason))];
        }
    };
    let own = machine.antigravity_hooks_file();
    let own = own.exists().then(|| diagnose_hooks_file(ANTIGRAVITY_HOOKS, &own));
    let of_role = |role: &Role, repo_root: Option<&Path>, declared: &RoleEnvironment| {
        diagnose_role_hooks_file(role, repo_root, declared, machine.home())
    };
    let built_in = Role::ALL
        .into_iter()
        .filter_map(|role| of_role(&role, Some(repo_path), &layered_table(&role, machine_agents, manifest_agents)));
    let archons = machine_agents
        .iter()
        .filter(|(role, _)| matches!(role, Role::Archon(_)))
        .filter_map(|(role, declared)| of_role(role, None, declared));
    own.into_iter().chain(built_in).chain(archons).collect()
}

/// Checks the hooks file that `declared` names for `role`. Returns `None` when it names none.
fn diagnose_role_hooks_file(
    role: &Role,
    repo_root: Option<&Path>,
    declared: &RoleEnvironment,
    home: &Path,
) -> Option<DoctorFinding> {
    let hooks = declared.declared_paths().find(|path| path.key == ANTIGRAVITY_HOOKS)?;
    let check = format!("agents.{role}.{ANTIGRAVITY_HOOKS}");
    Some(match existing_manifest_path(hooks, role.as_str(), repo_root, home) {
        Ok(path) => diagnose_hooks_file(&check, &path),
        Err(err) => check_antigravity_hooks_file(&check, AntigravityHooksFile::Missing(&err.into_reason())),
    })
}

fn diagnose_hooks_file(check: &str, path: &Path) -> DoctorFinding {
    match read_antigravity_hooks(path) {
        Ok(_) => check_antigravity_hooks_file(check, AntigravityHooksFile::Accepted(path)),
        Err(err) => check_antigravity_hooks_file(check, AntigravityHooksFile::Refused(&err.into_reason())),
    }
}

fn diagnose_compose(repo_path: &Path) -> Vec<DoctorFinding> {
    let listed = compose_projects().map_err(|err| err.to_string());
    let projects = listed.as_ref().map(Option::as_deref).map_err(String::as_str);
    let mut findings = vec![check_compose_networks(projects)];
    if let Ok(worktrees) = managed_worktrees_dir(repo_path) {
        findings.push(check_worktree_stacks(&worktrees, projects));
    }
    findings
}

fn diagnose_templates(repo_path: &Path, config: &ProjectConfig) -> Vec<DoctorFinding> {
    match template_scope(repo_path, config.forge.kind) {
        Ok(scope) => check_templates(&scope),
        Err(err) => vec![DoctorFinding {
            check: "templates".to_owned(),
            status: CheckStatus::Skip,
            detail: format!("cannot tell where the templates are: {err}"),
        }],
    }
}

fn diagnose_strata(machine: Option<&DaemonConfig>, search_path: Option<&std::ffi::OsStr>) -> Vec<DoctorFinding> {
    let entries = machine.map_or(&[][..], |cfg| cfg.strata.as_slice());
    if entries.is_empty() {
        return Vec::new();
    }
    let available = mem_available_gib().map_err(|err| err.to_string());
    check_strata(entries, search_path, available.as_ref().copied().map_err(String::as_str), probe_models)
}

/// Checks the archon files beside the machine config and in the checkout of each project it lists.
fn diagnose_archons(config: Option<&Path>) -> Result<Vec<DoctorFinding>> {
    let path = daemon_config_path(config)?;
    let text = read(&path)?;
    Ok(text.map_or_else(Vec::new, |text| check_archons(&CheckedArchons::read(&path, &text))))
}

fn diagnose_forge(
    repo: Option<&str>,
    config: Option<&ProjectConfig>,
    machine: Option<&DaemonConfig>,
) -> std::result::Result<Box<dyn CodeForge>, String> {
    let slug = repo.ok_or_else(|| "pass --repo <owner/repo> to read the repository on the forge".to_owned())?;
    let repo_id = RepoId::parse(slug).map_err(|err| err.to_string())?;
    let config = config.ok_or_else(|| "project manifest failed to load".to_owned())?;
    build_forge_with_machine(&repo_id, config, machine).map_err(|err| err.to_string())
}

fn diagnose_issue_statuses(
    repo: Option<&str>,
    machine: Option<&DaemonConfig>,
) -> std::result::Result<Vec<String>, String> {
    let slug = repo.ok_or_else(|| "pass --repo <owner/repo> to read the repository's issue statuses".to_owned())?;
    let repo_id = RepoId::parse(slug).map_err(|err| err.to_string())?;
    github_adapter(&repo_id, machine).and_then(|github| github.issue_statuses()).map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use egregore_factory_workflows::diagnose::{CheckStatus, DoctorFinding};

    use super::diagnose_passes;

    fn finding(status: CheckStatus) -> DoctorFinding {
        DoctorFinding { check: "queue".to_owned(), status, detail: String::new() }
    }

    #[test]
    fn diagnose_passes_with_a_warning_but_not_with_a_failure() {
        // Setup
        let warned = [finding(CheckStatus::Pass), finding(CheckStatus::Warn)];
        let failed = [finding(CheckStatus::Warn), finding(CheckStatus::Fail)];

        // Execute / Assert
        assert!(diagnose_passes(&warned));
        assert!(!diagnose_passes(&failed));
    }
}

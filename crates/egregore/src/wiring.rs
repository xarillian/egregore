//! Adapter construction and configuration loading shared across CLI commands.

use std::env;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::slice;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use egregore_contracts::xdg::MANIFEST_DEFAULTS_ENV;
use egregore_contracts::{AgentSession, ContextLimit};
use egregore_factory_classify::chorus::{ChorusDecideAdapter, DecisionQueue};
use egregore_factory_classify::harness_vote::HarnessClassifierAdapter;
use egregore_factory_classify::jev::JevAdapter;
use egregore_factory_forge::forgejo::{ForgejoAdapter, StagedForgejoTracker};
use egregore_factory_forge::github::{GitHubAdapter, GitHubAppTokenProvider, GitHubAuth};
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_forge::linear::LinearAdapter;
use egregore_factory_ledger::{SqliteLedger, SqliteStageStore};
use egregore_factory_rules::archon_checks::CheckedArchons;
use egregore_factory_rules::config::{
    BranchSource, ClassifierBackendKind, ClassifierConfig, ForgeKind, MISSING_MAINTAINER, ManifestDefaults,
    ProjectConfig, TrackerConfig, TrackerKind,
};
use egregore_factory_rules::daemon::{DaemonConfig, Identity, ProjectEntry};
use egregore_factory_rules::decision::{DecisionChoice, choose_decision_model, choose_lint_fallback};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::hooks::BodyRules;
use egregore_factory_rules::model_attribution::ModelAttribution;
use egregore_factory_rules::ports::{
    ClassifierBackend, CodeForge, HarnessCommandBuilder, IssueTracker, RepoId, StageStore, UsageLimit,
};
use egregore_factory_rules::secrets::Secret;
use egregore_factory_rules::templates::{PULL_REQUEST, TemplateScope, machine_templates_dir};
use egregore_factory_workflows::daemon::{OwnedProject, PolledProject, WaitingProject};
use egregore_harness_adapters::launch::build_command;
use egregore_harness_adapters::transcript::activity::last_message;
use egregore_harness_core::HarnessKind;
use egregore_harness_core::launch::LaunchSpec;
use egregore_harness_env::environment::Machine;
use egregore_harness_env::identity::{
    AgentIdentityConfig, IdentityPreflight, ServitorLaunch, default_gh_config_dir, default_tool_dir,
    egregore_credential_helper,
};
use egregore_harness_env::usage_limit::{looks_rate_limited, usage_limit_on_screen};
use egregore_swarm_runtime::git::{LocalGit, checkout_root, main_checkout_root, record_default_branch};
use egregore_swarm_runtime::herdr::HerdrAdapter;
use egregore_swarm_runtime::pi_catalog::require_model_window;
use jiff::tz::TimeZone;

use crate::credentials::{forgejo_token, github_auth, gitlab_token, linear_auth, require_key, require_secret};
use crate::needed_secrets::{project_needs, why_it_waits};
use crate::projects::{ProjectScope, chosen_projects};

/// Exit code for a lint or dry run that could not run, so CI can tell a broken setup from a change that failed.
pub(crate) const COULD_NOT_RUN: u8 = 2;

/// Reports why a command could not run and returns [`COULD_NOT_RUN`].
pub(crate) fn could_not_run(err: &Error) -> ExitCode {
    report_could_not_run(&format!("Error: {err}"))
}

/// Writes `report` to stderr and returns [`COULD_NOT_RUN`].
pub(crate) fn report_could_not_run(report: &str) -> ExitCode {
    // The exit code already says the command could not run, so a closed stderr loses only the detail.
    drop(writeln!(io::stderr().lock(), "{report}"));
    ExitCode::from(COULD_NOT_RUN)
}

pub(crate) fn now_epoch_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub(crate) fn load_daemon_config(config_path: Option<&Path>) -> Result<DaemonConfig> {
    DaemonConfig::load(&daemon_config_path(config_path)?)
}

/// Loads the machine config with the archons that each of its projects defines.
pub(crate) fn load_daemon_config_with_projects(config_path: Option<&Path>) -> Result<DaemonConfig> {
    DaemonConfig::load_with_projects(&daemon_config_path(config_path)?)
}

/// Returns `path`, or else where the machine config lives by default.
pub(crate) fn daemon_config_path(path: Option<&Path>) -> Result<PathBuf> {
    path.map_or_else(DaemonConfig::default_path, |path| Ok(path.to_path_buf()))
}

/// Returns the machine config at the default path when it loads, for commands that run without one.
pub(crate) fn readable_machine_config() -> Option<DaemonConfig> {
    load_optional_daemon_config(None).ok().flatten()
}

pub(crate) fn load_optional_daemon_config(path: Option<&Path>) -> Result<Option<DaemonConfig>> {
    if let Some(p) = path {
        return Ok(Some(DaemonConfig::load(p)?));
    }
    DaemonConfig::load_if_present(&DaemonConfig::default_path()?)
}

/// Loads the machine config with each archon whose file loads, and names on stderr why another does not. A running
/// daemon goes on without the archons of a broken file, so a command about that daemon must too.
pub(crate) fn load_daemon_config_with_valid_archons(config_path: Option<&Path>) -> Result<DaemonConfig> {
    let path = daemon_config_path(config_path)?;
    let text =
        fs::read_to_string(&path).map_err(|err| Error::Config(format!("failed to read {}: {err}", path.display())))?;
    let checked = CheckedArchons::read(&path, &text);
    for error in checked.files.iter().filter_map(|file| file.archon.as_ref().err()) {
        writeln!(io::stderr().lock(), "Left out an archon: {error}")?;
    }
    checked.config
}

/// Loads the config as [`load_daemon_config_with_valid_archons`] does, or returns `None` when `path` names no file and
/// none is at the default path.
pub(crate) fn load_optional_daemon_config_with_valid_archons(path: Option<&Path>) -> Result<Option<DaemonConfig>> {
    let is_expected = path.is_some() || DaemonConfig::default_path()?.is_file();
    is_expected.then(|| load_daemon_config_with_valid_archons(path)).transpose()
}

/// Returns the file whose `[defaults]` manifests run over: the machine config at `config`, or else the file the daemon
/// hands a sandboxed agent, or else the machine config at its default path.
///
/// # Errors
///
/// Returns [`Error::Config`] when the default path cannot be worked out.
pub(crate) fn defaults_path(config: Option<&Path>) -> Result<PathBuf> {
    let handed_over = env::var_os(MANIFEST_DEFAULTS_ENV).filter(|path| !path.is_empty());
    match (config, handed_over) {
        (None, Some(path)) => Ok(path.into()),
        _ => daemon_config_path(config),
    }
}

/// Returns the `[defaults]` of the file at [`defaults_path`], or none when no file is there and `config` names none.
///
/// # Errors
///
/// Returns [`Error::Config`] when the file does not load, since a manifest read without its defaults could send its
/// work elsewhere.
pub(crate) fn manifest_defaults(config: Option<&Path>) -> Result<ManifestDefaults> {
    let path = defaults_path(config)?;
    let machine = match config {
        Some(_) => Some(DaemonConfig::load(&path)?),
        None => DaemonConfig::load_if_present(&path)?,
    };
    Ok(machine.map_or_else(ManifestDefaults::default, |machine| machine.defaults))
}

pub(crate) fn resolve_ledger_path(path: Option<&Path>) -> Result<PathBuf> {
    match path {
        Some(path) => Ok(path.to_path_buf()),
        None => SqliteLedger::default_path(),
    }
}

/// Returns `named`, or else this machine's `egregore.db` when it exists. CI has none.
pub(crate) fn existing_database(named: Option<PathBuf>) -> Result<Option<PathBuf>> {
    match named {
        Some(path) => Ok(Some(path)),
        None => Ok(Some(SqliteLedger::default_path()?).filter(|path| path.is_file())),
    }
}

pub(crate) fn open_ledger(path: Option<&Path>) -> Result<SqliteLedger> {
    SqliteLedger::open(&resolve_ledger_path(path)?)
}

pub(crate) fn open_optional_ledger(path: Option<&Path>) -> Result<Option<SqliteLedger>> {
    path.map(|p| open_ledger(Some(p))).transpose()
}

/// A project's manifest, read before any adapter is built.
pub(crate) struct LoadedProject {
    pub(crate) repo: RepoId,
    pub(crate) path: PathBuf,
    pub(crate) config: ProjectConfig,
}

pub(crate) fn open_projects(
    entries: &[ProjectEntry],
    daemon_cfg: &DaemonConfig,
    ledger_path: Option<&Path>,
) -> Result<Vec<OwnedProject>> {
    connect_projects(load_projects(entries, &daemon_cfg.defaults)?, daemon_cfg, ledger_path)
}

fn load_projects(entries: &[ProjectEntry], defaults: &ManifestDefaults) -> Result<Vec<LoadedProject>> {
    entries.iter().map(|entry| load_project(entry, defaults)).collect()
}

pub(crate) fn load_project(entry: &ProjectEntry, defaults: &ManifestDefaults) -> Result<LoadedProject> {
    Ok(LoadedProject {
        repo: RepoId::parse(&entry.repo)?,
        path: entry.path.clone(),
        config: ProjectConfig::load_layered(&entry.path, defaults)?,
    })
}

/// Returns the manifest of `repo` over the defaults of `machine`.
pub(crate) fn project_config(machine: &DaemonConfig, repo: &RepoId) -> Result<ProjectConfig> {
    Ok(load_project(machine.known_project(&repo.to_string())?, &machine.defaults)?.config)
}

pub(crate) fn connect_projects(
    loaded: Vec<LoadedProject>,
    daemon_cfg: &DaemonConfig,
    ledger_path: Option<&Path>,
) -> Result<Vec<OwnedProject>> {
    let github_auth = shared_github_auth(&loaded, daemon_cfg)?;
    loaded.into_iter().map(|project| connect_project(project, github_auth.as_ref(), daemon_cfg, ledger_path)).collect()
}

/// Returns one GitHub login for all of `loaded`, or `None` when none of them is on GitHub.
fn shared_github_auth<'p>(
    loaded: impl IntoIterator<Item = &'p LoadedProject>,
    daemon_cfg: &DaemonConfig,
) -> Result<Option<GitHubAuth>> {
    let needs_github = loaded.into_iter().any(|project| {
        project.config.forge.kind == ForgeKind::GitHub || project.config.tracker.kind == TrackerKind::GitHub
    });
    if needs_github { github_auth(Some(daemon_cfg)).map(Some) } else { Ok(None) }
}

/// Connects each of `loaded` that has every key it cannot run without. The others wait. Keeps the order.
pub(crate) fn connect_polled(
    loaded: Vec<LoadedProject>,
    daemon_cfg: &DaemonConfig,
    ledger_path: Option<&Path>,
) -> Result<Vec<PolledProject>> {
    let checked: Vec<(LoadedProject, Option<String>)> = loaded
        .into_iter()
        .map(|project| {
            let reason = why_it_waits(&project_needs(daemon_cfg, &project), require_key);
            (project, reason)
        })
        .collect();
    let ready = checked.iter().filter(|(_, reason)| reason.is_none()).map(|(project, _)| project);
    let github_auth = shared_github_auth(ready, daemon_cfg)?;
    checked
        .into_iter()
        .map(|(project, reason)| connect_or_wait(project, reason, github_auth.as_ref(), daemon_cfg, ledger_path))
        .collect()
}

/// Connects `project`, unless there is a `reason` that it waits.
fn connect_or_wait(
    project: LoadedProject,
    reason: Option<String>,
    github: Option<&GitHubAuth>,
    daemon_cfg: &DaemonConfig,
    ledger_path: Option<&Path>,
) -> Result<PolledProject> {
    let Some(reason) = reason else {
        return connect_project(project, github, daemon_cfg, ledger_path).map(on_branch_of_forge);
    };
    let LoadedProject { repo, path, config } = project;
    Ok(PolledProject::Waiting(WaitingProject { repo, path, config, reason }))
}

/// Returns the default branch that `forge` names, and records it in the checkout at `path` for the commands that agents
/// run there. The daemon does not trust the recorded one, because an agent can change it.
fn branch_of_forge(forge: &dyn CodeForge, path: &Path) -> Result<String> {
    let branch = forge.default_branch()?;
    record_default_branch(path, &branch)?;
    Ok(branch)
}

/// Connects a project whose keys are all there to its forge and tracker, on the default branch that its manifest names or
/// its checkout recorded.
fn connect_project(
    LoadedProject { repo, path, config }: LoadedProject,
    github: Option<&GitHubAuth>,
    daemon_cfg: &DaemonConfig,
    ledger_path: Option<&Path>,
) -> Result<OwnedProject> {
    let forge = build_forge_with_auth(&repo, &config, github, Some(daemon_cfg))?;
    let tracker = build_tracker_with_auth(&repo, &config, github, Some(daemon_cfg), ledger_path)?;
    Ok(OwnedProject { repo, path, config, tracker, forge })
}

/// Puts `project` on the default branch that its forge names now, unless its manifest names one. It waits while the forge
/// does not answer.
fn on_branch_of_forge(mut project: OwnedProject) -> PolledProject {
    if project.config.branch_source == BranchSource::Forge {
        match branch_of_forge(project.forge.as_ref(), &project.path) {
            Ok(branch) => project.config.default_branch = branch,
            Err(err) => {
                let OwnedProject { repo, path, config, .. } = project;
                let reason = format!("its default branch cannot be read: {err}");
                return PolledProject::Waiting(WaitingProject { repo, path, config, reason });
            }
        }
    }
    PolledProject::Connected(project)
}

/// Rebuilds `project` from a manifest that changed while the daemon runs, refusing one it cannot run. A project whose key
/// is missing waits.
pub(crate) fn reconnect_project(
    daemon_cfg: &DaemonConfig,
    project: LoadedProject,
    ledger_path: Option<&Path>,
) -> Result<PolledProject> {
    require_runnable(slice::from_ref(&project))?;
    let reason = why_it_waits(&project_needs(daemon_cfg, &project), require_key);
    connect_or_wait(project, reason, None, daemon_cfg, ledger_path)
}

/// Loads the projects `egregore daemon run` would poll in `scope`, refusing them all when any manifest is not fit to
/// run.
pub(crate) fn load_runnable_projects(daemon_cfg: &DaemonConfig, scope: &ProjectScope) -> Result<Vec<LoadedProject>> {
    let loaded = load_projects(&chosen_projects(daemon_cfg, scope)?, &daemon_cfg.defaults)?;
    require_runnable(&loaded)?;
    Ok(loaded)
}

/// Returns the projects a changed machine config polls in `scope`. One in `polled` keeps the manifest it runs by, so a
/// manifest that is broken now cannot block the config. Any other has to be fit to run, as at startup.
pub(crate) fn reload_projects(
    daemon_cfg: &DaemonConfig,
    scope: &ProjectScope,
    polled: &[&PolledProject],
) -> Result<Vec<LoadedProject>> {
    let reload = |entry: &ProjectEntry| {
        let repo = RepoId::parse(&entry.repo)?;
        if let Some(project) = polled.iter().find(|project| project.is_at(&repo, &entry.path)) {
            return Ok(LoadedProject { repo, path: entry.path.clone(), config: project.config().clone() });
        }
        let added = load_project(entry, &daemon_cfg.defaults)?;
        require_runnable(slice::from_ref(&added))?;
        Ok(added)
    };
    chosen_projects(daemon_cfg, scope)?.iter().map(reload).collect()
}

fn require_runnable(loaded: &[LoadedProject]) -> Result<()> {
    require_queue_sections(loaded)?;
    require_maintainers(loaded)
}

fn require_queue_sections(loaded: &[LoadedProject]) -> Result<()> {
    let missing: Vec<String> = loaded
        .iter()
        .filter(|project| project.config.queue.is_none())
        .map(|project| format!("\n  {}: {}", project.repo, ProjectConfig::manifest_path(&project.path).display()))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(Error::Config(format!(
        "egregore starts no project while any manifest lacks [queue]. Missing from:{}\nAdd [queue] to \
         each with the filters it should pick up by, or unfiltered = true to take every issue the tracker lists.",
        missing.concat()
    )))
}

fn require_maintainers(loaded: &[LoadedProject]) -> Result<()> {
    for project in loaded {
        if project.config.tracker.is_missing_maintainer() {
            return Err(Error::Config(format!("{}: {MISSING_MAINTAINER}", project.repo)));
        }
    }
    Ok(())
}

/// Wires `crates/harness/*` launch command construction and usage-limit parsing into [`HerdrAdapter`].
#[derive(Debug, Clone)]
pub(crate) struct StandardHarnessBuilder {
    identity: AgentIdentityConfig,
    zone: TimeZone,
    /// The `pi` that lists each model's context window.
    pi_bin: String,
    /// What each agent and aeon it launches is told about its limits.
    limits: Option<String>,
}

impl StandardHarnessBuilder {
    pub(crate) fn new(identity: AgentIdentityConfig) -> Self {
        Self { identity, zone: TimeZone::system(), pi_bin: "pi".to_owned(), limits: None }
    }

    /// Refuses a pi launch whose written limit is above its model's window. The Strata launcher runs first, so pi
    /// already lists a Strata model here.
    fn require_pi_window(&self, harness: &str, model: &str, limit: &ContextLimit) -> Result<()> {
        match HarnessKind::named(harness) {
            Some(HarnessKind::Pi) => require_model_window(&self.pi_bin, limit, model),
            Some(HarnessKind::Claude | HarnessKind::Antigravity) | None => Ok(()),
        }
    }

    fn with_limits(mut self, limits: Option<String>) -> Self {
        self.limits = limits;
        self
    }

    fn agent_launch_spec(&self, spec: &egregore_factory_rules::ports::AgentLaunchSpec) -> Result<LaunchSpec> {
        Ok(self.told_limits(egregore_swarm_core::launch::agent_to_launch_spec(spec)?))
    }

    fn aeon_launch_spec(&self, spec: &egregore_factory_rules::ports::AeonLaunchSpec) -> Result<LaunchSpec> {
        Ok(self.told_limits(egregore_swarm_core::launch::aeon_to_launch_spec(spec)?))
    }

    fn told_limits(&self, mut spec: LaunchSpec) -> LaunchSpec {
        spec.environment.limits.clone_from(&self.limits);
        spec
    }
}

impl HarnessCommandBuilder for StandardHarnessBuilder {
    fn preflight(&self) -> Result<()> {
        self.identity.preflight()
    }

    fn build_agent_command(&self, spec: &egregore_factory_rules::ports::AgentLaunchSpec) -> Result<Vec<String>> {
        // Point git at the repository's hooks from here, since the agent's sandbox sees `.git/config` read-only.
        egregore_harness_env::guardrails::run_start(&spec.worktree)?;
        self.require_pi_window(&spec.harness, &spec.model, &spec.context_limit)?;
        build_command(&self.agent_launch_spec(spec)?, &self.identity, &Machine::from_env()?)
    }

    fn build_aeon_command(&self, spec: &egregore_factory_rules::ports::AeonLaunchSpec) -> Result<Vec<String>> {
        self.require_pi_window(&spec.harness, &spec.model, &spec.context_limit)?;
        build_command(&self.aeon_launch_spec(spec)?, &self.identity, &Machine::from_env()?)
    }

    fn looks_rate_limited(&self, text: &str) -> bool {
        looks_rate_limited(text)
    }

    fn usage_limit_on_screen(&self, screen: &str, rested_at: u64) -> Option<UsageLimit> {
        usage_limit_on_screen(screen, rested_at, &self.zone)
    }

    fn last_message(&self, session: &AgentSession) -> Result<Option<String>> {
        let AgentSession { harness, transcript, .. } = session;
        last_message(HarnessKind::require_named(harness)?, transcript)
            .map_err(|err| Error::Config(format!("the transcript {} was not read: {err}", transcript.display())))
    }
}

/// Returns a Herdr launcher for read-only status checks (supports usage-limit screen parsing without launching).
pub(crate) fn build_readonly_herdr_launcher() -> HerdrAdapter {
    HerdrAdapter::default().with_command_builder(Arc::new(StandardHarnessBuilder::new(AgentIdentityConfig::Untouched)))
}

/// Returns the Herdr launcher, whose agent and aeon terminals act as this machine's identity and are told `limits`.
pub(crate) fn build_herdr_launcher(
    daemon_cfg: &DaemonConfig,
    config_path: Option<&Path>,
    limits: Option<String>,
) -> Result<HerdrAdapter> {
    let builder = StandardHarnessBuilder::new(agent_identity(daemon_cfg, config_path)?).with_limits(limits);
    Ok(HerdrAdapter::default().with_command_builder(Arc::new(builder)))
}

/// Returns who the tools of this machine's agents act as.
pub(crate) fn agent_identity(daemon_cfg: &DaemonConfig, config_path: Option<&Path>) -> Result<AgentIdentityConfig> {
    Ok(match daemon_cfg.identity() {
        Identity::Operator => AgentIdentityConfig::operator(Secret::variable_names()),
        Identity::Servitor => AgentIdentityConfig::Servitor(servitor_launch(daemon_cfg, config_path)?),
    })
}

fn servitor_launch(daemon_cfg: &DaemonConfig, config_path: Option<&Path>) -> Result<ServitorLaunch> {
    let preflight: Option<IdentityPreflight> = match &daemon_cfg.github_app {
        Some(app_cfg) => {
            let provider = Arc::new(GitHubAppTokenProvider::from_config(app_cfg)?.for_agents());
            Some(Arc::new(move || provider.token().map(drop)))
        }
        None => None,
    };
    Ok(ServitorLaunch {
        egregore_bin: env::current_exe()?,
        config_path: config_path.map(Path::to_path_buf),
        tool_dir: default_tool_dir()?,
        search_path: env::var_os("PATH"),
        gh_config_dir: default_gh_config_dir()?,
        unset_env_vars: Secret::variable_names().map(str::to_owned).collect(),
        preflight,
    })
}

/// Returns local git for a project, answering GitHub's credential prompts as the servitor's App when agents act as it.
pub(crate) fn build_local_git(forge_kind: ForgeKind, config_path: Option<&Path>) -> LocalGit {
    let git = LocalGit::for_forge(forge_kind);
    if forge_kind != ForgeKind::GitHub {
        return git;
    }
    let servitor = load_optional_daemon_config(config_path)
        .ok()
        .flatten()
        .is_some_and(|cfg| cfg.identity() == Identity::Servitor && cfg.github_app.is_some());
    if servitor && let Ok(bin) = env::current_exe() {
        return git.with_credential_helper(egregore_credential_helper(&bin, config_path));
    }
    git
}

pub(crate) fn build_forge(repo_id: &RepoId, config: &ProjectConfig) -> Result<Box<dyn CodeForge>> {
    build_forge_with_machine(repo_id, config, readable_machine_config().as_ref())
}

pub(crate) fn build_forge_with_machine(
    repo_id: &RepoId,
    config: &ProjectConfig,
    machine: Option<&DaemonConfig>,
) -> Result<Box<dyn CodeForge>> {
    build_forge_with_auth(repo_id, config, None, machine)
}

fn build_forge_with_auth(
    repo_id: &RepoId,
    config: &ProjectConfig,
    github: Option<&GitHubAuth>,
    machine: Option<&DaemonConfig>,
) -> Result<Box<dyn CodeForge>> {
    match config.forge.kind {
        ForgeKind::GitHub => {
            let auth = shared_or_own_github_auth(github, machine)?;
            Ok(Box::new(GitHubAdapter::with_auth(repo_id.clone(), auth).with_labels(config.labels.clone())))
        }
        ForgeKind::GitLab => Ok(Box::new(
            GitLabAdapter::new(repo_id.clone(), config.forge.host.as_deref(), gitlab_token()?)
                .with_labels(config.labels.clone()),
        )),
        ForgeKind::Forgejo => Ok(Box::new(
            ForgejoAdapter::new(repo_id.clone(), forgejo_api_base(config)?, forgejo_token()?)
                .with_labels(config.labels.clone())
                .with_maintainer(config.tracker.effective_maintainer(repo_id)),
        )),
    }
}

pub(crate) fn build_tracker(
    repo_id: &RepoId,
    config: &ProjectConfig,
    ledger_path: Option<&Path>,
) -> Result<Box<dyn IssueTracker>> {
    build_tracker_with_machine(repo_id, config, readable_machine_config().as_ref(), ledger_path)
}

pub(crate) fn build_tracker_with_machine(
    repo_id: &RepoId,
    config: &ProjectConfig,
    machine: Option<&DaemonConfig>,
    ledger_path: Option<&Path>,
) -> Result<Box<dyn IssueTracker>> {
    build_tracker_with_auth(repo_id, config, None, machine, ledger_path)
}

/// Opens the ledger's stage store, which a Forgejo tracker keeps its issue stages in.
fn stage_store(ledger_path: Option<&Path>) -> Result<Arc<dyn StageStore>> {
    Ok(Arc::new(SqliteStageStore::open(&resolve_ledger_path(ledger_path)?)?))
}

/// Returns the Forgejo API base URL a project names, requiring `host` in `[forge]` or `[tracker]`.
pub(crate) fn forgejo_api_base(config: &ProjectConfig) -> Result<String> {
    config
        .forge
        .host
        .as_deref()
        .or(config.tracker.host.as_deref())
        .map(egregore_factory_rules::config::ForgeConfig::forgejo_api_base)
        .ok_or_else(|| Error::Config("Forgejo requires host in [forge] or [tracker]".to_owned()))
}

fn build_tracker_with_auth(
    repo_id: &RepoId,
    config: &ProjectConfig,
    github: Option<&GitHubAuth>,
    machine: Option<&DaemonConfig>,
    ledger_path: Option<&Path>,
) -> Result<Box<dyn IssueTracker>> {
    match config.tracker.kind {
        TrackerKind::GitHub => {
            let auth = shared_or_own_github_auth(github, machine)?;
            Ok(Box::new(github_tracker(GitHubAdapter::with_auth(repo_id.clone(), auth), repo_id, config)))
        }
        TrackerKind::GitLab => {
            let host = config.tracker.host.as_deref().or(config.forge.host.as_deref());
            let gitlab = GitLabAdapter::new(repo_id.clone(), host, gitlab_token()?)
                .with_labels(config.labels.clone())
                .with_backlog(config.tracker.backlog());
            Ok(Box::new(gitlab.with_queue(config.queue_filter(), config.tracker.effective_maintainer(repo_id))))
        }
        TrackerKind::Linear => Ok(Box::new(linear_tracker(config, machine)?)),
        TrackerKind::Forgejo => {
            let adapter = ForgejoAdapter::new(repo_id.clone(), forgejo_api_base(config)?, forgejo_token()?)
                .with_labels(config.labels.clone())
                .with_queue(config.queue_filter(), config.tracker.effective_maintainer(repo_id));
            Ok(Box::new(StagedForgejoTracker::new(adapter, stage_store(ledger_path)?)))
        }
    }
}

fn github_tracker(github: GitHubAdapter, repo_id: &RepoId, config: &ProjectConfig) -> GitHubAdapter {
    github
        .with_labels(config.labels.clone())
        .with_backlog(config.tracker.backlog())
        .with_queue(config.queue_filter(), config.tracker.effective_maintainer(repo_id))
}

/// Returns the GitHub auth the caller already resolved, or else resolves `machine`'s.
fn shared_or_own_github_auth(github: Option<&GitHubAuth>, machine: Option<&DaemonConfig>) -> Result<GitHubAuth> {
    github.map_or_else(|| github_auth(machine), |auth| Ok(auth.clone()))
}

/// Builds the Linear tracker of `config`, acting as `machine`'s identity.
pub(crate) fn build_linear_tracker(
    config: &ProjectConfig,
    machine: Option<&DaemonConfig>,
) -> Result<Box<dyn IssueTracker>> {
    Ok(Box::new(linear_tracker(config, machine)?))
}

fn linear_tracker(config: &ProjectConfig, machine: Option<&DaemonConfig>) -> Result<LinearAdapter> {
    Ok(linear_adapter(&config.tracker, machine)?.with_labels(config.labels.clone()).with_queue(config.queue_filter()))
}

/// Builds the Linear adapter for `tracker`, acting as `machine`'s identity.
pub(crate) fn linear_adapter(tracker: &TrackerConfig, machine: Option<&DaemonConfig>) -> Result<LinearAdapter> {
    Ok(LinearAdapter::new(linear_auth(machine)?, tracker.states.clone()).with_tracker(tracker))
}

/// Builds the GitHub adapter, acting as `machine`'s identity.
pub(crate) fn github_adapter(repo_id: &RepoId, machine: Option<&DaemonConfig>) -> Result<GitHubAdapter> {
    Ok(GitHubAdapter::with_auth(repo_id.clone(), github_auth(machine)?))
}

/// Chooses the classifier for a triage run from the flag, the manifest, and the machine config's `[decision]` table.
pub(crate) fn triage_decision(
    flag: Option<&str>,
    machine_config: Option<&Path>,
    project: &ProjectConfig,
) -> Result<DecisionChoice> {
    choose_on_this_machine(flag, machine_config, &project.classifier)
}

/// Chooses the model that answers for `classifier` from the flag and the machine config's `[decision]` table.
fn choose_on_this_machine(
    flag: Option<&str>,
    machine_config: Option<&Path>,
    classifier: &ClassifierConfig,
) -> Result<DecisionChoice> {
    let machine = load_optional_daemon_config(machine_config)?;
    choose_decision_model(flag, classifier, machine.as_ref().and_then(|m| m.decision.as_ref()))
}

pub(crate) fn build_classifier(choice: &DecisionChoice) -> Result<Option<Box<dyn ClassifierBackend>>> {
    match choice {
        DecisionChoice::Classifier(classifier) => build_manifest_classifier(classifier),
        DecisionChoice::Local { name, model } => {
            Ok(Some(Box::new(ChorusDecideAdapter::new(name.clone(), model, DecisionQueue::for_machine()?)?)))
        }
    }
}

fn build_manifest_classifier(classifier: &ClassifierConfig) -> Result<Option<Box<dyn ClassifierBackend>>> {
    match classifier.backend {
        ClassifierBackendKind::Jev => {
            let key = require_secret(Secret::TypesafeApiKey)?;
            Ok(Some(Box::new(JevAdapter::new(key).with_model(classifier.model.clone()))))
        }
        ClassifierBackendKind::Harness => {
            let adapter = HarnessClassifierAdapter::new(
                classifier.effective_harness_command(),
                classifier.samples,
                classifier.model.clone(),
            )?;
            Ok(Some(Box::new(adapter)))
        }
        ClassifierBackendKind::Local => {
            Err(Error::Config("[classifier].backend = \"local\" runs only a machine decision model".to_owned()))
        }
        ClassifierBackendKind::None => Ok(None),
    }
}

/// Returns a connector to the model that judges a project's lints.
pub(crate) fn lint_judge<'a>(
    flag: Option<&'a str>,
    machine_config: Option<&'a Path>,
) -> impl Fn(&ProjectConfig) -> Result<Option<Box<dyn ClassifierBackend>>> + 'a {
    move |config| {
        build_classifier(&choose_on_this_machine(flag, machine_config, config.lint.judge(&config.classifier))?)
    }
}

/// Returns a connector to the decision model that judges a project's triage.
pub(crate) fn decision_model<'a>(
    flag: Option<&'a str>,
    machine_config: Option<&'a Path>,
) -> impl Fn(&ProjectConfig) -> Result<Option<Box<dyn ClassifierBackend>>> + 'a {
    move |config| build_classifier(&triage_decision(flag, machine_config, config)?)
}

/// Returns a connector to the local model that judges a project's lints when its own model cannot run, as its
/// `[lint].fallback` allows.
pub(crate) fn lint_fallback<'a>(
    flag: Option<&'a str>,
    machine_config: Option<&'a Path>,
) -> impl Fn(&ProjectConfig) -> Result<Option<Box<dyn ClassifierBackend>>> + 'a {
    move |config| {
        let machine = load_optional_daemon_config(machine_config)?;
        let decision = machine.as_ref().and_then(|m| m.decision.as_ref());
        match choose_lint_fallback(config.lint.fallback, flag, config.lint.judge(&config.classifier), decision) {
            Some(choice) => build_classifier(&choice),
            None => Ok(None),
        }
    }
}

/// Returns where to look for the templates of the project on `forge` whose checkout contains `path`, and for this
/// machine's.
pub(crate) fn template_scope(path: &Path, forge: ForgeKind) -> Result<TemplateScope> {
    Ok(TemplateScope {
        checkout: checkout_root(path)?,
        main_checkout: main_checkout_root(path)?,
        forge,
        machine_dir: Some(machine_templates_dir()?),
    })
}

/// Returns the rules for a pull request body from the checkout that contains `path`, and from this process's model
/// attribution setting.
pub(crate) fn body_rules(path: &Path, forge: ForgeKind) -> Result<BodyRules> {
    let template = PULL_REQUEST.find(&template_scope(path, forge)?)?;
    Ok(BodyRules { template, attribution: ModelAttribution::from_env() })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use egregore_contracts::ContextLimit;
    use egregore_contracts::fingerprint::Fingerprint;
    use egregore_factory_rules::config::ProjectConfig;
    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::environment::AgentEnvironment;
    use egregore_factory_rules::ports::{
        AeonLaunchSpec, AgentLaunchSpec, AgentWork, HarnessCommandBuilder as _, IssueId, LaunchRoom, RepoId,
    };
    use egregore_harness_env::identity::AgentIdentityConfig;
    use egregore_test_support::write_executable;

    use super::{LoadedProject, StandardHarnessBuilder, existing_database, reconnect_project};

    #[test]
    fn a_named_database_is_used_although_no_file_is_there_yet() {
        // Setup
        let named = std::env::temp_dir().join(format!("egregore-wiring-no-database-{}.db", std::process::id()));

        // Execute
        let used = existing_database(Some(named.clone())).expect("database");

        // Assert
        assert_eq!(used, Some(named));
    }

    #[test]
    fn a_pi_agent_and_a_pi_aeon_with_a_limit_above_their_models_window_get_no_command() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-wiring-pi-window-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        let pi = dir.join("pi");
        write_executable(
            &pi,
            "#!/bin/sh\nread -r request\nprintf '%s\\n' '{\"command\":\"get_available_models\",\"data\":{\"models\":[\
             {\"provider\":\"local\",\"id\":\"qwen\",\"contextWindow\":200000}]}}'\n",
        )
        .expect("write fake pi");
        let builder = StandardHarnessBuilder {
            pi_bin: pi.display().to_string(),
            ..StandardHarnessBuilder::new(AgentIdentityConfig::Untouched)
        };
        let context_limit = ContextLimit::Set { tokens: 300_000, key: "harnesses.pi.context_limit".to_owned() };
        let environment = AgentEnvironment::aeon_outside_projects(&BTreeMap::new()).to_environment_bundle();
        let agent = AgentLaunchSpec {
            name: "sigil".to_owned(),
            title: "#9: Work".to_owned(),
            heading: "(#9) Work".to_owned(),
            repo: RepoId::parse("acme/widgets").expect("repo"),
            harness: "pi".to_owned(),
            model: "local/qwen".to_owned(),
            effort: String::new(),
            context_limit: context_limit.clone(),
            work: AgentWork::Implement(IssueId::GitHub(9)).to_work_ref(),
            worktree: dir.clone(),
            branch: "egregore/issue-9".to_owned(),
            prompt: "go".to_owned(),
            shared_target_dir: None,
            environment: environment.clone(),
            fingerprint: Some(Fingerprint::parse("tst-abc123").expect("fingerprint")),
            issue: None,
            resume: None,
            room: LaunchRoom::Servitor,
        };
        let aeon = AeonLaunchSpec {
            name: "aeon".to_owned(),
            heading: "aeon".to_owned(),
            harness: "pi".to_owned(),
            model: "local/qwen".to_owned(),
            mode: None,
            effort: String::new(),
            context_limit,
            cwd: dir.clone(),
            prompt: "watch".to_owned(),
            environment,
        };

        // Execute
        let refusals = [builder.build_agent_command(&agent), builder.build_aeon_command(&aeon)];

        // Assert
        for refusal in refusals {
            let refusal = refusal.expect_err("limit above the window").to_string();
            assert!(refusal.contains("harnesses.pi.context_limit is 300000"), "{refusal}");
        }
        drop(std::fs::remove_dir_all(&dir));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_spec_agent_an_implementing_agent_and_the_aeon_are_each_told_the_limits_they_share() {
        use egregore_contracts::ContextLimit;
        use egregore_factory_rules::environment::{AgentEnvironment, AgentsConfig};
        use egregore_factory_rules::fingerprint::Fingerprint;
        use egregore_factory_rules::ports::{AeonLaunchSpec, AgentLaunchSpec, AgentWork, IssueId, LaunchRoom};
        use egregore_harness_env::identity::AgentIdentityConfig;
        use egregore_swarm_runtime::agent_limits::agent_limits_context;
        use egregore_swarm_runtime::agent_slice::Shares;
        use egregore_swarm_runtime::sandbox::SandboxHost;

        use super::StandardHarnessBuilder;

        // Setup
        let shares = Shares::of_machine(&DaemonConfig::parse("").expect("machine config"));
        let host = SandboxHost {
            systemd_run: Some("/usr/bin/systemd-run".into()),
            slice_shares: shares,
            ..SandboxHost::for_machine().expect("host")
        };
        let builder = StandardHarnessBuilder::new(AgentIdentityConfig::Untouched)
            .with_limits(agent_limits_context(&host, None).expect("limits"));
        let environment = |role: &str| {
            let mut bundle = AgentEnvironment::aeon_outside_projects(&AgentsConfig::new()).to_environment_bundle();
            bundle.profile_label = role.to_owned();
            bundle
        };
        let agent = |role: &str, work: AgentWork| AgentLaunchSpec {
            name: "ldthmrgp".to_owned(),
            title: "#605: Limits".to_owned(),
            heading: "(#605) Limits".to_owned(),
            repo: RepoId::parse("acme/app").expect("repo"),
            harness: "claude".to_owned(),
            model: String::new(),
            effort: String::new(),
            work: work.to_work_ref(),
            worktree: "/wt".into(),
            branch: "main".to_owned(),
            prompt: "Do #605".to_owned(),
            shared_target_dir: None,
            environment: environment(role),
            context_limit: ContextLimit::Default,
            fingerprint: Some(Fingerprint::parse("servitor-abc123").expect("fingerprint")),
            issue: None,
            resume: None,
            room: LaunchRoom::Servitor,
        };
        let aeon = AeonLaunchSpec {
            name: "aeon".to_owned(),
            heading: "aeon".to_owned(),
            harness: "claude".to_owned(),
            model: String::new(),
            mode: None,
            effort: String::new(),
            cwd: "/work".into(),
            prompt: "Run the factory".to_owned(),
            environment: environment("aeon"),
            context_limit: ContextLimit::Default,
        };
        let issue = IssueId::GitHub(605);

        // Execute
        let launches = [
            builder.agent_launch_spec(&agent("spec", AgentWork::Spec(issue.clone()))),
            builder.agent_launch_spec(&agent("implementation", AgentWork::Implement(issue))),
            builder.aeon_launch_spec(&aeon),
        ];

        // Assert
        for launch in launches {
            let told = launch.expect("launch spec").environment.limits.expect("limits");
            assert!(
                told.contains("agents that Egregore starts on this machine, and the processes they run, share"),
                "{told}"
            );
            assert!(told.contains("CPU cores and") && told.contains("GiB of memory"), "{told}");
        }
    }

    #[test]
    fn a_manifest_that_drops_queue_while_the_daemon_runs_is_refused() {
        // Setup
        let machine = DaemonConfig::parse("").expect("machine config");
        let repo = RepoId::parse("acme/widgets").expect("repo");
        let without_queue = ProjectConfig::parse("default_branch = \"main\"\n").expect("manifest");

        // Execute
        let project = LoadedProject { repo, path: PathBuf::from("/src/widgets"), config: without_queue };
        let refused = reconnect_project(&machine, project, None);

        // Assert
        let message = refused.expect_err("no [queue]").to_string();
        assert!(message.contains("lacks [queue]"), "{message}");
        assert!(message.contains("acme/widgets: /src/widgets/.agents/egregore.toml"), "{message}");
    }
}

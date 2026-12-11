//! Adapter construction, secret lookup, and configuration loading shared across CLI commands.

use std::env;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use egregore_classify::chorus::{ChorusDecideAdapter, DecisionQueue};
use egregore_classify::harness_vote::HarnessClassifierAdapter;
use egregore_classify::jev::JevAdapter;
use egregore_domain::config::{
    ClassifierBackendKind, ClassifierConfig, ForgeKind, MISSING_LINEAR_MAINTAINER, ProjectConfig, TrackerConfig,
    TrackerKind,
};
use egregore_domain::daemon::{DaemonConfig, ProjectEntry};
use egregore_domain::decision::{DecisionChoice, choose_decision_model, choose_lint_fallback};
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{ClassifierBackend, CodeForge, IssueTracker, RepoId};
use egregore_engine::daemon::ProjectHandle;
use egregore_engine::diagnose::LinearIdentityMode;
use egregore_engine::digest::DigestDelivery;
use egregore_forge::github::{GitHubAdapter, GitHubAppTokenProvider, GitHubAuth};
use egregore_forge::gitlab::GitLabAdapter;
use egregore_forge::linear::{LinearAdapter, LinearAuth};
use egregore_harnesses::identity::IdentityPreflight;
use egregore_ledger::SqliteLedger;
use egregore_runtime::email::ResendEmailAdapter;
use egregore_runtime::git::{LocalGit, egregore_credential_helper};
use egregore_runtime::herdr::{AgentIdentityConfig, GitHubAppLaunchIdentity, HerdrAdapter, default_gh_config_dir};

use crate::github_token::resolve_github_auth;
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
    if writeln!(io::stderr().lock(), "{report}").is_err() {
        return ExitCode::from(COULD_NOT_RUN);
    }
    ExitCode::from(COULD_NOT_RUN)
}

pub(crate) fn now_epoch_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub(crate) fn load_daemon_config(config_path: Option<&Path>) -> Result<DaemonConfig> {
    let cfg_path = match config_path {
        Some(p) => p.to_path_buf(),
        None => DaemonConfig::default_path()?,
    };
    DaemonConfig::load(&cfg_path)
}

pub(crate) fn load_optional_daemon_config(path: Option<&Path>) -> Result<Option<DaemonConfig>> {
    if let Some(p) = path {
        return Ok(Some(DaemonConfig::load(p)?));
    }
    let default_path = DaemonConfig::default_path()?;
    if default_path.is_file() {
        return Ok(Some(DaemonConfig::load(&default_path)?));
    }
    Ok(None)
}

pub(crate) fn resolve_ledger_path(path: Option<&Path>) -> Result<PathBuf> {
    match path {
        Some(path) => Ok(path.to_path_buf()),
        None => SqliteLedger::default_path(),
    }
}

pub(crate) fn open_ledger(path: Option<&Path>) -> Result<SqliteLedger> {
    SqliteLedger::open(&resolve_ledger_path(path)?)
}

pub(crate) fn open_optional_ledger(path: Option<&Path>) -> Result<Option<SqliteLedger>> {
    path.map(|p| open_ledger(Some(p))).transpose()
}

pub(crate) struct OwnedProject {
    pub(crate) repo: RepoId,
    pub(crate) path: PathBuf,
    pub(crate) config: ProjectConfig,
    pub(crate) forge: Box<dyn CodeForge>,
    pub(crate) tracker: Box<dyn IssueTracker>,
}

impl OwnedProject {
    pub(crate) fn handle(&self) -> ProjectHandle<'_> {
        ProjectHandle {
            repo: self.repo.clone(),
            path: self.path.clone(),
            config: self.config.clone(),
            tracker: self.tracker.as_ref(),
            forge: self.forge.as_ref(),
        }
    }
}

/// A project's manifest, read before any adapter is built.
pub(crate) struct LoadedProject {
    pub(crate) repo: RepoId,
    pub(crate) path: PathBuf,
    pub(crate) config: ProjectConfig,
}

pub(crate) fn open_projects(entries: &[ProjectEntry], daemon_cfg: &DaemonConfig) -> Result<Vec<OwnedProject>> {
    connect_projects(load_projects(entries)?, daemon_cfg)
}

fn load_projects(entries: &[ProjectEntry]) -> Result<Vec<LoadedProject>> {
    entries
        .iter()
        .map(|entry| {
            Ok(LoadedProject {
                repo: RepoId::parse(&entry.repo)?,
                path: entry.path.clone(),
                config: ProjectConfig::load_from_repo(&entry.path)?,
            })
        })
        .collect()
}

pub(crate) fn connect_projects(loaded: Vec<LoadedProject>, daemon_cfg: &DaemonConfig) -> Result<Vec<OwnedProject>> {
    let github_auth = daemon_cfg.github_app.as_ref().map(|cfg| resolve_github_auth(Some(cfg))).transpose()?;
    loaded
        .into_iter()
        .map(|LoadedProject { repo, path, config }| {
            let forge = build_forge_with_auth(&repo, &config, github_auth.as_ref())?;
            let tracker = build_tracker_with_auth(&repo, &config, github_auth.as_ref())?;
            Ok(OwnedProject { repo, path, config, forge, tracker })
        })
        .collect()
}

/// Loads the projects `egregore daemon run` would poll in `scope`, refusing them all when any manifest is not fit to
/// run.
pub(crate) fn load_runnable_projects(daemon_cfg: &DaemonConfig, scope: &ProjectScope) -> Result<Vec<LoadedProject>> {
    let loaded = load_projects(&chosen_projects(daemon_cfg, scope)?)?;
    require_pickup_sections(&loaded)?;
    require_linear_maintainers(&loaded)?;
    Ok(loaded)
}

fn require_pickup_sections(loaded: &[LoadedProject]) -> Result<()> {
    let missing: Vec<String> = loaded
        .iter()
        .filter(|project| project.config.pickup.is_none())
        .map(|project| format!("\n  {}: {}", project.repo, project.path.join(".agents/egregore.toml").display()))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(Error::Config(format!(
        "egregore daemon run starts no project while any manifest lacks [pickup]. Missing from:{}\nAdd [pickup] to \
         each with the filters it should pick up by, or unfiltered = true to take every issue the tracker lists.",
        missing.concat()
    )))
}

fn require_linear_maintainers(loaded: &[LoadedProject]) -> Result<()> {
    for project in loaded {
        if project.config.tracker.missing_required_maintainer() {
            return Err(Error::Config(format!("{}: {MISSING_LINEAR_MAINTAINER}", project.repo)));
        }
    }
    Ok(())
}

pub(crate) fn build_herdr_launcher(daemon_cfg: &DaemonConfig, config_path: Option<&Path>) -> Result<HerdrAdapter> {
    let github_app = match &daemon_cfg.github_app {
        Some(app_cfg) => {
            let provider = Arc::new(GitHubAppTokenProvider::from_config(app_cfg)?);
            let preflight: IdentityPreflight = Arc::new(move || {
                let _token = provider.token()?;
                Ok(())
            });
            Some(GitHubAppLaunchIdentity {
                gh_config_dir: default_gh_config_dir()?,
                egregore_bin: env::current_exe()?,
                config_path: config_path.map(Path::to_path_buf),
                preflight: Some(preflight),
            })
        }
        None => None,
    };
    let identity = AgentIdentityConfig {
        github_app,
        linear_oauth: linear_identity_mode() == LinearIdentityMode::OAuthClientCredentials,
    };
    Ok(HerdrAdapter::default().with_agent_identity(identity))
}

pub(crate) fn build_local_git(forge_kind: ForgeKind, config_path: Option<&Path>) -> LocalGit {
    let git = LocalGit::for_forge(forge_kind);
    if forge_kind != ForgeKind::GitHub {
        return git;
    }
    let has_app = load_optional_daemon_config(config_path).ok().flatten().is_some_and(|cfg| cfg.github_app.is_some());
    if has_app && let Ok(bin) = env::current_exe() {
        return git.with_credential_helper(egregore_credential_helper(&bin, config_path));
    }
    git
}

pub(crate) fn build_forge(repo_id: &RepoId, config: &ProjectConfig) -> Result<Box<dyn CodeForge>> {
    let machine = load_optional_daemon_config(None).ok().flatten();
    build_forge_with_machine(repo_id, config, machine.as_ref())
}

pub(crate) fn build_forge_with_machine(
    repo_id: &RepoId,
    config: &ProjectConfig,
    machine: Option<&DaemonConfig>,
) -> Result<Box<dyn CodeForge>> {
    match config.forge.kind {
        ForgeKind::GitHub => Ok(Box::new(github_adapter(repo_id, machine)?)),
        ForgeKind::GitLab => build_forge_with_auth(repo_id, config, None),
    }
}

fn build_forge_with_auth(
    repo_id: &RepoId,
    config: &ProjectConfig,
    github_auth: Option<&GitHubAuth>,
) -> Result<Box<dyn CodeForge>> {
    match config.forge.kind {
        ForgeKind::GitHub => {
            let auth = match github_auth {
                Some(auth) => auth.clone(),
                None => resolve_github_auth(None)?,
            };
            Ok(Box::new(GitHubAdapter::with_auth(repo_id.clone(), auth)))
        }
        ForgeKind::GitLab => {
            Ok(Box::new(GitLabAdapter::new(repo_id.clone(), config.forge.host.as_deref(), require_gitlab_token()?)))
        }
    }
}

pub(crate) fn build_tracker(repo_id: &RepoId, config: &ProjectConfig) -> Result<Box<dyn IssueTracker>> {
    match config.tracker.kind {
        TrackerKind::GitHub => {
            let machine = load_optional_daemon_config(None).ok().flatten();
            let github = github_adapter(repo_id, machine.as_ref())?;
            Ok(Box::new(github_tracker(github, repo_id, config)))
        }
        TrackerKind::GitLab | TrackerKind::Linear => build_tracker_with_auth(repo_id, config, None),
    }
}

fn build_tracker_with_auth(
    repo_id: &RepoId,
    config: &ProjectConfig,
    github_auth: Option<&GitHubAuth>,
) -> Result<Box<dyn IssueTracker>> {
    match config.tracker.kind {
        TrackerKind::GitHub => {
            let auth = match github_auth {
                Some(auth) => auth.clone(),
                None => resolve_github_auth(None)?,
            };
            Ok(Box::new(github_tracker(GitHubAdapter::with_auth(repo_id.clone(), auth), repo_id, config)))
        }
        TrackerKind::GitLab => {
            let gitlab = GitLabAdapter::new(repo_id.clone(), config.forge.host.as_deref(), require_gitlab_token()?);
            Ok(Box::new(gitlab.with_pickup(config.pickup_filter(), config.tracker.effective_maintainer(repo_id))))
        }
        TrackerKind::Linear => build_linear_tracker(config),
    }
}

fn github_tracker(github: GitHubAdapter, repo_id: &RepoId, config: &ProjectConfig) -> GitHubAdapter {
    github.with_pickup(config.pickup_filter(), config.tracker.effective_maintainer(repo_id))
}

pub(crate) fn build_linear_tracker(config: &ProjectConfig) -> Result<Box<dyn IssueTracker>> {
    Ok(Box::new(linear_adapter(&config.tracker)?.with_pickup(config.pickup_filter())))
}

pub(crate) fn linear_adapter(tracker: &TrackerConfig) -> Result<LinearAdapter> {
    Ok(LinearAdapter::new(require_linear_auth()?, tracker.states.clone()).with_tracker(tracker))
}

/// Builds the GitHub adapter, authenticating as the machine's GitHub App when it configures one.
pub(crate) fn github_adapter(repo_id: &RepoId, machine: Option<&DaemonConfig>) -> Result<GitHubAdapter> {
    let auth = resolve_github_auth(machine.and_then(|m| m.github_app.as_ref()))?;
    Ok(GitHubAdapter::with_auth(repo_id.clone(), auth))
}

/// Chooses the classifier for a triage run from the flag, the manifest, and the machine config's `[decision]` table.
pub(crate) fn triage_decision(
    flag: Option<&str>,
    machine_config: Option<&Path>,
    project: &ProjectConfig,
) -> Result<DecisionChoice> {
    let machine = load_optional_daemon_config(machine_config)?;
    choose_decision_model(flag, &project.classifier, machine.as_ref().and_then(|m| m.decision.as_ref()))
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
            Ok(Some(Box::new(JevAdapter::new(require_typesafe_key()?).with_model(classifier.model.clone()))))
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

/// Returns a connector to the decision model that judges a project's triage and lints.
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
        match choose_lint_fallback(config.lint.fallback, flag, &config.classifier, decision) {
            Some(choice) => build_classifier(&choice),
            None => Ok(None),
        }
    }
}

fn require_gitlab_token() -> Result<String> {
    for var in ["GITLAB_TOKEN", "GL_TOKEN"] {
        if let Ok(token) = env::var(var)
            && !token.trim().is_empty()
        {
            return Ok(token);
        }
    }
    Err(Error::Config("GITLAB_TOKEN or GL_TOKEN must be set".to_owned()))
}

fn require_typesafe_key() -> Result<String> {
    resolve_secret("TYPESAFE_API_KEY").ok_or_else(|| {
        Error::Config("TYPESAFE_API_KEY must be set in the environment or the keychain (service `egregore`)".to_owned())
    })
}

pub(crate) fn linear_identity_mode() -> LinearIdentityMode {
    if linear_oauth_pair().is_some() {
        return LinearIdentityMode::OAuthClientCredentials;
    }
    if resolve_secret("LINEAR_API_KEY").is_some() {
        return LinearIdentityMode::PersonalApiKey;
    }
    LinearIdentityMode::Unconfigured
}

fn linear_oauth_pair() -> Option<(String, String)> {
    Some((resolve_secret("LINEAR_CLIENT_ID")?, resolve_secret("LINEAR_CLIENT_SECRET")?))
}

fn require_linear_auth() -> Result<LinearAuth> {
    // Prefer client-credentials OAuth so Linear attributes agent actions to the app rather than a personal account.
    if let Some((id, secret)) = linear_oauth_pair() {
        return Ok(LinearAuth::oauth(id, secret));
    }
    if let Some(key) = resolve_secret("LINEAR_API_KEY") {
        return Ok(LinearAuth::ApiKey(key));
    }
    Err(Error::Config("LINEAR_CLIENT_ID + LINEAR_CLIENT_SECRET (or LINEAR_API_KEY) must be set".to_owned()))
}

pub(crate) fn resolve_secret(key: &str) -> Option<String> {
    if let Some(val) = env::var(key).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
        return Some(val);
    }

    #[cfg(target_os = "macos")]
    let output =
        Command::new("security").args(["find-generic-password", "-s", "egregore", "-a", key, "-w"]).output().ok()?;

    #[cfg(not(target_os = "macos"))]
    let output = Command::new("secret-tool").args(["lookup", "service", "egregore", "key", key]).output().ok()?;

    if !output.status.success() {
        return None;
    }
    let val = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!val.is_empty()).then_some(val)
}

pub(crate) fn digest_addresses(
    daemon_cfg: Option<&DaemonConfig>,
    to: Option<String>,
    from: Option<String>,
) -> (Option<String>, String) {
    let recipient = to
        .or_else(|| daemon_cfg.and_then(|c| c.digest.to.clone()))
        .or_else(|| env::var("EGREGORE_DIGEST_TO").ok())
        .filter(|s| !s.trim().is_empty());
    let sender = from
        .or_else(|| daemon_cfg.and_then(|c| c.digest.from.clone()))
        .or_else(|| env::var("EGREGORE_DIGEST_FROM").ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "egregore@resend.dev".to_owned());
    (recipient, sender)
}

pub(crate) fn digest_delivery(daemon_cfg: &DaemonConfig) -> Option<DigestDelivery> {
    let api_key = resolve_secret("RESEND_API_KEY")?;
    let (Some(to), from) = digest_addresses(Some(daemon_cfg), None, None) else {
        return None;
    };
    Some(DigestDelivery { sender: Box::new(ResendEmailAdapter::new(api_key)), to, from })
}

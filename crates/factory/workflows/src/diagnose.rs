//! Repository configuration and guardrail health diagnostics (`egregore diagnose`).

use std::collections::BTreeSet;
use std::env;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::iter;
use std::path::{Path, PathBuf};

use egregore_contracts::declared_env::{existing_manifest_path, profile_skills};
use egregore_factory_rules::BETTERLEAKS_MISSING;
use egregore_factory_rules::adversarial_review::reviewers_of;
use egregore_factory_rules::app_permissions::{AppGrant, shortfalls};
use egregore_factory_rules::archon_checks::CheckedArchons;
use egregore_factory_rules::compose::ComposeProject;
use egregore_factory_rules::config::{
    ClassifierBackendKind, ForgeConfig, ForgeKind, LintRun, MISSING_LINEAR_MAINTAINER, ManifestDefaults, ProjectConfig,
    ReviewConfig, ReviewRuns, SpecConfig, TrackerConfig, TrackerKind,
};
use egregore_factory_rules::daemon::comment_handover::AGENT_TAG;
use egregore_factory_rules::daemon::roles::Role;
use egregore_factory_rules::daemon::{ArchonConfig, DaemonConfig, Identity};
use egregore_factory_rules::decision::{DecisionConfig, LocalDecisionModel, choose_local_model};
use egregore_factory_rules::environment::{AgentsConfig, RoleEnvironment, layered_table, missing_table_notice};
use egregore_factory_rules::error::Error;
use egregore_factory_rules::guardrails::{covers, listed_patterns};
use egregore_factory_rules::issue_status::IssueStatus;
use egregore_factory_rules::ports::{CodeForge, ScanFailure};
use egregore_factory_rules::project_archons::{PROJECT_ARCHONS_DIR, names_archon_of};
use egregore_factory_rules::queue::MISSING_QUEUE;
use egregore_factory_rules::secrets::SecretsFile;
use egregore_factory_rules::share::{CpuShare, MemoryShare};
use egregore_factory_rules::strata::{Readiness, ServerAnswer, StrataModel};
use egregore_factory_rules::template::name_placeholders;
use egregore_factory_rules::templates::{COMMENT_SIGNATURE, FoundTemplate, TEMPLATES, Template, TemplateScope};
use egregore_factory_rules::triage::classifiers::{
    LINTS_DIR, load_issue_classifiers, load_lints, load_review_classifiers,
};

use crate::lint::{has_lints_job, lints_need_a_model};
use crate::merge_rule::{StatusPoster, check_merge_rule};

/// Result of one diagnostic check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Pass,
    /// The check passed with a caveat the operator should read.
    Warn,
    Fail,
    /// The check could not run, so it neither passed nor failed.
    Skip,
}

impl CheckStatus {
    /// Returns the badge a doctor line opens with.
    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Warn => "WARN",
            Self::Skip => "SKIP",
            Self::Fail => "FAIL",
        }
    }
}

/// Single diagnostic finding produced by `egregore diagnose`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorFinding {
    pub check: String,
    pub status: CheckStatus,
    pub detail: String,
}

/// Returns a line such as `[PASS] check                detail`.
pub(crate) fn badged_line(badge: &str, check: &str, detail: &str) -> String {
    format!("[{badge}] {check:<20} {detail}")
}

/// Writes the doctor line `[PASS] check                detail` that `egregore diagnose`, lints, and review triage
/// all print, with the check name padded so the details line up.
impl fmt::Display for DoctorFinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&badged_line(self.status.badge(), &self.check, &self.detail))
    }
}

impl DoctorFinding {
    pub(crate) fn pass(check: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { check: check.into(), status: CheckStatus::Pass, detail: detail.into() }
    }

    pub(crate) fn warn(check: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { check: check.into(), status: CheckStatus::Warn, detail: detail.into() }
    }

    pub(crate) fn fail(check: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { check: check.into(), status: CheckStatus::Fail, detail: detail.into() }
    }

    pub(crate) fn skip(check: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { check: check.into(), status: CheckStatus::Skip, detail: detail.into() }
    }
}

/// Checks local repository configuration, the review size limit, guardrails, protected list, classifiers, triage
/// secrets, and the merge rule.
///
/// `forge` is the forge to read the triage environment and the default branch's rulesets from, or the reason it is
/// unavailable. `machine_agents` is the machine config's `[agents]`, which the role checks layer under the manifest's,
/// and `defaults` its `[defaults]`, which the manifest runs over. `poster` is who posts the daemon's statuses. Where
/// review triage runs in CI, the review size limit and the triage secrets come from the manifest alone, since the
/// workflow reads nothing else.
#[must_use]
pub fn run_doctor(
    repo_path: &Path,
    forge: std::result::Result<&dyn CodeForge, &str>,
    machine_agents: &AgentsConfig,
    defaults: &ManifestDefaults,
    poster: StatusPoster,
) -> Vec<DoctorFinding> {
    let mut findings = Vec::new();
    let config = ProjectConfig::load_layered(repo_path, defaults);
    let in_repository = ProjectConfig::load_from_repo(repo_path);
    match (&config, &in_repository) {
        (Ok(cfg), Ok(in_repository)) => {
            findings.push(DoctorFinding::pass(
                "manifest",
                format!(".agents/egregore.toml parsed (default_branch={})", cfg.default_branch),
            ));
            findings.push(check_review_runs(cfg));
            let judged_by = match cfg.review.runs {
                ReviewRuns::Daemon => cfg,
                ReviewRuns::Ci => in_repository,
            };
            findings.push(check_size_limit(&judged_by.review));
            findings.extend(check_forge(&cfg.forge, &in_repository.forge));
            findings.push(check_triage_secrets(cfg, in_repository, forge));
            findings.push(check_merge_rule(forge, cfg, poster));
            findings.push(check_queue(cfg));
            findings.push(DoctorFinding::pass("triage-on-fail", cfg.triage.on_fail.as_str()));
            findings.push(check_spec(&cfg.spec));
            findings.extend(check_tracker_maintainer(&cfg.tracker));
            findings.extend(check_agent_environments(repo_path, machine_agents, &cfg.agents));
        }
        (Err(err), _) | (_, Err(err)) => findings.push(DoctorFinding::fail("manifest", err.to_string())),
    }

    let forge_kind = config.as_ref().ok().map(|cfg| cfg.forge.kind);
    findings.extend(check_guardrails(repo_path, forge_kind));
    findings.push(check_protected(repo_path));

    let backend = config.as_ref().ok().map(|cfg| cfg.classifier.backend);
    findings.push(check_lints(repo_path, config.as_ref().ok().zip(in_repository.as_ref().ok())));
    findings.extend(check_classifiers(repo_path, backend));

    findings
}

/// Reports, for each role, whether its `[agents.<role>]` table exists and every path it names is there.
///
/// A missing path only warns: the machine config's paths name the factory machine's files, which another machine
/// running diagnose, such as CI, does not have.
fn check_agent_environments(repo_path: &Path, machine: &AgentsConfig, manifest: &AgentsConfig) -> Vec<DoctorFinding> {
    let Some(home) = env::var_os("HOME").filter(|home| !home.is_empty()).map(PathBuf::from) else {
        return vec![DoctorFinding::warn("agents", "HOME is not set, so the paths [agents.*] names cannot be checked")];
    };
    Role::ALL
        .into_iter()
        .map(|role| check_agent_environment(repo_path, &home, &role, &layered_table(&role, machine, manifest)))
        .collect()
}

fn check_agent_environment(repo_path: &Path, home: &Path, role: &Role, declared: &RoleEnvironment) -> DoctorFinding {
    let check = format!("agents.{role}");
    if declared.is_unconfigured() {
        return DoctorFinding::warn(
            check,
            format!("{role} agents get only the baseline: {}", missing_table_notice(role)),
        );
    }
    let mut problems: Vec<String> = declared
        .declared_paths()
        .filter_map(|path| existing_manifest_path(path, role.as_str(), Some(repo_path), home).err())
        .map(|err| err.to_string())
        .collect();
    if problems.is_empty()
        && let Err(err) = profile_skills(declared, role.as_str(), Some(repo_path), home)
    {
        problems.push(err.to_string());
    }
    if problems.is_empty() {
        DoctorFinding::pass(check, format!("every path [agents.{role}] names is present"))
    } else {
        DoctorFinding::warn(check, format!("{role} agents will not launch on this machine: {}", problems.join("; ")))
    }
}

/// Fails when `[defaults.forge]` gives the project a forge that review triage, which reads the manifest alone, would not
/// use.
fn check_forge(layered: &ForgeConfig, in_repository: &ForgeConfig) -> Option<DoctorFinding> {
    (layered != in_repository).then(|| {
        DoctorFinding::fail(
            "forge",
            "[defaults.forge] sets this project's forge, but review triage reads the manifest alone: set [forge] in \
             .agents/egregore.toml",
        )
    })
}

/// Reports how many code lines a change may add or remove before review triage holds it for size. Every setting
/// passes, `off` included.
fn check_size_limit(review: &ReviewConfig) -> DoctorFinding {
    let detail = review
        .max_diff_lines
        .map_or_else(|| "off (max_diff_lines = 0)".to_owned(), |lines| format!("{lines} code lines"));
    DoctorFinding::pass("size-limit", detail)
}

/// Reports where review triage runs.
fn check_review_runs(config: &ProjectConfig) -> DoctorFinding {
    let detail = match config.review.runs {
        ReviewRuns::Daemon => "review triage runs in the daemon on this machine",
        ReviewRuns::Ci => "review triage runs in the project's CI",
    };
    DoctorFinding::pass("review-runs", detail)
}

/// Reports the `[queue]` filter in force, failing when the section is missing, since `egregore run` then refuses the
/// project.
fn check_queue(config: &ProjectConfig) -> DoctorFinding {
    match &config.queue {
        Some(filter) => DoctorFinding::pass("queue", filter.to_string()),
        None => DoctorFinding::fail("queue", MISSING_QUEUE),
    }
}

/// Reports whether the spec stage is on. Specs live in the `divining` board's `specs` table in `egregore.db`.
fn check_spec(spec: &SpecConfig) -> DoctorFinding {
    let stage = if spec.enabled { "enabled" } else { "disabled" };
    DoctorFinding::pass("spec", format!("{stage}, with specs stored in egregore.db"))
}

/// Checks that a Linear tracker names its maintainer. Other trackers produce no finding.
fn check_tracker_maintainer(tracker: &TrackerConfig) -> Option<DoctorFinding> {
    if tracker.kind != TrackerKind::Linear || tracker.team_key.is_none() {
        return None;
    }
    Some(match tracker.maintainer.as_deref() {
        Some(maintainer) => DoctorFinding::pass("tracker:maintainer", maintainer),
        None => DoctorFinding::fail("tracker:maintainer", MISSING_LINEAR_MAINTAINER),
    })
}

fn check_guardrails(repo_path: &Path, forge: Option<ForgeKind>) -> Vec<DoctorFinding> {
    let guardrails_path = repo_path.join(".agents/guardrails");
    match fs::read_to_string(&guardrails_path) {
        Ok(raw) => {
            let patterns = listed_patterns(&raw);
            let status = pattern_count("guardrails", ".agents/guardrails", patterns.len());
            vec![status, check_guardrail_coverage(&patterns, forge, repo_path)]
        }
        Err(err) => vec![DoctorFinding::fail("guardrails", format!("missing .agents/guardrails: {err}"))],
    }
}

fn check_protected(repo_path: &Path) -> DoctorFinding {
    let protected_path = repo_path.join(".agents/protected");
    match fs::read_to_string(&protected_path) {
        Ok(raw) => pattern_count("protected", ".agents/protected", listed_patterns(&raw).len()),
        Err(err) => DoctorFinding::fail("protected", format!("missing .agents/protected: {err}")),
    }
}

/// Passes a pattern list at `file` that defines any patterns, and fails an empty one, which protects nothing.
fn pattern_count(check: &str, file: &str, count: usize) -> DoctorFinding {
    if count == 0 {
        DoctorFinding::fail(check, format!("{file} defines no patterns"))
    } else {
        DoctorFinding::pass(check, format!("{file} defines {count} patterns"))
    }
}

fn check_classifiers(repo_path: &Path, backend: Option<ClassifierBackendKind>) -> Vec<DoctorFinding> {
    if backend == Some(ClassifierBackendKind::None) {
        return vec![DoctorFinding::pass(
            "classifiers",
            "classifier backend is `none`; skipping YAML classifier checks",
        )];
    }
    let issues = match load_issue_classifiers(repo_path) {
        Ok(map) => DoctorFinding::pass("issue-classifiers", format!("validated {} issue classifier(s)", map.len())),
        Err(err) => DoctorFinding::fail("issue-classifiers", err.to_string()),
    };
    let review = match load_review_classifiers(repo_path) {
        Ok(map) => DoctorFinding::pass("review-classifiers", format!("validated {} review classifier(s)", map.len())),
        Err(err) => DoctorFinding::fail("review-classifiers", err.to_string()),
    };
    vec![issues, review]
}

/// Validates the lints in `.agents/lints/`. A repository without lints passes because lints are optional and the check
/// ran. `config` is `None` when the manifest failed to load.
fn check_lints(repo_path: &Path, config: Option<(&ProjectConfig, &ProjectConfig)>) -> DoctorFinding {
    match load_lints(repo_path) {
        Ok(lints) if lints.is_empty() => {
            DoctorFinding::pass("lints", format!("no lint in {LINTS_DIR}/, so `egregore lint` has nothing to judge"))
        }
        Ok(lints) => match config.and_then(|(config, in_repository)| {
            unposted_lints(repo_path, config, in_repository).or_else(|| unjudgeable_lints(config, in_repository))
        }) {
            Some(problem) => DoctorFinding::fail("lints", problem),
            None => DoctorFinding::pass("lints", format!("validated {} lint(s)", lints.len())),
        },
        Err(err) => DoctorFinding::fail("lints", err.to_string()),
    }
}

/// Returns why nothing judges the project's lints, or `None` when something does. The `Lints` job is part of the review
/// workflow, which a project that leaves review triage to the daemon may not have.
fn unposted_lints(repo_path: &Path, config: &ProjectConfig, in_repository: &ProjectConfig) -> Option<String> {
    if in_repository.lint.run != LintRun::Ci {
        return None;
    }
    match has_lints_job(config, repo_path) {
        Ok(true) => None,
        Ok(false) => Some(
            "[lint] run = \"ci\", but review triage runs in the daemon and nothing starts a review workflow to run \
             lints in: set [lint] run = \"before\", or [review] runs = \"ci\""
                .to_owned(),
        ),
        Err(err) => Some(err.to_string()),
    }
}

/// Returns why a model cannot judge the project's lints where they run, or `None` when each can. `config` judges them on
/// this machine, and `in_repository`, the manifest without `[defaults]`, judges them in CI.
fn unjudgeable_lints(config: &ProjectConfig, in_repository: &ProjectConfig) -> Option<String> {
    let in_ci = in_repository.lint.run.runs_in_ci().then_some(in_repository);
    let ci_judge = in_ci.map(|manifest| manifest.lint.judge(&manifest.classifier));
    if let Some(judge) = ci_judge.filter(|judge| judge.backend == ClassifierBackendKind::Local) {
        return Some(format!(
            "lints run in CI, but [{}].backend = \"local\" runs only on this machine: name another in [lint] backend, or \
             set [lint] run = \"before\"",
            judge.table()
        ));
    }
    iter::once(config)
        .chain(in_ci)
        .find(|judged| judged.lint.judge(&judged.classifier).backend == ClassifierBackendKind::None)
        .map(|judged| lints_need_a_model(judged).to_string())
}

/// Checks that the guardrails cover the protected list, classifiers, manifest, and the forge's CI entry point.
///
/// `forge` is `None` when the manifest failed to load, so the manifest check reports that and the CI path is skipped
/// rather than guessed. A repository at `repo_path` with `.agents/lints/` or `.agents/archons/` must cover it too, since
/// an agent must not be able to weaken the lints that judge it or change what an archon is told and may do.
fn check_guardrail_coverage(patterns: &[&str], forge: Option<ForgeKind>, repo_path: &Path) -> DoctorFinding {
    let ci_entry_point = forge.map(ForgeKind::ci_entry_point);
    let optional =
        [(LINTS_DIR, "rubric.yml"), (PROJECT_ARCHONS_DIR, "archon.toml"), (PROJECT_ARCHONS_DIR, "archon.md")];
    let present: Vec<String> = optional
        .into_iter()
        .filter(|(dir, _)| repo_path.join(dir).is_dir())
        .map(|(dir, file)| format!("{dir}/{file}"))
        .collect();
    let required = [".agents/protected", ".agents/classifiers/issues/scope.yml", ".agents/egregore.toml"];
    let uncovered: Vec<&str> = required
        .into_iter()
        .chain(ci_entry_point)
        .chain(present.iter().map(String::as_str))
        .filter(|rel| !patterns.iter().any(|p| covers(p, Path::new(rel))))
        .collect();
    if !uncovered.is_empty() {
        return DoctorFinding::fail("guardrail-coverage", format!("guardrails do not cover: {}", uncovered.join(", ")));
    }
    let detail = match ci_entry_point {
        Some(path) => format!("guardrails cover protected list, classifiers, manifest, and CI entry point {path}"),
        None => "guardrails cover protected list, classifiers, and manifest; CI entry point unknown".to_owned(),
    };
    DoctorFinding::pass("guardrail-coverage", detail)
}

/// Reports the template in use in `scope` for each kind of text.
#[must_use]
pub fn check_templates(scope: &TemplateScope) -> Vec<DoctorFinding> {
    TEMPLATES.iter().map(|template| check_template(template, template.find(scope))).collect()
}

fn check_template(template: &Template, found: std::result::Result<FoundTemplate, Error>) -> DoctorFinding {
    let check = format!("template:{}", template.name());
    let found = match found {
        Ok(found) => found,
        Err(err) => return DoctorFinding::fail(check, err.to_string()),
    };
    let source = found.source();
    if *template == COMMENT_SIGNATURE && found.text().contains(AGENT_TAG) {
        return DoctorFinding::warn(
            check,
            format!("{source} holds an `{AGENT_TAG}` tag, so the agent it names skips every signed comment. Remove it"),
        );
    }
    if *template != COMMENT_SIGNATURE && found.text().trim().is_empty() {
        return DoctorFinding::warn(check, format!("{source} is empty, and egregore uses it. Fill it in or remove it"));
    }
    let unfilled = found.unfilled_placeholders();
    if unfilled.is_empty() {
        DoctorFinding::pass(check, source.to_string())
    } else {
        DoctorFinding::warn(check, format!("egregore does not fill in {} of {source}", name_placeholders(&unfilled)))
    }
}

/// Reports where the GitHub token came from, never the token itself, or why there is none.
///
/// A missing token skips rather than fails: a GitLab project needs none, and CI runs `diagnose` without one.
#[must_use]
pub fn check_github_token(source: std::result::Result<&str, &str>) -> DoctorFinding {
    match source {
        Ok(source) => DoctorFinding::pass("github-token", format!("read from {source}")),
        Err(reason) => DoctorFinding::skip("github-token", reason),
    }
}

/// Checks that the GitHub App's installation holds every permission egregore needs, naming each one it lacks.
///
/// `grant` is `None` when the machine has no `[github_app]` table, or the reason GitHub's answer could not be read.
#[must_use]
pub fn check_app_permissions(grant: std::result::Result<Option<&AppGrant>, &str>) -> DoctorFinding {
    let check = "app-permissions";
    let grant = match grant {
        Ok(Some(grant)) => grant,
        Ok(None) => return DoctorFinding::skip(check, "the machine config has no [github_app] table"),
        Err(reason) => {
            return DoctorFinding::skip(check, format!("cannot read the GitHub App's granted permissions: {reason}"));
        }
    };
    let lacking = shortfalls(&grant.permissions);
    if lacking.is_empty() {
        return DoctorFinding::pass(check, "the GitHub App installation has every permission egregore needs");
    }
    DoctorFinding::fail(
        check,
        format!(
            "the GitHub App installation lacks {}. Change them at {}, then approve the change as the installation's owner",
            lacking.join(", "),
            grant.settings_page
        ),
    )
}

/// Checks that the secret scanner the agents' secret guard needs runs, failing with how to install it when it is missing.
#[must_use]
pub fn check_secret_scanner(probe: std::result::Result<(), ScanFailure>) -> DoctorFinding {
    match probe {
        Ok(()) => DoctorFinding::pass("secret-scanner", "betterleaks runs"),
        Err(ScanFailure::NotInstalled) => DoctorFinding::fail("secret-scanner", BETTERLEAKS_MISSING),
        Err(ScanFailure::Failed(reason)) => {
            DoctorFinding::fail("secret-scanner", format!("betterleaks fails: {reason}"))
        }
    }
}

/// The first git release, as major and minor, that runs configured hooks, such as the one that refuses model
/// attribution in an agent's commits.
const CONFIGURED_HOOKS_GIT: (u32, u32) = (2, 54);

/// Checks that git runs configured hooks, from what `git --version` printed or why it could not run. An older git
/// only warns, since `diagnose` also runs on machines that launch no agents.
#[must_use]
pub fn check_git_version(version: std::result::Result<&str, &str>) -> DoctorFinding {
    const CHECK: &str = "git-version";
    let printed = match version {
        Ok(printed) => printed.trim(),
        Err(reason) => return DoctorFinding::skip(CHECK, format!("cannot read git's version: {reason}")),
    };
    match major_minor(printed) {
        Some(found) if found >= CONFIGURED_HOOKS_GIT => DoctorFinding::pass(CHECK, printed),
        Some(_) => DoctorFinding::warn(
            CHECK,
            format!(
                "{printed} ignores configured hooks, which git 2.54 added, so agents' commits are not checked for \
                 model attribution and only review triage holds them"
            ),
        ),
        None => DoctorFinding::skip(CHECK, format!("cannot read a version from `{printed}`")),
    }
}

/// Reads the major and minor numbers from a line such as `git version 2.54.0.windows.1`.
fn major_minor(printed: &str) -> Option<(u32, u32)> {
    let mut parts = printed.strip_prefix("git version ")?.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// Whether this machine limits the CPU and memory of agents, for [`check_agent_limits`].
#[derive(Debug, Clone, Copy)]
pub enum AgentLimits<'a> {
    /// All agents together have these parts of the machine.
    Shared {
        cpu: CpuShare,
        memory: MemoryShare,
    },
    /// Linux whose systemd user session cannot limit agents, and why.
    Unavailable(&'a str),
    /// This process already runs in the slice of this name, where a sandbox hides the session bus.
    Inside(&'a str),
    MacOs,
}

/// Checks that agents run under CPU and memory limits, failing on Linux when they cannot and warning on macOS.
#[must_use]
pub fn check_agent_limits(limits: AgentLimits<'_>) -> DoctorFinding {
    const CHECK: &str = "agent-limits";
    match limits {
        AgentLimits::Shared { cpu, memory } => DoctorFinding::pass(
            CHECK,
            format!(
                "all agents together may use {:.0}% of all cores and {:.0}% of the memory",
                cpu.get() * 100.0,
                memory.get() * 100.0
            ),
        ),
        AgentLimits::Unavailable(reason) => {
            DoctorFinding::fail(CHECK, format!("agents run without CPU and memory limits, because {reason}"))
        }
        AgentLimits::Inside(slice) => DoctorFinding::skip(
            CHECK,
            format!("cannot check from inside {slice}, where a sandbox hides the session bus"),
        ),
        AgentLimits::MacOs => DoctorFinding::warn(CHECK, "agents have no CPU or memory limit on macOS"),
    }
}

/// Whether the installed `agy` loads egregore's hooks, for [`check_agy_hooks`].
#[derive(Debug, Clone, Copy)]
pub enum AgyHooks<'a> {
    NotInstalled,
    Loaded,
    /// Why they are not loaded.
    NotLoaded(&'a str),
    /// Why nothing says which hooks are loaded, such as the error that `agy` answered instead.
    Refused(&'a str),
}

/// Checks that agents on Antigravity run egregore's hooks. `version` is what `agy --version` printed, or `None` when it
/// failed.
#[must_use]
pub fn check_agy_hooks(version: Option<&str>, hooks: AgyHooks<'_>) -> DoctorFinding {
    const CHECK: &str = "agy-hooks";
    let agy = version.map_or_else(|| "agy (version unknown)".to_owned(), |version| format!("agy {version}"));
    match hooks {
        AgyHooks::NotInstalled => DoctorFinding::skip(CHECK, "agy is not on PATH"),
        AgyHooks::Loaded => DoctorFinding::pass(CHECK, format!("{agy} loads egregore's hooks")),
        AgyHooks::NotLoaded(reason) => DoctorFinding::fail(
            CHECK,
            format!("{agy} does not load egregore's hooks, so do not run agents on Antigravity: {reason}"),
        ),
        AgyHooks::Refused(error) => DoctorFinding::skip(CHECK, format!("cannot read which hooks {agy} loads: {error}")),
    }
}

/// Whether an `agy` session would accept a hooks file, for [`check_antigravity_hooks_file`].
#[derive(Debug, Clone, Copy)]
pub enum AntigravityHooksFile<'a> {
    Accepted(&'a Path),
    /// Why a launch fails on the file.
    Refused(&'a str),
    /// Why there is no file to check.
    Missing(&'a str),
}

/// Reports, as `check`, whether agents on Antigravity can start with a hooks file.
///
/// A missing file only skips, since another machine that runs diagnose, such as CI, does not have the factory machine's
/// files. For a built-in role, `agents.<role>` also warns about it.
#[must_use]
pub fn check_antigravity_hooks_file(check: &str, file: AntigravityHooksFile<'_>) -> DoctorFinding {
    match file {
        AntigravityHooksFile::Accepted(path) => DoctorFinding::pass(check, format!("agy accepts {}", path.display())),
        AntigravityHooksFile::Refused(reason) => DoctorFinding::fail(check, reason),
        AntigravityHooksFile::Missing(reason) => DoctorFinding::skip(check, reason),
    }
}

/// Checks for Docker Compose projects that ran in an agent worktree under `worktrees` that no longer exists, as a
/// removed worktree leaves behind when the manifest has no `[worktree] teardown_cmd` or the teardown failed.
///
/// `projects` is every Compose project on the host, `None` when Docker is not installed, or why it could not be read.
#[must_use]
pub fn check_worktree_stacks(
    worktrees: &Path,
    projects: std::result::Result<Option<&[ComposeProject]>, &str>,
) -> DoctorFinding {
    let projects = match listed_projects(WORKTREE_STACKS, projects) {
        Ok(projects) => projects,
        Err(skipped) => return skipped,
    };
    let left: Vec<String> =
        projects.iter().filter(|project| project.outlived_its_worktree(worktrees)).map(describe_stack).collect();
    if left.is_empty() {
        return DoctorFinding::pass(WORKTREE_STACKS, "no Compose project outlived its agent worktree");
    }
    DoctorFinding::warn(
        WORKTREE_STACKS,
        format!(
            "Compose projects outlived their agent worktrees: {}. Stop each with `docker compose -p <name> down`, and \
             set [worktree] teardown_cmd so the daemon stops them when it removes a worktree",
            left.join("; ")
        ),
    )
}

const WORKTREE_STACKS: &str = "worktree-stacks";

/// Checks for Compose projects of which only networks are left, whichever repository started them. Each such network
/// holds one of Docker's address pools, and no container label ties it to a directory, so it is reported for the host.
///
/// `projects` is every Compose project on the host, `None` when Docker is not installed, or why it could not be read.
#[must_use]
pub fn check_compose_networks(projects: std::result::Result<Option<&[ComposeProject]>, &str>) -> DoctorFinding {
    let projects = match listed_projects(COMPOSE_NETWORKS, projects) {
        Ok(projects) => projects,
        Err(skipped) => return skipped,
    };
    let left: Vec<String> = projects
        .iter()
        .filter(|project| project.left_only_networks())
        .map(|project| format!("{} (project {})", project.networks.join(", "), project.name))
        .collect();
    if left.is_empty() {
        return DoctorFinding::pass(COMPOSE_NETWORKS, "every Compose network has a container");
    }
    DoctorFinding::warn(
        COMPOSE_NETWORKS,
        format!(
            "Compose networks are left without containers, each holding an address pool: {}. Remove each with \
             `docker network rm <name>`",
            left.join("; ")
        ),
    )
}

const COMPOSE_NETWORKS: &str = "compose-networks";

/// Returns the listed Compose projects, or the finding `check` gives when they could not be listed.
fn listed_projects<'a>(
    check: &str,
    projects: std::result::Result<Option<&'a [ComposeProject]>, &str>,
) -> std::result::Result<&'a [ComposeProject], DoctorFinding> {
    match projects {
        Ok(Some(projects)) => Ok(projects),
        Ok(None) => Err(DoctorFinding::skip(check, "docker is not installed")),
        Err(reason) => Err(DoctorFinding::skip(check, format!("cannot list Compose projects: {reason}"))),
    }
}

fn describe_stack(project: &ComposeProject) -> String {
    let networks = if project.networks.is_empty() { "none".to_owned() } else { project.networks.join(", ") };
    format!(
        "{} (containers: {}; networks: {networks}) from {}",
        project.name,
        project.containers,
        project.working_dir.as_deref().map_or_else(String::new, |dir| dir.display().to_string())
    )
}

/// Checks that the repository's issues can take every status the daemon moves them through, matched by name.
///
/// `found` is the names of the statuses GitHub lists for the repository, or why they could not be read. `backlog` is
/// the status of issues that are not ready.
#[must_use]
pub fn check_issue_statuses(found: std::result::Result<&[String], &str>, backlog: &str) -> DoctorFinding {
    let names = match found {
        Ok(names) => names,
        Err(reason) => return DoctorFinding::skip("issue-statuses", format!("cannot read issue statuses: {reason}")),
    };
    let missing: Vec<&str> = IssueStatus::ALL
        .into_iter()
        .map(|status| if status == IssueStatus::Backlog { backlog } else { status.name() })
        .filter(|status| !names.iter().any(|name| name.eq_ignore_ascii_case(status)))
        .collect();
    if missing.is_empty() {
        DoctorFinding::pass("issue-statuses", format!("issues can take {}", names.join(", ")))
    } else {
        DoctorFinding::fail("issue-statuses", format!("issues cannot take {}", missing.join(", ")))
    }
}

/// Checks each local decision model in the machine config so its model file exists and its command resolves on
/// `search_path`. A project whose classifier `backend` is `local` also needs the machine's default to name one.
///
/// `machine` is the machine config's `[decision]` table (`None` when it has none), or why the machine config could not
/// be read. `backend` is `None` when the project manifest could not be read.
#[must_use]
pub fn check_decision_models(
    machine: std::result::Result<Option<&DecisionConfig>, &str>,
    backend: Option<ClassifierBackendKind>,
    search_path: Option<&OsStr>,
) -> Vec<DoctorFinding> {
    let decision = match machine {
        Err(reason) => return vec![DoctorFinding::fail("machine-config", reason)],
        Ok(decision) => decision,
    };
    let local_default =
        backend.filter(|kind| *kind == ClassifierBackendKind::Local).map(|_| check_local_default(decision));
    let models = decision.into_iter().flat_map(|decision| {
        decision
            .models
            .iter()
            .map(|(name, model)| check_decision_model(name, model, decision.default.as_deref(), search_path))
    });
    local_default.into_iter().chain(models).collect()
}

/// Checks that the machine's `[decision].default` names a local model for a project that never runs Jev.
fn check_local_default(machine: Option<&DecisionConfig>) -> DoctorFinding {
    match choose_local_model(None, machine) {
        Ok((name, _)) => DoctorFinding::pass("local-backend", format!("triage runs the machine default `{name}`")),
        Err(err) => DoctorFinding::fail("local-backend", err.to_string()),
    }
}

fn check_decision_model(
    name: &str,
    model: &LocalDecisionModel,
    default: Option<&str>,
    search_path: Option<&OsStr>,
) -> DoctorFinding {
    let mut problems = Vec::new();
    if !model.path.is_file() {
        problems.push(format!("model file {} is missing", model.path.display()));
    }
    if let Some(program) = model.command.first()
        && !command_found(program, search_path)
    {
        problems.push(format!("`{program}` is not on PATH"));
    }
    let check = format!("decision:{name}");
    if problems.is_empty() {
        let marker = if default == Some(name) { " (default)" } else { "" };
        DoctorFinding::pass(check, format!("{} runs {}{marker}", model.command.join(" "), model.path.display()))
    } else {
        DoctorFinding::fail(check, problems.join("; "))
    }
}

/// Returns whether `program` names a file, either as a path or as a bare name found in a `search_path` directory.
fn command_found(program: &str, search_path: Option<&OsStr>) -> bool {
    let program = Path::new(program);
    if program.components().count() > 1 {
        return program.is_file();
    }
    search_path.is_some_and(|paths| env::split_paths(paths).any(|dir| dir.join(program).is_file()))
}

/// Checks each `[strata."<model>"]` table: its `serve` program must resolve on `search_path`, and the finding reports what
/// `probe` finds at the server and host RAM (`available_ram_gib`, or why it is unknown) against the entry's floor.
#[must_use]
pub fn check_strata(
    entries: &[StrataModel],
    search_path: Option<&OsStr>,
    available_ram_gib: std::result::Result<u64, &str>,
    probe: impl Fn(&StrataModel) -> ServerAnswer,
) -> Vec<DoctorFinding> {
    entries.iter().map(|entry| check_strata_entry(entry, search_path, available_ram_gib, &probe)).collect()
}

fn check_strata_entry(
    entry: &StrataModel,
    search_path: Option<&OsStr>,
    available_ram_gib: std::result::Result<u64, &str>,
    probe: &impl Fn(&StrataModel) -> ServerAnswer,
) -> DoctorFinding {
    let program = entry.serve.first().map_or("", String::as_str);
    if !command_found(program, search_path) {
        return DoctorFinding::fail("strata", format!("{}: serve program `{program}` is not on PATH", entry.model));
    }
    let readiness = entry.judge(&probe(entry));
    let server = describe_readiness(entry, &readiness);
    let ram = describe_ram(entry, available_ram_gib, &readiness);
    DoctorFinding::pass("strata", format!("{}: {server}; {ram}", entry.model))
}

fn describe_readiness(entry: &StrataModel, readiness: &Readiness) -> String {
    let url = entry.models_url();
    match readiness {
        Readiness::Serving => format!("{url} serves {}", entry.served_id()),
        Readiness::Stopped => format!("nothing listens at {url} (starts on demand)"),
        Readiness::Loading => format!("{url} is loading"),
        Readiness::ServesOther(ids) => {
            format!(
                "{url} serves {} instead of {}, so pi launches on it are refused",
                ids.join(", "),
                entry.served_id()
            )
        }
    }
}

/// Reports host RAM against the floor, warning only when a launch would have to start the server.
fn describe_ram(
    entry: &StrataModel,
    available_ram_gib: std::result::Result<u64, &str>,
    readiness: &Readiness,
) -> String {
    let floor = entry.min_free_ram_gib;
    match available_ram_gib {
        Ok(gib) if gib < floor && *readiness == Readiness::Stopped => {
            format!("MemAvailable {gib} GiB is below the {floor} GiB floor, so starting the server would be refused")
        }
        Ok(gib) => format!("MemAvailable {gib} GiB (floor {floor} GiB)"),
        Err(reason) => format!("MemAvailable unknown ({reason}; floor {floor} GiB)"),
    }
}

/// Reports the secrets file and whether a daemon serves agents' credentials, without reading any secret.
///
/// `file` is the parsed secrets file, `None` when there is none, or why it could not be read. `daemon_serving` is whether
/// a daemon answers on the credential socket, or why the socket cannot be located.
#[must_use]
pub fn check_secrets(
    file: std::result::Result<Option<&SecretsFile>, &str>,
    daemon_serving: std::result::Result<bool, &str>,
) -> DoctorFinding {
    let daemon = match daemon_serving {
        Ok(true) => "The daemon serves agents' credentials".to_owned(),
        Ok(false) => "No daemon is serving credentials, so agent commands read secrets themselves".to_owned(),
        Err(reason) => format!("The credential socket cannot be located ({reason})"),
    };
    match file {
        Err(reason) => DoctorFinding::fail("secrets", reason),
        Ok(None) => DoctorFinding::pass(
            "secrets",
            format!("no ~/.config/egregore/secrets.env, so secrets come from the environment and keyring. {daemon}"),
        ),
        Ok(Some(file)) => {
            let named: Vec<String> =
                file.entries().map(|(secret, source)| format!("{secret} ({})", source.kind())).collect();
            DoctorFinding::pass("secrets", format!("secrets.env names {}. {daemon}", named.join(", ")))
        }
    }
}

/// How the local machine would authenticate to Linear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinearIdentityMode {
    /// `LINEAR_CLIENT_ID` and `LINEAR_CLIENT_SECRET` are set (OAuth app actor).
    OAuthClientCredentials,
    /// Only a personal `LINEAR_API_KEY` is set.
    PersonalApiKey,
    /// Neither OAuth credentials nor a personal API key is set.
    Unconfigured,
}

/// Machine-level credential signals inspected by [`check_agent_identity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentIdentityCheck {
    /// Who the machine configuration says agents act as.
    pub identity: Identity,
    /// Result of validating `[github_app]` from machine config:
    /// `Ok(Some(detail))` when valid, `Ok(None)` when absent, `Err(reason)` when misconfigured.
    pub github_app: std::result::Result<Option<String>, String>,
    /// Linear authentication mode available on this machine.
    pub linear_auth: LinearIdentityMode,
}

/// Checks that agents act as the identity the machine configuration names.
///
/// As the operator, agents use the operator's own logins, so only a Linear project's missing `LINEAR_API_KEY` is
/// reported. As the servitor, fails when a GitHub or GitLab token resolves to the maintainer account, when
/// `[github_app]` is invalid, or when a Linear project authenticates with a personal `LINEAR_API_KEY`, naming the fix
/// in each case.
#[must_use]
pub fn check_agent_identity(
    config: &ProjectConfig,
    forge: std::result::Result<&dyn CodeForge, &str>,
    identity: &AgentIdentityCheck,
) -> DoctorFinding {
    if identity.identity == Identity::Operator {
        return check_operator_identity(config, identity.linear_auth);
    }
    let mut results = vec![check_forge_identity(config, forge, identity)];
    if config.tracker.kind == TrackerKind::Linear {
        results.push(check_linear_identity(identity.linear_auth));
    }

    let failures: Vec<&str> =
        results.iter().filter(|(status, _)| *status == CheckStatus::Fail).map(|(_, detail)| detail.as_str()).collect();
    if !failures.is_empty() {
        return DoctorFinding::fail("agent-identity", failures.join("; "));
    }
    let details: Vec<&str> = results.iter().map(|(_, detail)| detail.as_str()).collect();
    if results.iter().any(|(status, _)| *status == CheckStatus::Skip) {
        DoctorFinding::skip("agent-identity", details.join("; "))
    } else {
        DoctorFinding::pass("agent-identity", details.join("; "))
    }
}

fn check_operator_identity(config: &ProjectConfig, linear: LinearIdentityMode) -> DoctorFinding {
    const OPERATOR: &str = "agents act as you (identity = \"operator\" in ~/.config/egregore/config.toml)";
    if config.tracker.kind == TrackerKind::Linear && linear != LinearIdentityMode::PersonalApiKey {
        return DoctorFinding::skip(
            "agent-identity",
            format!("{OPERATOR}, but LINEAR_API_KEY is not set, so Linear cannot be reached"),
        );
    }
    DoctorFinding::pass("agent-identity", OPERATOR)
}

fn check_forge_identity(
    config: &ProjectConfig,
    forge: std::result::Result<&dyn CodeForge, &str>,
    identity: &AgentIdentityCheck,
) -> (CheckStatus, String) {
    match config.forge.kind {
        ForgeKind::GitHub => match &identity.github_app {
            Err(reason) => (
                CheckStatus::Fail,
                format!(
                    "invalid [github_app] configuration ({reason}); fix [github_app] in ~/.config/egregore/config.toml"
                ),
            ),
            Ok(Some(detail)) => (CheckStatus::Pass, format!("GitHub uses App identity ({detail})")),
            Ok(None) => {
                verify_forge_actor(config, forge, "GitHub", "configure [github_app] in ~/.config/egregore/config.toml")
            }
        },
        ForgeKind::GitLab => verify_forge_actor(
            config,
            forge,
            "GitLab",
            "set GITLAB_TOKEN to a project access token or a dedicated Developer bot user token",
        ),
        ForgeKind::Forgejo => {
            verify_forge_actor(config, forge, "Forgejo", "set FORGEJO_TOKEN to a dedicated servitor user's token")
        }
    }
}

/// Checks the forge token's actor against the maintainer, skipping with `fix` when the forge cannot be read.
fn verify_forge_actor(
    config: &ProjectConfig,
    forge: std::result::Result<&dyn CodeForge, &str>,
    forge_name: &str,
    fix: &str,
) -> (CheckStatus, String) {
    match forge {
        Ok(forge) => check_forge_actor(forge, config.tracker.effective_maintainer(forge.repo_id()), forge_name, fix),
        Err(reason) => {
            (CheckStatus::Skip, format!("cannot verify {forge_name} agent identity ({reason}). To fix it, {fix}"))
        }
    }
}

fn check_forge_actor(forge: &dyn CodeForge, maintainer: &str, forge_name: &str, fix: &str) -> (CheckStatus, String) {
    match forge.authenticated_actor() {
        Ok(actor) if !actor.is_bot && actor.login.eq_ignore_ascii_case(maintainer) => {
            (CheckStatus::Fail, format!("{forge_name} token belongs to maintainer `{}`; {fix}", actor.login))
        }
        Ok(actor) if actor.is_bot => {
            (CheckStatus::Pass, format!("{forge_name} authenticates as bot `{}`", actor.login))
        }
        Ok(actor) => (
            CheckStatus::Pass,
            format!("{forge_name} authenticates as `{}` (distinct from maintainer `{maintainer}`)", actor.login),
        ),
        Err(err) => (CheckStatus::Skip, format!("cannot identify {forge_name} token actor: {err}")),
    }
}

fn check_linear_identity(mode: LinearIdentityMode) -> (CheckStatus, String) {
    match mode {
        LinearIdentityMode::OAuthClientCredentials => {
            (CheckStatus::Pass, "Linear uses OAuth client credentials (LINEAR_CLIENT_ID / LINEAR_CLIENT_SECRET)".to_owned())
        }
        LinearIdentityMode::PersonalApiKey => (
            CheckStatus::Fail,
            "Linear authenticates with personal LINEAR_API_KEY; set LINEAR_CLIENT_ID and LINEAR_CLIENT_SECRET and unset \
             LINEAR_API_KEY"
                .to_owned(),
        ),
        LinearIdentityMode::Unconfigured => (
            CheckStatus::Skip,
            "Linear credentials are not set; set LINEAR_CLIENT_ID and LINEAR_CLIENT_SECRET".to_owned(),
        ),
    }
}

/// Checks `[aeon]` model resolution and `[notify]` in the machine configuration.
#[must_use]
pub fn check_aeon_config(machine: std::result::Result<Option<&DaemonConfig>, &str>) -> Vec<DoctorFinding> {
    let Ok(Some(cfg)) = machine else {
        return Vec::new();
    };
    let mut findings = Vec::new();
    if cfg.aeon.is_some() {
        let names: Vec<String> = cfg.aeon_chain().iter().map(|c| format!("{}/{}", c.harness, c.model)).collect();
        findings.push(DoctorFinding::pass("aeon", format!("models: {}", names.join(", "))));
    }
    if let Some(herdr) = cfg.notify.as_ref().and_then(|notify| notify.herdr.as_ref()) {
        findings.push(DoctorFinding::pass("notify:herdr", format!("action: {}", herdr.action.as_str())));
    }
    findings
}

/// Warns when `[adversarial_review]` of `project` is on and `machine` has no slots for the reviewer of a harness that
/// implements issues. The change then waits for the operator.
#[must_use]
pub fn check_adversarial_review(project: &ProjectConfig, machine: &DaemonConfig) -> DoctorFinding {
    const CHECK: &str = "adversarial-review";
    let settings = &project.adversarial_review;
    if !settings.enabled {
        return DoctorFinding::pass(CHECK, "off");
    }
    let implements = |author: &&str| machine.roles_on(author).contains(&Role::Implementation);
    let authors = machine.harnesses.iter().map(|harness| harness.name.as_str()).filter(implements);
    let unreviewed: Vec<&str> = authors.filter(|author| reviewers_of(settings, machine, author).is_empty()).collect();
    if unreviewed.is_empty() {
        return DoctorFinding::pass(CHECK, format!("on, with at most {} review(s) of each change", settings.reviews));
    }
    DoctorFinding::warn(
        CHECK,
        format!(
            "changes by {} will wait for you, because their reviewer runs on a harness without slots. Set `by` in \
             [adversarial_review.<harness>] to a harness with slots",
            unreviewed.join(" and ")
        ),
    )
}

/// Checks each archon of the machine and its projects, and that no `[[role_slots]]` entry or `[agents.<name>]` table is
/// for a project's archon that does not exist.
#[must_use]
pub fn check_archons(checked: &CheckedArchons) -> Vec<DoctorFinding> {
    let refused = checked.files.iter().filter_map(|file| {
        let err = file.archon.as_ref().err()?;
        let name = file.path.file_stem().unwrap_or_default().display();
        Some(DoctorFinding::fail(format!("archon:{name}"), err.to_string()))
    });
    let mut findings: Vec<DoctorFinding> = refused.collect();
    if let Ok(config) = &checked.config {
        findings.extend(config.archons.iter().map(|archon| check_archon(config, archon)));
        findings.extend(absent_project_archons(config).into_iter().map(|name| {
            let detail = "the machine config has settings for this archon, and no archon file that loads defines it";
            DoctorFinding::warn(format!("archon:{name}"), detail)
        }));
    }
    findings
}

fn check_archon(config: &DaemonConfig, archon: &ArchonConfig) -> DoctorFinding {
    let check = format!("archon:{}", archon.name);
    let place = archon.place("");
    match config.archon_chain(&archon.name).first() {
        Some(first) => DoctorFinding::pass(check, format!("{place}, first model {}/{}", first.harness, first.model)),
        None => DoctorFinding::warn(check, format!("{place}: no [harnesses.<name>] table is there to run it")),
    }
}

/// Returns each archon that the machine config names as one of a listed project and that has no file.
fn absent_project_archons(config: &DaemonConfig) -> BTreeSet<&str> {
    let named = config.role_slots.iter().map(|entry| &entry.role).chain(config.agents.keys());
    let is_absent = |name: &&str| {
        config.projects.iter().any(|project| names_archon_of(project, name))
            && config.archons.iter().all(|archon| archon.name != *name)
    };
    named.map(Role::as_str).filter(is_absent).collect()
}

/// Checks that the triage environment named in the manifest holds every secret the classifier backend needs, and the
/// lints' backend when lints run in CI. The daemon judges with this machine's own secrets, so it needs none there.
fn check_triage_secrets(
    config: &ProjectConfig,
    in_repository: &ProjectConfig,
    forge: std::result::Result<&dyn CodeForge, &str>,
) -> DoctorFinding {
    if config.review.runs == ReviewRuns::Daemon {
        return DoctorFinding::pass(
            "triage-secrets",
            "review triage runs in the daemon, which needs no secret in the forge",
        );
    }
    let environment = &config.triage.environment;
    let lint = &in_repository.lint;
    let lint_judge = lint.run.runs_in_ci().then(|| lint.judge(&in_repository.classifier));
    let backends = iter::once(&in_repository.classifier).chain(lint_judge).map(|judge| judge.backend);
    let required: BTreeSet<&str> =
        backends.flat_map(|backend| backend.required_triage_secrets().iter().copied()).collect();
    if required.is_empty() {
        return DoctorFinding::pass("triage-secrets", "classifier backend needs no triage secrets");
    }
    let forge = match forge {
        Ok(forge) => forge,
        Err(reason) => return DoctorFinding::skip("triage-secrets", format!("cannot read the forge: {reason}")),
    };
    let repo = forge.repo_id();
    match forge.environment_secret_names(environment) {
        Err(err) => DoctorFinding::skip("triage-secrets", format!("cannot read the forge: {err}")),
        Ok(None) => {
            DoctorFinding::fail("triage-secrets", format!("environment `{environment}` does not exist in {repo}"))
        }
        Ok(Some(names)) => {
            let required: Vec<&str> = required.into_iter().collect();
            let missing: Vec<&str> = required.iter().copied().filter(|name| !names.iter().any(|n| n == name)).collect();
            if missing.is_empty() {
                DoctorFinding::pass(
                    "triage-secrets",
                    format!("environment `{environment}` has {}", required.join(", ")),
                )
            } else {
                DoctorFinding::fail(
                    "triage-secrets",
                    format!("environment `{environment}` is missing {}", missing.join(", ")),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::fs;

    use egregore_factory_rules::app_permissions::{AppGrant, REQUIRED_APP_PERMISSIONS};
    use egregore_factory_rules::archon_checks::CheckedArchons;
    use egregore_factory_rules::config::{ManifestDefaults, ProjectConfig};
    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::environment::AgentsConfig;
    use egregore_factory_rules::strata::{ServerAnswer, StrataModel};

    use crate::merge_rule::StatusPoster;

    use egregore_factory_rules::BETTERLEAKS_MISSING;
    use egregore_factory_rules::ports::ScanFailure;

    use super::{
        AgyHooks, CheckStatus, check_adversarial_review, check_aeon_config, check_agy_hooks, check_app_permissions,
        check_archons, check_compose_networks, check_git_version, check_issue_statuses, check_secret_scanner,
        check_strata, check_worktree_stacks, run_doctor,
    };
    use egregore_factory_rules::compose::ComposeProject;
    use egregore_test_support::temp_socket_dir;

    #[test]
    fn a_reviewer_without_slots_is_a_warning_while_the_adversarial_review_is_on() {
        // Setup
        let claude = "[harnesses.claude]\ndefault_model = \"opus\"\ndaytime_slots = 1\nnighttime_slots = 1\n";
        let antigravity =
            "[harnesses.antigravity]\ndefault_model = \"gemini-pro\"\ndaytime_slots = 1\nnighttime_slots = 0\n";
        let (one, both) = (claude.to_owned(), format!("{claude}{antigravity}"));
        let on = "[adversarial_review]\nenabled = true\n";
        let cases = [
            ("", &one, CheckStatus::Pass, "off"),
            (on, &one, CheckStatus::Warn, "changes by claude will wait"),
            (on, &both, CheckStatus::Pass, "at most 1 review"),
            (
                &format!("{on}[adversarial_review.claude]\nby = \"claude\"\n"),
                &one,
                CheckStatus::Pass,
                "at most 1 review",
            ),
            (
                &format!("{on}[adversarial_review.claude]\nby = \"random\"\n"),
                &one,
                CheckStatus::Pass,
                "at most 1 review",
            ),
        ];

        for (manifest, machine, status, said) in cases {
            let project = ProjectConfig::parse(manifest).expect("manifest");
            let machine = DaemonConfig::parse(machine).expect("machine config");

            // Execute
            let finding = check_adversarial_review(&project, &machine);

            // Assert
            assert_eq!(finding.status, status, "{manifest}: {finding}");
            assert!(finding.detail.contains(said), "{manifest}: {finding}");
        }
    }

    #[test]
    fn each_archon_gets_a_finding_and_so_does_a_setting_for_a_project_archon_without_a_file() {
        // Setup
        let dir = temp_socket_dir("doctor-archons");
        let archons = dir.join(".agents/archons");
        fs::create_dir_all(&archons).expect("archon folder");
        fs::write(archons.join("docs.toml"), "").expect("docs");
        fs::write(archons.join("broken.toml"), "moddel = \"opus\"\n").expect("broken");
        let text = format!(
            "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"opus\"\n\
             [archons.herald]\n[projects.\"acme/app\"]\npath = {dir:?}\n[agents.spec]\nno_context = true\n\
             [agents.acme__app__docs]\nno_context = true\n[agents.acme__app__gone]\nno_context = true\n"
        );

        // Execute
        let findings = check_archons(&CheckedArchons::read(&dir.join("config.toml"), &text));

        // Assert
        let found: Vec<_> = findings.iter().map(|finding| (finding.check.as_str(), finding.status)).collect();
        assert_eq!(
            found,
            [
                ("archon:broken", CheckStatus::Fail),
                ("archon:herald", CheckStatus::Pass),
                ("archon:acme__app__docs", CheckStatus::Pass),
                ("archon:acme__app__gone", CheckStatus::Warn),
            ]
        );
        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn git_older_than_configured_hooks_warns_and_an_unreadable_version_is_skipped() {
        // Setup
        let versions = [
            Ok("git version 2.53.9\n"),
            Ok("git version 2.54.0\n"),
            Ok("git version 3.0.1"),
            Ok("git version 2.54.0.windows.1"),
            Ok("something else"),
            Err("No such file or directory"),
        ];

        // Execute
        let findings = versions.map(check_git_version);

        // Assert
        assert_eq!(
            findings.clone().map(|finding| finding.status),
            [
                CheckStatus::Warn,
                CheckStatus::Pass,
                CheckStatus::Pass,
                CheckStatus::Pass,
                CheckStatus::Skip,
                CheckStatus::Skip
            ]
        );
        assert!(findings[0].detail.contains("model attribution"), "{}", findings[0]);
        assert!(findings[5].detail.contains("No such file or directory"), "{}", findings[5]);
    }

    #[test]
    fn agy_fails_only_when_it_runs_without_egregores_hooks_and_the_finding_names_its_version() {
        // Setup
        let cases = [
            (None, AgyHooks::NotInstalled, CheckStatus::Skip, "not on PATH"),
            (Some("1.6.6"), AgyHooks::Loaded, CheckStatus::Pass, "agy 1.6.6"),
            (Some("1.6.5"), AgyHooks::NotLoaded("it lists no hook"), CheckStatus::Fail, "agy 1.6.5"),
            (Some("1.6.5"), AgyHooks::NotLoaded("it lists no hook"), CheckStatus::Fail, "it lists no hook"),
            (None, AgyHooks::NotLoaded("it lists no hook"), CheckStatus::Fail, "version unknown"),
            (Some("1.6.6"), AgyHooks::Refused("signed out"), CheckStatus::Skip, "agy 1.6.6"),
            (Some("1.6.6"), AgyHooks::Refused("signed out"), CheckStatus::Skip, "signed out"),
        ];

        for (version, hooks, status, detail) in cases {
            // Execute
            let finding = check_agy_hooks(version, hooks);

            // Assert
            assert_eq!(finding.status, status, "{finding}");
            assert!(finding.detail.contains(detail), "{finding}");
        }
    }

    fn stack(name: &str, working_dir: &std::path::Path) -> ComposeProject {
        ComposeProject {
            name: name.to_owned(),
            working_dir: Some(working_dir.to_path_buf()),
            containers: 3,
            networks: vec![format!("{name}_default")],
        }
    }

    #[test]
    fn a_compose_project_whose_worktree_is_gone_warns_and_one_still_in_use_does_not() {
        // Setup
        let worktrees = std::env::temp_dir().join(format!("egregore-worktree-stacks-{}", std::process::id()));
        let live = worktrees.join("441-search");
        std::fs::create_dir_all(&live).expect("live worktree");
        let projects = [
            stack("app-409", &worktrees.join("409-login")),
            stack("app-441", &live),
            stack("elsewhere", std::path::Path::new("/srv/gone")),
        ];

        // Execute
        let finding = check_worktree_stacks(&worktrees, Ok(Some(&projects)));

        // Assert
        assert_eq!(finding.status, CheckStatus::Warn);
        assert!(
            finding.detail.contains(&format!(
                "app-409 (containers: 3; networks: app-409_default) from {}",
                worktrees.join("409-login").display()
            )),
            "{}",
            finding.detail
        );
        assert!(!finding.detail.contains("app-441") && !finding.detail.contains("elsewhere"), "{}", finding.detail);
    }

    #[test]
    fn a_compose_project_left_with_only_networks_warns_naming_them() {
        // Setup
        let orphan = ComposeProject {
            name: "487".to_owned(),
            working_dir: None,
            containers: 0,
            networks: vec!["487_default".to_owned(), "487_db".to_owned()],
        };
        let running = stack("app-441", std::path::Path::new("/repo/.agents/worktrees/441-search"));

        // Execute
        let finding = check_compose_networks(Ok(Some(&[orphan, running])));

        // Assert
        assert_eq!(finding.status, CheckStatus::Warn);
        assert!(finding.detail.contains("487_default, 487_db (project 487)"), "{}", finding.detail);
        assert!(!finding.detail.contains("app-441"), "{}", finding.detail);
    }

    #[test]
    fn compose_networks_pass_when_every_project_has_a_container_and_skip_without_docker() {
        // Setup
        let running = stack("app-441", std::path::Path::new("/repo/.agents/worktrees/441-search"));

        // Execute
        let clean = check_compose_networks(Ok(Some(&[running])));
        let no_docker = check_compose_networks(Ok(None));

        // Assert
        assert_eq!(clean.status, CheckStatus::Pass);
        assert_eq!((no_docker.status, no_docker.detail.as_str()), (CheckStatus::Skip, "docker is not installed"));
    }

    #[test]
    fn worktree_stacks_pass_when_none_outlived_a_worktree_and_skip_without_docker() {
        // Setup
        let worktrees = std::path::Path::new("/repo/.agents/worktrees");

        // Execute
        let clean = check_worktree_stacks(worktrees, Ok(Some(&[])));
        let no_docker = check_worktree_stacks(worktrees, Ok(None));
        let refused = check_worktree_stacks(worktrees, Err("permission denied"));

        // Assert
        assert_eq!(clean.status, CheckStatus::Pass);
        assert_eq!((no_docker.status, no_docker.detail.as_str()), (CheckStatus::Skip, "docker is not installed"));
        assert_eq!(refused.status, CheckStatus::Skip);
        assert!(refused.detail.contains("permission denied"), "{}", refused.detail);
    }

    #[test]
    fn the_secret_scanner_check_fails_with_the_install_message_when_betterleaks_is_missing() {
        // Setup
        let failure = ScanFailure::Failed("exited with 1".to_owned());

        // Execute
        let working = check_secret_scanner(Ok(()));
        let missing = check_secret_scanner(Err(ScanFailure::NotInstalled));
        let broken = check_secret_scanner(Err(failure));

        // Assert
        assert_eq!(working.status, CheckStatus::Pass);
        assert_eq!((missing.status, missing.detail.as_str()), (CheckStatus::Fail, BETTERLEAKS_MISSING));
        assert_eq!(broken.status, CheckStatus::Fail);
    }

    #[test]
    fn issue_statuses_pass_only_when_every_status_the_daemon_moves_issues_through_exists() {
        // Setup
        let complete: Vec<String> =
            ["Backlog", "Todo", "In progress", "In review", "Done", "Not planned"].map(str::to_owned).to_vec();
        let without_review: Vec<String> = ["Backlog", "Todo", "In Progress", "Done"].map(str::to_owned).to_vec();

        // Execute
        let passing = check_issue_statuses(Ok(&complete), "Backlog");
        let failing = check_issue_statuses(Ok(&without_review), "Icebox");
        let unread = check_issue_statuses(Err("no GitHub token"), "Backlog");

        // Assert
        assert_eq!(passing.status, CheckStatus::Pass, "{}", passing.detail);
        assert_eq!(failing.status, CheckStatus::Fail);
        assert_eq!(failing.detail, "issues cannot take Icebox, In review");
        assert_eq!(unread.status, CheckStatus::Skip);
    }

    fn full_grant() -> AppGrant {
        AppGrant {
            permissions: REQUIRED_APP_PERMISSIONS
                .iter()
                .map(|permission| (permission.key.to_owned(), permission.level.as_str().to_owned()))
                .collect(),
            settings_page: "https://github.com/settings/apps/servitor/permissions".to_owned(),
        }
    }

    #[test]
    fn app_permissions_pass_when_the_installation_holds_every_one() {
        // Setup
        let grant = full_grant();

        // Execute
        let finding = check_app_permissions(Ok(Some(&grant)));

        // Assert
        assert_eq!((finding.check.as_str(), finding.status), ("app-permissions", CheckStatus::Pass));
    }

    #[test]
    fn app_permissions_fail_naming_only_the_shortfalls_and_where_to_fix_them() {
        // Setup
        let mut grant = full_grant();
        grant.permissions.remove("checks");
        grant.permissions.insert("contents".to_owned(), "read".to_owned());

        // Execute
        let finding = check_app_permissions(Ok(Some(&grant)));

        // Assert
        assert_eq!(finding.status, CheckStatus::Fail);
        assert_eq!(
            finding.detail,
            "the GitHub App installation lacks Contents (needs write, has read), Checks (needs read, not granted). \
             Change them at https://github.com/settings/apps/servitor/permissions, then approve the change as the \
             installation's owner"
        );
    }

    #[test]
    fn app_permissions_skip_without_an_app_or_when_the_grant_cannot_be_read() {
        // Setup
        let unreadable = "connection refused";

        // Execute
        let without_app = check_app_permissions(Ok(None));
        let unread = check_app_permissions(Err(unreadable));

        // Assert
        assert_eq!(without_app.status, CheckStatus::Skip);
        assert!(without_app.detail.contains("no [github_app] table"), "{}", without_app.detail);
        assert_eq!(unread.status, CheckStatus::Skip);
        assert!(unread.detail.contains(unreadable), "{}", unread.detail);
    }

    fn strata_entries(serve: &str) -> Vec<StrataModel> {
        DaemonConfig::parse(&format!("[strata.\"llama.cpp/qwen\"]\nserve = [\"{serve}\", \"launch\"]\n"))
            .expect("cfg")
            .strata
    }

    #[test]
    fn a_strata_serve_program_missing_from_path_fails() {
        // Setup
        let entries = strata_entries("no-such-strata");

        // Execute
        let findings = check_strata(&entries, Some(OsStr::new("/bin")), Ok(20), |_| ServerAnswer::NotListening);

        // Assert
        assert_eq!(findings[0].check, "strata");
        assert_eq!(findings[0].status, CheckStatus::Fail);
        assert!(findings[0].detail.contains("`no-such-strata` is not on PATH"), "{}", findings[0].detail);
    }

    #[test]
    fn a_stopped_strata_server_reports_it_starts_on_demand_and_warns_below_the_ram_floor() {
        // Setup
        let entries = strata_entries("/bin/sh");

        // Execute
        let findings = check_strata(&entries, None, Ok(8), |_| ServerAnswer::NotListening);

        // Assert
        assert_eq!(findings[0].status, CheckStatus::Pass);
        assert!(findings[0].detail.contains("starts on demand"), "{}", findings[0].detail);
        assert!(findings[0].detail.contains("8 GiB is below the 12 GiB floor"), "{}", findings[0].detail);
    }

    #[test]
    fn a_serving_strata_server_reports_its_model_and_ram_without_a_warning() {
        // Setup
        let entries = strata_entries("/bin/sh");

        // Execute
        let findings = check_strata(&entries, None, Ok(8), |_| ServerAnswer::Models(vec!["qwen".to_owned()]));

        // Assert
        assert_eq!(findings[0].status, CheckStatus::Pass);
        assert!(findings[0].detail.contains("/v1/models serves qwen"), "{}", findings[0].detail);
        assert!(findings[0].detail.contains("MemAvailable 8 GiB (floor 12 GiB)"), "{}", findings[0].detail);
    }

    #[test]
    fn a_strata_server_on_another_model_is_reported() {
        // Setup
        let entries = strata_entries("/bin/sh");

        // Execute
        let findings =
            check_strata(&entries, None, Err("no /proc"), |_| ServerAnswer::Models(vec!["other".to_owned()]));

        // Assert
        assert!(findings[0].detail.contains("serves other instead of qwen"), "{}", findings[0].detail);
        assert!(findings[0].detail.contains("MemAvailable unknown (no /proc"), "{}", findings[0].detail);
    }

    #[test]
    fn check_aeon_config_lists_the_chain_and_the_herdr_action() {
        // Setup
        let cfg = DaemonConfig::parse("[aeon]\n[notify.herdr]\n").expect("cfg");

        // Execute
        let findings = check_aeon_config(Ok(Some(&cfg)));

        // Assert
        let checks: Vec<(&str, CheckStatus)> = findings.iter().map(|f| (f.check.as_str(), f.status)).collect();
        assert_eq!(checks, [("aeon", CheckStatus::Pass), ("notify:herdr", CheckStatus::Pass)]);
        assert!(findings[0].detail.contains("antigravity/gemini-pro-orchestrator-neon"), "{}", findings[0].detail);
        assert_eq!(findings[1].detail, "action: agent.focus");
    }

    #[test]
    fn a_forge_that_only_the_defaults_name_fails_since_review_triage_would_use_another() {
        // Setup
        let repo = std::env::temp_dir().join(format!("egregore-doctor-default-forge-{}", std::process::id()));
        fs::create_dir_all(repo.join(".agents")).expect("manifest directory");
        fs::write(repo.join(".agents/egregore.toml"), "default_branch = \"main\"\n").expect("manifest");
        let machine = DaemonConfig::parse("[defaults.forge]\nkind = \"gitlab\"\n").expect("machine config");
        let forge_finding = |defaults: &ManifestDefaults| {
            let findings = run_doctor(&repo, Err("offline"), &AgentsConfig::new(), defaults, StatusPoster::Unknown);
            findings.into_iter().find(|finding| finding.check == "forge").map(|finding| finding.status)
        };

        // Execute
        let found = [forge_finding(&machine.defaults), forge_finding(&ManifestDefaults::default())];

        // Assert
        drop(fs::remove_dir_all(&repo));
        assert_eq!(found, [Some(CheckStatus::Fail), None]);
    }
}

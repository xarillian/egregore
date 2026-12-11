#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! CLI entry point wiring `egregore-domain`, `egregore-engine`, and `egregore-adapters`.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{CommandFactory as _, Parser, Subcommand, ValueEnum};

use egregore_adapters::betterleaks::BetterleaksScanner;
use egregore_adapters::chorus::{ChorusDecideAdapter, DecisionQueue};
use egregore_adapters::daemon_log::{self, DaemonLogWriter};
use egregore_adapters::email::ResendEmailAdapter;
use egregore_adapters::git::{LocalGit, egregore_credential_helper};
use egregore_adapters::github::{GitHubAdapter, GitHubAppTokenProvider, GitHubAuth, RetireReport};
use egregore_adapters::gitlab::GitLabAdapter;
use egregore_adapters::harness::HarnessClassifierAdapter;
use egregore_adapters::herdr::{AgentIdentityConfig, GitHubAppLaunchIdentity, HerdrAdapter, default_gh_config_dir};
use egregore_adapters::jev::JevAdapter;
use egregore_adapters::ledger::SqliteLedger;
use egregore_adapters::linear::{LinearAdapter, LinearAuth};
use egregore_adapters::notify::discord::DiscordNotifier;
use egregore_adapters::sleep::SystemSleepInhibitor;
use egregore_adapters::strata::{StrataLauncher, StrataServer, mem_available_gib, probe_models};
use egregore_adapters::worktree::LocalWorktreeManager;
use egregore_domain::config::{
    ClassifierBackendKind, ClassifierConfig, ForgeKind, MISSING_LINEAR_MAINTAINER, ProjectConfig, TrackerConfig,
    TrackerKind,
};
use egregore_domain::daemon::{DaemonConfig, ProjectEntry};
use egregore_domain::decision::{DecisionChoice, choose_decision_model, choose_lint_fallback};
use egregore_domain::error::{Error, Result};
use egregore_domain::hooks::{HarnessKind, HookEvent, HookVerdict};
use egregore_domain::labels::Priority;
use egregore_domain::ports::{
    ClassifierBackend, CodeForge, DecisionReplyReader, IssueDraft, IssueId, IssueTracker, LedgerStore,
    PullRequestDraft, RepoId, WorktreeManager,
};
use egregore_domain::secret_guard::unchecked_refusal;
use egregore_domain::triage::issue_rules::IssueType;
use egregore_engine::authoring::{create_issue, create_pr};
use egregore_engine::daemon::{
    DaemonDeps, LoopOptions, PassContext, ProjectHandle, regina_hour, run_loop_with_context, run_once_with_context,
};
use egregore_engine::digest::{DigestDelivery, build_digest, epoch_secs_to_iso, send_digest};
use egregore_engine::doctor::{
    AgentIdentityCheck, CheckStatus, CredentialStatus, DoctorFinding, LinearIdentityMode, check_agent_identity,
    check_decision_models, check_demiurge_config, check_github_token, check_issue_statuses, check_secret_scanner,
    check_strata, run_doctor,
};
use egregore_engine::hooks::{run_commit_msg, run_guard, run_preflight, run_start, run_stop};
use egregore_engine::lint::{LINTS_JUDGED_IN_CI, LintDeps, run_lints};
use egregore_engine::merge_rule::{MergeRuleSync, REVIEW_TRIAGE, sync_merge_rule};
use egregore_engine::status::collect_status;
use egregore_engine::sync::{sync_labels, write_workflow_stubs};
use egregore_engine::triage::issue::{IssueTriageOutcome, run_logged_issue_triage};

mod decisions;
mod github_token;
mod issue_command;
mod projects;
mod resolve;
mod review;
mod secret_hook;
mod snag;
mod spec;
mod start;
mod token;
mod update;

use decisions::{AnswerArgs, AskArgs, DecisionsArgs, handle_answer, handle_ask, handle_decisions};
use github_token::{NO_GITHUB_TOKEN, github_token_source, resolve_github_auth};
use projects::{ProjectScope, ProjectScopeArgs, chosen_projects};
use resolve::{ResolveArgs, handle_resolve};
use review::{ReviewArgs, handle_review};
use snag::{ReportArgs, handle_report};
use spec::{SpecAction, handle_spec};
use token::{TokenArgs, handle_token};
use update::handle_update;

/// Package version and commit SHA embedded at build time.
const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("EGREGORE_COMMIT"), ")");

#[derive(Parser)]
#[command(
    name = "egregore",
    version = VERSION,
    about = "Software factory for agent-driven development",
    long_about = "Egregore is a software factory for agent-driven development across multiple repositories.\n\n\
        Its daemon polls configured issue trackers and git forges, triages issues and pull requests with \
        decision models, dispatches coding agents (servitors) in isolated worktrees inside Herdr terminals, \
        and automates branch updates, CI repair, and merging. A long-lived orchestrator agent (the demiurge) \
        sits between the operator and the servitors to review specs, watch the factory, and route blocking decisions."
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

/// Renders the full output of `egregore --help` for embedding in agent prompts.
pub(crate) fn render_cli_help() -> String {
    Cli::command().render_long_help().to_string()
}

#[derive(Subcommand)]
enum Commands {
    /// Run issue or pull request triage.
    Triage {
        #[command(subcommand)]
        target: TriageTarget,
    },
    /// Handle agent harness lifecycle hooks (`start`, `guard`, `preflight`, `commit-msg`, `stop`, `secrets`).
    Hook {
        #[arg(value_enum)]
        harness: CliHarness,
        #[arg(value_enum)]
        event: CliHookEvent,
        /// Optional JSON payload or commit-message file path (reads stdin if omitted).
        payload: Option<String>,
        /// Target file path (for `guard` or `commit-msg`).
        #[arg(long)]
        file: Option<PathBuf>,
        /// Head branch name (for `preflight`).
        #[arg(long, default_value = "HEAD")]
        head_ref: String,
    },
    /// File a structured issue in the configured tracker.
    File {
        /// Repository slug (`owner/repo`).
        repo: String,
        /// Issue title.
        #[arg(long)]
        title: String,
        /// File containing the issue body Markdown.
        #[arg(long)]
        body_file: PathBuf,
        /// Priority label (`p0`..`p3`).
        #[arg(long)]
        priority: Option<String>,
        /// Issue type (`Feature`, `Enhancement`, `Bug`, `Decision`, `Docs`, `Research`).
        #[arg(long, rename_all = "kebab-case")]
        r#type: Option<String>,
        /// Extra label(s) to apply.
        #[arg(long = "label")]
        labels: Vec<String>,
        /// Offer the issue for triage at once: Todo on GitHub, `egregore:triage` elsewhere. Omit for agent-filed follow-ups.
        #[arg(long)]
        triage: bool,
        /// Target repository checkout path.
        #[arg(long, default_value = ".")]
        repo_path: PathBuf,
    },
    /// Run the `preflight` body and advisory lint checks, then open a pull request (a merge request on GitLab).
    Open {
        /// Repository slug (`owner/repo`).
        repo: String,
        /// Pull request title.
        #[arg(long)]
        title: String,
        /// File containing the pull request body Markdown.
        #[arg(long)]
        body_file: PathBuf,
        /// Head branch name.
        #[arg(long)]
        head: String,
        /// Base branch name (defaults to `default_branch` in `.agents/egregore.toml`).
        #[arg(long)]
        base: Option<String>,
        /// Target repository checkout path.
        #[arg(long, default_value = ".")]
        repo_path: PathBuf,
    },
    /// Start the demiurge in Herdr with the daemon running as a terminal under it (the default with no subcommand).
    Start {
        /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`).
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Run the dispatch and cleanup daemon on the project checkout it starts in, or on the machine config's projects.
    Run {
        /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`) that configures harnesses and names the projects polled outside a project checkout or with `--all`.
        #[arg(long)]
        config: Option<PathBuf>,
        #[command(flatten)]
        scope: ProjectScopeArgs,
        /// Execute a single scheduling pass and exit.
        #[arg(long)]
        once: bool,
        /// Polling interval in seconds when running continuously (defaults to daemon config's `poll_interval_secs`, 300s).
        #[arg(long)]
        interval_secs: Option<u64>,
        /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db` or `~/.local/share/egregore/egregore.db`).
        #[arg(long)]
        ledger: Option<PathBuf>,
    },
    /// Show running agents, stalled claims, ready-queue outlooks, and open factory pull requests.
    Status {
        /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`) that configures harnesses and names the projects shown outside a project checkout or with `--all`.
        #[arg(long)]
        config: Option<PathBuf>,
        #[command(flatten)]
        scope: ProjectScopeArgs,
        /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db` or `~/.local/share/egregore/egregore.db`).
        #[arg(long)]
        ledger: Option<PathBuf>,
    },
    /// Print a cached GitHub App installation token, or speak the git credential-helper protocol.
    Token(TokenArgs),
    /// Synchronize forge labels and, for GitHub, the review triage merge rule and the reusable workflow caller stubs.
    Sync {
        /// Repository slug (`owner/repo`). Required unless `--workflows-only` is set.
        #[arg(long)]
        repo: Option<String>,
        /// Target repository checkout path.
        #[arg(long, default_value = ".")]
        repo_path: PathBuf,
        /// Git ref of `xarillian/egregore` referenced by generated workflow stubs.
        #[arg(long, default_value = "main")]
        egregore_ref: String,
        /// Synchronize only forge labels, without the merge rule or the workflow stubs.
        #[arg(long, conflicts_with = "workflows_only")]
        labels_only: bool,
        /// Write only the GitHub workflow stubs without calling the forge.
        #[arg(long)]
        workflows_only: bool,
        /// Environment variable holding a GitHub admin token for creating or updating branch rulesets.
        #[arg(long)]
        admin_token_env: Option<String>,
        /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`).
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Verify `.agents/` configuration, guardrails, protected list, classifiers, triage secrets, and the merge rule.
    Diagnose {
        /// Repository slug (`owner/repo`) whose triage environment and merge rule to check. Skips those checks when unset.
        #[arg(long)]
        repo: Option<String>,
        /// Target repository checkout path.
        #[arg(long, default_value = ".")]
        repo_path: PathBuf,
        /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`) whose local decision models to check.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Judge the working tree's changes against the decision-model lints in `.agents/lints/`.
    ///
    /// Exits 0 when every lint passes, 1 when a lint fails, and 2 when the lints cannot run, saying that review triage
    /// in CI will judge them. With `[lint] fallback = "local"`, the machine's `[decision].default` judges when the
    /// project's model cannot be built or fails a call.
    Lint {
        /// Branch or commit to diff from (defaults to `default_branch` in `.agents/egregore.toml`).
        #[arg(long)]
        base: Option<String>,
        /// Target repository checkout path.
        #[arg(long, default_value = ".")]
        repo_path: PathBuf,
        /// Decision model to classify with (`jev` or a name under `[decision.models]` in the machine config). Naming
        /// one turns off the `[lint]` fallback.
        #[arg(long)]
        decision_model: Option<String>,
        /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`) that declares local decision models.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Print classifier override and hold statistics from the local SQLite ledger.
    Tally {
        /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db` or `~/.local/share/egregore/egregore.db`).
        #[arg(long)]
        ledger: Option<PathBuf>,
    },
    /// Record an agent friction snag in SQLite and file an issue where the project's `[snags]` table sends it.
    Report(ReportArgs),
    /// Hand a spec agent's spec back to the factory.
    Spec {
        #[command(subcommand)]
        action: SpecAction,
    },
    /// Close an issue the default branch already solves: comment where each criterion is met, label it
    /// `egregore:duplicate`, and close it.
    Resolve(ResolveArgs),
    /// Record a pending decision for the maintainer from inside an `hc` terminal.
    Ask(AskArgs),
    /// List pending or all recorded decisions, or show one decision in full.
    Decisions(DecisionsArgs),
    /// Answer a pending decision and send the answer to the asking agent's terminal.
    Answer(AnswerArgs),
    /// Build the head of `main` from xarillian/egregore and install it over this binary.
    Update,
    /// Build or send the morning digest email.
    Brief {
        /// Send via Resend instead of printing the digest to stdout.
        #[arg(long)]
        send: bool,
        /// Recipient email (defaults to `[digest].to` or `$EGREGORE_DIGEST_TO`).
        #[arg(long)]
        to: Option<String>,
        /// Sender email (defaults to `[digest].from`, `$EGREGORE_DIGEST_FROM`, or `egregore@resend.dev`).
        #[arg(long)]
        from: Option<String>,
        /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`) that holds the `[digest]` settings.
        #[arg(long)]
        config: Option<PathBuf>,
        /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db` or `~/.local/share/egregore/egregore.db`).
        #[arg(long)]
        ledger: Option<PathBuf>,
    },
}

/// How a listing command prints: lines for people, or JSON for the Herdr panes.
#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum OutputFormat {
    Text,
    Json,
}

#[derive(Clone, Copy, ValueEnum)]
enum CliHarness {
    Claude,
    Antigravity,
    Pi,
}

impl From<CliHarness> for HarnessKind {
    fn from(value: CliHarness) -> Self {
        match value {
            CliHarness::Claude => Self::Claude,
            CliHarness::Antigravity => Self::Antigravity,
            CliHarness::Pi => Self::Pi,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum CliHookEvent {
    Start,
    Guard,
    Preflight,
    CommitMsg,
    Stop,
    Secrets,
}

impl From<CliHookEvent> for HookEvent {
    fn from(value: CliHookEvent) -> Self {
        match value {
            CliHookEvent::Start => Self::Start,
            CliHookEvent::Guard => Self::Guard,
            CliHookEvent::Preflight => Self::Preflight,
            CliHookEvent::CommitMsg => Self::CommitMsg,
            CliHookEvent::Stop => Self::Stop,
            CliHookEvent::Secrets => Self::Secrets,
        }
    }
}

#[derive(Subcommand)]
enum TriageTarget {
    /// Evaluate an issue (`42` on GitHub or GitLab, `ENG-42` on Linear) against fixed rules and classifiers.
    Issue {
        /// Repository slug (`owner/repo`).
        repo: String,
        /// Issue number (`42`) or Linear identifier (`ENG-42`).
        issue_id: String,
        /// Target repository checkout path.
        #[arg(long, default_value = ".")]
        repo_path: PathBuf,
        /// Path to the SQLite ledger (triage records no verdict without it).
        #[arg(long)]
        ledger: Option<PathBuf>,
        /// Decision model to classify with (`jev` or a name under `[decision.models]` in the machine config).
        #[arg(long)]
        decision_model: Option<String>,
        /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`) that declares local decision models.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Evaluate a pull request (a merge request on GitLab) against maintainer sign-off, fixed rules, and review classifiers.
    Review(ReviewArgs),
}

/// Treats a bare `egregore` as `egregore start`.
fn parse_cli(mut args: Vec<OsString>) -> Cli {
    if args.len() == 1 {
        args.push("start".into());
    }
    Cli::parse_from(args)
}

fn main() -> ExitCode {
    let cli = parse_cli(env::args_os().collect());
    match dispatch(cli) {
        Ok(code) => code,
        Err(err) => {
            if writeln!(io::stderr().lock(), "Error: {err}").is_err() {
                return ExitCode::FAILURE;
            }
            ExitCode::FAILURE
        }
    }
}

fn dispatch(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Commands::Triage { target } => handle_triage(target),
        Commands::Hook { harness, event, payload, file, head_ref } => {
            handle_hooks(harness.into(), event.into(), payload, file.as_deref(), &head_ref)
        }
        Commands::File { repo, title, body_file, priority, r#type, labels, triage, repo_path } => handle_file(
            &repo,
            title,
            &body_file,
            priority.as_deref(),
            r#type.as_deref(),
            labels,
            if triage { FileTriage::Immediate } else { FileTriage::Deferred },
            &repo_path,
        ),
        Commands::Open { repo, title, body_file, head, base, repo_path } => {
            handle_open(&repo, title, &body_file, head, base, &repo_path)
        }
        Commands::Start { config } => start::handle_start(config.as_deref()),
        Commands::Run { config, scope, once, interval_secs, ledger } => {
            let mode = if once { RunMode::Once } else { RunMode::Loop(interval_secs.map(Duration::from_secs)) };
            handle_run(config.as_deref(), &scope.scope()?, mode, ledger.as_deref())
        }
        Commands::Status { config, scope, ledger } => {
            handle_status(config.as_deref(), &scope.scope()?, ledger.as_deref())
        }
        Commands::Token(args) => handle_token(&args),
        Commands::Sync { repo, repo_path, egregore_ref, labels_only, workflows_only, admin_token_env, config } => {
            let scope = match (labels_only, workflows_only) {
                (true, _) => SyncScope::LabelsOnly,
                (_, true) => SyncScope::WorkflowsOnly,
                (false, false) => SyncScope::All,
            };
            handle_sync(&SyncRequest {
                repo: repo.as_deref(),
                repo_path: &repo_path,
                egregore_ref: &egregore_ref,
                scope,
                admin_token_env: admin_token_env.as_deref(),
                machine_config: config.as_deref(),
            })
        }
        Commands::Diagnose { repo, repo_path, config } => {
            handle_diagnose(repo.as_deref(), &repo_path, config.as_deref())
        }
        Commands::Update => handle_update(),
        Commands::Lint { base, repo_path, decision_model, config } => {
            Ok(handle_lint(base.as_deref(), &repo_path, decision_model.as_deref(), config.as_deref()))
        }
        Commands::Tally { ledger } => handle_tally(ledger.as_deref()),
        Commands::Report(args) => handle_report(args),
        Commands::Spec { action } => handle_spec(action),
        Commands::Resolve(args) => handle_resolve(args),
        Commands::Ask(args) => handle_ask(&args),
        Commands::Decisions(args) => handle_decisions(&args),
        Commands::Answer(args) => handle_answer(&args),
        Commands::Brief { send, to, from, config, ledger } => {
            let mode = if send { BriefMode::Send } else { BriefMode::Print };
            handle_brief(mode, to, from, config.as_deref(), ledger.as_deref())
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FileTriage {
    Immediate,
    Deferred,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyncScope {
    All,
    LabelsOnly,
    WorkflowsOnly,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BriefMode {
    Print,
    Send,
}

#[expect(clippy::too_many_arguments, reason = "maps directly to `egregore file` CLI flags")]
fn handle_file(
    repo: &str,
    title: String,
    body_file: &Path,
    priority: Option<&str>,
    issue_type: Option<&str>,
    labels: Vec<String>,
    triage: FileTriage,
    repo_path: &Path,
) -> Result<ExitCode> {
    let repo_id = RepoId::parse(repo)?;
    let config = ProjectConfig::load_from_repo(repo_path)?;
    let tracker = build_tracker(&repo_id, &config)?;
    let body = fs::read_to_string(body_file)?;
    let parsed_priority = match priority {
        Some(p) => Priority::from_name(p)
            .ok_or_else(|| Error::Validation(format!("invalid priority `{p}`; expected p0..p3")))?,
        None => Priority::Unset,
    };
    let created_id = create_issue(
        tracker.as_ref(),
        &IssueDraft {
            title,
            body,
            priority: parsed_priority,
            issue_type: issue_type.map(IssueType::from_name),
            labels,
            ready_for_triage: triage == FileTriage::Immediate,
        },
    )?;
    writeln!(io::stdout().lock(), "Created {repo_id} {created_id}.")?;
    Ok(ExitCode::SUCCESS)
}

fn handle_open(
    repo: &str,
    title: String,
    body_file: &Path,
    head: String,
    base: Option<String>,
    repo_path: &Path,
) -> Result<ExitCode> {
    let repo_id = RepoId::parse(repo)?;
    let config = ProjectConfig::load_from_repo(repo_path)?;
    let forge = build_forge(&repo_id, &config)?;
    let body = fs::read_to_string(body_file)?;
    let base_branch = base.unwrap_or_else(|| config.default_branch.clone());
    let git = build_local_git(config.forge.kind, None);
    let connect = decision_model(None, None);
    let fallback = lint_fallback(None, None);
    let fingerprint = LocalWorktreeManager.read_fingerprint(repo_path)?;
    let opened = create_pr(
        forge.as_ref(),
        repo_path,
        &PullRequestDraft { title, body, head_branch: head, base_branch },
        &LintDeps { git: &git, connect: &connect, fallback: &fallback },
        fingerprint.as_ref(),
    )?;
    let mut out = io::stdout().lock();
    if let Some(notice) = opened.notice {
        writeln!(out, "{notice}")?;
    }
    writeln!(out, "Opened PR #{}: {}", opened.pull_request.number, opened.pull_request.url)?;
    Ok(ExitCode::SUCCESS)
}

struct SyncRequest<'a> {
    repo: Option<&'a str>,
    repo_path: &'a Path,
    egregore_ref: &'a str,
    scope: SyncScope,
    admin_token_env: Option<&'a str>,
    machine_config: Option<&'a Path>,
}

fn handle_sync(req: &SyncRequest<'_>) -> Result<ExitCode> {
    let mut out = io::stdout().lock();
    let config = ProjectConfig::load_or_default(req.repo_path)?;
    let machine_cfg = load_optional_daemon_config(req.machine_config)?;
    if req.scope != SyncScope::WorkflowsOnly {
        let slug = req.repo.ok_or_else(|| {
            Error::Validation("--repo <owner/repo> is required unless --workflows-only is set".to_owned())
        })?;
        let repo_id = RepoId::parse(slug)?;
        let forge = build_forge_with_machine(&repo_id, &config, machine_cfg.as_ref())?;
        if config.tracker.kind == TrackerKind::GitHub {
            let retired = github_adapter(&repo_id, machine_cfg.as_ref())?.retire_stage_labels()?;
            writeln!(out, "Stage labels retired on {repo_id}: {}.", describe_retirement(&retired))?;
        }
        let report = sync_labels(forge.as_ref(), config.tracker.kind)?;
        writeln!(
            out,
            "Labels synced on {repo_id}: {} created, {} updated, {} unchanged.",
            report.created_labels.len(),
            report.updated_labels.len(),
            report.unchanged_labels.len()
        )?;
        if req.scope == SyncScope::All && config.forge.kind == ForgeKind::GitHub {
            if let Some(var_name) = req.admin_token_env {
                let admin_token = read_explicit_token_env(var_name)?;
                let admin_forge = GitHubAdapter::new(repo_id.clone(), admin_token);
                let outcome = sync_merge_rule(&admin_forge, &config.default_branch)?;
                writeln!(out, "Merge rule on {repo_id}: {}", describe_merge_rule(&outcome, &config.default_branch))?;
            } else {
                writeln!(
                    out,
                    "Merge rule on {repo_id}: skipped (pass --admin-token-env <VAR> with an admin token to create or \
                     update rulesets)."
                )?;
            }
        }
    }
    if req.scope != SyncScope::LabelsOnly {
        let files = write_workflow_stubs(req.repo_path, req.egregore_ref, &config.triage.environment)?;
        for path in files {
            writeln!(out, "Wrote {}", path.display())?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn describe_retirement(report: &RetireReport) -> String {
    let moved: Vec<String> =
        report.moved.iter().map(|(number, status)| format!("#{number} to {}", status.name())).collect();
    let moved = if moved.is_empty() { "no open issue".to_owned() } else { moved.join(", ") };
    let deleted =
        if report.deleted_labels.is_empty() { "no label".to_owned() } else { report.deleted_labels.join(", ") };
    format!("moved {moved}; deleted {deleted}")
}

fn read_explicit_token_env(var_name: &str) -> Result<String> {
    env::var(var_name)
        .ok()
        .map(|val| val.trim().to_owned())
        .filter(|val| !val.is_empty())
        .ok_or_else(|| Error::Config(format!("--admin-token-env `{var_name}` is unset or empty")))
}

fn handle_diagnose(repo: Option<&str>, repo_path: &Path, machine_config: Option<&Path>) -> Result<ExitCode> {
    let project_config = ProjectConfig::load_from_repo(repo_path).ok();
    let machine_cfg_res = load_optional_daemon_config(machine_config);
    let machine_cfg = machine_cfg_res.as_ref().ok().and_then(Option::as_ref);
    let forge = diagnose_forge(repo, project_config.as_ref(), machine_cfg);
    let forge_ref = match &forge {
        Ok(forge) => Ok(forge.as_ref()),
        Err(reason) => Err(reason.as_str()),
    };
    let mut findings = run_doctor(repo_path, forge_ref);
    let github_app_check = validate_github_app_for_diagnose(machine_cfg);
    let token_source = match &github_app_check {
        Ok(Some(detail)) => Some(format!("[github_app] ({detail})")),
        Ok(None) | Err(_) => github_token_source().map(|source| source.to_string()),
    };
    findings.push(check_github_token(token_source.as_deref().ok_or(NO_GITHUB_TOKEN)));
    findings.push(check_secret_scanner(BetterleaksScanner.probe()));
    if let Some(cfg) = project_config.as_ref() {
        let identity = AgentIdentityCheck { github_app: github_app_check, linear_auth: linear_identity_mode() };
        findings.push(check_agent_identity(cfg, forge_ref, &identity));
    }
    findings.extend(diagnose_decision_models(&machine_cfg_res, project_config.as_ref()));
    if project_config.as_ref().is_some_and(|cfg| cfg.tracker.kind == TrackerKind::GitHub) {
        let statuses = diagnose_issue_statuses(repo, machine_cfg);
        findings.push(check_issue_statuses(statuses.as_deref().map_err(String::as_str)));
    }
    let mut out = io::stdout().lock();
    for finding in &findings {
        writeln!(out, "[{}] {:<20} {}", badge(finding.status), finding.check, finding.detail)?;
    }
    Ok(if diagnose_passes(&findings) { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

const fn badge(status: CheckStatus) -> &'static str {
    match status {
        CheckStatus::Pass => "PASS",
        CheckStatus::Warn => "WARN",
        CheckStatus::Skip => "SKIP",
        CheckStatus::Fail => "FAIL",
    }
}

/// Returns whether `egregore diagnose` exits successfully: warnings and skipped checks pass, failures do not.
fn diagnose_passes(findings: &[DoctorFinding]) -> bool {
    findings.iter().all(|finding| finding.status != CheckStatus::Fail)
}

fn validate_github_app_for_diagnose(machine: Option<&DaemonConfig>) -> std::result::Result<Option<String>, String> {
    let Some(app_cfg) = machine.and_then(|cfg| cfg.github_app.as_ref()) else {
        return Ok(None);
    };
    GitHubAppTokenProvider::from_config(app_cfg)
        .map(|_| Some(format!("app {}, installation {}", app_cfg.app_id, app_cfg.installation_id)))
        .map_err(|err| err.to_string())
}

fn handle_tally(ledger_path: Option<&Path>) -> Result<ExitCode> {
    let path = resolve_ledger_path(ledger_path)?;
    let ledger_conn = SqliteLedger::open(&path)?;
    let stats = ledger_conn.classifier_override_stats()?;
    let mut out = io::stdout().lock();
    if stats.is_empty() {
        writeln!(out, "No review triage verdicts recorded yet in {}.", path.display())?;
        return Ok(ExitCode::SUCCESS);
    }
    writeln!(out, "{:<30} {:<24} {:>6} {:>9} {:>8}", "REPO", "CLASSIFIER", "HOLDS", "OVERRIDES", "RATE")?;
    for row in stats {
        let rate = if row.holds == 0 {
            0.0
        } else {
            let overrides_f = f64::from(u32::try_from(row.overrides).unwrap_or(u32::MAX));
            let holds_f = f64::from(u32::try_from(row.holds).unwrap_or(u32::MAX));
            (overrides_f / holds_f) * 100.0
        };
        writeln!(out, "{:<30} {:<24} {:>6} {:>9} {:>7.1}%", row.repo, row.classifier, row.holds, row.overrides, rate)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn handle_brief(
    mode: BriefMode,
    to: Option<String>,
    from: Option<String>,
    config: Option<&Path>,
    ledger: Option<&Path>,
) -> Result<ExitCode> {
    let daemon_cfg = load_optional_daemon_config(config)?;
    let ledger_conn = open_ledger(ledger)?;
    let now_secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let now_iso = epoch_secs_to_iso(now_secs);
    let (recipient, sender_addr) = digest_addresses(daemon_cfg.as_ref(), to, from);

    match mode {
        BriefMode::Send => {
            let recipient = recipient.filter(|addr| addr != "dry-run@localhost").ok_or_else(|| {
                Error::Config("--to, [digest].to, or EGREGORE_DIGEST_TO must be set with --send".to_owned())
            })?;
            let api_key = resolve_secret("RESEND_API_KEY").ok_or_else(|| {
                Error::Config(
                    "RESEND_API_KEY must be set in env or system keyring (`service egregore key RESEND_API_KEY`) with --send"
                        .to_owned(),
                )
            })?;
            let adapter = ResendEmailAdapter::new(api_key);
            let email = send_digest(&ledger_conn, &adapter, &recipient, &sender_addr, &now_iso)?;
            writeln!(io::stdout().lock(), "Sent digest `{}` to {recipient}.", email.subject)?;
        }
        BriefMode::Print => {
            let recipient = recipient.as_deref().unwrap_or("dry-run@localhost");
            let email = build_digest(&ledger_conn, recipient, &sender_addr, &now_iso)?;
            writeln!(io::stdout().lock(), "Subject: {}\n\n{}", email.subject, email.text_body)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn handle_triage(target: TriageTarget) -> Result<ExitCode> {
    match target {
        TriageTarget::Issue { repo, issue_id, repo_path, ledger, decision_model, config: machine_config } => {
            let repo_id = RepoId::parse(&repo)?;
            let config = ProjectConfig::load_from_repo(&repo_path)?;
            let parsed_id = IssueId::parse_for_tracker(&issue_id, config.tracker.kind)?;
            let choice = triage_decision(decision_model.as_deref(), machine_config.as_deref(), &config)?;
            let classifier = build_classifier(&choice)?;
            let tracker = build_tracker(&repo_id, &config)?;
            let ledger_conn = open_optional_ledger(ledger.as_deref())?;
            let ledger_ref = ledger_conn.as_ref().map(|l| -> &dyn LedgerStore { l });

            let log = DaemonLogWriter::new(io::stderr(), daemon_log::default_path()?)?;
            let outcome = run_logged_issue_triage(
                &log,
                tracker.as_ref(),
                classifier.as_deref(),
                &repo_id,
                &parsed_id,
                &repo_path,
                ledger_ref,
            )?;
            let mut out = io::stdout().lock();
            match outcome {
                IssueTriageOutcome::Ready => {
                    writeln!(out, "{repo_id} {parsed_id} is ready for implementation.")?;
                    Ok(ExitCode::SUCCESS)
                }
                IssueTriageOutcome::NotReady(reasons) => {
                    writeln!(out, "{repo_id} {parsed_id} is not ready:")?;
                    for reason in reasons {
                        writeln!(out, "- {reason}")?;
                    }
                    Ok(ExitCode::from(3))
                }
            }
        }
        TriageTarget::Review(args) => handle_review(&args),
    }
}

/// Exit code for a lint or dry run that could not run, so CI can tell a broken setup from a change that failed.
const COULD_NOT_RUN: u8 = 2;

/// Reports why a command could not run and returns [`COULD_NOT_RUN`].
fn could_not_run(err: &Error) -> ExitCode {
    report_could_not_run(&format!("Error: {err}"))
}

/// Writes `report` to stderr and returns [`COULD_NOT_RUN`].
fn report_could_not_run(report: &str) -> ExitCode {
    // The exit code already says the command could not run, so a closed stderr loses only the detail.
    if writeln!(io::stderr().lock(), "{report}").is_err() {
        return ExitCode::from(COULD_NOT_RUN);
    }
    ExitCode::from(COULD_NOT_RUN)
}

fn handle_lint(base: Option<&str>, repo_path: &Path, flag: Option<&str>, machine_config: Option<&Path>) -> ExitCode {
    match run_lint_command(base, repo_path, flag, machine_config) {
        Ok(code) => code,
        Err(err) => report_could_not_run(&format!("Error: {err}\n{LINTS_JUDGED_IN_CI}")),
    }
}

fn run_lint_command(
    base: Option<&str>,
    repo_path: &Path,
    flag: Option<&str>,
    machine_config: Option<&Path>,
) -> Result<ExitCode> {
    let config = ProjectConfig::load_from_repo(repo_path)?;
    let git = build_local_git(config.forge.kind, None);
    let connect = decision_model(flag, machine_config);
    let fallback = lint_fallback(flag, machine_config);
    let outcome = run_lints(&LintDeps { git: &git, connect: &connect, fallback: &fallback }, &config, repo_path, base)?;
    let mut out = io::stdout().lock();
    for line in outcome.lines() {
        writeln!(out, "{line}")?;
    }
    Ok(if outcome.passed() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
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
fn lint_fallback<'a>(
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

fn handle_hooks(
    harness: HarnessKind,
    event: HookEvent,
    payload_arg: Option<String>,
    file_arg: Option<&Path>,
    head_ref: &str,
) -> Result<ExitCode> {
    let verdict = match hook_verdict(harness, event, payload_arg, file_arg, head_ref) {
        // Harnesses run a tool call whose hook exits 1, so the secret guard refuses whatever went wrong.
        Err(err) if event == HookEvent::Secrets => HookVerdict::Refuse(unchecked_refusal(&err.to_string())),
        verdict => verdict?,
    };
    reply_hook(harness, event, verdict)
}

fn hook_verdict(
    harness: HarnessKind,
    event: HookEvent,
    payload_arg: Option<String>,
    file_arg: Option<&Path>,
    head_ref: &str,
) -> Result<HookVerdict> {
    let raw = match payload_arg {
        Some(arg) if !(event == HookEvent::CommitMsg && Path::new(&arg).is_file()) => arg,
        Some(path_str) if event == HookEvent::CommitMsg => {
            let msg = fs::read_to_string(path_str)?;
            return Ok(run_commit_msg(&msg));
        }
        None => {
            let mut buf = String::new();
            io::stdin().read_to_string(&mut buf)?;
            buf
        }
        Some(_) => String::new(),
    };

    let payload: serde_json::Value = if raw.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(&raw).map_err(|err| Error::Validation(format!("invalid hook JSON payload: {err}")))?
    };

    let directory = extract_hook_directory(harness, &payload);
    let already_sent_back = extract_already_sent_back(harness, &payload);

    let verdict = match event {
        HookEvent::Start => run_start(&directory)?,
        HookEvent::Guard => {
            let target = file_arg.map(Path::to_path_buf).or_else(|| extract_hook_target(harness, &payload));
            match target {
                Some(path) => run_guard(&directory, &path)?,
                None => HookVerdict::Allow,
            }
        }
        HookEvent::CommitMsg => {
            let msg = match file_arg {
                Some(path) => fs::read_to_string(path)?,
                None => payload.get("message").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
            };
            run_commit_msg(&msg)
        }
        HookEvent::Preflight => {
            let body = match file_arg {
                Some(path) => fs::read_to_string(path)?,
                None => payload.get("body").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
            };
            let branch = payload.get("head_ref").and_then(serde_json::Value::as_str).unwrap_or(head_ref);
            let connect = decision_model(None, None);
            let fallback = lint_fallback(None, None);
            let lints = LintDeps { git: &LocalGit::default(), connect: &connect, fallback: &fallback };
            run_preflight(&directory, &body, branch, None, &lints)?
        }
        HookEvent::Stop => {
            if already_sent_back {
                HookVerdict::Allow
            } else {
                run_stop(&directory)?
            }
        }
        HookEvent::Secrets => secret_hook::secrets_verdict(harness, &payload),
    };
    Ok(verdict)
}

fn reply_hook(harness: HarnessKind, event: HookEvent, verdict: HookVerdict) -> Result<ExitCode> {
    match harness {
        HarnessKind::Antigravity => {
            let json = match (&verdict, event) {
                // agy reads an explicit allow as permission to skip its own checks, which the guard must not grant.
                (HookVerdict::Allow, HookEvent::Start | HookEvent::Secrets) => serde_json::json!({}),
                (HookVerdict::Refuse(reason), HookEvent::Start) => {
                    serde_json::json!({ "injectSteps": [{ "errorMessage": reason }] })
                }
                (HookVerdict::Allow, _) => serde_json::json!({ "decision": "allow" }),
                (HookVerdict::AllowWithNotice(notice), _) => {
                    serde_json::json!({ "decision": "allow", "reason": notice })
                }
                (HookVerdict::Refuse(reason), HookEvent::Stop) => {
                    serde_json::json!({ "decision": "continue", "reason": reason })
                }
                (HookVerdict::Refuse(reason), _) => {
                    serde_json::json!({ "decision": "deny", "reason": reason })
                }
            };
            writeln!(io::stdout().lock(), "{json}")?;
            Ok(ExitCode::SUCCESS)
        }
        HarnessKind::Claude | HarnessKind::Pi => match verdict {
            HookVerdict::Allow => Ok(ExitCode::SUCCESS),
            HookVerdict::AllowWithNotice(notice) => {
                writeln!(io::stdout().lock(), "{notice}")?;
                Ok(ExitCode::SUCCESS)
            }
            HookVerdict::Refuse(reason) => {
                writeln!(io::stderr().lock(), "{reason}")?;
                Ok(ExitCode::from(2))
            }
        },
    }
}

fn extract_hook_directory(harness: HarnessKind, payload: &serde_json::Value) -> PathBuf {
    let candidate = match harness {
        HarnessKind::Claude => payload
            .get("cwd")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .or_else(|| env::var("CLAUDE_PROJECT_DIR").ok()),
        HarnessKind::Antigravity => {
            payload.get("cwd").and_then(serde_json::Value::as_str).map(str::to_owned).or_else(|| {
                payload
                    .get("workspacePaths")
                    .and_then(|v| v.get(0))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
        }
        HarnessKind::Pi => payload.get("cwd").and_then(serde_json::Value::as_str).map(str::to_owned),
    };
    candidate.filter(|s| !s.is_empty()).map_or_else(|| PathBuf::from("."), PathBuf::from)
}

fn extract_hook_target(harness: HarnessKind, payload: &serde_json::Value) -> Option<PathBuf> {
    let raw = match harness {
        HarnessKind::Claude => payload
            .get("tool_input")
            .and_then(|ti| ti.get("file_path").or_else(|| ti.get("path")))
            .and_then(serde_json::Value::as_str),
        HarnessKind::Antigravity => payload
            .get("toolCall")
            .and_then(|tc| tc.get("args"))
            .and_then(|args| args.get("Path").or_else(|| args.get("TargetFile")).or_else(|| args.get("path")))
            .and_then(serde_json::Value::as_str),
        HarnessKind::Pi => payload.get("path").and_then(serde_json::Value::as_str),
    };
    raw.filter(|s| !s.is_empty()).map(PathBuf::from)
}

fn extract_already_sent_back(harness: HarnessKind, payload: &serde_json::Value) -> bool {
    match harness {
        HarnessKind::Claude => payload.get("stop_hook_active") == Some(&serde_json::Value::Bool(true)),
        HarnessKind::Antigravity => {
            let cont = payload.get("continuationActive") == Some(&serde_json::Value::Bool(true));
            let term = payload
                .get("terminationReason")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|r| r != "NO_TOOL_CALL");
            cont || term
        }
        HarnessKind::Pi => false,
    }
}

#[derive(Clone, Copy)]
pub(crate) enum RunMode {
    Once,
    Loop(Option<Duration>),
}

struct OwnedProject {
    repo: RepoId,
    path: PathBuf,
    config: ProjectConfig,
    forge: Box<dyn CodeForge>,
    tracker: Box<dyn IssueTracker>,
}

impl OwnedProject {
    fn handle(&self) -> ProjectHandle<'_> {
        ProjectHandle {
            repo: self.repo.clone(),
            path: self.path.clone(),
            config: self.config.clone(),
            tracker: self.tracker.as_ref(),
            forge: self.forge.as_ref(),
        }
    }
}

pub(crate) fn load_daemon_config(config_path: Option<&Path>) -> Result<DaemonConfig> {
    let cfg_path = match config_path {
        Some(p) => p.to_path_buf(),
        None => DaemonConfig::default_path()?,
    };
    DaemonConfig::load(&cfg_path)
}

fn open_projects(entries: &[ProjectEntry], daemon_cfg: &DaemonConfig) -> Result<Vec<OwnedProject>> {
    connect_projects(load_projects(entries)?, daemon_cfg)
}

/// A project's manifest, read before any adapter is built.
pub(crate) struct LoadedProject {
    repo: RepoId,
    path: PathBuf,
    config: ProjectConfig,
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

fn connect_projects(loaded: Vec<LoadedProject>, daemon_cfg: &DaemonConfig) -> Result<Vec<OwnedProject>> {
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

/// Loads the projects `egregore run` would poll in `scope`, refusing them all when any manifest is not fit to run.
pub(crate) fn load_runnable_projects(daemon_cfg: &DaemonConfig, scope: &ProjectScope) -> Result<Vec<LoadedProject>> {
    let loaded = load_projects(&chosen_projects(daemon_cfg, scope)?)?;
    require_pickup_sections(&loaded)?;
    require_linear_maintainers(&loaded)?;
    Ok(loaded)
}

/// Refuses the run when any project's manifest has no `[pickup]` section, before credentials are read or a project is
/// touched. Names every such manifest at once, since one missing section stops the daemon for every project.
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
        "egregore run starts no project while any manifest lacks [pickup]. Missing from:{}\nAdd [pickup] to each with \
         the filters it should pick up by, or unfiltered = true to take every issue the tracker lists.",
        missing.concat()
    )))
}

/// Refuses the run when any Linear project leaves `[tracker] maintainer` unset, before the daemon touches a project.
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
            Some(GitHubAppLaunchIdentity {
                gh_config_dir: default_gh_config_dir()?,
                egregore_bin: env::current_exe()?,
                config_path: config_path.map(Path::to_path_buf),
                token_provider: Some(provider),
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

fn handle_status(config_path: Option<&Path>, scope: &ProjectScope, ledger_path: Option<&Path>) -> Result<ExitCode> {
    let daemon_cfg = load_daemon_config(config_path)?;
    let owned = open_projects(&chosen_projects(&daemon_cfg, scope)?, &daemon_cfg)?;
    let ledger = open_ledger(ledger_path)?;
    let handles: Vec<ProjectHandle<'_>> = owned.iter().map(OwnedProject::handle).collect();
    let worktrees = LocalWorktreeManager;
    let launcher = HerdrAdapter::default();
    let log = DaemonLogWriter::console_only(io::stderr());
    let judge = decision_model(None, config_path);
    let deps =
        DaemonDeps { worktrees: &worktrees, launcher: &launcher, ledger: &ledger, log: &log, decision_model: &judge };

    let now = now_epoch_secs();
    let status = collect_status(&daemon_cfg, &handles, &deps, regina_hour(now), now)?;
    let mut out = io::stdout().lock();
    for line in status.lines() {
        writeln!(out, "{line}")?;
    }
    Ok(ExitCode::SUCCESS)
}

pub(crate) fn handle_run(
    config_path: Option<&Path>,
    scope: &ProjectScope,
    mode: RunMode,
    ledger_path: Option<&Path>,
) -> Result<ExitCode> {
    let daemon_cfg = load_daemon_config(config_path)?;
    let owned = connect_projects(load_runnable_projects(&daemon_cfg, scope)?, &daemon_cfg)?;
    let ledger = open_ledger(ledger_path)?;
    let worktrees = LocalWorktreeManager;
    let herdr = build_herdr_launcher(&daemon_cfg, config_path)?;
    let launcher = StrataLauncher::new(&herdr, daemon_cfg.strata.clone(), StrataServer::for_machine()?);
    let handles: Vec<ProjectHandle<'_>> = owned.iter().map(OwnedProject::handle).collect();
    let start_dir = env::current_dir()?;
    let cli_help = render_cli_help();
    let discord_reader = daemon_cfg
        .notify
        .as_ref()
        .and_then(|n| n.discord.as_ref())
        .and_then(|d| resolve_secret("DISCORD_BOT_TOKEN").map(|tok| DiscordNotifier::new(tok, d.user_id.clone())));
    let reply_reader: Option<&dyn DecisionReplyReader> = match &discord_reader {
        Some(d) => Some(d),
        None => None,
    };
    let context =
        PassContext { daemon_cwd: Some(&start_dir), reply_reader, cli_help: Some(&cli_help), ..PassContext::default() };

    let log = DaemonLogWriter::stdout(daemon_log::default_path()?)?;
    let judge = decision_model(None, config_path);
    let deps =
        DaemonDeps { worktrees: &worktrees, launcher: &launcher, ledger: &ledger, log: &log, decision_model: &judge };
    let mut inhibitor = SystemSleepInhibitor::default();
    match mode {
        RunMode::Once => {
            let _summary = run_once_with_context(
                &daemon_cfg,
                &handles,
                &deps,
                &mut inhibitor,
                now_epoch_secs,
                || digest_delivery(&daemon_cfg),
                &context,
            )?;
        }
        RunMode::Loop(interval_override) => {
            let interval = interval_override.unwrap_or_else(|| Duration::from_secs(daemon_cfg.poll_interval_secs));
            run_loop_with_context(
                &daemon_cfg,
                &handles,
                &deps,
                &mut inhibitor,
                LoopOptions {
                    interval,
                    poll_step: Duration::from_secs(30),
                    now_epoch_secs,
                    sleep_fn: thread::sleep,
                    connect_digest: || digest_delivery(&daemon_cfg),
                    keep_running: || true,
                    stderr: io::stderr(),
                },
                &context,
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub(crate) fn now_epoch_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn build_forge(repo_id: &RepoId, config: &ProjectConfig) -> Result<Box<dyn CodeForge>> {
    let machine = load_optional_daemon_config(None).ok().flatten();
    build_forge_with_machine(repo_id, config, machine.as_ref())
}

fn build_forge_with_machine(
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

fn build_linear_tracker(config: &ProjectConfig) -> Result<Box<dyn IssueTracker>> {
    Ok(Box::new(linear_adapter(&config.tracker)?.with_pickup(config.pickup_filter())))
}

pub(crate) fn linear_adapter(tracker: &TrackerConfig) -> Result<LinearAdapter> {
    Ok(LinearAdapter::new(require_linear_auth()?, tracker.states.clone()).with_tracker(tracker))
}

/// Chooses the classifier for a triage run from the flag, the manifest, and the machine config's `[decision]` table.
fn triage_decision(
    flag: Option<&str>,
    machine_config: Option<&Path>,
    project: &ProjectConfig,
) -> Result<DecisionChoice> {
    let machine = load_optional_daemon_config(machine_config)?;
    choose_decision_model(flag, &project.classifier, machine.as_ref().and_then(|m| m.decision.as_ref()))
}

fn build_classifier(choice: &DecisionChoice) -> Result<Option<Box<dyn ClassifierBackend>>> {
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
        // choose_decision_model resolves a local project to a machine model, so this backend never reaches here.
        ClassifierBackendKind::Local => {
            Err(Error::Config("[classifier].backend = \"local\" runs only a machine decision model".to_owned()))
        }
        ClassifierBackendKind::None => Ok(None),
    }
}

fn diagnose_decision_models(
    machine_res: &Result<Option<DaemonConfig>>,
    project: Option<&ProjectConfig>,
) -> Vec<DoctorFinding> {
    let search_path = env::var_os("PATH");
    // run_doctor already reports a manifest that fails to load, so here it only leaves no backend to check.
    let backend = project.map(|cfg| cfg.classifier.backend);
    match machine_res {
        Ok(machine) => {
            let mut findings = check_decision_models(
                Ok(machine.as_ref().and_then(|m| m.decision.as_ref())),
                backend,
                search_path.as_deref(),
            );
            let discord_status =
                if machine.as_ref().and_then(|m| m.notify.as_ref()).and_then(|n| n.discord.as_ref()).is_some()
                    && resolve_secret("DISCORD_BOT_TOKEN").is_some()
                {
                    CredentialStatus::Present
                } else {
                    CredentialStatus::Missing
                };
            findings.extend(check_demiurge_config(Ok(machine.as_ref()), discord_status));
            findings.extend(diagnose_strata(machine.as_ref(), search_path.as_deref()));
            findings
        }
        Err(err) => check_decision_models(Err(&err.to_string()), backend, search_path.as_deref()),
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

fn describe_merge_rule(outcome: &MergeRuleSync, branch: &str) -> String {
    match outcome {
        MergeRuleSync::AlreadyRequired { ruleset } => {
            format!("ruleset `{ruleset}` already requires `{REVIEW_TRIAGE}` on `{branch}`.")
        }
        MergeRuleSync::AddedTo { ruleset } => format!(
            "ruleset `{ruleset}` now requires `{REVIEW_TRIAGE}` on `{branch}`, and the repository admin role can bypass it."
        ),
        MergeRuleSync::Created { ruleset } => format!(
            "created ruleset `{ruleset}`, which requires `{REVIEW_TRIAGE}` on `{branch}` and lets only the repository \
             admin role bypass it."
        ),
    }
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

/// Builds the GitHub adapter, authenticating as the machine's GitHub App when it configures one.
pub(crate) fn github_adapter(repo_id: &RepoId, machine: Option<&DaemonConfig>) -> Result<GitHubAdapter> {
    let auth = resolve_github_auth(machine.and_then(|m| m.github_app.as_ref()))?;
    Ok(GitHubAdapter::with_auth(repo_id.clone(), auth))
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

fn open_optional_ledger(path: Option<&Path>) -> Result<Option<SqliteLedger>> {
    path.map(|p| open_ledger(Some(p))).transpose()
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

fn linear_identity_mode() -> LinearIdentityMode {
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

fn digest_addresses(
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

fn digest_delivery(daemon_cfg: &DaemonConfig) -> Option<DigestDelivery> {
    let api_key = resolve_secret("RESEND_API_KEY")?;
    let (Some(to), from) = digest_addresses(Some(daemon_cfg), None, None) else {
        return None;
    };
    Some(DigestDelivery { sender: Box::new(ResendEmailAdapter::new(api_key)), to, from })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(status: CheckStatus) -> DoctorFinding {
        DoctorFinding { check: "pickup".to_owned(), status, detail: String::new() }
    }

    #[test]
    fn diagnose_passes_with_a_warning_but_not_with_a_failure() {
        let warned = [finding(CheckStatus::Pass), finding(CheckStatus::Warn)];
        let failed = [finding(CheckStatus::Warn), finding(CheckStatus::Fail)];

        assert!(diagnose_passes(&warned));
        assert!(!diagnose_passes(&failed));
    }

    #[test]
    fn a_bare_invocation_starts_the_demiurge_and_daemon() {
        let cli = parse_cli(vec!["egregore".into()]);

        assert!(matches!(cli.command, Commands::Start { config: None }));
    }

    #[test]
    fn an_explicit_subcommand_is_left_alone() {
        let cli = parse_cli(vec!["egregore".into(), "status".into()]);

        assert!(matches!(cli.command, Commands::Status { .. }));
    }
}

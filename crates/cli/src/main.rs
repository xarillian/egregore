#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! CLI entry point wiring `egregore-domain`, `egregore-engine`, and `egregore-adapters`.

use std::env;
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand, ValueEnum};

use egregore_adapters::chorus::ChorusDecideAdapter;
use egregore_adapters::email::ResendEmailAdapter;
use egregore_adapters::git::{LocalGit, LocalRuleRunner};
use egregore_adapters::github::GitHubAdapter;
use egregore_adapters::gitlab::GitLabAdapter;
use egregore_adapters::harness::HarnessClassifierAdapter;
use egregore_adapters::herdr::HerdrAdapter;
use egregore_adapters::jev::JevAdapter;
use egregore_adapters::ledger::SqliteLedger;
use egregore_adapters::linear::{LinearAdapter, LinearAuth};
use egregore_adapters::sleep::SystemSleepInhibitor;
use egregore_adapters::worktree::LocalWorktreeManager;
use egregore_domain::config::{
    ClassifierBackendKind, ClassifierConfig, ForgeKind, ProjectConfig, TrackerConfig, TrackerKind, TriageConfig,
};
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::decision::{DecisionChoice, choose_decision_model};
use egregore_domain::error::{Error, Result};
use egregore_domain::hooks::{HarnessKind, HookEvent, HookVerdict};
use egregore_domain::labels::{self, Priority};
use egregore_domain::ports::{
    ClassifierBackend, CodeForge, IssueDraft, IssueId, IssueTracker, LedgerStore, PullRequestDraft, RepoId,
};
use egregore_domain::triage::issue_rules::IssueType;
use egregore_engine::authoring::{create_issue, create_pr};
use egregore_engine::daemon::{
    DaemonDeps, ProjectHandle, WaitOptions, run_pass, sync_sleep_inhibition, wait_for_next_pass,
};
use egregore_engine::digest::{build_digest, send_digest};
use egregore_engine::doctor::{CheckStatus, DoctorFinding, check_decision_models, run_doctor};
use egregore_engine::hooks::{run_commit_msg, run_pre_edit, run_pre_pr, run_session_start, run_stop};
use egregore_engine::lint::{LintDeps, run_lints};
use egregore_engine::sync::{sync_labels, write_workflow_stubs};
use egregore_engine::triage::issue::{IssueTriageOutcome, run_issue_triage};
use egregore_engine::triage::review::{CommitSource, ReviewDeps, ReviewTriageInput, run_review_triage};

mod snag;

use snag::{SnagAction, handle_snag};

#[derive(Parser)]
#[command(name = "egregore", version, about = "Software factory for agent-driven development")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Print the canonical `egregore:*` and priority (`p0`-`p3`) labels.
    Labels,
    /// Run issue or pull request triage.
    Triage {
        #[command(subcommand)]
        target: TriageTarget,
    },
    /// Handle agent harness lifecycle hooks (`session-start`, `pre-edit`, `pre-pr`, `commit-msg`, `stop`).
    Hooks {
        #[arg(value_enum)]
        harness: CliHarness,
        #[arg(value_enum)]
        event: CliHookEvent,
        /// Optional JSON payload or commit-message file path (reads stdin if omitted).
        payload: Option<String>,
        /// Target file path (for `pre-edit` or `commit-msg`).
        #[arg(long)]
        file: Option<PathBuf>,
        /// Head branch name (for `pre-pr`).
        #[arg(long, default_value = "HEAD")]
        head_ref: String,
    },
    /// Create a structured issue in the configured tracker.
    Issue {
        #[command(subcommand)]
        action: IssueAction,
    },
    /// Validate and open a pull request on the project's forge.
    Pr {
        #[command(subcommand)]
        action: PrAction,
    },
    /// Run the multi-project dispatch and cleanup daemon.
    Run {
        /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`) that configures the daemon's projects and harnesses.
        #[arg(long)]
        config: Option<PathBuf>,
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
    /// Synchronize forge labels and, for GitHub, the reusable workflow caller stubs.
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
        /// Synchronize only forge labels without writing workflow stubs.
        #[arg(long, conflicts_with = "workflows_only")]
        labels_only: bool,
        /// Write only the GitHub workflow stubs without calling the forge.
        #[arg(long)]
        workflows_only: bool,
    },
    /// Verify `.agents/` configuration, guardrails, protected list, classifiers, and triage secrets.
    Doctor {
        /// Repository slug (`owner/repo`) whose triage environment to check. Skips that check when unset.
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
    /// Exits 0 when every lint passes, 1 when a lint fails, and 2 when the lints cannot run.
    Lint {
        /// Branch or commit to diff from: the diff runs from its merge base with `HEAD` to the working tree (defaults to
        /// `default_branch` in `.agents/egregore.toml`).
        #[arg(long)]
        base: Option<String>,
        /// Target repository checkout path.
        #[arg(long, default_value = ".")]
        repo_path: PathBuf,
        /// Decision model to classify with: `jev` or a name under `[decision.models]` in the machine config.
        #[arg(long)]
        decision_model: Option<String>,
        /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`) that declares local decision models.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Print classifier override and hold statistics from the local SQLite ledger.
    Stats {
        /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db` or `~/.local/share/egregore/egregore.db`).
        #[arg(long)]
        ledger: Option<PathBuf>,
    },
    /// Report a factory snag or improvement opportunity.
    Snag {
        #[command(subcommand)]
        action: SnagAction,
    },
    /// Build or send the morning digest email.
    Digest {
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
    SessionStart,
    PreEdit,
    PrePr,
    CommitMsg,
    Stop,
}

impl From<CliHookEvent> for HookEvent {
    fn from(value: CliHookEvent) -> Self {
        match value {
            CliHookEvent::SessionStart => Self::SessionStart,
            CliHookEvent::PreEdit => Self::PreEdit,
            CliHookEvent::PrePr => Self::PrePr,
            CliHookEvent::CommitMsg => Self::CommitMsg,
            CliHookEvent::Stop => Self::Stop,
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
        /// Path to the SQLite ledger; triage records no verdict without it.
        #[arg(long)]
        ledger: Option<PathBuf>,
        /// Decision model to classify with: `jev` or a name under `[decision.models]` in the machine config.
        #[arg(long)]
        decision_model: Option<String>,
        /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`) that declares local decision models.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Evaluate a pull request (a merge request on GitLab) against maintainer sign-off, fixed rules, and review classifiers.
    Review {
        /// Repository slug (`owner/repo`).
        repo: String,
        /// Pull request number (the merge request IID on GitLab).
        #[arg(long)]
        pr: Option<u64>,
        /// Head commit SHA (used by `workflow_run` triggers).
        #[arg(long)]
        head_sha: Option<String>,
        /// Name of the CI event that triggered triage; `workflow_run` finds the pull request from `--head-sha`.
        #[arg(long, default_value = "workflow_dispatch")]
        event: String,
        /// URL of the CI run the check links to for details.
        #[arg(long, default_value = "")]
        run_url: String,
        /// Maintainer's forge username (defaults to the repository owner).
        #[arg(long)]
        maintainer: Option<String>,
        /// Target repository checkout path.
        #[arg(long, default_value = ".")]
        repo_path: PathBuf,
        /// Path to the SQLite ledger; triage records no verdict without it.
        #[arg(long)]
        ledger: Option<PathBuf>,
        /// Decision model to classify with: `jev` or a name under `[decision.models]` in the machine config.
        #[arg(long)]
        decision_model: Option<String>,
        /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`) that declares local decision models.
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum IssueAction {
    /// Create a new issue in the configured tracker.
    Create {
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
        /// Immediately label for triage (`egregore:triage`). Omit for agent-filed follow-ups.
        #[arg(long)]
        triage: bool,
        /// Target repository checkout path.
        #[arg(long, default_value = ".")]
        repo_path: PathBuf,
    },
}

#[derive(Subcommand)]
enum PrAction {
    /// Run the `pre-pr` body and lint checks, then open the pull request (a merge request on GitLab).
    Create {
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
}

fn main() -> ExitCode {
    let cli = Cli::parse();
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
        Commands::Labels => {
            let mut out = io::stdout().lock();
            for spec in labels::canonical_labels() {
                writeln!(out, "{:<26} #{:<6} {}", spec.name, spec.color, spec.description)?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Triage { target } => handle_triage(target),
        Commands::Hooks { harness, event, payload, file, head_ref } => {
            handle_hooks(harness.into(), event.into(), payload, file.as_deref(), &head_ref)
        }
        Commands::Issue { action } => match action {
            IssueAction::Create { repo, title, body_file, priority, r#type, labels, triage, repo_path } => {
                let repo_id = RepoId::parse(&repo)?;
                let config = ProjectConfig::load_from_repo(&repo_path)?;
                let tracker = build_tracker(&repo_id, &config)?;
                let body = fs::read_to_string(&body_file)?;
                let parsed_priority = match priority.as_deref() {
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
                        issue_type: r#type.as_deref().map(IssueType::from_name),
                        labels,
                        ready_for_triage: triage,
                    },
                )?;
                writeln!(io::stdout().lock(), "Created {repo_id} {created_id}.")?;
                Ok(ExitCode::SUCCESS)
            }
        },
        Commands::Pr { action } => match action {
            PrAction::Create { repo, title, body_file, head, base, repo_path } => {
                let repo_id = RepoId::parse(&repo)?;
                let config = ProjectConfig::load_from_repo(&repo_path)?;
                let forge = build_forge(&repo_id, &config)?;
                let body = fs::read_to_string(&body_file)?;
                let base_branch = base.unwrap_or_else(|| config.default_branch.clone());
                let git = LocalGit::for_forge(config.forge.kind);
                let connect = lint_model(None, None);
                let created = create_pr(
                    forge.as_ref(),
                    &repo_path,
                    &PullRequestDraft { title, body, head_branch: head, base_branch },
                    &LintDeps { git: &git, connect: &connect },
                )?;
                writeln!(io::stdout().lock(), "Opened PR #{}: {}", created.number, created.url)?;
                Ok(ExitCode::SUCCESS)
            }
        },
        Commands::Run { config, once, interval_secs, ledger } => {
            let mode = if once { RunMode::Once } else { RunMode::Loop(interval_secs.map(Duration::from_secs)) };
            handle_run(config.as_deref(), mode, ledger.as_deref())
        }
        Commands::Sync { repo, repo_path, egregore_ref, labels_only, workflows_only } => {
            let mut out = io::stdout().lock();
            if !workflows_only {
                let slug = repo.ok_or_else(|| {
                    Error::Validation("--repo <owner/repo> is required unless --workflows-only is set".to_owned())
                })?;
                let repo_id = RepoId::parse(&slug)?;
                let forge: Box<dyn CodeForge> = if repo_path.join(".agents").join("egregore.toml").is_file() {
                    let config = ProjectConfig::load_from_repo(&repo_path)?;
                    build_forge(&repo_id, &config)?
                } else {
                    Box::new(GitHubAdapter::new(repo_id.clone(), require_github_token()?))
                };
                let report = sync_labels(forge.as_ref())?;
                writeln!(
                    out,
                    "Labels synced on {repo_id}: {} created, {} updated, {} unchanged.",
                    report.created_labels.len(),
                    report.updated_labels.len(),
                    report.unchanged_labels.len()
                )?;
            }
            if !labels_only {
                let files = write_workflow_stubs(&repo_path, &egregore_ref, &triage_environment(&repo_path)?)?;
                for path in files {
                    writeln!(out, "Wrote {}", path.display())?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Doctor { repo, repo_path, config } => {
            let forge = doctor_forge(repo.as_deref(), &repo_path);
            let mut findings = match &forge {
                Ok(forge) => run_doctor(&repo_path, Ok(forge.as_ref())),
                Err(reason) => run_doctor(&repo_path, Err(reason)),
            };
            findings.extend(doctor_decision_models(config.as_deref(), &repo_path));
            let mut out = io::stdout().lock();
            let mut all_passed = true;
            for finding in &findings {
                let badge = match finding.status {
                    CheckStatus::Pass => "PASS",
                    CheckStatus::Skip => "SKIP",
                    CheckStatus::Fail => {
                        all_passed = false;
                        "FAIL"
                    }
                };
                writeln!(out, "[{badge}] {:<20} {}", finding.check, finding.detail)?;
            }
            Ok(if all_passed { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
        Commands::Lint { base, repo_path, decision_model, config } => {
            Ok(handle_lint(base.as_deref(), &repo_path, decision_model.as_deref(), config.as_deref()))
        }
        Commands::Stats { ledger } => {
            let path = match ledger {
                Some(path) => path,
                None => SqliteLedger::default_path()?,
            };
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
                writeln!(
                    out,
                    "{:<30} {:<24} {:>6} {:>9} {:>7.1}%",
                    row.repo, row.classifier, row.holds, row.overrides, rate
                )?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Snag { action } => handle_snag(action),
        Commands::Digest { send, to, from, config, ledger } => {
            let daemon_cfg = load_optional_daemon_config(config.as_deref())?;
            let db_path = match ledger {
                Some(p) => p,
                None => SqliteLedger::default_path()?,
            };
            let ledger_conn = SqliteLedger::open(&db_path)?;
            let now_secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let now_iso = epoch_secs_to_iso(now_secs);
            let recipient = to
                .or_else(|| daemon_cfg.as_ref().and_then(|c| c.digest.to.clone()))
                .or_else(|| env::var("EGREGORE_DIGEST_TO").ok())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "dry-run@localhost".to_owned());
            let sender_addr = from
                .or_else(|| daemon_cfg.as_ref().and_then(|c| c.digest.from.clone()))
                .or_else(|| env::var("EGREGORE_DIGEST_FROM").ok())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "egregore@resend.dev".to_owned());

            if send {
                if recipient == "dry-run@localhost" {
                    return Err(Error::Config(
                        "--to, [digest].to, or EGREGORE_DIGEST_TO must be set with --send".to_owned(),
                    ));
                }
                let api_key = resolve_resend_api_key().ok_or_else(|| {
                    Error::Config(
                        "RESEND_API_KEY must be set in env or system keyring (`service egregore key RESEND_API_KEY`) with --send"
                            .to_owned(),
                    )
                })?;
                let adapter = ResendEmailAdapter::new(api_key);
                let email = send_digest(&ledger_conn, &adapter, &recipient, &sender_addr, &now_iso)?;
                writeln!(io::stdout().lock(), "Sent digest `{}` to {recipient}.", email.subject)?;
            } else {
                let email = build_digest(&ledger_conn, &recipient, &sender_addr, &now_iso)?;
                writeln!(io::stdout().lock(), "Subject: {}\n\n{}", email.subject, email.text_body)?;
            }
            Ok(ExitCode::SUCCESS)
        }
    }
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

            let outcome = run_issue_triage(
                tracker.as_ref(),
                classifier.as_deref(),
                &repo_id.to_string(),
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
        TriageTarget::Review {
            repo,
            pr,
            head_sha,
            event,
            run_url,
            maintainer,
            repo_path,
            ledger,
            decision_model,
            config: machine_config,
        } => {
            let repo_id = RepoId::parse(&repo)?;
            let config = ProjectConfig::load_from_repo(&repo_path)?;
            let choice = triage_decision(decision_model.as_deref(), machine_config.as_deref(), &config)?;
            let forge = build_forge(&repo_id, &config)?;
            let tracker = build_tracker(&repo_id, &config)?;
            let classifier = build_classifier(&choice);
            let ledger_conn = open_optional_ledger(ledger.as_deref())?;
            let maintainer_login = maintainer.unwrap_or_else(|| repo_id.owner.clone());

            let git = LocalGit::for_forge(config.forge.kind);
            let rules = LocalRuleRunner;
            let deps = ReviewDeps {
                forge: forge.as_ref(),
                tracker: tracker.as_ref(),
                classifier: classifier.as_ref().map(Option::as_deref),
                git: &git,
                rules: &rules,
                ledger: ledger_conn.as_ref().map(|l| -> &dyn LedgerStore { l }),
            };

            let conclusion = run_review_triage(
                &deps,
                &ReviewTriageInput {
                    pr_number: pr,
                    head_sha,
                    event_name: event,
                    run_url,
                    repo_path,
                    maintainer: maintainer_login,
                    commit_source: CommitSource::FetchOrigin,
                },
            )?;
            writeln!(io::stdout().lock(), "Review triage concluded: {}", conclusion.as_str())?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// Exit code for lints that could not run, so CI can tell a broken setup from a change that failed a lint.
const LINTS_COULD_NOT_RUN: u8 = 2;

fn handle_lint(base: Option<&str>, repo_path: &Path, flag: Option<&str>, machine_config: Option<&Path>) -> ExitCode {
    match run_lint_command(base, repo_path, flag, machine_config) {
        Ok(code) => code,
        Err(err) => {
            if writeln!(io::stderr().lock(), "Error: {err}").is_err() {
                return ExitCode::from(LINTS_COULD_NOT_RUN);
            }
            ExitCode::from(LINTS_COULD_NOT_RUN)
        }
    }
}

fn run_lint_command(
    base: Option<&str>,
    repo_path: &Path,
    flag: Option<&str>,
    machine_config: Option<&Path>,
) -> Result<ExitCode> {
    let config = ProjectConfig::load_from_repo(repo_path)?;
    let git = LocalGit::for_forge(config.forge.kind);
    let connect = lint_model(flag, machine_config);
    let outcome = run_lints(&LintDeps { git: &git, connect: &connect }, &config, repo_path, base)?;
    let mut out = io::stdout().lock();
    for line in outcome.lines() {
        writeln!(out, "{line}")?;
    }
    Ok(if outcome.passed() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// Returns a connector to the decision model a project's lints run on, chosen as triage chooses its classifier.
fn lint_model<'a>(
    flag: Option<&'a str>,
    machine_config: Option<&'a Path>,
) -> impl Fn(&ProjectConfig) -> Result<Option<Box<dyn ClassifierBackend>>> + 'a {
    move |config| build_classifier(&triage_decision(flag, machine_config, config)?)
}

fn handle_hooks(
    harness: HarnessKind,
    event: HookEvent,
    payload_arg: Option<String>,
    file_arg: Option<&Path>,
    head_ref: &str,
) -> Result<ExitCode> {
    let raw = match payload_arg {
        Some(arg) if !(event == HookEvent::CommitMsg && Path::new(&arg).is_file()) => arg,
        Some(path_str) if event == HookEvent::CommitMsg => {
            let msg = fs::read_to_string(path_str)?;
            return reply_hook(harness, event, run_commit_msg(&msg));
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
        HookEvent::SessionStart => run_session_start(&directory)?,
        HookEvent::PreEdit => {
            let target = file_arg.map(Path::to_path_buf).or_else(|| extract_hook_target(harness, &payload));
            match target {
                Some(path) => run_pre_edit(&directory, &path)?,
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
        HookEvent::PrePr => {
            let body = match file_arg {
                Some(path) => fs::read_to_string(path)?,
                None => payload.get("body").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
            };
            let branch = payload.get("head_ref").and_then(serde_json::Value::as_str).unwrap_or(head_ref);
            let connect = lint_model(None, None);
            run_pre_pr(&directory, &body, branch, None, &LintDeps { git: &LocalGit::default(), connect: &connect })?
        }
        HookEvent::Stop => {
            if already_sent_back {
                HookVerdict::Allow
            } else {
                run_stop(&directory)?
            }
        }
    };

    reply_hook(harness, event, verdict)
}

fn reply_hook(harness: HarnessKind, event: HookEvent, verdict: HookVerdict) -> Result<ExitCode> {
    match harness {
        HarnessKind::Antigravity => {
            let json = match (&verdict, event) {
                (HookVerdict::Allow, HookEvent::SessionStart) => serde_json::json!({}),
                (HookVerdict::Refuse(reason), HookEvent::SessionStart) => {
                    serde_json::json!({ "injectSteps": [{ "errorMessage": reason }] })
                }
                (HookVerdict::Allow, _) => serde_json::json!({ "decision": "allow" }),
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
enum RunMode {
    Once,
    Loop(Option<Duration>),
}

fn handle_run(config_path: Option<&Path>, mode: RunMode, ledger_path: Option<&Path>) -> Result<ExitCode> {
    let cfg_path = match config_path {
        Some(p) => p.to_path_buf(),
        None => DaemonConfig::default_path()?,
    };
    let daemon_cfg = DaemonConfig::load(&cfg_path)?;
    let db_path = match ledger_path {
        Some(p) => p.to_path_buf(),
        None => SqliteLedger::default_path()?,
    };
    let ledger = SqliteLedger::open(&db_path)?;
    let worktrees = LocalWorktreeManager;
    let launcher = HerdrAdapter::default();

    struct OwnedProject {
        repo: RepoId,
        path: PathBuf,
        config: ProjectConfig,
        forge: Box<dyn CodeForge>,
        tracker: Box<dyn IssueTracker>,
    }

    let mut owned = Vec::with_capacity(daemon_cfg.projects.len());
    for entry in &daemon_cfg.projects {
        let repo = RepoId::parse(&entry.repo)?;
        let proj_cfg = ProjectConfig::load_from_repo(&entry.path)?;
        let forge = build_forge(&repo, &proj_cfg)?;
        let tracker = build_tracker(&repo, &proj_cfg)?;
        owned.push(OwnedProject { repo, path: entry.path.clone(), config: proj_cfg, forge, tracker });
    }

    let handles: Vec<ProjectHandle<'_>> = owned
        .iter()
        .map(|p| ProjectHandle {
            repo: p.repo.clone(),
            path: p.path.clone(),
            config: p.config.clone(),
            tracker: p.tracker.as_ref(),
            forge: p.forge.as_ref(),
        })
        .collect();

    let deps = DaemonDeps { worktrees: &worktrees, launcher: &launcher, ledger: &ledger };
    let mut inhibitor = SystemSleepInhibitor::default();

    loop {
        let now_secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let regina_hour = u8::try_from((now_secs.saturating_sub(6 * 3600) / 3600) % 24).unwrap_or(0);
        let summary = run_pass(&daemon_cfg, &handles, &deps, regina_hour, now_secs)?;
        sync_sleep_inhibition(&mut inhibitor, summary.active_runs)?;
        maybe_send_scheduled_digest(&daemon_cfg, &ledger, regina_hour, now_secs)?;
        {
            let mut out = io::stdout().lock();
            writeln!(
                out,
                "Pass complete: {} launched, {} repaired, {} cleaned, {} skipped (red master), {} rate-limited, {} active.",
                summary.launched.len(),
                summary.repaired_prs.len(),
                summary.cleaned_worktrees.len(),
                summary.skipped_red_repos.len(),
                summary.rate_limited_harnesses.len(),
                summary.active_runs
            )?;
        }
        match mode {
            RunMode::Once => return Ok(ExitCode::SUCCESS),
            RunMode::Loop(interval_override) => {
                let interval = interval_override.unwrap_or_else(|| Duration::from_secs(daemon_cfg.poll_interval_secs));
                let _wake = wait_for_next_pass(
                    &daemon_cfg,
                    &launcher,
                    &ledger,
                    &mut inhibitor,
                    WaitOptions {
                        initial_active_runs: summary.active_runs,
                        interval,
                        poll_step: Duration::from_secs(30),
                        now_epoch_secs: || SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
                        sleep_fn: thread::sleep,
                    },
                )?;
            }
        }
    }
}

fn build_forge(repo_id: &RepoId, config: &ProjectConfig) -> Result<Box<dyn CodeForge>> {
    match config.forge.kind {
        ForgeKind::GitHub => Ok(Box::new(GitHubAdapter::new(repo_id.clone(), require_github_token()?))),
        ForgeKind::GitLab => {
            Ok(Box::new(GitLabAdapter::new(repo_id.clone(), config.forge.host.as_deref(), require_gitlab_token()?)))
        }
    }
}

fn build_tracker(repo_id: &RepoId, config: &ProjectConfig) -> Result<Box<dyn IssueTracker>> {
    match config.tracker.kind {
        TrackerKind::GitHub => Ok(Box::new(GitHubAdapter::new(repo_id.clone(), require_github_token()?))),
        TrackerKind::GitLab => {
            Ok(Box::new(GitLabAdapter::new(repo_id.clone(), config.forge.host.as_deref(), require_gitlab_token()?)))
        }
        TrackerKind::Linear => build_linear_tracker(&config.tracker),
    }
}

fn build_linear_tracker(tracker: &TrackerConfig) -> Result<Box<dyn IssueTracker>> {
    Ok(Box::new(linear_adapter(tracker)?))
}

fn linear_adapter(tracker: &TrackerConfig) -> Result<LinearAdapter> {
    Ok(LinearAdapter::new(require_linear_auth()?, tracker.states.clone()).with_team_key(tracker.team_key.clone()))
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
        DecisionChoice::Local { name, model } => Ok(Some(Box::new(ChorusDecideAdapter::new(name.clone(), model)?))),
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

/// Checks the local decision models in the machine config against the project's classifier backend, or reports why the
/// machine config could not be read.
fn doctor_decision_models(machine_config: Option<&Path>, repo_path: &Path) -> Vec<DoctorFinding> {
    let search_path = env::var_os("PATH");
    // run_doctor already reports a manifest that fails to load; here it only leaves no backend to check.
    let backend = ProjectConfig::load_from_repo(repo_path).ok().map(|project| project.classifier.backend);
    match load_optional_daemon_config(machine_config) {
        Ok(machine) => check_decision_models(
            Ok(machine.as_ref().and_then(|m| m.decision.as_ref())),
            backend,
            search_path.as_deref(),
        ),
        Err(err) => check_decision_models(Err(&err.to_string()), backend, search_path.as_deref()),
    }
}

/// Returns the manifest's triage environment, or the default when the repository has no manifest yet.
fn triage_environment(repo_path: &Path) -> Result<String> {
    if repo_path.join(".agents").join("egregore.toml").is_file() {
        Ok(ProjectConfig::load_from_repo(repo_path)?.triage.environment)
    } else {
        Ok(TriageConfig::default().environment)
    }
}

/// Builds the forge `doctor` reads the triage environment from, or explains why it cannot.
fn doctor_forge(repo: Option<&str>, repo_path: &Path) -> std::result::Result<Box<dyn CodeForge>, String> {
    let slug = repo.ok_or_else(|| "pass --repo <owner/repo> to check the triage environment".to_owned())?;
    let repo_id = RepoId::parse(slug).map_err(|err| err.to_string())?;
    let config = ProjectConfig::load_from_repo(repo_path).map_err(|err| err.to_string())?;
    build_forge(&repo_id, &config).map_err(|err| err.to_string())
}

fn open_optional_ledger(path: Option<&Path>) -> Result<Option<SqliteLedger>> {
    match path {
        Some(path) => Ok(Some(SqliteLedger::open(path)?)),
        None => Ok(None),
    }
}

fn require_github_token() -> Result<String> {
    for var in ["GH_TOKEN", "GITHUB_TOKEN"] {
        if let Ok(token) = env::var(var)
            && !token.trim().is_empty()
        {
            return Ok(token);
        }
    }
    Err(Error::Config("GH_TOKEN or GITHUB_TOKEN must be set".to_owned()))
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
    env::var("TYPESAFE_API_KEY")
        .ok()
        .filter(|val| !val.trim().is_empty())
        .ok_or_else(|| Error::Config("TYPESAFE_API_KEY must be set".to_owned()))
}

fn require_linear_auth() -> Result<LinearAuth> {
    if let Ok(key) = env::var("LINEAR_API_KEY")
        && !key.trim().is_empty()
    {
        return Ok(LinearAuth::ApiKey(key));
    }
    if let (Ok(id), Ok(secret)) = (env::var("LINEAR_CLIENT_ID"), env::var("LINEAR_CLIENT_SECRET"))
        && !id.trim().is_empty()
        && !secret.trim().is_empty()
    {
        return Ok(LinearAuth::oauth(id, secret));
    }
    Err(Error::Config("LINEAR_API_KEY or LINEAR_CLIENT_ID + LINEAR_CLIENT_SECRET must be set".to_owned()))
}

fn load_optional_daemon_config(path: Option<&Path>) -> Result<Option<DaemonConfig>> {
    if let Some(p) = path {
        return Ok(Some(DaemonConfig::load(p)?));
    }
    let default_path = DaemonConfig::default_path()?;
    if default_path.is_file() {
        return Ok(Some(DaemonConfig::load(&default_path)?));
    }
    Ok(None)
}

fn resolve_resend_api_key() -> Option<String> {
    if let Some(val) = env::var("RESEND_API_KEY").ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
        return Some(val);
    }

    #[cfg(target_os = "macos")]
    let output = Command::new("security")
        .args(["find-generic-password", "-s", "egregore", "-a", "RESEND_API_KEY", "-w"])
        .output()
        .ok()?;

    #[cfg(not(target_os = "macos"))]
    let output =
        Command::new("secret-tool").args(["lookup", "service", "egregore", "key", "RESEND_API_KEY"]).output().ok()?;

    if !output.status.success() {
        return None;
    }
    let val = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!val.is_empty()).then_some(val)
}

fn maybe_send_scheduled_digest(
    daemon_cfg: &DaemonConfig,
    ledger: &SqliteLedger,
    regina_hour: u8,
    now_secs: u64,
) -> Result<()> {
    if !daemon_cfg.digest.enabled || daemon_cfg.effective_digest_hour() != Some(regina_hour) {
        return Ok(());
    }
    let Some(api_key) = resolve_resend_api_key() else {
        return Ok(());
    };
    let Some(recipient) =
        daemon_cfg.digest.to.clone().or_else(|| env::var("EGREGORE_DIGEST_TO").ok()).filter(|s| !s.trim().is_empty())
    else {
        return Ok(());
    };
    let now_iso = epoch_secs_to_iso(now_secs);
    let today = now_iso.get(..10).unwrap_or("");
    if ledger.last_digest_cursor()?.as_deref().and_then(|s| s.get(..10)) == Some(today) {
        return Ok(());
    }
    let sender = daemon_cfg
        .digest
        .from
        .clone()
        .or_else(|| env::var("EGREGORE_DIGEST_FROM").ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "egregore@resend.dev".to_owned());
    let adapter = ResendEmailAdapter::new(api_key);
    let _sent = send_digest(ledger, &adapter, &recipient, &sender, &now_iso)?;
    Ok(())
}

fn epoch_secs_to_iso(epoch_secs: u64) -> String {
    let secs_i = i64::try_from(epoch_secs).unwrap_or(0);
    let days = secs_i.div_euclid(86_400);
    let secs_of_day = secs_i.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

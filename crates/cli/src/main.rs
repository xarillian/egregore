#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! CLI entry point wiring `egregore-domain`, `egregore-engine`, and `egregore-adapters`.

use std::env;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use egregore_adapters::git::{LocalGit, LocalRuleRunner};
use egregore_adapters::github::GitHubAdapter;
use egregore_adapters::harness::HarnessClassifierAdapter;
use egregore_adapters::jev::JevAdapter;
use egregore_adapters::ledger::SqliteLedger;
use egregore_adapters::linear::{LinearAdapter, LinearAuth};
use egregore_domain::config::{ClassifierBackendKind, ProjectConfig, TrackerKind};
use egregore_domain::error::{Error, Result};
use egregore_domain::labels;
use egregore_domain::ports::{ClassifierBackend, IssueId, IssueTracker, LedgerStore, RepoId};
use egregore_engine::doctor::{CheckStatus, run_doctor};
use egregore_engine::sync::{sync_labels, write_workflow_stubs};
use egregore_engine::triage::issue::{IssueTriageOutcome, run_issue_triage};
use egregore_engine::triage::review::{CommitSource, ReviewDeps, ReviewTriageInput, run_review_triage};

#[derive(Parser)]
#[command(name = "egregore", version, about = "GitHub-native software factory for agent-driven development")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Print canonical `egregore:*` and priority (`p0`-`p3`) GitHub labels.
    Labels,
    /// Run issue or pull request triage.
    Triage {
        #[command(subcommand)]
        target: TriageTarget,
    },
    /// Synchronize GitHub labels and reusable workflow caller stubs.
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
        /// Synchronize only GitHub labels without writing workflow stubs.
        #[arg(long, conflicts_with = "workflows_only")]
        labels_only: bool,
        /// Write only workflow stubs without calling GitHub.
        #[arg(long)]
        workflows_only: bool,
    },
    /// Verify `.agents/` configuration, guardrails, protected list, and classifiers.
    Doctor {
        /// Target repository checkout path.
        #[arg(long, default_value = ".")]
        repo_path: PathBuf,
    },
    /// Print classifier override and hold statistics from the local SQLite ledger.
    Stats {
        /// Optional path to the SQLite ledger database.
        #[arg(long)]
        ledger: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum TriageTarget {
    /// Evaluate an issue (`42` for GitHub, `ENG-42` for Linear) against fixed rules and classifiers.
    Issue {
        /// Repository slug (`owner/repo`).
        repo: String,
        /// Issue number (`42`) or Linear identifier (`ENG-42`).
        issue_id: String,
        /// Target repository checkout path.
        #[arg(long, default_value = ".")]
        repo_path: PathBuf,
        /// Optional SQLite ledger path.
        #[arg(long)]
        ledger: Option<PathBuf>,
    },
    /// Evaluate a pull request against maintainer sign-off, fixed rules, and review classifiers.
    Review {
        /// Repository slug (`owner/repo`).
        repo: String,
        /// Pull request number.
        #[arg(long)]
        pr: Option<u64>,
        /// Head commit SHA (used by `workflow_run` triggers).
        #[arg(long)]
        head_sha: Option<String>,
        /// Triggering GitHub event name.
        #[arg(long, default_value = "workflow_dispatch")]
        event: String,
        /// GitHub Actions run URL for check details.
        #[arg(long, default_value = "")]
        run_url: String,
        /// Maintainer GitHub login (defaults to repository owner).
        #[arg(long)]
        maintainer: Option<String>,
        /// Target repository checkout path.
        #[arg(long, default_value = ".")]
        repo_path: PathBuf,
        /// Optional SQLite ledger path.
        #[arg(long)]
        ledger: Option<PathBuf>,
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
        Commands::Triage { target } => match target {
            TriageTarget::Issue { repo, issue_id, repo_path, ledger } => {
                let repo_id = RepoId::parse(&repo)?;
                let config = ProjectConfig::load_from_repo(&repo_path)?;
                let parsed_id = IssueId::parse_for_tracker(&issue_id, config.tracker.kind)?;
                let tracker = build_tracker(&repo_id, &config)?;
                let classifier = build_classifier(&config)?;
                let ledger_conn = open_optional_ledger(ledger.as_deref())?;
                let ledger_ref = ledger_conn.as_ref().map(|l| -> &dyn LedgerStore { l });
                let classifier_ref = classifier.as_deref();

                let outcome = run_issue_triage(
                    tracker.as_ref(),
                    classifier_ref,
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
            TriageTarget::Review { repo, pr, head_sha, event, run_url, maintainer, repo_path, ledger } => {
                let repo_id = RepoId::parse(&repo)?;
                let config = ProjectConfig::load_from_repo(&repo_path)?;
                let forge = GitHubAdapter::new(repo_id.clone(), require_github_token()?);
                let tracker = build_tracker(&repo_id, &config)?;
                let classifier = build_classifier(&config)?;
                let ledger_conn = open_optional_ledger(ledger.as_deref())?;
                let maintainer_login = maintainer.unwrap_or_else(|| repo_id.owner.clone());

                let git = LocalGit;
                let rules = LocalRuleRunner;
                let deps = ReviewDeps {
                    forge: &forge,
                    tracker: tracker.as_ref(),
                    classifier: classifier.as_deref(),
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
        },
        Commands::Sync { repo, repo_path, egregore_ref, labels_only, workflows_only } => {
            let mut out = io::stdout().lock();
            if !workflows_only {
                let slug = repo.ok_or_else(|| {
                    Error::Validation("--repo <owner/repo> is required unless --workflows-only is set".to_owned())
                })?;
                let repo_id = RepoId::parse(&slug)?;
                let forge = GitHubAdapter::new(repo_id.clone(), require_github_token()?);
                let report = sync_labels(&forge)?;
                writeln!(
                    out,
                    "Labels synced on {repo_id}: {} created, {} updated, {} unchanged.",
                    report.created_labels.len(),
                    report.updated_labels.len(),
                    report.unchanged_labels.len()
                )?;
            }
            if !labels_only {
                let files = write_workflow_stubs(&repo_path, &egregore_ref)?;
                for path in files {
                    writeln!(out, "Wrote {}", path.display())?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Doctor { repo_path } => {
            let findings = run_doctor(&repo_path);
            let mut out = io::stdout().lock();
            let mut all_passed = true;
            for finding in &findings {
                let badge = match finding.status {
                    CheckStatus::Pass => "PASS",
                    CheckStatus::Fail => {
                        all_passed = false;
                        "FAIL"
                    }
                };
                writeln!(out, "[{badge}] {:<20} {}", finding.check, finding.detail)?;
            }
            Ok(if all_passed { ExitCode::SUCCESS } else { ExitCode::FAILURE })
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
    }
}

fn build_tracker(repo_id: &RepoId, config: &ProjectConfig) -> Result<Box<dyn IssueTracker>> {
    match config.tracker.kind {
        TrackerKind::GitHub => Ok(Box::new(GitHubAdapter::new(repo_id.clone(), require_github_token()?))),
        TrackerKind::Linear => {
            let auth = require_linear_auth()?;
            Ok(Box::new(LinearAdapter::new(
                auth,
                config.tracker.queue_state.clone(),
                config.tracker.ready_state.clone(),
                config.tracker.not_ready_state.clone(),
            )))
        }
    }
}

fn build_classifier(config: &ProjectConfig) -> Result<Option<Box<dyn ClassifierBackend>>> {
    match config.classifier.backend {
        ClassifierBackendKind::Jev => Ok(Some(Box::new(JevAdapter::new(require_typesafe_key()?)))),
        ClassifierBackendKind::Harness => {
            let adapter = HarnessClassifierAdapter::new(
                config.classifier.effective_harness_command(),
                config.classifier.samples,
                config.classifier.model.clone(),
            )?;
            Ok(Some(Box::new(adapter)))
        }
        ClassifierBackendKind::None => Ok(None),
    }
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

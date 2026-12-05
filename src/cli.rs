//! Command-line interface for the Egregore software factory.

use std::env;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::error::{Error, Result};
use crate::github::{GitHubClient, RepoId};
use crate::jev::JevClient;
use crate::labels;
use crate::ledger::Ledger;
use crate::sync::{CheckStatus, run_doctor, sync_labels, write_workflow_stubs};
use crate::triage::{CommitSource, IssueTriageOutcome, ReviewTriageInput, run_issue_triage, run_review_triage};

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
    /// Evaluate a GitHub issue against fixed rules and `.agents/classifiers/issues/*.yml`.
    Issue {
        /// Repository slug (`owner/repo`).
        repo: String,
        /// GitHub issue number.
        number: u64,
        /// Target repository checkout path.
        #[arg(long, default_value = ".")]
        repo_path: PathBuf,
        /// Optional SQLite ledger path.
        #[arg(long)]
        ledger: Option<PathBuf>,
    },
    /// Evaluate a pull request against maintainer sign-off, fixed rules, and `.agents/classifiers/review/*.yml`.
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

/// Parses process arguments, executes the selected command, and returns its exit code.
#[must_use]
pub fn run() -> ExitCode {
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
            TriageTarget::Issue { repo, number, repo_path, ledger } => {
                let repo_id = RepoId::parse(&repo)?;
                let github = GitHubClient::new(require_github_token()?);
                let jev = JevClient::new(require_typesafe_key()?);
                let ledger_conn = open_optional_ledger(ledger.as_deref())?;
                let outcome = run_issue_triage(&github, &jev, &repo_id, number, &repo_path, ledger_conn.as_ref())?;
                let mut out = io::stdout().lock();
                match outcome {
                    IssueTriageOutcome::Ready => {
                        writeln!(out, "{repo_id}#{number} is ready (egregore:implementation).")?;
                        Ok(ExitCode::SUCCESS)
                    }
                    IssueTriageOutcome::NotReady(reasons) => {
                        writeln!(out, "{repo_id}#{number} moved to egregore:under-specified:")?;
                        for reason in reasons {
                            writeln!(out, "- {reason}")?;
                        }
                        Ok(ExitCode::from(3))
                    }
                }
            }
            TriageTarget::Review { repo, pr, head_sha, event, run_url, maintainer, repo_path, ledger } => {
                let repo_id = RepoId::parse(&repo)?;
                let github = GitHubClient::new(require_github_token()?);
                let jev = JevClient::new(require_typesafe_key()?);
                let ledger_conn = open_optional_ledger(ledger.as_deref())?;
                let maintainer_login = maintainer.unwrap_or_else(|| repo_id.owner.clone());
                let conclusion = run_review_triage(
                    &github,
                    &jev,
                    &ReviewTriageInput {
                        repo: repo_id,
                        pr_number: pr,
                        head_sha,
                        event_name: event,
                        run_url,
                        repo_path,
                        maintainer: maintainer_login,
                        commit_source: CommitSource::FetchOrigin,
                    },
                    ledger_conn.as_ref(),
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
                let github = GitHubClient::new(require_github_token()?);
                let report = sync_labels(&github, &repo_id)?;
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
                None => Ledger::default_path()?,
            };
            let ledger_conn = Ledger::open(&path)?;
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

fn open_optional_ledger(path: Option<&Path>) -> Result<Option<Ledger>> {
    match path {
        Some(path) => Ok(Some(Ledger::open(path)?)),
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

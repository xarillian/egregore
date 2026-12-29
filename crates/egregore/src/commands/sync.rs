//! `egregore sync`: synchronizes forge labels, GitHub merge rules, and reusable workflow caller stubs.

use std::env;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use egregore_factory_forge::github::{GitHubAdapter, RetireReport};
use egregore_factory_rules::config::{ForgeKind, ProjectConfig, ReviewRuns, TrackerKind};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::RepoId;
use egregore_factory_workflows::merge_rule::{MergeRuleSync, REVIEW_TRIAGE, StatusPoster, sync_merge_rule};
use egregore_factory_workflows::sync::{sync_labels, write_workflow_stubs};

use crate::wiring::{build_forge_with_machine, github_adapter, load_optional_daemon_config, manifest_defaults};

#[derive(Args)]
struct WorkflowsOnlyFlag {
    /// Write only the GitHub workflow stubs without calling the forge.
    #[arg(long)]
    workflows_only: bool,
}

#[derive(Args)]
pub(crate) struct SyncArgs {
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
    #[command(flatten)]
    workflows_only: WorkflowsOnlyFlag,
    /// Environment variable holding a GitHub admin token for creating or updating branch rulesets.
    #[arg(long)]
    admin_token_env: Option<String>,
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`).
    #[arg(long)]
    config: Option<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyncScope {
    All,
    LabelsOnly,
    WorkflowsOnly,
}

pub(crate) fn handle_sync(args: &SyncArgs) -> Result<ExitCode> {
    let scope = match (args.labels_only, args.workflows_only.workflows_only) {
        (true, _) => SyncScope::LabelsOnly,
        (_, true) => SyncScope::WorkflowsOnly,
        (false, false) => SyncScope::All,
    };
    let mut out = io::stdout().lock();
    let defaults = manifest_defaults(args.config.as_deref())?;
    let config = ProjectConfig::load_layered_or_default(&args.repo_path, &defaults)?;
    let machine_cfg = load_optional_daemon_config(args.config.as_deref())?;
    if scope != SyncScope::WorkflowsOnly {
        let slug = args.repo.as_deref().ok_or_else(|| {
            Error::Validation("--repo <owner/repo> is required unless --workflows-only is set".to_owned())
        })?;
        let repo_id = RepoId::parse(slug)?;
        let forge = build_forge_with_machine(&repo_id, &config, machine_cfg.as_ref())?;
        if config.tracker.kind == TrackerKind::GitHub {
            let retired = github_adapter(&repo_id, machine_cfg.as_ref())?.retire_stage_labels()?;
            writeln!(out, "Stage labels retired on {repo_id}: {}.", describe_retirement(&retired))?;
        }
        let report = sync_labels(forge.as_ref(), config.tracker.kind, &config.labels)?;
        writeln!(
            out,
            "Labels synced on {repo_id}: {} created, {} updated, {} unchanged.",
            report.created_labels.len(),
            report.updated_labels.len(),
            report.unchanged_labels.len()
        )?;
        if scope == SyncScope::All {
            let source = StatusPoster::of_machine(machine_cfg.as_ref()).triage_source(&config);
            match config.forge.kind {
                ForgeKind::GitHub => {
                    if let Some(var_name) = args.admin_token_env.as_deref() {
                        let admin_token = read_explicit_token_env(var_name)?;
                        let admin_forge = GitHubAdapter::new(repo_id.clone(), admin_token);
                        let outcome = sync_merge_rule(&admin_forge, &config.default_branch, source)?;
                        writeln!(
                            out,
                            "Merge rule on {repo_id}: {}",
                            describe_merge_rule(&outcome, &config.default_branch)
                        )?;
                    } else {
                        writeln!(
                            out,
                            "Merge rule on {repo_id}: skipped (pass --admin-token-env <VAR> with an admin token to \
                             create or update rulesets)."
                        )?;
                    }
                }
                ForgeKind::Forgejo => {
                    let outcome = sync_merge_rule(forge.as_ref(), &config.default_branch, source)?;
                    writeln!(
                        out,
                        "Merge rule on {repo_id}: {}",
                        describe_merge_rule(&outcome, &config.default_branch)
                    )?;
                }
                ForgeKind::GitLab => {}
            }
        }
    }
    if scope != SyncScope::LabelsOnly {
        write_workflows(&mut out, args, &config)?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Writes the review workflow of a project whose review triage runs in CI.
fn write_workflows(out: &mut impl io::Write, args: &SyncArgs, config: &ProjectConfig) -> Result<()> {
    if config.review.runs == ReviewRuns::Daemon {
        writeln!(
            out,
            "Review workflow: skipped, since review triage runs in the daemon ([review] runs = \"ci\" moves it to CI)."
        )?;
        return Ok(());
    }
    let environment = &config.triage.environment;
    for path in write_workflow_stubs(&args.repo_path, config.forge.kind, &args.egregore_ref, environment)? {
        writeln!(out, "Wrote {}", path.display())?;
    }
    Ok(())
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

fn describe_merge_rule(outcome: &MergeRuleSync, branch: &str) -> String {
    match outcome {
        MergeRuleSync::AlreadyRequired { ruleset } => {
            format!("ruleset `{ruleset}` already requires `{REVIEW_TRIAGE}` on `{branch}`.")
        }
        MergeRuleSync::AddedTo { ruleset } => format!(
            "ruleset `{ruleset}` now requires `{REVIEW_TRIAGE}` on `{branch}`, and the repository admin role can bypass it."
        ),
        MergeRuleSync::Corrected { rulesets } => {
            let named = rulesets.iter().map(|ruleset| format!("`{ruleset}`")).collect::<Vec<_>>().join(", ");
            format!("{named} now requires `{REVIEW_TRIAGE}` on `{branch}` from the identity that posts it.")
        }
        MergeRuleSync::Created { ruleset } => format!(
            "created ruleset `{ruleset}`, which requires `{REVIEW_TRIAGE}` on `{branch}` and lets only the repository \
             admin role bypass it."
        ),
    }
}

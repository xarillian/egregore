//! `egregore triage issue-label`: lets the maintainer skip issue triage by moving an issue to ready and reverts
//! unauthorized moves to ready back to the issue's previous stage.

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use egregore_domain::config::ProjectConfig;
use egregore_domain::error::{Error, Result};
use egregore_domain::labels::EgregoreLabel;
use egregore_domain::ports::{IssueId, RepoId};
use egregore_domain::triage::label_gate::{AppliedLabel, StageGate};
use egregore_engine::triage::label_gate::gate_applied_label;

use crate::build_tracker;

#[derive(Args)]
pub(crate) struct IssueLabelArgs {
    /// Repository slug (`owner/repo`). Its owner is the maintainer unless `[tracker].maintainer` overrides it.
    repo: String,
    /// Issue number.
    issue_id: String,
    /// Label applied to the issue.
    #[arg(long)]
    label: String,
    /// Login of whoever applied the label.
    #[arg(long)]
    sender: String,
    /// Target repository checkout path.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
}

/// Gates the label `args` names and prints what egregore did about it.
pub(crate) fn handle_issue_label(args: &IssueLabelArgs) -> Result<ExitCode> {
    let repo_id = RepoId::parse(&args.repo)?;
    let config = ProjectConfig::load_from_repo(&args.repo_path)?;
    let issue_id = IssueId::parse_for_tracker(&args.issue_id, config.tracker.kind)?;
    let label = EgregoreLabel::from_name(&args.label)
        .ok_or_else(|| Error::Validation(format!("`{}` is not an egregore label", args.label)))?;
    let tracker = build_tracker(&repo_id, &config)?;

    let maintainer = config.tracker.effective_maintainer(&repo_id);
    let applied = AppliedLabel { label, sender: &args.sender, maintainer };
    let gate = gate_applied_label(tracker.as_ref(), config.tracker.kind, &issue_id, applied)?;

    let mut out = io::stdout().lock();
    match gate {
        StageGate::AllowMaintainerSkip => {
            writeln!(out, "{repo_id} {issue_id} moved to ready by maintainer `{}` (triage skipped).", args.sender)?;
        }
        StageGate::Revert { target, .. } => {
            writeln!(
                out,
                "{repo_id} {issue_id}: reverted `{}` applied by `{}` back to `{}`.",
                args.label,
                args.sender,
                target.as_str()
            )?;
        }
        StageGate::Allow => writeln!(out, "{repo_id} {issue_id}: `{}` stays.", args.label)?,
    }
    Ok(ExitCode::SUCCESS)
}

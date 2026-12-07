//! `egregore triage issue-label`: lets the maintainer skip issue triage and takes back labels anyone else applies to skip it.

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use egregore_domain::config::ProjectConfig;
use egregore_domain::error::{Error, Result};
use egregore_domain::labels::EgregoreLabel;
use egregore_domain::ports::{IssueId, RepoId};
use egregore_domain::triage::label_gate::{AppliedLabel, LabelGate};
use egregore_engine::triage::label_gate::gate_applied_label;

use crate::build_tracker;

#[derive(Args)]
pub(crate) struct IssueLabelArgs {
    /// Repository slug (`owner/repo`). Its owner is the maintainer.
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

    let applied = AppliedLabel { label, sender: &args.sender, maintainer: &repo_id.owner };
    let gate = gate_applied_label(tracker.as_ref(), &issue_id, applied)?;

    let mut out = io::stdout().lock();
    match gate {
        LabelGate::SkipTriage { .. } => writeln!(out, "{repo_id} {issue_id} skipped issue triage.")?,
        LabelGate::Refuse { .. } => {
            writeln!(out, "{repo_id} {issue_id}: removed `{}` that `{}` applied.", args.label, args.sender)?;
        }
        LabelGate::Allow => writeln!(out, "{repo_id} {issue_id}: `{}` stays.", args.label)?,
    }
    Ok(ExitCode::SUCCESS)
}

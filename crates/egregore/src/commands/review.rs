//! `egregore review`: the agents of a change request, submit, and answer its reviews.

use std::fs;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Subcommand};

use egregore_factory_rules::adversarial_review::{FindingAnswer, FindingId};
use egregore_factory_rules::error::Result;

use crate::issue_desk::ReviewCall;

#[derive(Subcommand)]
pub(crate) enum ReviewAction {
    /// Have another agent review the commit that this worktree is on, before its pull request opens.
    Request(RequestArgs),
    /// Submit what this reviewer found.
    Submit(SubmitArgs),
    /// Record what this implementing agent decided about a finding.
    Answer(AnswerArgs),
}

#[derive(Args)]
pub(crate) struct RequestArgs {
    /// Issue number, or a Linear identifier like `ENG-123`.
    issue: String,
    /// Checkout of the project the issue belongs to.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
}

#[derive(Args)]
pub(crate) struct SubmitArgs {
    /// Issue number, or a Linear identifier like `ENG-123`.
    issue: String,
    /// Markdown file with the report. Each `##` heading starts a finding.
    #[arg(long, required_unless_present = "no_findings", conflicts_with = "no_findings")]
    file: Option<PathBuf>,
    /// Report that the review found nothing.
    #[arg(long)]
    no_findings: bool,
    /// Checkout of the project the issue belongs to.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
}

#[derive(Args)]
pub(crate) struct AnswerArgs {
    /// Issue number, or a Linear identifier like `ENG-123`.
    issue: String,
    /// The finding, as the report numbers it, such as `1.2`.
    #[arg(long)]
    finding: String,
    /// The change now takes the finding into account.
    #[arg(long)]
    acted_on: bool,
    /// The change stays as it is, for this reason. The pull request names the finding and the reason.
    #[arg(long, value_name = "REASON", required_unless_present = "acted_on", conflicts_with = "acted_on")]
    declined: Option<String>,
    /// Checkout of the project the issue belongs to.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
}

pub(crate) fn handle_review(action: ReviewAction) -> Result<ExitCode> {
    let told = match action {
        ReviewAction::Request(RequestArgs { issue, repo_path }) => ReviewCall::Request.perform(&repo_path, &issue)?,
        ReviewAction::Submit(SubmitArgs { issue, file, repo_path, .. }) => {
            let report = file.map(fs::read_to_string).transpose()?;
            ReviewCall::Submit { report }.perform(&repo_path, &issue)?
        }
        ReviewAction::Answer(AnswerArgs { issue, finding, declined, repo_path, .. }) => {
            let answer = declined.map_or(FindingAnswer::ActedOn, |reason| FindingAnswer::Declined { reason });
            ReviewCall::Answer { finding: FindingId::parse(&finding)?, answer }.perform(&repo_path, &issue)?
        }
    };
    writeln!(io::stdout().lock(), "{told}")?;
    Ok(ExitCode::SUCCESS)
}

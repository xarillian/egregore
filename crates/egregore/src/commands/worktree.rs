//! `egregore worktree create` makes a worktree in a project that the archon running it may change.

use std::io::{self, Write as _};
use std::process::ExitCode;

use clap::{Args, Subcommand};
use egregore_factory_rules::error::{Error, Result};

use crate::rpc::agent_socket;
use crate::worktree_desk::ask_create;

#[derive(Subcommand)]
pub(crate) enum WorktreeAction {
    /// Make a worktree on a new branch, which this archon can write to from its next turn on.
    Create(CreateArgs),
}

#[derive(Args)]
pub(crate) struct CreateArgs {
    /// Project (`owner/repo`), one that `implement_in` in this archon's config lists.
    project: String,
    /// Name of the new branch.
    branch: String,
}

pub(crate) fn handle_worktree(action: &WorktreeAction) -> Result<ExitCode> {
    match action {
        WorktreeAction::Create(args) => handle_create(args),
    }
}

fn handle_create(args: &CreateArgs) -> Result<ExitCode> {
    let socket = agent_socket().ok_or_else(|| {
        Error::Validation("only an archon can use `egregore worktree create`, from its own session".to_owned())
    })?;
    let path = ask_create(&socket, &args.project, &args.branch)?;
    writeln!(
        io::stdout().lock(),
        "{}\nEnd your turn now. The worktree is read-only until egregore wakes you again, which it does at once.",
        path.display()
    )?;
    Ok(ExitCode::SUCCESS)
}

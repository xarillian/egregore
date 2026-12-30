//! `egregore snag` records a snag in the ledger and files it where the project it is about sends snags.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, ValueEnum};

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{SnagInput, SnagKind};

use crate::rpc::{agent_socket, refused_flag};
use crate::snag_desk::{ReportedSnag, SnagReport, ask_desk_to_report};
use crate::snag_filing::{SnagFiling, SnagProject};
use crate::wiring::{load_daemon_config, manifest_defaults, readable_machine_config};

#[derive(Args)]
pub(crate) struct SnagArgs {
    #[arg(long, value_enum)]
    kind: CliSnagKind,
    #[arg(long, default_value = "unknown")]
    model: String,
    /// Your suspected cause, which the issue prints as the reporter's unverified inference. A fix is the maintainer's
    /// choice, so the hypothesis proposes none.
    #[arg(long)]
    hypothesis: Option<String>,
    /// The project that the snag is about, by its name in the machine config (defaults to the project you work in).
    #[arg(long, value_name = "OWNER/REPO", conflicts_with_all = ["repo", "repo_path"])]
    project: Option<String>,
    /// Source repository recorded with the snag (defaults to the project's `origin` repository).
    #[arg(long)]
    repo: Option<String>,
    /// Checkout whose `.agents/egregore.toml` decides where the issue is filed (defaults to the current directory).
    #[arg(long)]
    repo_path: Option<PathBuf>,
    /// Record locally without filing an issue, such as for a snag about no project.
    #[arg(long)]
    no_issue: bool,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
    /// What you observed: the command, its output, or the stale doc line. Holds facts, not causes or fixes.
    summary: String,
}

impl SnagArgs {
    /// Returns the snag as the ledger records it for the project called `repo`.
    fn into_input(self, repo: String) -> SnagInput {
        let Self { kind, model, hypothesis, summary, .. } = self;
        SnagInput { kind: kind.into(), repo, model, summary, hypothesis, reporter: None }
    }

    /// Refuses each flag whose value the daemon chooses for an agent.
    fn refuse_the_daemons_choices(&self) -> Result<()> {
        let project = "the project. Name another one with --project";
        if self.ledger.is_some() {
            return Err(refused_flag("--ledger", "the database"));
        }
        if self.repo_path.is_some() {
            return Err(refused_flag("--repo-path", project));
        }
        if self.repo.is_some() {
            return Err(refused_flag("--repo", project));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum CliSnagKind {
    Repair,
    Improvement,
}

impl From<CliSnagKind> for SnagKind {
    fn from(value: CliSnagKind) -> Self {
        match value {
            CliSnagKind::Repair => Self::Repair,
            CliSnagKind::Improvement => Self::Improvement,
        }
    }
}

pub(crate) fn handle_snag(args: SnagArgs) -> Result<ExitCode> {
    match agent_socket() {
        Some(socket) => report_through_desk(&socket, args)?,
        None => report_directly(args)?,
    }
    Ok(ExitCode::SUCCESS)
}

/// Records and files the snag from this process, with this machine's own config.
fn report_directly(mut args: SnagArgs) -> Result<()> {
    let db_path = args.ledger.take();
    let machine = args.project.is_some().then(|| load_daemon_config(None)).transpose()?;
    let project = match (&args.project, &machine) {
        (Some(name), Some(machine)) => SnagProject::named(machine.known_project(name)?)?,
        _ => SnagProject::at(args.repo_path.as_deref().unwrap_or_else(|| Path::new("."))),
    };
    let filing = match &machine {
        _ if args.no_issue => SnagFiling::NotRequested,
        Some(machine) => project.filing(&machine.defaults, Some(machine), db_path.as_deref())?,
        None => local_filing(&project, db_path.as_deref())?,
    };
    let repo = args.repo.take().unwrap_or_else(|| project.name().to_owned());
    filing.report(db_path.as_deref(), &args.into_input(repo), &mut io::stdout().lock())?;
    Ok(())
}

/// Returns where a snag about `project` goes by the config that this process can read.
fn local_filing(project: &SnagProject, db_path: Option<&Path>) -> Result<SnagFiling> {
    project.filing(&manifest_defaults(None)?, readable_machine_config().as_ref(), db_path)
}

/// Sends the snag to the daemon at `socket`, which records and files it.
fn report_through_desk(socket: &Path, args: SnagArgs) -> Result<()> {
    args.refuse_the_daemons_choices()?;
    let here = SnagProject::at(Path::new("."));
    let report = SnagReport {
        kind: args.kind.into(),
        summary: args.summary,
        model: args.model,
        hypothesis: args.hypothesis,
        project: args.project,
        here: here.name().to_owned(),
        file_issue: !args.no_issue,
    };
    match ask_desk_to_report(socket, &report)? {
        Some(reported) => Ok(write!(io::stdout(), "{}", reported.told)?),
        None => report_from_an_unlisted_project(socket, &here, report),
    }
}

/// Reports a snag of the aeon or an archon from `here`, a project that the machine config does not list. The daemon does
/// not read its manifest, so this process files the issue. A snag without an issue still goes to the daemon's ledger.
fn report_from_an_unlisted_project(socket: &Path, here: &SnagProject, report: SnagReport) -> Result<()> {
    let filing = local_filing(here, None)?;
    let mut out = io::stdout().lock();
    if filing.files_an_issue() {
        filing.report(None, &report.into_input(here.name().to_owned(), None), &mut out)?;
        return Ok(());
    }
    let ReportedSnag { told, has_issue } = ask_desk_to_report(socket, &SnagReport { file_issue: false, ..report })?
        .ok_or_else(|| Error::Config("the daemon did not record the snag".to_owned()))?;
    write!(out, "{told}")?;
    if !has_issue && let Some(note) = filing.unfiled_note() {
        writeln!(out, "{note}")?;
    }
    Ok(())
}

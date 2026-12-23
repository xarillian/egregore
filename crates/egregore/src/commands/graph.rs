//! `egregore graph`: draws each project's dependency graph from its tracker.

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use egregore_factory_graph::FINISHED_NOTE;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::FinishedIssues;
use egregore_factory_workflows::daemon::{OwnedProject, ProjectHandle};
use egregore_factory_workflows::dependency_graph::{drawing_path, publish_graph};
use egregore_swarm_runtime::dependency_graph_dir;

use crate::projects::{ProjectScopeArgs, chosen_projects};
use crate::wiring::{load_daemon_config, open_projects};

#[derive(Args)]
pub(crate) struct GraphArgs {
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`).
    #[arg(long)]
    config: Option<PathBuf>,
    #[command(flatten)]
    scope: ProjectScopeArgs,
    /// Folder to write the graphs in (defaults to `$XDG_STATE_HOME/egregore/graphs`).
    #[arg(long)]
    dir: Option<PathBuf>,
}

pub(crate) fn handle_graph(args: &GraphArgs) -> Result<ExitCode> {
    let daemon_cfg = load_daemon_config(args.config.as_deref())?;
    let owned = open_projects(&chosen_projects(&daemon_cfg, &args.scope.scope()?)?, &daemon_cfg, None)?;
    let handles: Vec<ProjectHandle<'_>> = owned.iter().map(OwnedProject::handle).collect();
    let dir = match &args.dir {
        Some(dir) => dir.clone(),
        None => dependency_graph_dir()?,
    };
    let mut out = io::stdout().lock();
    for project in &handles {
        let drawing = drawing_path(&dir, &project.repo);
        publish_graph(project, &drawing, None)?;
        writeln!(out, "{}", drawing.display())?;
        if project.config.graph.finished == FinishedIssues::Blocking {
            writeln!(out, "  {FINISHED_NOTE}")?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

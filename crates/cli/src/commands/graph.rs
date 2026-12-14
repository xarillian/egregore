//! `egregore graph`: draws each project's dependency graph from its tracker, and opens it in Herdr on request.

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use egregore_domain::dependency_graph::FINISHED_NOTE;
use egregore_domain::error::Result;
use egregore_domain::ports::FinishedIssues;
use egregore_engine::daemon::{OwnedProject, ProjectHandle};
use egregore_engine::dependency_graph::{GraphFiles, publish_graph};
use egregore_runtime::dependency_graph_dir;
use egregore_runtime::herdr::{FontInstall, HerdrAdapter, app_home, font_dir, install_fonts, install_mods};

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
    /// Also open each graph in a tab of the open Herdr window.
    #[arg(long)]
    herdr: bool,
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
    if args.herdr {
        install_mods(&app_home()?)?;
        if install_fonts(&font_dir()?)? == FontInstall::Added {
            writeln!(out, "Installed the Jost font. Restart Herdr to draw the graph in it.")?;
        }
    }
    let herdr = HerdrAdapter::default();
    for project in &handles {
        let files = GraphFiles::under(&dir, &project.repo);
        publish_graph(project, &files)?;
        writeln!(out, "{}", files.page.display())?;
        if project.config.graph.finished == FinishedIssues::Blocking {
            writeln!(out, "  {FINISHED_NOTE}")?;
        }
        if args.herdr {
            herdr.show_dependency_graph(&project.repo, &files.drawing)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

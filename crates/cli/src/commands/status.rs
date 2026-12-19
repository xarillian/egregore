//! `egregore status`: shows daemon state, harness/role slots, running agents, queue order, and open PRs.

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use egregore_domain::error::Result;
use egregore_engine::daemon::{DaemonDeps, OwnedProject, ProjectHandle};
use egregore_engine::status::collect_status;
use egregore_engine::time::regina_hour;
use egregore_runtime::daemon_log::DaemonLogWriter;
use egregore_runtime::worktree::LocalWorktreeManager;

use crate::credentials::daemon_build;
use crate::divining_adapter::DiviningSpecStore;
use crate::projects::{ProjectScopeArgs, chosen_projects};
use crate::wiring::{
    build_readonly_herdr_launcher, decision_model, load_daemon_config, now_epoch_secs, open_ledger, open_projects,
    resolve_ledger_path,
};

#[derive(Args)]
pub(crate) struct StatusArgs {
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`).
    #[arg(long)]
    config: Option<PathBuf>,
    #[command(flatten)]
    scope: ProjectScopeArgs,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

pub(crate) fn handle_status(args: &StatusArgs) -> Result<ExitCode> {
    let daemon_cfg = load_daemon_config(args.config.as_deref())?;
    let scope = args.scope.scope()?;
    let owned = open_projects(&chosen_projects(&daemon_cfg, &scope)?, &daemon_cfg, args.ledger.as_deref())?;
    let ledger_path = resolve_ledger_path(args.ledger.as_deref())?;
    let ledger = open_ledger(Some(&ledger_path))?;
    let specs = DiviningSpecStore::open(&ledger_path)?;
    let handles: Vec<ProjectHandle<'_>> = owned.iter().map(OwnedProject::handle).collect();
    let worktrees = LocalWorktreeManager;
    let launcher = build_readonly_herdr_launcher();
    let log = DaemonLogWriter::console_only(io::stderr());
    let judge = decision_model(None, args.config.as_deref());
    let deps = DaemonDeps {
        worktrees: &worktrees,
        launcher: &launcher,
        ledger: &ledger,
        specs: &specs,
        log: &log,
        decision_model: &judge,
    };

    let now = now_epoch_secs();
    let mut status = collect_status(&daemon_cfg, &handles, &deps, regina_hour(now), now)?;
    match daemon_build().and_then(|build| build.map_or(Ok(None), |build| build.newer_binary())) {
        Ok(newer) => status.newer_daemon_binary = newer,
        Err(err) => writeln!(io::stderr().lock(), "warning: cannot tell which build the daemon runs: {err}")?,
    }
    let mut out = io::stdout().lock();
    for line in status.lines() {
        writeln!(out, "{line}")?;
    }
    Ok(ExitCode::SUCCESS)
}

//! `egregore lint`: judges the working tree's changes against `.agents/lints/`.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Args;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::Result;
use egregore_factory_workflows::lint::{LINTS_JUDGED_IN_CI, LintDeps, run_lints};

use crate::wiring::{build_local_git, decision_model, lint_fallback, manifest_defaults, report_could_not_run};

#[derive(Args)]
pub(crate) struct LintArgs {
    /// Branch or commit to diff from (defaults to `default_branch` in `.agents/egregore.toml`).
    #[arg(long)]
    base: Option<String>,
    /// Target repository checkout path.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
    /// Decision model to classify with (`jev` or a name under `[decision.models]` in the machine config). Naming one
    /// turns off the `[lint]` fallback.
    #[arg(long)]
    decision_model: Option<String>,
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`) that declares local decision models.
    #[arg(long)]
    config: Option<PathBuf>,
}

pub(crate) fn handle_lint(args: &LintArgs) -> ExitCode {
    match run_lint_command(
        args.base.as_deref(),
        &args.repo_path,
        args.decision_model.as_deref(),
        args.config.as_deref(),
    ) {
        Ok(code) => code,
        Err(err) => report_could_not_run(&format!("Error: {err}\n{LINTS_JUDGED_IN_CI}")),
    }
}

fn run_lint_command(
    base: Option<&str>,
    repo_path: &Path,
    flag: Option<&str>,
    machine_config: Option<&Path>,
) -> Result<ExitCode> {
    let config = ProjectConfig::load_layered(repo_path, &manifest_defaults(machine_config)?)?;
    let git = build_local_git(config.forge.kind, None);
    let connect = decision_model(flag, machine_config);
    let fallback = lint_fallback(flag, machine_config);
    let outcome = run_lints(&LintDeps { git: &git, connect: &connect, fallback: &fallback }, &config, repo_path, base)?;
    let mut out = io::stdout().lock();
    for line in outcome.lines() {
        writeln!(out, "{line}")?;
    }
    Ok(if outcome.passed() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

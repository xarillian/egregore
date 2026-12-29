//! `egregore lint`: judges the working tree's changes against `.agents/lints/`.

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::Result;
use egregore_factory_workflows::lint::{LintDeps, run_lints, unrun_lints_note};

use crate::wiring::{build_local_git, lint_fallback, lint_judge, manifest_defaults, report_could_not_run};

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
    let layered = manifest_defaults(args.config.as_deref())
        .and_then(|defaults| ProjectConfig::load_layered(&args.repo_path, &defaults));
    let config = match layered {
        Ok(config) => config,
        Err(err) => return report_could_not_run(&format!("Error: {err}")),
    };
    match run_lint_command(&config, args) {
        Ok(code) => code,
        Err(err) => report_could_not_run(&format!("Error: {err}\n{}", unrun_lints_note(config.lint.run))),
    }
}

fn run_lint_command(config: &ProjectConfig, args: &LintArgs) -> Result<ExitCode> {
    let git = build_local_git(config.forge.kind, None);
    let connect = lint_judge(args.decision_model.as_deref(), args.config.as_deref());
    let fallback = lint_fallback(args.decision_model.as_deref(), args.config.as_deref());
    let deps = LintDeps { git: &git, connect: &connect, fallback: &fallback };
    let outcome = run_lints(&deps, config, &args.repo_path, args.base.as_deref())?;
    let mut out = io::stdout().lock();
    for line in outcome.lines() {
        writeln!(out, "{line}")?;
    }
    Ok(if outcome.passed() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

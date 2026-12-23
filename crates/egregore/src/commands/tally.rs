//! `egregore tally`: prints classifier override and hold statistics from the local SQLite ledger.

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::LedgerStore as _;

use crate::wiring::resolve_ledger_path;

#[derive(Args)]
pub(crate) struct TallyArgs {
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

pub(crate) fn handle_tally(args: &TallyArgs) -> Result<ExitCode> {
    let path = resolve_ledger_path(args.ledger.as_deref())?;
    let ledger_conn = SqliteLedger::open(&path)?;
    let stats = ledger_conn.classifier_override_stats()?;
    let mut out = io::stdout().lock();
    if stats.is_empty() {
        writeln!(out, "No review triage verdicts recorded yet in {}.", path.display())?;
        return Ok(ExitCode::SUCCESS);
    }
    writeln!(out, "{:<30} {:<24} {:>6} {:>9} {:>8}", "REPO", "CLASSIFIER", "HOLDS", "OVERRIDES", "RATE")?;
    for row in stats {
        let rate = if row.holds == 0 {
            0.0
        } else {
            let overrides_f = f64::from(u32::try_from(row.overrides).unwrap_or(u32::MAX));
            let holds_f = f64::from(u32::try_from(row.holds).unwrap_or(u32::MAX));
            (overrides_f / holds_f) * 100.0
        };
        writeln!(out, "{:<30} {:<24} {:>6} {:>9} {:>7.1}%", row.repo, row.classifier, row.holds, row.overrides, rate)?;
    }
    Ok(ExitCode::SUCCESS)
}

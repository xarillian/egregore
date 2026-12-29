//! Lines for CI repairs that wait out the repair delay, each logged once per pull request head across passes.

use egregore_factory_rules::daemon::effect::repair_wait_key;
use egregore_factory_rules::daemon::reconciler::waiting_repairs;
use egregore_factory_rules::daemon::world::WorldView;
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::error::Result;

use super::DaemonDeps;

/// Logs each CI repair in `view` that only the repair delay holds, unless an earlier pass logged it for the same head.
///
/// # Errors
///
/// Returns an error if the ledger cannot be read or written, or the log cannot be written.
pub(super) fn log_waiting_repairs(deps: &DaemonDeps<'_>, view: &WorldView<'_>) -> Result<()> {
    for repair in waiting_repairs(view) {
        let key = repair_wait_key(&repair.repo, repair.pr_number, &repair.head_sha);
        let event = DaemonEvent::RepairWaiting { repair: &repair };
        deps.record_once(&repair.repo, &key, &event, view.snapshot.now_epoch_secs)?;
    }
    Ok(())
}

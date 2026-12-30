//! Ends a harness's cooldown for the operator, and reads the ends that the ledger holds.

use std::collections::BTreeSet;

use egregore_factory_rules::daemon::effect::EffectKind;
use egregore_factory_rules::daemon::stall::EndedCooldown;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog, LedgerLog};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{LedgerStore, SwarmRuntimeState};

use crate::daemon::DaemonDeps;

/// Ends the cooldowns of `harness` and of every model on it, and returns whether any was running at `now_epoch_secs`.
/// Without one, it writes nothing.
///
/// The ledger keeps each end, so a limit notice from before it starts no cooldown again, also after a daemon restart.
///
/// # Errors
///
/// Returns an error if the swarm state, the ledger, or the log cannot be read or written. A cooldown whose end the
/// ledger or the log does not take keeps running.
pub fn end_cooldown(
    runtime_state: &dyn SwarmRuntimeState,
    ledger: &dyn LedgerStore,
    log: &dyn DaemonLog,
    harness: &str,
    now_epoch_secs: u64,
) -> Result<bool> {
    let running = runtime_state.cooldowns(now_epoch_secs)?;
    let ends: BTreeSet<u64> =
        running.into_iter().filter(|cooldown| cooldown.harness == harness).map(|cooldown| cooldown.until).collect();
    if ends.is_empty() {
        return Ok(false);
    }
    for until in ends {
        let end = EndedCooldown { ended_at: now_epoch_secs, until };
        ledger.record_effect(&end.key(harness), now_epoch_secs)?;
    }
    // Log before the end, so that a failed write leaves a cooldown that the operator can end again.
    LedgerLog::new(ledger, log, now_epoch_secs).record(&DaemonEvent::CooldownEnded { harness })?;
    runtime_state.end_cooldowns(harness, now_epoch_secs)?;
    Ok(true)
}

/// Returns the cooldowns of `harness` that the operator ended, as the ledger holds them.
pub(crate) fn ended_cooldowns(deps: &DaemonDeps<'_>, harness: &str) -> Result<Vec<EndedCooldown>> {
    let applied = deps.ledger.applied_effects(EffectKind::CooldownEnded, harness);
    let applied = deps.check(None, "read ended cooldowns", applied)?;
    Ok(applied.iter().filter_map(|effect| EndedCooldown::parse(&effect.event)).collect())
}

#[cfg(test)]
mod tests {
    use egregore_factory_rules::daemon::effect::EffectKind;
    use egregore_factory_rules::daemon::stall::EndedCooldown;
    use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
    use egregore_factory_rules::error::{Error, Result};
    use egregore_factory_rules::ports::Cooldown;

    use super::{end_cooldown, ended_cooldowns};
    use crate::daemon::fakes::{Fakes, locked};

    fn cooldown(harness: &str, model: Option<&str>, until: u64) -> Cooldown {
        Cooldown { harness: harness.to_owned(), model: model.map(str::to_owned), until }
    }

    /// A log whose every write fails, as on a full disk.
    struct FullLog;

    impl DaemonLog for FullLog {
        fn record(&self, _: &DaemonEvent<'_>) -> Result<()> {
            Err(Error::Config("the disk is full".to_owned()))
        }

        fn local_time(&self, epoch_secs: u64) -> String {
            epoch_secs.to_string()
        }
    }

    #[test]
    fn a_cooldown_whose_end_cannot_be_logged_keeps_running() {
        // Setup
        let fakes = Fakes::default();
        let claude = cooldown("claude", None, 300);
        locked(&fakes.swarm.cooldowns).push(claude.clone());

        // Execute
        let ended = end_cooldown(&fakes.swarm, &fakes.ledger, &FullLog, "claude", 100);

        // Assert
        assert!(ended.is_err());
        assert_eq!(*locked(&fakes.swarm.cooldowns), [claude]);
    }

    #[test]
    fn ending_a_harness_and_two_models_records_each_end_time_and_logs_one_line() {
        // Setup
        let fakes = Fakes::default();
        let pi = cooldown("pi", None, 500);
        locked(&fakes.swarm.cooldowns).extend([
            cooldown("claude", None, 300),
            cooldown("claude", Some("fable"), 400),
            cooldown("claude", Some("opus"), 300),
            pi.clone(),
        ]);

        // Execute
        let ended = end_cooldown(&fakes.swarm, &fakes.ledger, &fakes.log, "claude", 100).expect("end");

        // Assert
        assert!(ended);
        assert_eq!(*locked(&fakes.swarm.cooldowns), [pi]);
        let recorded = ended_cooldowns(&fakes.deps(), "claude").expect("recorded");
        assert_eq!(recorded, [300, 400].map(|until| EndedCooldown { ended_at: 100, until }));
        assert_eq!(*fakes.log.lines.borrow(), ["claude           cooldown: ended (by the operator)"]);
    }

    #[test]
    fn ending_a_harness_that_is_not_cooling_down_changes_nothing() {
        // Setup
        let fakes = Fakes::default();
        let pi = cooldown("pi", None, 500);
        locked(&fakes.swarm.cooldowns).extend([cooldown("claude", None, 100), pi.clone()]);

        // Execute
        let ended = ["claude", "unknown"].map(|harness| {
            end_cooldown(&fakes.swarm, &fakes.ledger, &fakes.log, harness, 100).expect("nothing to end")
        });

        // Assert
        assert_eq!(ended, [false, false]);
        assert!(locked(&fakes.swarm.cooldowns).contains(&pi));
        for harness in ["claude", "unknown"] {
            let effects = fakes.deps().ledger.applied_effects(EffectKind::CooldownEnded, harness).expect("effects");
            assert_eq!(effects, []);
        }
        assert!(fakes.log.lines.borrow().is_empty());
    }
}

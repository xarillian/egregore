//! The aeon resting at its harness's usage limit, and the harness it runs on.

use std::collections::BTreeSet;

use crate::aeon::AEON_HARNESS_LABEL;
use crate::daemon::DaemonConfig;
use crate::daemon::effect::{EffectKey, EffectKind};
use crate::daemon::stall::{EndedCooldown, RecordedPause, pause_event, running_limit};
use crate::daemon::world::MODEL_LABEL;
use crate::ports::{TerminalInfo, UsageLimit};

/// An aeon whose session shows its harness reached a usage limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AeonPause {
    pub terminal: String,
    /// The harness the aeon runs on, or `None` when neither its labels nor the config say.
    pub harness: Option<String>,
    pub limit: UsageLimit,
    /// When the aeon went to rest (Unix epoch seconds).
    pub rested_at: u64,
}

impl AeonPause {
    /// Returns the pause the aeon in `terminal` shows at `now`, or `None` when it lacks a rest time, shows no limit, or
    /// shows one whose reset has passed or whose cooldown the operator ended. `recorded` holds the pauses the ledger has
    /// for [`Self::subject`], and `ended` the ended cooldowns of the aeon's harness.
    #[must_use]
    pub fn paused(
        config: &DaemonConfig,
        terminal: &TerminalInfo,
        recorded: &[RecordedPause],
        ended: &[EndedCooldown],
        now: u64,
    ) -> Option<Self> {
        let (limit, rested_at) = running_limit(terminal, recorded, ended, now)?;
        Some(Self { terminal: terminal.address.clone(), harness: aeon_harness(config, terminal), limit, rested_at })
    }

    /// Returns the ledger subject of the pauses of the aeon in the terminal at `address`.
    #[must_use]
    pub fn subject(address: &str) -> String {
        format!("aeon {address}")
    }

    /// Returns the ledger key naming this pause, so each pause of an aeon gets one log line.
    #[must_use]
    pub fn key(&self) -> EffectKey {
        EffectKey {
            kind: EffectKind::UsageLimit,
            subject: Self::subject(&self.terminal),
            event: pause_event(&self.limit, self.rested_at),
        }
    }
}

/// Returns the harness the aeon in `terminal` runs on, from its label.
///
/// An aeon that an older egregore launched has no such label and outlives a daemon restart. Its harness is the one
/// whose entries in the aeon's chain run its model, when only one harness does.
#[must_use]
pub fn aeon_harness(config: &DaemonConfig, terminal: &TerminalInfo) -> Option<String> {
    if let Some(harness) = terminal.labels.get(AEON_HARNESS_LABEL) {
        return Some(harness.clone());
    }
    let model = terminal.labels.get(MODEL_LABEL)?;
    let running: BTreeSet<String> = config
        .aeon_chain()
        .into_iter()
        .filter(|candidate| candidate.model == *model)
        .map(|candidate| candidate.harness)
        .collect();
    if running.len() == 1 { running.into_iter().next() } else { None }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::{AeonPause, aeon_harness};
    use crate::aeon::AEON_HARNESS_LABEL;
    use crate::daemon::DaemonConfig;
    use crate::daemon::effect::{EffectKey, EffectKind};
    use crate::daemon::stall::RecordedPause;
    use crate::daemon::world::MODEL_LABEL;
    use crate::ports::{TerminalActivity, TerminalInfo, UsageLimit};

    fn aeon(labels: &[(&str, &str)], resets_at: Option<u64>) -> TerminalInfo {
        TerminalInfo {
            address: "t-aeon".to_owned(),
            name: Some("aeon".to_owned()),
            cwd: PathBuf::from("/tmp"),
            status_state: "done".to_owned(),
            labels: labels
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect::<BTreeMap<_, _>>(),
            activity: TerminalActivity {
                status_since_epoch_secs: Some(100),
                usage_limit: Some(UsageLimit { notice: "Usage limit reached".to_owned(), resets_at }),
                ..TerminalActivity::default()
            },
        }
    }

    fn config(entries: &[(&str, &str)]) -> DaemonConfig {
        let harnesses: String = ["claude", "pi"]
            .map(|name| format!("[harnesses.{name}]\ndaytime_slots = 1\nnighttime_slots = 1\n"))
            .concat();
        let slots: String = entries
            .iter()
            .map(|(harness, model)| {
                format!(
                    "[[role_slots]]\nrole = \"aeon\"\nharness = \"{harness}\"\nmodel = \"{model}\"\n\
                     daytime_slots = 1\nnighttime_slots = 1\n"
                )
            })
            .collect();
        DaemonConfig::parse(&format!("[aeon]\n{harnesses}{slots}")).expect("config")
    }

    #[test]
    fn the_aeons_harness_comes_from_its_label_or_the_one_harness_running_its_model() {
        // Setup
        let config = config(&[("claude", "fable"), ("claude", "shared"), ("pi", "shared")]);
        let labelled = aeon(&[(AEON_HARNESS_LABEL, "pi"), (MODEL_LABEL, "fable")], None);
        let unlabelled = [Some("fable"), Some("shared"), Some("gone"), None]
            .map(|model| aeon(&model.map(|model| (MODEL_LABEL, model)).into_iter().collect::<Vec<_>>(), None));

        // Execute
        let from_label = aeon_harness(&config, &labelled);
        let from_model = unlabelled.map(|terminal| aeon_harness(&config, &terminal));

        // Assert
        assert_eq!(from_label.as_deref(), Some("pi"));
        assert_eq!(from_model, [Some("claude".to_owned()), None, None, None]);
    }

    #[test]
    fn a_pause_is_keyed_by_its_reset_or_its_rest_and_a_passed_reset_is_none() {
        // Setup
        let config = config(&[("claude", "fable")]);
        let labels = [(MODEL_LABEL, "fable")];
        let key = |event: &str| EffectKey {
            kind: EffectKind::UsageLimit,
            subject: "aeon t-aeon".to_owned(),
            event: event.to_owned(),
        };

        // Execute
        let keys = [Some(201), Some(200), None].map(|resets_at| {
            AeonPause::paused(&config, &aeon(&labels, resets_at), &[], &[], 200).map(|pause| pause.key())
        });
        let after_a_reset = [100, 99].map(|rested_at| {
            let recorded = [RecordedPause { resets_at: 200, rested_at }];
            AeonPause::paused(&config, &aeon(&labels, None), &recorded, &[], 200).map(|pause| pause.key())
        });

        // Assert
        let timeless = Some(key("no reset time, resting since 100"));
        assert_eq!(keys, [Some(key("until 201, resting since 100")), None, timeless.clone()]);
        assert_eq!(after_a_reset, [None, timeless], "only a reset from the same rest has passed");
    }
}

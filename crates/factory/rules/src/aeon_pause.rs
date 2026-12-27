//! The aeon resting at its harness's usage limit, and the harness it runs on.

use crate::aeon::AEON_HARNESS_LABEL;
use crate::daemon::effect::{EffectKey, EffectKind};
use crate::daemon::stall::{RecordedPause, pause_event, running_limit};
use crate::ports::{TerminalInfo, UsageLimit};

/// An aeon whose session shows its harness reached a usage limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AeonPause {
    pub terminal: String,
    /// The harness the aeon runs on, or `None` when it has no harness label.
    pub harness: Option<String>,
    pub limit: UsageLimit,
    /// When the aeon went to rest (Unix epoch seconds).
    pub rested_at: u64,
}

impl AeonPause {
    /// Returns the pause the aeon in `terminal` shows at `now`, or `None` when it lacks a rest time, shows no limit, or
    /// shows one whose reset has passed. `recorded` holds the pauses the ledger has for [`Self::subject`].
    #[must_use]
    pub fn paused(terminal: &TerminalInfo, recorded: &[RecordedPause], now: u64) -> Option<Self> {
        let (limit, rested_at) = running_limit(terminal, recorded, now)?;
        Some(Self { terminal: terminal.address.clone(), harness: aeon_harness(terminal), limit, rested_at })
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
#[must_use]
pub fn aeon_harness(terminal: &TerminalInfo) -> Option<String> {
    terminal.labels.get(AEON_HARNESS_LABEL).cloned()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::AeonPause;
    use crate::aeon::AEON_HARNESS_LABEL;
    use crate::daemon::effect::{EffectKey, EffectKind};
    use crate::daemon::stall::RecordedPause;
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

    #[test]
    fn a_pause_is_keyed_by_its_reset_or_its_rest_and_a_passed_reset_is_none() {
        // Setup
        let labels = [(AEON_HARNESS_LABEL, "claude")];
        let key = |event: &str| EffectKey {
            kind: EffectKind::UsageLimit,
            subject: "aeon t-aeon".to_owned(),
            event: event.to_owned(),
        };

        // Execute
        let keys = [Some(201), Some(200), None]
            .map(|resets_at| AeonPause::paused(&aeon(&labels, resets_at), &[], 200).map(|pause| pause.key()));
        let after_a_reset = [100, 99].map(|rested_at| {
            let recorded = [RecordedPause { resets_at: 200, rested_at }];
            AeonPause::paused(&aeon(&labels, None), &recorded, 200).map(|pause| pause.key())
        });

        // Assert
        let timeless = Some(key("no reset time, resting since 100"));
        assert_eq!(keys, [Some(key("until 201, resting since 100")), None, timeless.clone()]);
        assert_eq!(after_a_reset, [None, timeless], "only a reset from the same rest has passed");
    }
}

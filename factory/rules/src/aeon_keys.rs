//! Effect keys for aeon launch and watch tracking in the factory ledger.

use egregore_config::aeon::{AEON_LAUNCH, AEON_WATCH};

use crate::daemon::effect::EffectKey;

/// Returns the key recording that the aeon at `address` launched at `launched_at`.
#[must_use]
pub fn launch_key(address: &str, launched_at: u64) -> EffectKey {
    EffectKey { kind: AEON_LAUNCH, subject: address.to_owned(), event: format!("launched at {launched_at}") }
}

/// Returns the key recording watch prompt `watch` to the aeon at `address` launched at `launched_at`.
#[must_use]
pub fn watch_key(address: &str, launched_at: u64, watch: u64) -> EffectKey {
    EffectKey {
        kind: AEON_WATCH,
        subject: format!("{address} launched at {launched_at}"),
        event: format!("watch {watch}"),
    }
}

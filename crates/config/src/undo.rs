//! How long the daemon holds a board answer before it applies it, as `undo_secs` sets it.

use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

const DEFAULT_SECS: u64 = 8;

/// Seconds the operator has to undo a reply or an answer on the board, from 5 to 10.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(try_from = "u64", into = "u64")]
#[schemars(extend("minimum" = UndoTime::LEAST, "maximum" = UndoTime::MOST))]
pub struct UndoTime(u64);

impl UndoTime {
    pub const LEAST: u64 = 5;
    pub const MOST: u64 = 10;

    #[must_use]
    pub const fn as_duration(self) -> Duration {
        Duration::from_secs(self.0)
    }
}

impl Default for UndoTime {
    fn default() -> Self {
        Self(DEFAULT_SECS)
    }
}

impl TryFrom<u64> for UndoTime {
    type Error = Error;

    fn try_from(secs: u64) -> Result<Self> {
        if (Self::LEAST..=Self::MOST).contains(&secs) {
            Ok(Self(secs))
        } else {
            Err(Error::Config(format!("undo_secs must be from {} to {}, got {secs}", Self::LEAST, Self::MOST)))
        }
    }
}

impl From<UndoTime> for u64 {
    fn from(time: UndoTime) -> Self {
        time.0
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use proptest::prelude::*;

    use crate::machine::DaemonConfig;

    proptest! {
        #[test]
        fn undo_secs_loads_exactly_when_it_is_from_5_to_10(secs in 0_u64..40) {
            // Execute
            let parsed = DaemonConfig::parse(&format!("undo_secs = {secs}\n"));

            // Assert
            prop_assert_eq!(parsed.is_ok(), (5..=10).contains(&secs), "{}", secs);
        }
    }

    #[test]
    fn undo_secs_is_8_when_unset_and_the_refusal_names_the_key_and_the_range() {
        // Setup / Execute
        let unset = DaemonConfig::parse("").expect("empty config");
        let refused = DaemonConfig::parse("undo_secs = 4\n").expect_err("too short").to_string();

        // Assert
        assert_eq!(unset.undo_secs.as_duration(), Duration::from_secs(8));
        assert!(refused.contains("undo_secs must be from 5 to 10, got 4"), "{refused}");
    }
}

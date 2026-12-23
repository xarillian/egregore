//! Generic daytime/nighttime slot accounting across harness pools.

use std::collections::BTreeMap;

use egregore_config::machine::{DaemonConfig, HarnessPoolEntry};
use egregore_contracts::{HARNESS_LABEL, TerminalInfo, is_aeon_terminal, is_busy_status};

/// Live harness slot counts derived from running terminals.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlotPool {
    busy_by_harness: BTreeMap<String, usize>,
}

impl SlotPool {
    /// Counts currently busy agent terminals (excluding aeon terminals) by harness label.
    #[must_use]
    pub fn from_terminals(terminals: &[TerminalInfo]) -> Self {
        let mut busy_by_harness = BTreeMap::new();
        for terminal in terminals {
            if is_aeon_terminal(terminal) || !is_busy_status(&terminal.status_state) {
                continue;
            }
            if let Some(harness) = terminal.labels.get(HARNESS_LABEL) {
                *busy_by_harness.entry(harness.clone()).or_insert(0) += 1;
            }
        }
        Self { busy_by_harness }
    }

    /// Returns how many busy slots `harness` currently holds.
    #[must_use]
    pub fn busy(&self, harness: &str) -> usize {
        self.busy_by_harness.get(harness).copied().unwrap_or(0)
    }

    /// Returns whether `pool` has at least one free slot at `hour` under `config.schedule`.
    #[must_use]
    pub fn has_free_slot(&self, config: &DaemonConfig, pool: &HarnessPoolEntry, hour: u8) -> bool {
        self.busy(&pool.name) < pool.slot_limit(config.schedule, hour)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use egregore_config::DaemonConfig;
    use egregore_contracts::{AEON_ROLE_LABEL, AEON_ROLE_VALUE, HARNESS_LABEL, TerminalActivity, TerminalInfo};

    use super::SlotPool;

    #[derive(Clone, Copy)]
    enum Role {
        Worker,
        Aeon,
    }

    fn term(addr: &str, harness: &str, state: &str, role: Role) -> TerminalInfo {
        let mut labels = BTreeMap::from([(HARNESS_LABEL.to_owned(), harness.to_owned())]);
        if matches!(role, Role::Aeon) {
            labels.insert(AEON_ROLE_LABEL.to_owned(), AEON_ROLE_VALUE.to_owned());
        }
        TerminalInfo {
            address: addr.to_owned(),
            name: None,
            cwd: PathBuf::from("/wt"),
            status_state: state.to_owned(),
            labels,
            activity: TerminalActivity::default(),
        }
    }

    #[test]
    fn counts_only_busy_non_aeon_terminals() {
        // Setup
        let cfg = DaemonConfig::parse("[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 2\n").expect("cfg");
        let terminals = [
            term("t1", "claude", "working", Role::Worker),
            term("t2", "claude", "idle", Role::Worker),
            term("t3", "claude", "working", Role::Aeon),
        ];

        // Execute
        let pool = SlotPool::from_terminals(&terminals);

        // Assert
        assert_eq!(pool.busy("claude"), 1);
        assert!(!pool.has_free_slot(&cfg, &cfg.harnesses[0], 12));
        assert!(pool.has_free_slot(&cfg, &cfg.harnesses[0], 23));
    }
}

//! The `betterleaks` secret scanner behind the agents' secret guard, run with the memory log's own arguments.

use egregore_betterleaks::ScanError;
use egregore_domain::ports::{ScanFailure, SecretFinding, SecretScanner};

/// Scans with `betterleaks` on `PATH`, keeping only each finding's rule so the secret stays here.
#[derive(Debug, Clone, Default)]
pub struct BetterleaksScanner;

impl BetterleaksScanner {
    /// Checks that `betterleaks` runs, for `egregore diagnose`.
    ///
    /// # Errors
    ///
    /// Returns [`ScanFailure::NotInstalled`] when it is missing and [`ScanFailure::Failed`] when it fails.
    pub fn probe(&self) -> Result<(), ScanFailure> {
        egregore_betterleaks::probe(None).map_err(failure)
    }
}

impl SecretScanner for BetterleaksScanner {
    fn scan(&self, text: &str) -> Result<Vec<SecretFinding>, ScanFailure> {
        let findings = egregore_betterleaks::scan(None, text).map_err(failure)?;
        Ok(findings.into_iter().map(|finding| SecretFinding { rule_id: finding.rule_id }).collect())
    }
}

fn failure(err: ScanError) -> ScanFailure {
    match err {
        ScanError::NotInstalled => ScanFailure::NotInstalled,
        ScanError::Failed(reason) => ScanFailure::Failed(reason),
    }
}

//! Fail-closed secret redaction before writing session events or facts into SQLite.

pub use egregore_betterleaks::Finding;
use egregore_betterleaks::ScanError;

use crate::error::{Error, Result};

/// Strategy interface for secret redaction (defaulting to [`BetterleaksMasker`]).
pub trait Masker {
    /// Masks secrets across `texts`, returning redacted copies in identical order.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Mask`] when scanning cannot complete fail-closed.
    fn mask_secrets(&self, texts: &[String]) -> Result<Vec<String>>;
}

/// Fail-closed secret scanner backed by the `betterleaks` CLI.
#[derive(Debug, Clone, Default)]
pub struct BetterleaksMasker {
    binary: Option<String>,
}

impl BetterleaksMasker {
    /// Constructs a masker invoking `betterleaks` on `PATH`.
    #[must_use]
    pub const fn new() -> Self {
        Self { binary: None }
    }

    /// Constructs a masker invoking an explicit `binary` path (for tests).
    #[must_use]
    pub fn with_binary(binary: impl Into<String>) -> Self {
        Self { binary: Some(binary.into()) }
    }

    fn scan(&self, joined: &str) -> Result<Vec<Finding>> {
        egregore_betterleaks::scan(self.binary.as_deref(), joined).map_err(|err| match err {
            ScanError::NotInstalled => Error::Mask(
                "betterleaks is not installed, and nothing is logged or stored unmasked; install betterleaks first"
                    .to_owned(),
            ),
            ScanError::Failed(reason) => Error::Mask(reason),
        })
    }
}

impl Masker for BetterleaksMasker {
    fn mask_secrets(&self, texts: &[String]) -> Result<Vec<String>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let joined = texts.join("\n");
        let findings = self.scan(&joined)?;
        if findings.is_empty() {
            return Ok(texts.to_vec());
        }
        Ok(apply_findings(texts, &findings))
    }
}

/// Applies parsed `betterleaks` [`Finding`] entries to `texts`.
///
/// Decoded (non-verbatim) matches replace the containing lines, while verbatim matches replace only
/// the secret token inside the match so surrounding prose remains intact.
#[must_use]
pub fn apply_findings(texts: &[String], findings: &[Finding]) -> Vec<String> {
    let mut first_lines = Vec::with_capacity(texts.len());
    let mut line_cursor = 1usize;
    for text in texts {
        first_lines.push(line_cursor);
        line_cursor += text.split('\n').count();
    }

    let mut placed = Vec::with_capacity(findings.len());
    for f in findings {
        let idx = first_lines.iter().rposition(|&first| first <= f.start_line).unwrap_or(0);
        let Some(base_line) = first_lines.get(idx).copied() else {
            continue;
        };
        let Some(target) = texts.get(idx) else {
            continue;
        };
        let first_line = f.start_line.saturating_sub(base_line);
        let last_line = f.end_line.max(f.start_line).saturating_sub(base_line);
        let verbatim = !f.secret.is_empty() && f.match_text.contains(&f.secret) && target.contains(&f.match_text);
        placed.push(PlacedFinding { finding: f, index: idx, first_line, last_line, verbatim });
    }

    let mut masked = texts.to_vec();
    for p in placed.iter().filter(|p| !p.verbatim) {
        if let Some(entry) = masked.get_mut(p.index) {
            *entry = mask_lines(entry, p.first_line, p.last_line, &p.finding.rule_id);
        }
    }
    for p in placed.iter().filter(|p| p.verbatim) {
        if let Some(entry) = masked.get_mut(p.index) {
            let replacement = masked_match(&p.finding.match_text, &p.finding.secret, &p.finding.rule_id);
            *entry = entry.replace(&p.finding.match_text, &replacement);
        }
    }
    masked
}

fn masked_match(match_text: &str, secret: &str, rule_id: &str) -> String {
    match match_text.rsplit_once(secret) {
        Some((prefix, suffix)) => format!("{prefix}[masked: {rule_id}]{suffix}"),
        None => format!("[masked: {rule_id}]"),
    }
}

fn mask_lines(text: &str, first_line: usize, last_line: usize, rule_id: &str) -> String {
    text.split('\n')
        .enumerate()
        .map(
            |(at, line)| {
                if (first_line..=last_line).contains(&at) { format!("[masked: {rule_id}]") } else { line.to_owned() }
            },
        )
        .collect::<Vec<_>>()
        .join("\n")
}

struct PlacedFinding<'a> {
    finding: &'a Finding,
    index: usize,
    first_line: usize,
    last_line: usize,
    verbatim: bool,
}

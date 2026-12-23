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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use egregore_test_support::write_executable;

    use super::{BetterleaksMasker, Finding, Masker as _, apply_findings, mask_lines, masked_match};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_bin(label: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("eg-mask-{label}-{}-{n}", std::process::id()))
    }

    #[test]
    fn apply_findings_redacts_verbatim_secret_inline_while_keeping_surrounding_text() {
        // Setup
        let texts = vec![
            "first line\nsecond line".to_owned(),
            "token = ghp_secret123456 end".to_owned(),
            "untouched third entry".to_owned(),
        ];
        let findings = vec![Finding {
            start_line: 3,
            end_line: 3,
            match_text: "token = ghp_secret123456".to_owned(),
            secret: "ghp_secret123456".to_owned(),
            rule_id: "github-pat".to_owned(),
        }];

        // Execute
        let masked = apply_findings(&texts, &findings);

        // Assert
        assert_eq!(masked[0], "first line\nsecond line");
        assert_eq!(masked[1], "token = [masked: github-pat] end");
        assert_eq!(masked[2], "untouched third entry");
    }

    #[test]
    fn apply_findings_replaces_entire_line_range_for_non_verbatim_findings() {
        // Setup
        let texts = vec!["keep\nencoded line 1\nencoded line 2\nafter".to_owned()];
        let findings = vec![Finding {
            start_line: 2,
            end_line: 3,
            match_text: "decoded-secret".to_owned(),
            secret: "decoded-secret".to_owned(),
            rule_id: "generic-api-key".to_owned(),
        }];

        // Execute
        let masked = apply_findings(&texts, &findings);

        // Assert
        assert_eq!(masked[0], "keep\n[masked: generic-api-key]\n[masked: generic-api-key]\nafter");
    }

    #[test]
    fn helper_functions_handle_missing_secret_and_single_line_ranges() {
        // Setup / Execute
        let fallback = masked_match("outer", "absent", "rule-x");
        let inline = masked_match("pre secret suf", "secret", "rule-x");
        let lines = mask_lines("a\nb\nc", 1, 1, "rule-y");

        // Assert
        assert_eq!(fallback, "[masked: rule-x]");
        assert_eq!(inline, "pre [masked: rule-x] suf");
        assert_eq!(lines, "a\n[masked: rule-y]\nc");
    }

    #[test]
    fn betterleaks_masker_handles_empty_clean_finding_and_errors() {
        // Setup
        let clean_bin = temp_bin("clean");
        let dirty_bin = temp_bin("dirty");
        let fail_bin = temp_bin("fail");
        write_executable(&clean_bin, "#!/bin/sh\ncat > /dev/null\nprintf '[]'\n").expect("clean bin");
        write_executable(
            &dirty_bin,
            "#!/bin/sh\ncat > /dev/null\nprintf '[{\"StartLine\":1,\"EndLine\":1,\"Match\":\"k=sec\",\"Secret\":\"sec\",\"RuleID\":\"r1\"}]'\n",
        )
        .expect("dirty bin");
        write_executable(&fail_bin, "#!/bin/sh\nexit 2\n").expect("fail bin");

        // Execute
        let empty = BetterleaksMasker::with_binary(clean_bin.to_string_lossy()).mask_secrets(&[]).expect("empty");
        let clean = BetterleaksMasker::with_binary(clean_bin.to_string_lossy())
            .mask_secrets(&["hello".to_owned()])
            .expect("clean");
        let dirty = BetterleaksMasker::with_binary(dirty_bin.to_string_lossy())
            .mask_secrets(&["k=sec".to_owned()])
            .expect("dirty");
        let failed = BetterleaksMasker::with_binary(fail_bin.to_string_lossy()).mask_secrets(&["hello".to_owned()]);
        let missing = BetterleaksMasker::with_binary("nonexistent-betterleaks-999").mask_secrets(&["hello".to_owned()]);

        // Assert
        assert!(empty.is_empty());
        assert_eq!(clean, vec!["hello".to_owned()]);
        assert_eq!(dirty, vec!["k=[masked: r1]".to_owned()]);
        assert!(failed.is_err());
        assert!(missing.expect_err("missing").to_string().contains("not installed"));
        drop(std::fs::remove_file(&clean_bin));
        drop(std::fs::remove_file(&dirty_bin));
        drop(std::fs::remove_file(&fail_bin));
    }
}

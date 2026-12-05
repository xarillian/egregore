//! Fail-closed secret redaction before writing session events or facts into SQLite.

use std::io::{self, Write as _};
use std::process::{Command, Stdio};

use serde::Deserialize;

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
        if joined.trim().is_empty() {
            return Ok(Vec::new());
        }

        let program = self.binary.as_deref().unwrap_or("betterleaks");
        let mut cmd = Command::new(program);
        cmd.args([
            "stdin",
            "--no-banner",
            "--log-level",
            "error",
            "--ignore-gitleaks-allow",
            "--exit-code",
            "0",
            "--report-format",
            "json",
            "--report-path",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_remove("BETTERLEAKS_VALIDATE")
        .env_remove("BETTERLEAKS_ANALYZE");

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(Error::Mask(
                    "betterleaks is not installed, and nothing is logged or stored unmasked; install betterleaks first"
                        .to_owned(),
                ));
            }
            Err(err) => return Err(Error::Mask(format!("failed spawning `{program}`: {err}"))),
        };

        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(joined.as_bytes()).map_err(|err| Error::Mask(format!("failed writing stdin: {err}")))?;
        }
        let output =
            child.wait_with_output().map_err(|err| Error::Mask(format!("failed running `{program}`: {err}")))?;
        if !output.status.success() {
            return Err(Error::Mask(format!("betterleaks exited with {}", output.status)));
        }

        let raw = String::from_utf8_lossy(&output.stdout);
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "null" {
            return Ok(Vec::new());
        }
        serde_json::from_str(trimmed).map_err(|err| Error::Mask(format!("invalid betterleaks JSON: {err}")))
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

/// Single detection entry emitted by `betterleaks --report-format json`.
#[derive(Debug, Clone, Deserialize)]
pub struct Finding {
    #[serde(rename = "StartLine")]
    pub start_line: usize,
    #[serde(rename = "EndLine")]
    pub end_line: usize,
    #[serde(rename = "Match")]
    pub match_text: String,
    #[serde(rename = "Secret", default)]
    pub secret: String,
    #[serde(rename = "RuleID")]
    pub rule_id: String,
}

struct PlacedFinding<'a> {
    finding: &'a Finding,
    index: usize,
    first_line: usize,
    last_line: usize,
    verbatim: bool,
}

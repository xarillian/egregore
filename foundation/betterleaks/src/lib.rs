#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Runs the `betterleaks` secret scanner with the one argument list every Egregore caller shares, so the memory log's
//! masking and the agents' secret guard find the same secrets.

use std::fmt;
use std::io::{self, Write as _};
use std::process::{Command, Stdio};

use serde::Deserialize;

const DEFAULT_PROGRAM: &str = "betterleaks";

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

/// Why a scan produced no answer. Neither variant carries scanned text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanError {
    /// The scanner is not on `PATH` (or at the explicit program path).
    NotInstalled,
    /// The scanner ran but its answer cannot be trusted.
    Failed(String),
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled => write!(f, "betterleaks is not installed"),
            Self::Failed(reason) => write!(f, "{reason}"),
        }
    }
}

/// Scans `text` for secrets with `program` (`betterleaks` on `PATH` when `None`).
///
/// # Errors
///
/// Returns [`ScanError::NotInstalled`] when the program cannot be found, and [`ScanError::Failed`] when it cannot be
/// run or its report cannot be read.
pub fn scan(program: Option<&str>, text: &str) -> Result<Vec<Finding>, ScanError> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let program = program.unwrap_or(DEFAULT_PROGRAM);
    let mut child = scan_command(program)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| spawn_error(program, &err))?;
    let sent = child.stdin.take().map_or(Ok(()), |mut stdin| stdin.write_all(text.as_bytes()));
    let output =
        child.wait_with_output().map_err(|err| ScanError::Failed(format!("failed running `{program}`: {err}")))?;
    if !output.status.success() {
        return Err(ScanError::Failed(format!("betterleaks exited with {}", output.status)));
    }
    // A scanner that stopped reading early has not checked all of the text, whatever its report says.
    sent.map_err(|err| ScanError::Failed(format!("betterleaks did not read all of the text: {err}")))?;
    parse_report(&String::from_utf8_lossy(&output.stdout))
}

/// Checks that `program` (`betterleaks` on `PATH` when `None`) runs.
///
/// # Errors
///
/// Returns [`ScanError::NotInstalled`] when the program cannot be found, and [`ScanError::Failed`] when it fails.
pub fn probe(program: Option<&str>) -> Result<(), ScanError> {
    let program = program.unwrap_or(DEFAULT_PROGRAM);
    let output =
        Command::new(program).arg("version").stdin(Stdio::null()).output().map_err(|err| spawn_error(program, &err))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(ScanError::Failed(format!("`{program} version` exited with {}", output.status)))
    }
}

fn scan_command(program: &str) -> Command {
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
    .env_remove("BETTERLEAKS_VALIDATE")
    .env_remove("BETTERLEAKS_ANALYZE");
    cmd
}

fn spawn_error(program: &str, err: &io::Error) -> ScanError {
    if err.kind() == io::ErrorKind::NotFound {
        ScanError::NotInstalled
    } else {
        ScanError::Failed(format!("failed spawning `{program}`: {err}"))
    }
}

/// Reads a JSON report. A parse error names only its position, since the report quotes the secrets it found.
fn parse_report(raw: &str) -> Result<Vec<Finding>, ScanError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Ok(Vec::new());
    }
    serde_json::from_str(trimmed).map_err(|err| {
        ScanError::Failed(format!("invalid betterleaks JSON at line {} column {}", err.line(), err.column()))
    })
}

#[cfg(test)]
mod tests {
    use super::{ScanError, parse_report, probe, scan};

    #[test]
    fn an_empty_or_null_report_has_no_findings() {
        assert!(parse_report("").expect("empty").is_empty());
        assert!(parse_report(" null ").expect("null").is_empty());
    }

    #[test]
    fn a_report_yields_each_rule_id() {
        let report = r#"[{"StartLine":1,"EndLine":1,"Match":"m","Secret":"s","RuleID":"github-app-token"}]"#;

        let findings = parse_report(report).expect("report");

        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].rule_id, "github-app-token");
    }

    #[test]
    fn an_unreadable_report_fails_without_quoting_it() {
        let err = parse_report(r#"[{"StartLine":"ghs_secret"}]"#).expect_err("bad report");

        let ScanError::Failed(reason) = err else { panic!("expected a failure, got {err:?}") };
        assert!(!reason.contains("ghs_secret"), "{reason}");
    }

    #[test]
    fn a_missing_scanner_is_reported_as_not_installed() {
        let missing = Some("definitely-missing-betterleaks-bin-12345");

        assert_eq!(scan(missing, "text").expect_err("missing"), ScanError::NotInstalled);
        assert_eq!(probe(missing).expect_err("missing"), ScanError::NotInstalled);
    }

    #[test]
    fn blank_text_is_never_sent_to_the_scanner() {
        // Setup
        let missing = Some("definitely-missing-betterleaks-bin-12345");

        // Execute
        let findings = scan(missing, " \n").expect("blank");

        // Assert
        assert!(findings.is_empty());
    }

    #[test]
    fn display_formats_not_installed_and_failed_variants() {
        // Setup
        let not_installed = ScanError::NotInstalled;
        let failed = ScanError::Failed("exit code 2".to_owned());

        // Execute
        let rendered = [not_installed.to_string(), failed.to_string()];

        // Assert
        assert_eq!(rendered, ["betterleaks is not installed", "exit code 2"]);
    }

    #[test]
    fn a_scanner_that_stops_reading_early_is_never_trusted() {
        // Setup
        let dir = std::env::temp_dir().join(format!("eg-betterleaks-early-{}", std::process::id()));
        let (crashes, claims_clean) = (dir.join("crashes"), dir.join("claims-clean"));
        egregore_test_support::write_executable(&crashes, "#!/bin/sh\nexit 2\n").expect("crashing scanner");
        egregore_test_support::write_executable(&claims_clean, "#!/bin/sh\necho '[]'\n").expect("careless scanner");
        let more_than_a_pipe_holds = "x".repeat(1 << 20);

        // Execute
        let crashed = scan(Some(&crashes.to_string_lossy()), &more_than_a_pipe_holds);
        let careless = scan(Some(&claims_clean.to_string_lossy()), &more_than_a_pipe_holds);

        // Assert
        let crashed = crashed.expect_err("crashed").to_string();
        assert!(crashed.starts_with("betterleaks exited with"), "{crashed}");
        let careless = careless.expect_err("careless").to_string();
        assert!(careless.starts_with("betterleaks did not read all of the text"), "{careless}");
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn scan_and_probe_succeed_and_surface_non_zero_exits_from_stub_scanner() {
        // Setup
        let dir = std::env::temp_dir().join(format!("eg-betterleaks-{}", std::process::id()));
        let ok_bin = dir.join("ok-scanner");
        let fail_bin = dir.join("fail-scanner");
        egregore_test_support::write_executable(
            &ok_bin,
            "#!/bin/sh\nif [ \"$1\" = \"version\" ]; then exit 0; fi\ncat >/dev/null\nprintf '[{\"StartLine\":1,\"EndLine\":1,\"Match\":\"k=s\",\"Secret\":\"s\",\"RuleID\":\"r1\"}]'\n",
        )
        .expect("ok bin");
        egregore_test_support::write_executable(&fail_bin, "#!/bin/sh\nexit 2\n").expect("fail bin");

        // Execute
        let ok_str = ok_bin.to_string_lossy().into_owned();
        let fail_str = fail_bin.to_string_lossy().into_owned();
        let probed_ok = probe(Some(&ok_str));
        let probed_fail = probe(Some(&fail_str));
        let scanned_ok = scan(Some(&ok_str), "k=s").expect("scan ok");
        let scanned_fail = scan(Some(&fail_str), "k=s");

        // Assert
        assert!(probed_ok.is_ok());
        assert!(matches!(probed_fail, Err(ScanError::Failed(_))));
        assert_eq!(scanned_ok.len(), 1);
        assert_eq!(scanned_ok[0].rule_id, "r1");
        assert!(matches!(scanned_fail, Err(ScanError::Failed(_))));
        drop(std::fs::remove_dir_all(&dir));
    }
}

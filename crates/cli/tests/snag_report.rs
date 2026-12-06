//! Runs `egregore snag report` as a subprocess to check what it tells the reporter.

use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Output};

use egregore_adapters::ledger::SqliteLedger;
use egregore_domain::ports::{LedgerStore, SnagInput, SnagKind};
use egregore_engine::snags::snag_fingerprint;

const SOURCE_REPO: &str = "acme/widgets";
const SUMMARY: &str = "node is missing from PATH in daemon-launched shells";

/// Holds an empty scratch directory unique to one test and removes it on drop, even when the test fails.
struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn new(name: &str) -> io::Result<Self> {
        let path = env::temp_dir().join(format!("egregore-cli-{name}-{}", std::process::id()));
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn ledger(&self) -> PathBuf {
        self.path.join("egregore.db")
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _cleanup: io::Result<()> = fs::remove_dir_all(&self.path);
    }
}

/// Runs `egregore snag report` with no GitHub token variables set, recording into `ledger`.
fn report_without_token(ledger: &PathBuf, extra: &[&str]) -> io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_egregore"))
        .args(["snag", "report", "--kind", "repair", "--repo", SOURCE_REPO, "--ledger"])
        .arg(ledger)
        .args(extra)
        .arg(SUMMARY)
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .output()
}

#[test]
fn report_without_token_says_no_issue_was_filed() {
    let dir = ScratchDir::new("snag-no-token").expect("scratch dir");

    let output = report_without_token(&dir.ledger(), &[]).expect("run egregore");

    assert!(output.status.success(), "the snag is still recorded: {output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Recorded snag"), "{stdout}");
    assert!(stdout.contains("No issue filed on xarillian/egregore"), "{stdout}");
    assert!(stdout.contains("no GitHub token found"), "{stdout}");
}

#[test]
fn report_with_no_issue_flag_stays_quiet_about_the_token() {
    let dir = ScratchDir::new("snag-no-issue").expect("scratch dir");

    let output = report_without_token(&dir.ledger(), &["--no-issue"]).expect("run egregore");

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Recorded snag"), "{stdout}");
    assert!(!stdout.contains("No issue filed"), "--no-issue asked for no issue: {stdout}");
}

#[test]
fn report_of_an_already_filed_snag_stays_quiet_about_the_token() {
    let dir = ScratchDir::new("snag-already-filed").expect("scratch dir");
    let ledger = SqliteLedger::open(&dir.ledger()).expect("ledger");
    let fingerprint = snag_fingerprint(SnagKind::Repair, SOURCE_REPO, SUMMARY);
    let input = SnagInput {
        kind: SnagKind::Repair,
        repo: SOURCE_REPO.to_owned(),
        model: "unknown".to_owned(),
        summary: SUMMARY.to_owned(),
        hypothesis: None,
    };
    ledger.upsert_snag(&fingerprint, &input).expect("first report");
    ledger.link_snag_issue(&fingerprint, 17).expect("link issue");
    drop(ledger);

    let output = report_without_token(&dir.ledger(), &[]).expect("run egregore");

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("occurrences: 2"), "{stdout}");
    assert!(!stdout.contains("No issue filed"), "the snag already has an issue: {stdout}");
}

#[test]
fn report_with_invalid_target_repo_fails() {
    let dir = ScratchDir::new("snag-bad-target").expect("scratch dir");

    let output = report_without_token(&dir.ledger(), &["--target-repo", "not-a-repo"]).expect("run egregore");

    assert!(!output.status.success(), "an invalid --target-repo is an error: {output:?}");
}

//! Runs `egregore spec pending --format json` against projects whose `[spec]` destination decides which links a
//! waiting spec's row carries.

mod isolated;

use std::env;
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use egregore_adapters::ledger::SqliteLedger;
use egregore_domain::daemon::effect::{EffectKey, SPEC_REVIEW_REQUEST};
use egregore_domain::ports::LedgerStore as _;
use serde_json::Value;

type TestResult = Result<(), Box<dyn Error>>;

const ISSUE_URL: &str = "https://github.com/acme/app/issues/7";
const SPEC_FILE: &str = "docs/specs/2026-12-10-issue-7-add-the-thing.md";

/// Holds a project with one spec waiting for review, and removes it on drop, even when the test fails.
struct Project(PathBuf);

impl Project {
    fn new(name: &str, spec_table: &str) -> Result<Self, Box<dyn Error>> {
        let root = env::temp_dir().join(format!("egregore-cli-spec-pending-{name}-{}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        let project = Self(root);
        let checkout = project.0.join("app");
        fs::create_dir_all(checkout.join(".agents"))?;
        fs::write(checkout.join(".agents/egregore.toml"), format!("[spec]\nenabled = true\n{spec_table}"))?;
        fs::create_dir_all(checkout.join("docs/specs"))?;
        fs::write(checkout.join(SPEC_FILE), "1. Do the thing.\n")?;
        for args in [&["init", "--quiet"][..], &["remote", "add", "origin", "https://github.com/acme/app.git"]] {
            assert!(Command::new("git").args(args).current_dir(&checkout).status()?.success(), "git {args:?}");
        }
        fs::write(
            project.0.join("config.toml"),
            format!("[demiurge]\n\n[[projects]]\nrepo = \"acme/app\"\npath = {checkout:?}\n"),
        )?;
        let key =
            EffectKey { kind: SPEC_REVIEW_REQUEST, subject: "acme/app 7".to_owned(), event: "episode 0".to_owned() };
        SqliteLedger::open(&project.0.join("egregore.db"))?.record_effect(&key, now()?)?;
        Ok(project)
    }

    /// Returns the one spec row `egregore spec pending --format json` lists.
    fn pending_row(&self) -> Result<Value, Box<dyn Error>> {
        let output = isolated::egregore(&self.0)
            .args(["spec", "pending", "--format", "json"])
            .args(["--config".as_ref(), self.0.join("config.toml").as_path()])
            .args(["--ledger".as_ref(), self.0.join("egregore.db").as_path()])
            .env("GH_TOKEN", "token")
            .output()?;
        assert!(output.status.success(), "{output:?}");
        let listing: Value = serde_json::from_slice(&output.stdout)?;
        Ok(listing["specs"][0].clone())
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _cleanup: io::Result<()> = fs::remove_dir_all(&self.0);
    }
}

fn now() -> Result<u64, Box<dyn Error>> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn links_spec_file(row: &Value) -> bool {
    row["spec_file"].as_str().is_some_and(|path| Path::new(path).ends_with(SPEC_FILE))
}

#[test]
fn a_file_destination_links_the_spec_file_and_not_the_issue() -> TestResult {
    let project = Project::new("file", "destination = \"file\"\ndir = \"docs/specs\"\n")?;

    let row = project.pending_row()?;

    assert!(row["issue_url"].is_null(), "{row}");
    assert!(links_spec_file(&row), "{row}");
    Ok(())
}

#[test]
fn an_issue_destination_links_the_issue_and_not_a_spec_file() -> TestResult {
    let project = Project::new("issue", "destination = \"issue\"\n")?;

    let row = project.pending_row()?;

    assert_eq!(row["issue_url"], ISSUE_URL);
    assert!(row["spec_file"].is_null(), "{row}");
    Ok(())
}

#[test]
fn a_both_destination_links_the_issue_and_the_spec_file() -> TestResult {
    let project = Project::new("both", "destination = \"both\"\ndir = \"docs/specs\"\n")?;

    let row = project.pending_row()?;

    assert_eq!(row["issue_url"], ISSUE_URL);
    assert!(links_spec_file(&row), "{row}");
    Ok(())
}

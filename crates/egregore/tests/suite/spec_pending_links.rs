//! Runs `egregore spec pending --format json` and checks that waiting specs report `spec_id` and `revision` from
//! `egregore.db` and leave `issue_url` null.

use crate::isolated;
use std::env;
use std::error::Error;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use egregore_divining_domain::NewSpec;
use egregore_divining_store::DiviningStore;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::daemon::work_state::WaitsOn;
use egregore_factory_rules::ports::{RepoId, StateStore as _, WaitObservation};
use serde_json::Value;

type TestResult = Result<(), Box<dyn Error>>;

/// Holds a project with one spec waiting for review, and removes it on drop, even when the test fails.
struct Project(PathBuf, String);

impl Project {
    fn new(name: &str) -> Result<Self, Box<dyn Error>> {
        let root = env::temp_dir().join(format!("egregore-cli-spec-pending-{name}-{}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        let checkout = root.join("app");
        fs::create_dir_all(checkout.join(".agents"))?;
        fs::write(checkout.join(".agents/egregore.toml"), "[spec]\nenabled = true\n")?;
        for args in [&["init", "--quiet"][..], &["remote", "add", "origin", "https://github.com/acme/app.git"]] {
            assert!(Command::new("git").args(args).current_dir(&checkout).status()?.success(), "git {args:?}");
        }
        fs::write(root.join("config.toml"), format!("[aeon]\n\n[projects.\"acme/app\"]\npath = {checkout:?}\n"))?;
        let db_path = root.join("egregore.db");
        let saved = DiviningStore::open(&db_path)?.save_spec(&NewSpec {
            repo: "acme/app".to_owned(),
            issue: "#7".to_owned(),
            episode: 0,
            commit_sha: "abc123".to_owned(),
            author_id: "servitor".to_owned(),
            body: "1. Do the thing.\n".to_owned(),
            created_at: now()?,
        })?;
        let waiting = WaitObservation {
            work: "#7".to_owned(),
            condition: "spec_with_aeon".to_owned(),
            waits_on: WaitsOn::Aeon,
            reason: "its spec waits for the aeon's review".to_owned(),
            until: None,
        };
        SqliteLedger::open(&db_path)?.observe_waits(&RepoId::parse("acme/app")?, &[waiting], now()?)?;
        Ok(Self(root, saved.id))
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

#[test]
fn pending_spec_reports_spec_id_and_revision_from_egregore_db_and_not_the_issue() -> TestResult {
    // Setup
    let project = Project::new("db-backed")?;

    // Execute
    let row = project.pending_row()?;

    // Assert
    assert!(row["issue_url"].is_null(), "{row}");
    assert_eq!(row["spec_id"].as_str(), Some(project.1.as_str()), "{row}");
    assert_eq!(row["revision"].as_u64(), Some(1), "{row}");
    assert_eq!(row["reviewer"].as_str(), Some("aeon"), "{row}");
    assert!(row["seconds_waited"].is_u64() && row["submitted_at"].is_string(), "{row}");
    Ok(())
}

#[test]
fn a_pending_spec_names_the_operator_before_it_is_on_the_board_when_only_they_approve_specs() -> TestResult {
    // Setup
    let project = Project::new("operator")?;
    fs::write(project.0.join("app/.agents/egregore.toml"), "[spec]\nenabled = true\napproval = \"operator\"\n")?;

    // Execute
    let row = project.pending_row()?;

    // Assert
    assert_eq!(row["reviewer"].as_str(), Some("operator"), "{row}");
    Ok(())
}

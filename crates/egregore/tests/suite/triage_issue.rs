//! Runs `egregore triage issue` against a fake Forgejo.

use crate::isolated;
use crate::support::factory::TestResult;
use crate::support::text;

use egregore_factory_ledger::SqliteStageStore;
use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::daemon::Stage;
use egregore_factory_rules::ports::{IssueId, RepoId, StageStore as _};
use egregore_test_support::git::TempRepo;
use egregore_test_support::http::{MockHttpServer, MockResponse};

const ISSUE: &str = r###"{"number":53,"title":"Add the flag","body":"## Open\n\n- Which name?","state":"open",
"created_at":"2026-12-13T00:00:00Z"}"###;

#[test]
fn triaging_an_issue_in_progress_prints_its_stage_exits_1_and_changes_nothing() -> TestResult {
    // Setup
    let forgejo = MockHttpServer::with_handler(|req| match req.path.as_str() {
        "/api/v1/repos/acme/app/issues/53" => MockResponse::json(200, ISSUE),
        _ => MockResponse::json(200, "[]"),
    })?;
    let project = TempRepo::new("cli-triage-issue")?;
    let manifest = format!(
        "default_branch = \"main\"\n[forge]\nkind = \"forgejo\"\nhost = \"{}\"\n[tracker]\nkind = \"forgejo\"\n\
         [classifier]\nbackend = \"none\"\n",
        forgejo.base_url()
    );
    project.write(".agents/egregore.toml", &manifest)?;
    let ledger = project.path.join("egregore.db");
    let (repo, issue) = (RepoId::parse("acme/app")?, IssueId::Forgejo(53));
    SqliteStageStore::open(&ledger)?.set_stage(&repo, &issue, Stage::InProgress)?;

    // Execute
    let output = isolated::egregore(&project.path)
        .args(["triage", "issue", "acme/app", "53", "--repo-path"])
        .arg(&project.path)
        .arg("--ledger")
        .arg(&ledger)
        .env("FORGEJO_TOKEN", "token")
        .output()?;

    // Assert
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "acme/app #53 was not judged: it is in the `in-progress` stage, not the triage stage.\n"
    );
    let requests = forgejo.requests();
    assert!(!requests.is_empty() && requests.iter().all(|req| req.method == "GET"), "{requests:?}");
    let stages = SqliteStageStore::open(&ledger)?.stages(&repo, TrackerKind::Forgejo)?;
    assert_eq!(stages.get(&issue), Some(&Stage::InProgress));
    Ok(())
}

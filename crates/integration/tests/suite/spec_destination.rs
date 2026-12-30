//! Checks that `SpecDesk` stores and revises specs in the `SpecStore` without touching the worktree or issue body.

use crate::support;
use std::error::Error;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use crate::support::TestResult;
use crate::support::spec_store::MemorySpecStore;
use crate::support::{MockServer, TempRepo, daemon_log_in, written_field};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::SpecApproval;
use egregore_factory_rules::daemon::effect::{EffectKey, EffectKind, issue_subject};
use egregore_factory_rules::ports::{
    IssueId, LedgerStore, RepoId, SpecReview, SpecReviewOutcome, SpecStore as _, SpecVerdict,
};
use egregore_factory_workflows::spec::SpecDesk;

const DESCRIPTION: &str = "# Description\n\nCount a text's characters.\n\n# Acceptance Criteria\n\n- AC1: it counts.";
const LEGACY_SPEC_DESCRIPTION: &str = "# Description\n\nCount a text's characters.\n\n# Acceptance Criteria\n\n- AC1: it counts.\n\n<details><summary>Spec</summary>\n\n<!-- egregore:spec -->\n\nLegacy AC99 plan.\n\n<!-- /egregore:spec -->\n\n</details>\n";
const DAY_ONE: u64 = 1_700_000_000; // 2023-11-14
const DAY_TWO: u64 = DAY_ONE + 86_400;

/// A project checkout with a linked worktree and a GitHub issue 21 served by a mock.
struct Desk {
    _origin: TempRepo,
    main: TempRepo,
    _worktree: PathBuf,
    github: MockServer,
    description: Arc<Mutex<String>>,
    repo: RepoId,
    issue: IssueId,
    ledger: SqliteLedger,
    specs: MemorySpecStore,
    logs: TempRepo,
}

impl Desk {
    fn new(initial_description: &str) -> Result<Self, Box<dyn Error>> {
        let origin = TempRepo::new("spec-destination-origin")?;
        origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
        let main = TempRepo::new("spec-destination")?;
        main.write("README.md", "project\n")?;
        main.write(".agents/egregore.toml", "default_branch = \"main\"\n")?;
        main.init_git_with_base("main")?;
        main.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
        main.git(&["push", "--quiet", "-u", "origin", "main"])?;
        let worktree = main.path.join(".agents/worktrees/issue-21");
        main.git(&["worktree", "add", "--quiet", &worktree.display().to_string(), "-b", "issue-21"])?;
        let description = Arc::new(Mutex::new(initial_description.to_owned()));
        let github = MockServer::github(issue_21_served_from(&description))?;
        let repo = RepoId::parse("acme/app")?;
        let issue = IssueId::GitHub(21);
        let ledger = SqliteLedger::open_in_memory()?;
        let claim =
            EffectKey { kind: EffectKind::Claim, subject: issue_subject(&repo, &issue), event: "episode 0".to_owned() };
        ledger.record_effect(&claim, DAY_ONE)?;
        Ok(Self {
            _origin: origin,
            main,
            _worktree: worktree,
            github,
            description,
            repo,
            issue,
            ledger,
            specs: MemorySpecStore::new(),
            logs: TempRepo::new("spec-destination-log")?,
        })
    }

    fn with_desk<T>(&self, run: impl FnOnce(&SpecDesk<'_>) -> Result<T, Box<dyn Error>>) -> Result<T, Box<dyn Error>> {
        let tracker = GitHubAdapter::with_urls(
            self.repo.clone(),
            &self.github.base_url,
            format!("{}/graphql", self.github.base_url),
            "tok",
        );
        let log = daemon_log_in(&self.logs.path)?;
        run(&SpecDesk {
            tracker: &tracker,
            ledger: &self.ledger,
            specs: &self.specs,
            log: &log,
            approval: SpecApproval::Aeon,
        })
    }

    fn submit(&self, spec: &str, now: u64) -> TestResult {
        self.with_desk(|desk| Ok(desk.submit(&self.repo, &self.issue, spec, "aaa111", now).map(drop)?))
    }

    fn description(&self) -> String {
        self.description.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn issue_writes(&self) -> usize {
        self.github.requests().iter().filter(|r| r.method == "PATCH").count()
    }
}

/// Serves issue 21 with the description the issue holds now, and lets a write replace it.
fn issue_21_served_from(
    description: &Arc<Mutex<String>>,
) -> impl Fn(&support::RecordedRequest) -> (u16, String) + Send + 'static {
    let served = Arc::clone(description);
    move |req| {
        let body = served.lock().unwrap_or_else(PoisonError::into_inner).clone();
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/graphql") if req.body.contains("issue(number:") => (
                200,
                serde_json::json!({ "data": { "repository": { "issue": {
                    "number": 21,
                    "title": "Count a text's characters",
                    "body": body,
                    "status": { "name": "In progress" },
                    "labels": { "nodes": [] },
                    "blockedBy": { "nodes": [] },
                    "comments": { "nodes": [] }
                } } } })
                .to_string(),
            ),
            ("GET", "/repos/acme/app/issues/21") => (200, serde_json::json!({ "body": body }).to_string()),
            ("PATCH", "/repos/acme/app/issues/21") => {
                let Some(written) = written_field(req, "/body") else { return (400, "{}".to_owned()) };
                *served.lock().unwrap_or_else(PoisonError::into_inner) = written;
                (200, "{}".to_owned())
            }
            _ => (404, "{}".to_owned()),
        }
    }
}

#[test]
fn submit_saves_revisions_in_spec_store_and_leaves_main_and_issue_untouched() -> TestResult {
    // Setup
    let desk = Desk::new(DESCRIPTION)?;

    // Execute
    desk.submit("1. Old plan.", DAY_ONE)?;
    desk.submit("1. Count `chars()`.", DAY_TWO)?;

    // Assert
    let latest = desk.specs.latest_spec(&desk.repo, &desk.issue, Some(0))?.expect("saved spec");
    assert_eq!(latest.revision, 2);
    assert_eq!(latest.body, "1. Count `chars()`.");
    assert!(!desk.main.path.join(".agents/specs").exists(), "the main checkout gets no spec file");
    assert_eq!(desk.issue_writes(), 0, "the issue is never written");
    assert_eq!(desk.description(), DESCRIPTION);
    assert!(desk.specs.spec_submitted(&desk.repo, &desk.issue, 0)?, "the submission is recorded");
    Ok(())
}

#[test]
fn a_revision_by_the_reviewer_is_approved_as_saved() -> TestResult {
    // Setup
    let desk = Desk::new(DESCRIPTION)?;
    desk.submit("1. Count bytes.", DAY_ONE)?;

    // Execute
    let revised = desk.with_desk(|d| {
        Ok(d.review_revise(&desk.repo, &desk.issue, "1. Count `chars()`, per AC1.", "aeon", DAY_TWO)?)
    })?;

    // Assert
    assert_eq!(revised.outcome, SpecReviewOutcome::Revised);
    assert!(revised.check.missing_criteria.is_empty(), "the revision mentions AC1: {:?}", revised.check);
    let latest = desk.specs.latest_spec(&desk.repo, &desk.issue, Some(0))?.expect("revised spec");
    assert_eq!(latest.revision, 2);
    assert_eq!(latest.body, "1. Count `chars()`, per AC1.");
    let SpecReview::Ruled(ruling) = desk.specs.spec_review(&latest)? else { return Err("no ruling".into()) };
    assert_eq!((ruling.verdict, ruling.by.as_str()), (SpecVerdict::Approved, "aeon"));
    assert_eq!(desk.issue_writes(), 0, "revisions never reach the issue");
    Ok(())
}

#[test]
fn an_approved_spec_takes_no_new_revision_and_a_denied_one_does() -> TestResult {
    // Setup
    let desk = Desk::new(DESCRIPTION)?;
    desk.submit("1. Count bytes.", DAY_ONE)?;

    // Execute
    desk.with_desk(|d| Ok(d.review_deny(&desk.repo, &desk.issue, "AC1 counts characters.", "aeon", DAY_ONE)?))?;
    desk.submit("1. Count `chars()`, per AC1.", DAY_TWO)?;
    let approved = desk.with_desk(|d| Ok(d.review_approve(&desk.repo, &desk.issue, "aeon", DAY_TWO)?))?;
    let after_approval = desk.submit("1. Count words.", DAY_TWO).expect_err("the spec is settled").to_string();

    // Assert
    assert_eq!(approved.outcome, SpecReviewOutcome::Approved);
    assert_eq!(approved.check.acceptance_criteria, ["AC1"]);
    assert!(after_approval.contains("aeon already approved the spec for acme/app #21"), "{after_approval}");
    assert_eq!(desk.specs.latest_spec(&desk.repo, &desk.issue, Some(0))?.map(|spec| spec.revision), Some(2));
    Ok(())
}

#[test]
fn legacy_spec_in_issue_description_is_never_read_by_review_approve_and_stays_untouched() -> TestResult {
    // Setup
    let desk = Desk::new(LEGACY_SPEC_DESCRIPTION)?;

    // Execute / Assert: without a stored spec, review_approve refuses rather than reading the issue body.
    let missing = desk
        .with_desk(|d| Ok(d.review_approve(&desk.repo, &desk.issue, "aeon", DAY_ONE)))?
        .expect_err("no stored spec");
    assert!(missing.to_string().contains("has no submitted spec"), "{missing}");

    // Saving and revising a spec leaves the legacy description block untouched.
    desk.submit("1. Stored AC1 plan.", DAY_ONE)?;
    let revised =
        desk.with_desk(|d| Ok(d.review_revise(&desk.repo, &desk.issue, "1. Revised AC1 plan.", "aeon", DAY_TWO)?))?;
    assert_eq!(revised.check.acceptance_criteria, ["AC1"], "legacy AC99 must be ignored");
    assert_eq!(desk.issue_writes(), 0);
    assert_eq!(desk.description(), LEGACY_SPEC_DESCRIPTION);
    Ok(())
}

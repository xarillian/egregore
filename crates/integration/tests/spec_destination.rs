//! Checks where `egregore spec submit` and `egregore spec review` put a spec when a project keeps it in a file.

mod support;

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use egregore_adapters::git::main_checkout_root;
use egregore_adapters::github::GitHubAdapter;
use egregore_adapters::ledger::SqliteLedger;
use egregore_domain::config::SpecDestination;
use egregore_domain::daemon::effect::{CLAIM, EffectKey, issue_subject};
use egregore_domain::ports::{IssueId, LedgerStore, RepoId, SpecReviewOutcome};
use egregore_engine::spec::SpecDesk;
use support::{MockServer, TempRepo, daemon_log_in, written_field};

const DESCRIPTION: &str = "# Description\n\nCount a text's characters.\n\n# Acceptance Criteria\n\n- AC1: it counts.";
const DAY_ONE: u64 = 1_700_000_000; // 2023-11-14
const DAY_TWO: u64 = DAY_ONE + 86_400;

type TestResult = Result<(), Box<dyn Error>>;

/// A project checkout with a linked worktree, as a spec agent works in, and a GitHub issue 21 served by a mock.
struct Desk {
    main: TempRepo,
    worktree: PathBuf,
    github: MockServer,
    description: Arc<Mutex<String>>,
    repo: RepoId,
    issue: IssueId,
    ledger: SqliteLedger,
    logs: TempRepo,
}

impl Desk {
    fn new() -> Result<Self, Box<dyn Error>> {
        let main = TempRepo::new("spec-destination")?;
        main.write("README.md", "project\n")?;
        main.init_git_with_base("main")?;
        let worktree = main.path.join(".agents/worktrees/issue-21");
        main.git(&["worktree", "add", "--quiet", &worktree.display().to_string(), "-b", "issue-21"])?;
        let description = Arc::new(Mutex::new(DESCRIPTION.to_owned()));
        let github = MockServer::github(issue_21_served_from(&description))?;
        let repo = RepoId::parse("acme/app")?;
        let issue = IssueId::GitHub(21);
        let ledger = SqliteLedger::open_in_memory()?;
        let claim = EffectKey { kind: CLAIM, subject: issue_subject(&repo, &issue), event: "episode 0".to_owned() };
        ledger.record_effect(&claim, DAY_ONE)?;
        Ok(Self {
            main,
            worktree,
            github,
            description,
            repo,
            issue,
            ledger,
            logs: TempRepo::new("spec-destination-log")?,
        })
    }

    /// Runs `run` with a desk built the way the CLI builds one inside the worktree: its checkout is the main one the
    /// worktree belongs to.
    fn with_desk<T>(
        &self,
        destination: &SpecDestination,
        run: impl FnOnce(&SpecDesk<'_>) -> Result<T, Box<dyn Error>>,
    ) -> Result<T, Box<dyn Error>> {
        let tracker = GitHubAdapter::with_urls(
            self.repo.clone(),
            &self.github.base_url,
            format!("{}/graphql", self.github.base_url),
            "tok",
        );
        let log = daemon_log_in(&self.logs.path)?;
        let checkout = main_checkout_root(&self.worktree)?;
        run(&SpecDesk { tracker: &tracker, ledger: &self.ledger, log: &log, destination, checkout: &checkout })
    }

    fn submit(&self, destination: &SpecDestination, spec: &str, now: u64) -> TestResult {
        self.with_desk(destination, |desk| Ok(desk.submit(&self.repo, &self.issue, spec, "aaa111", now).map(drop)?))
    }

    fn spec_files(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let Ok(entries) = fs::read_dir(self.main.path.join("docs/specs")) else { return Ok(Vec::new()) };
        let mut names = Vec::new();
        for entry in entries {
            names.push(entry?.file_name().to_string_lossy().into_owned());
        }
        names.sort();
        Ok(names)
    }

    fn spec_file(&self, name: &str) -> Result<String, Box<dyn Error>> {
        Ok(fs::read_to_string(self.main.path.join("docs/specs").join(name))?)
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

fn file_in_docs() -> SpecDestination {
    SpecDestination::File { dir: Path::new("docs/specs").to_path_buf() }
}

fn both_in_docs() -> SpecDestination {
    SpecDestination::Both { dir: Path::new("docs/specs").to_path_buf() }
}

#[test]
fn a_file_spec_lands_uncommitted_in_the_main_checkout_not_the_worktree_and_resubmitting_rewrites_it() -> TestResult {
    let desk = Desk::new()?;

    desk.submit(&file_in_docs(), "1. Old plan.", DAY_ONE)?;
    desk.submit(&file_in_docs(), "1. Count `chars()`.", DAY_TWO)?;

    let files = desk.spec_files()?;
    assert_eq!(files, ["2023-11-14-issue-21-count-a-texts-characters.md"], "one file, named for the first day");
    assert_eq!(desk.spec_file(&files[0])?, "1. Count `chars()`.\n");
    assert!(!desk.worktree.join("docs").exists(), "the worktree gets no spec file");
    assert_eq!(desk.main.git(&["status", "--porcelain", "--", "docs"])?.trim(), "?? docs/");
    assert_eq!(desk.issue_writes(), 0, "the issue is never written");
    assert_eq!(desk.description(), DESCRIPTION);
    assert!(desk.ledger.spec_submitted(&desk.repo, &desk.issue, 0)?, "the submission is recorded");
    Ok(())
}

#[test]
fn a_revised_file_spec_replaces_the_file_and_an_approval_reads_the_spec_from_it() -> TestResult {
    let desk = Desk::new()?;
    desk.submit(&file_in_docs(), "1. Count bytes.", DAY_ONE)?;

    let revised = desk.with_desk(&file_in_docs(), |d| {
        Ok(d.review_revise(&desk.repo, &desk.issue, "1. Count `chars()`, per AC1.", DAY_TWO)?)
    })?;

    assert_eq!(revised.outcome, SpecReviewOutcome::Revised);
    assert!(revised.check.missing_criteria.is_empty(), "the revision mentions AC1: {:?}", revised.check);
    let files = desk.spec_files()?;
    assert_eq!(files.len(), 1, "revising adds no second file");
    assert_eq!(desk.spec_file(&files[0])?, "1. Count `chars()`, per AC1.\n");
    assert_eq!(desk.issue_writes(), 0, "the revision never reaches the issue");
    Ok(())
}

#[test]
fn approving_a_file_spec_finds_it_in_the_file_and_one_never_submitted_is_refused() -> TestResult {
    let desk = Desk::new()?;
    let refused = desk.with_desk(&file_in_docs(), |d| Ok(d.review_approve(&desk.repo, &desk.issue, DAY_ONE)?));
    assert!(refused.is_err_and(|err| err.to_string().contains("has no submitted spec")));
    desk.submit(&file_in_docs(), "1. Count AC1.", DAY_ONE)?;

    let approved = desk.with_desk(&file_in_docs(), |d| Ok(d.review_approve(&desk.repo, &desk.issue, DAY_TWO)?))?;

    assert_eq!(approved.outcome, SpecReviewOutcome::Approved);
    assert_eq!(approved.check.acceptance_criteria, ["AC1"], "the alignment check ran on the file's spec");
    Ok(())
}

#[test]
fn a_both_spec_lands_in_the_issue_and_the_file_and_a_revision_replaces_both() -> TestResult {
    let desk = Desk::new()?;

    desk.submit(&both_in_docs(), "1. Count bytes.", DAY_ONE)?;
    desk.with_desk(&both_in_docs(), |d| {
        Ok(d.review_revise(&desk.repo, &desk.issue, "1. Count `chars()`.", DAY_TWO).map(drop)?)
    })?;

    let files = desk.spec_files()?;
    assert_eq!(files, ["2023-11-14-issue-21-count-a-texts-characters.md"]);
    assert_eq!(desk.spec_file(&files[0])?, "1. Count `chars()`.\n");
    let description = desk.description();
    assert!(description.starts_with(DESCRIPTION), "{description}");
    assert!(description.contains("1. Count `chars()`."), "{description}");
    assert!(!description.contains("Count bytes"), "{description}");
    Ok(())
}

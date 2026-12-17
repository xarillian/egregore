//! Checks where `egregore spec submit` and `egregore spec review` write and read specs inside the issue's worktree,
//! and verifies git-ignore cleanliness, `run_stop` stability, and clean worktree removal.

mod support;

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use egregore_domain::config::DEFAULT_SPEC_DIR;
use egregore_domain::daemon::effect::{CLAIM, EffectKey, issue_subject};
use egregore_domain::hooks::HookVerdict;
use egregore_domain::ports::{IssueId, LedgerStore, RepoId, SpecReviewOutcome, WorktreeManager as _};
use egregore_engine::hooks::run_stop;
use egregore_engine::spec::SpecDesk;
use egregore_forge::github::GitHubAdapter;
use egregore_ledger::SqliteLedger;
use egregore_runtime::worktree::LocalWorktreeManager;
use support::{MockServer, TempRepo, daemon_log_in, written_field};

const DESCRIPTION: &str = "# Description\n\nCount a text's characters.\n\n# Acceptance Criteria\n\n- AC1: it counts.";
const LEGACY_SPEC_DESCRIPTION: &str = "# Description\n\nCount a text's characters.\n\n# Acceptance Criteria\n\n- AC1: it counts.\n\n<details><summary>Spec</summary>\n\n<!-- egregore:spec -->\n\nLegacy AC99 plan.\n\n<!-- /egregore:spec -->\n\n</details>\n";
const DAY_ONE: u64 = 1_700_000_000; // 2023-11-14
const DAY_TWO: u64 = DAY_ONE + 86_400;

type TestResult = Result<(), Box<dyn Error>>;

/// A project checkout with a linked worktree, as a spec agent works in, and a GitHub issue 21 served by a mock.
struct Desk {
    _origin: TempRepo,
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
    fn new(gitignore: Option<&str>, initial_description: &str) -> Result<Self, Box<dyn Error>> {
        let origin = TempRepo::new("spec-destination-origin")?;
        origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
        let main = TempRepo::new("spec-destination")?;
        main.write("README.md", "project\n")?;
        main.write(
            ".agents/egregore.toml",
            "default_branch = \"main\"\nverify_cmd = [\"sh\", \"-c\", \"test ! -f verify_ran && touch verify_ran\"]\n",
        )?;
        if let Some(ignore) = gitignore {
            main.write(".gitignore", ignore)?;
        }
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
        let claim = EffectKey { kind: CLAIM, subject: issue_subject(&repo, &issue), event: "episode 0".to_owned() };
        ledger.record_effect(&claim, DAY_ONE)?;
        Ok(Self {
            _origin: origin,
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

    fn with_desk<T>(
        &self,
        spec_dir: &Path,
        run: impl FnOnce(&SpecDesk<'_>) -> Result<T, Box<dyn Error>>,
    ) -> Result<T, Box<dyn Error>> {
        let tracker = GitHubAdapter::with_urls(
            self.repo.clone(),
            &self.github.base_url,
            format!("{}/graphql", self.github.base_url),
            "tok",
        );
        let log = daemon_log_in(&self.logs.path)?;
        run(&SpecDesk { tracker: &tracker, ledger: &self.ledger, log: &log, spec_dir, worktree: &self.worktree })
    }

    fn submit(&self, spec_dir: &Path, spec: &str, now: u64) -> TestResult {
        self.with_desk(spec_dir, |desk| Ok(desk.submit(&self.repo, &self.issue, spec, "aaa111", now).map(drop)?))
    }

    fn spec_files(&self, spec_dir: &Path) -> Result<Vec<String>, Box<dyn Error>> {
        let Ok(entries) = fs::read_dir(self.worktree.join(spec_dir)) else { return Ok(Vec::new()) };
        let mut names = Vec::new();
        for entry in entries {
            names.push(entry?.file_name().to_string_lossy().into_owned());
        }
        names.sort();
        Ok(names)
    }

    fn spec_file(&self, spec_dir: &Path, name: &str) -> Result<String, Box<dyn Error>> {
        Ok(fs::read_to_string(self.worktree.join(spec_dir).join(name))?)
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
fn submit_writes_to_the_worktree_leaves_main_and_issue_untouched_and_rewrites_on_resubmit() -> TestResult {
    let desk = Desk::new(Some(".agents/specs/\n"), DESCRIPTION)?;
    let default_dir = Path::new(DEFAULT_SPEC_DIR);

    desk.submit(default_dir, "1. Old plan.", DAY_ONE)?;
    desk.submit(default_dir, "1. Count `chars()`.", DAY_TWO)?;

    let files = desk.spec_files(default_dir)?;
    assert_eq!(files, ["2023-11-14-issue-21-count-a-texts-characters.md"], "one file, named for the first day");
    assert_eq!(desk.spec_file(default_dir, &files[0])?, "1. Count `chars()`.\n");
    assert!(!desk.main.path.join(".agents/specs").exists(), "the main checkout gets no spec file");
    assert_eq!(desk.issue_writes(), 0, "the issue is never written");
    assert_eq!(desk.description(), DESCRIPTION);
    assert!(desk.ledger.spec_submitted(&desk.repo, &desk.issue, 0)?, "the submission is recorded");
    Ok(())
}

#[test]
fn submit_refuses_when_the_worktree_does_not_exist_and_creates_no_directory() -> TestResult {
    let desk = Desk::new(None, DESCRIPTION)?;
    let missing_worktree = desk.main.path.join(".agents/worktrees/issue-999");

    let tracker = GitHubAdapter::with_urls(
        desk.repo.clone(),
        &desk.github.base_url,
        format!("{}/graphql", desk.github.base_url),
        "tok",
    );
    let log = daemon_log_in(&desk.logs.path)?;
    let spec_desk = SpecDesk {
        tracker: &tracker,
        ledger: &desk.ledger,
        log: &log,
        spec_dir: Path::new(DEFAULT_SPEC_DIR),
        worktree: &missing_worktree,
    };

    let err = spec_desk.submit(&desk.repo, &desk.issue, "1. Plan.", "aaa111", DAY_ONE).expect_err("missing worktree");

    assert!(err.to_string().contains("no worktree exists"), "{err}");
    assert!(!missing_worktree.exists(), "must not create an orphan worktree directory");
    Ok(())
}

#[test]
fn review_revise_replaces_the_worktree_file_and_approve_reads_from_it() -> TestResult {
    let desk = Desk::new(Some(".agents/specs/\n"), DESCRIPTION)?;
    let custom_dir = Path::new("docs/specs");
    desk.submit(custom_dir, "1. Count bytes.", DAY_ONE)?;

    let revised = desk.with_desk(custom_dir, |d| {
        Ok(d.review_revise(&desk.repo, &desk.issue, "1. Count `chars()`, per AC1.", DAY_TWO)?)
    })?;
    let approved = desk.with_desk(custom_dir, |d| Ok(d.review_approve(&desk.repo, &desk.issue, DAY_TWO)?))?;

    assert_eq!(revised.outcome, SpecReviewOutcome::Revised);
    assert!(revised.check.missing_criteria.is_empty(), "the revision mentions AC1: {:?}", revised.check);
    assert_eq!(approved.outcome, SpecReviewOutcome::Approved);
    assert_eq!(approved.check.acceptance_criteria, ["AC1"]);
    let files = desk.spec_files(custom_dir)?;
    assert_eq!(files.len(), 1, "revising adds no second file");
    assert_eq!(desk.spec_file(custom_dir, &files[0])?, "1. Count `chars()`, per AC1.\n");
    assert_eq!(desk.issue_writes(), 0, "revisions never reach the issue");
    Ok(())
}

#[test]
fn legacy_spec_in_issue_description_is_never_read_by_review_approve_and_stays_untouched() -> TestResult {
    let desk = Desk::new(Some(".agents/specs/\n"), LEGACY_SPEC_DESCRIPTION)?;
    let default_dir = Path::new(DEFAULT_SPEC_DIR);
    let tracker = GitHubAdapter::with_urls(
        desk.repo.clone(),
        &desk.github.base_url,
        format!("{}/graphql", desk.github.base_url),
        "tok",
    );
    let log = daemon_log_in(&desk.logs.path)?;
    let spec_desk = SpecDesk {
        tracker: &tracker,
        ledger: &desk.ledger,
        log: &log,
        spec_dir: default_dir,
        worktree: &desk.worktree,
    };

    // Record a submission without a worktree file: review_approve must refuse rather than reading the issue body.
    desk.ledger.record_spec_submission(&egregore_domain::ports::SpecSubmission {
        repo: desk.repo.clone(),
        issue: desk.issue.clone(),
        episode: 0,
        commit: "aaa111".to_owned(),
    })?;
    let missing = spec_desk.review_approve(&desk.repo, &desk.issue, DAY_ONE).expect_err("no worktree file");
    assert!(missing.to_string().contains("has no spec file in"), "{missing}");

    // Writing and revising a worktree spec leaves the legacy description block untouched.
    spec_desk.submit(&desk.repo, &desk.issue, "1. Worktree AC1 plan.", "aaa111", DAY_ONE)?;
    let revised = spec_desk.review_revise(&desk.repo, &desk.issue, "1. Revised worktree AC1 plan.", DAY_TWO)?;
    assert_eq!(revised.check.acceptance_criteria, ["AC1"], "legacy AC99 must be ignored");
    assert_eq!(desk.issue_writes(), 0);
    assert_eq!(desk.description(), LEGACY_SPEC_DESCRIPTION);
    Ok(())
}

#[test]
fn worktree_spec_is_ignored_keeps_run_stop_clean_and_removes_worktree_without_force() -> TestResult {
    for (name, gitignore, spec_dir, expected_exclude) in [
        ("with-gitignore", Some(".agents/specs/\n"), Path::new(DEFAULT_SPEC_DIR), None),
        ("without-gitignore", None, Path::new("docs/specs"), Some("/docs/specs/")),
    ] {
        let desk = Desk::new(gitignore, DESCRIPTION)?;

        desk.submit(spec_dir, "1. Count AC1.", DAY_ONE)?;

        let exclude_text = match fs::read_to_string(desk.main.path.join(".git/info/exclude")) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(err) => return Err(err.into()),
        };
        match expected_exclude {
            None => assert!(!exclude_text.contains("/.agents/specs/"), "{name}: {exclude_text}"),
            Some(pattern) => assert!(exclude_text.lines().any(|l| l == pattern), "{name}: {exclude_text}"),
        }

        // Clean worktree: git status and LocalWorktreeManager::is_dirty stay clean.
        assert!(!LocalWorktreeManager.is_dirty(&desk.worktree)?, "{name}: worktree must stay clean");
        // Clean worktree must pass run_stop without executing verify_cmd.
        assert_eq!(run_stop(&desk.worktree)?, HookVerdict::Allow, "{name}: run_stop must skip clean worktree");
        assert!(!desk.worktree.join("verify_ran").exists(), "{name}: verify_cmd must not run on clean worktree");

        // Make a real committed change so run_stop hashes the worktree and runs verify_cmd once.
        fs::write(desk.worktree.join("README.md"), "changed\n")?;
        let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        let commit_status = std::process::Command::new("git")
            .args(identity)
            .args(["commit", "-am", "change"])
            .current_dir(&desk.worktree)
            .status()?;
        assert!(commit_status.success(), "{name}: git commit");
        assert_eq!(run_stop(&desk.worktree)?, HookVerdict::Allow, "{name}: first run_stop on committed change");
        assert!(desk.worktree.join("verify_ran").exists(), "{name}: verify_cmd ran once");
        fs::remove_file(desk.worktree.join("verify_ran"))?;

        // Revising the spec file must not change the worktree hash (verify_cmd would fail if re-run).
        desk.with_desk(spec_dir, |d| {
            Ok(d.review_revise(&desk.repo, &desk.issue, "1. Revised AC1.", DAY_TWO).map(drop)?)
        })?;
        assert!(!LocalWorktreeManager.is_dirty(&desk.worktree)?, "{name}: revised spec must stay ignored");
        assert_eq!(run_stop(&desk.worktree)?, HookVerdict::Allow, "{name}: revised spec must not bust run_stop cache");
        assert!(!desk.worktree.join("verify_ran").exists(), "{name}: verify_cmd must stay cached");
        LocalWorktreeManager.remove_worktree(&desk.main.path, &desk.worktree, "issue-21")?;
        assert!(!desk.worktree.exists(), "{name}: worktree removed cleanly");
    }
    Ok(())
}

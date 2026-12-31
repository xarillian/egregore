//! `egregore review` and the check of `egregore pr open`, run as sandboxed servitors run them: with only their board socket
//! and, for the pull request, a forge token. A real daemon keeps the reviews in its own database.

use std::fs;
use std::path::Path;
use std::process::Output;

use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::adversarial_review::{
    AgentModel, ChangeReview, ClaimedChange, FindingAnswer, ReviewId, ReviewState,
};
use egregore_factory_rules::ports::{ChangeReviewStore as _, IssueId, RepoId, UnreportedEnd};
use egregore_test_support::http::{MockHttpServer, MockResponse, RecordedRequest};

use crate::isolated;
use crate::support::factory::{Factory, TestResult, answer_as_gitlab, git, text};

const BODY: &str = "Closes #7\n\n# Description\nAdd a flag.\n\n## Divergences\nNone.\n\n# Testing\n## Suite\nRan.\n## \
                    Benchmarks\nNot applicable.\n\n# Reversion\nRevert merge commit.\n\n# Detail Log\n# Detail\nMore.\n# \
                    Changelog\n- A file.\n";
const REPORT: &str =
    "## The empty flag panics\n\n`lib.rs:7` unwraps it.\n\n## The help is missing\n\nSee `cli.rs:3`.\n";

/// Answers as [`answer_as_gitlab`] does, and opens merge request 5.
fn answer(request: &RecordedRequest) -> MockResponse {
    if request.method == "POST" && request.path.ends_with("/merge_requests") {
        return MockResponse::json(201, r#"{"iid":5,"web_url":"https://gitlab.com/acme/app/-/merge_requests/5"}"#);
    }
    answer_as_gitlab(request)
}

/// The implementing agent of acme/app #7 and the reviewers of its change.
struct Change {
    factory: Factory,
}

impl Change {
    /// Launches the implementing agent in a project with `table` as its `[adversarial_review]`.
    fn start(label: &str, table: &str) -> TestResult<Self> {
        let factory = Factory::start_with(label, MockHttpServer::with_handler(answer)?, |_| String::new())?;
        let manifest = factory.root.join("app/.agents/egregore.toml");
        let settings = fs::read_to_string(&manifest)?;
        fs::write(&manifest, format!("{settings}[adversarial_review]\n{table}"))?;
        fs::write(factory.root.join("sandbox/body.md"), BODY)?;
        fs::write(factory.root.join("sandbox/report.md"), REPORT)?;
        let app = factory.root.join("app");
        fs::write(app.join(".git/info/exclude"), ".agents/\n")?;
        fs::create_dir(factory.root.join("wt/.agents"))?;
        fs::copy(&manifest, factory.root.join("wt/.agents/egregore.toml"))?;
        git(&app, &["clone", "--quiet", "--branch", "egregore/issue-7", ".", "../copy"])?;
        git(&factory.root.join("copy"), &["remote", "set-url", "origin", "https://gitlab.com/acme/app.git"])?;
        factory.assign("implement", "wt")?;
        Ok(Self { factory })
    }

    fn as_author(&self, args: &[&str]) -> TestResult<Output> {
        self.factory.assign("implement", "wt")?;
        self.factory.servitor("wt", args)
    }

    /// Runs egregore as the reviewer does, in its copy of the change.
    fn as_reviewer(&self, args: &[&str]) -> TestResult<Output> {
        self.factory.assign("review", "copy")?;
        self.factory.servitor("copy", args)
    }

    fn open_pull_request(&self) -> TestResult<Output> {
        self.open_pull_request_in("acme/app", &self.factory.socket())
    }

    /// Opens the pull request in `repo`, and asks the daemon at `socket` about its reviews.
    fn open_pull_request_in(&self, repo: &str, socket: &Path) -> TestResult<Output> {
        self.factory.assign("implement", "wt")?;
        let args = ["pr", "open", repo, "--title", "Add a flag", "--body-file", "../sandbox/body.md", "--head"];
        let output = isolated::egregore(&self.factory.root.join("forge-home"))
            .args(args)
            .arg("egregore/issue-7")
            .current_dir(self.factory.root.join("wt"))
            .env("GITLAB_TOKEN", "token")
            .env("EGREGORE_BOARD_SOCKET", socket)
            .output()?;
        Ok(output)
    }

    /// Returns the bodies of the pull requests that opened.
    fn opened(&self) -> TestResult<Vec<String>> {
        let writes = self.factory.writes();
        let opened = writes.iter().filter(|write| write.path.ends_with("/merge_requests"));
        let mut bodies = Vec::new();
        for write in opened {
            let sent: serde_json::Value = serde_json::from_str(&write.body)?;
            bodies.push(sent["description"].as_str().unwrap_or_default().to_owned());
        }
        Ok(bodies)
    }

    fn id(number: u32) -> TestResult<ReviewId> {
        let change = ClaimedChange { repo: RepoId::parse("acme/app")?, issue: IssueId::GitLab(7), episode: 0 };
        Ok(ReviewId { change, number })
    }

    fn ledger(&self) -> TestResult<SqliteLedger> {
        Ok(SqliteLedger::open(&self.factory.db())?)
    }

    fn reviews(&self) -> TestResult<Vec<ChangeReview>> {
        Ok(self.ledger()?.reviews_of(&Self::id(1)?.change)?)
    }

    /// Starts the reviewer of review `number`, as a pass of the daemon does.
    fn start_reviewer(&self, number: u32) -> TestResult {
        let reviewer = AgentModel { harness: "antigravity".to_owned(), model: Some("gemini-pro".to_owned()) };
        Ok(self.ledger()?.record_reviewer_start(&Self::id(number)?, &reviewer, "t1", 10)?)
    }

    /// Requests review `number` and has its reviewer submit `report`, a file or `--no-findings`.
    fn review(&self, number: u32, report: &[&str]) -> TestResult {
        let requested = self.as_author(&["review", "request", "7"])?;
        assert!(requested.status.success(), "{}", text(&requested));
        self.start_reviewer(number)?;
        let submitted = self.as_reviewer(&[&["review", "submit", "7"], report].concat())?;
        assert!(submitted.status.success(), "{}", text(&submitted));
        Ok(())
    }

    fn answer_finding(&self, finding: &str, decision: &[&str]) -> TestResult<Output> {
        self.as_author(&[&["review", "answer", "7", "--finding", finding], decision].concat())
    }
}

const WITH_FINDINGS: [&str; 2] = ["--file", "../sandbox/report.md"];

#[test]
fn a_pull_request_opens_only_after_the_last_review_or_a_report_without_findings() -> TestResult {
    for last in [&WITH_FINDINGS[..], &["--no-findings"]] {
        // Setup
        let change = Change::start("review-gate", "enabled = true\nreviews = 2\n")?;
        let mut refusals = Vec::new();

        // Execute
        refusals.push((change.open_pull_request()?, "review 1 was not requested"));
        assert!(change.as_author(&["review", "request", "7"])?.status.success());
        refusals.push((change.open_pull_request()?, "review 1 has no report"));
        change.start_reviewer(1)?;
        refusals.push((change.open_pull_request()?, "review 1 has no report"));
        assert!(change.as_reviewer(&[&["review", "submit", "7"], &WITH_FINDINGS[..]].concat())?.status.success());
        refusals.push((change.open_pull_request()?, "these findings have no answer: 1.1, 1.2"));
        change.answer_finding("1.1", &["--acted-on"])?;
        refusals.push((change.open_pull_request()?, "these findings have no answer: 1.2"));
        change.answer_finding("1.2", &["--acted-on"])?;
        refusals.push((change.open_pull_request()?, "review 2 was not requested"));
        change.review(2, last)?;
        if last == WITH_FINDINGS {
            refusals.push((change.open_pull_request()?, "these findings have no answer: 2.1, 2.2"));
            change.answer_finding("2.1", &["--acted-on"])?;
            change.answer_finding("2.2", &["--acted-on"])?;
        }
        let while_refused = change.opened()?.len();
        let opened = change.open_pull_request()?;

        // Assert
        for (refused, why) in refusals {
            assert!(!refused.status.success() && text(&refused).contains(why), "{why}: {}", text(&refused));
        }
        assert_eq!(while_refused, 0);
        assert!(opened.status.success(), "{}", text(&opened));
        let bodies = change.opened()?;
        assert!(matches!(bodies.as_slice(), [body] if !body.contains("Adversarial review")), "{bodies:?}");
    }
    Ok(())
}

#[test]
fn another_letter_case_of_the_repository_does_not_open_the_pull_request_without_a_review() -> TestResult {
    // Setup
    let change = Change::start("review-case", "enabled = true\n")?;

    // Execute
    let refused = change.open_pull_request_in("Acme/App", &change.factory.socket())?;

    // Assert
    assert!(!refused.status.success() && text(&refused).contains("review 1 was not requested"), "{}", text(&refused));
    assert!(change.opened()?.is_empty());
    Ok(())
}

#[test]
fn without_a_daemon_a_pull_request_opens_only_in_a_project_with_the_step_off() -> TestResult {
    let opens_with = |enabled: &str| -> TestResult<(bool, String)> {
        // Setup
        let change = Change::start("review-no-daemon", &format!("enabled = {enabled}\n"))?;

        // Execute
        let output = change.open_pull_request_in("acme/app", Path::new("/nowhere/board.sock"))?;
        Ok((!change.opened()?.is_empty(), text(&output)))
    };

    // Assert
    let (on, off) = (opens_with("true")?, opens_with("false")?);
    assert!(!on.0 && on.1.contains("whether the reviews of this change have ended"), "{}", on.1);
    assert!(off.0, "{}", off.1);
    Ok(())
}

#[test]
fn with_the_step_off_the_pull_request_is_unchanged_and_no_review_can_be_requested() -> TestResult {
    // Setup
    let change = Change::start("review-off", "enabled = false\n")?;

    // Execute
    let requested = change.as_author(&["review", "request", "7"])?;
    let opened = change.open_pull_request()?;

    // Assert
    assert!(!requested.status.success() && text(&requested).contains("no adversarial review"), "{}", text(&requested));
    assert!(opened.status.success(), "{}", text(&opened));
    let bodies = change.opened()?;
    assert!(matches!(bodies.as_slice(), [body] if body.starts_with(BODY.trim_end())), "{bodies:?}");
    assert!(!bodies[0].contains("Adversarial review"), "{bodies:?}");
    assert_eq!(change.reviews()?, []);
    Ok(())
}

#[test]
fn the_pull_request_names_each_declined_finding_with_its_reason() -> TestResult {
    // Setup
    let change = Change::start("review-declined", "enabled = true\n")?;
    change.review(1, &WITH_FINDINGS)?;

    // Execute
    let first = change.answer_finding("1.1", &["--declined", "The parser refuses an empty flag."])?;
    let last = change.answer_finding("1.2", &["--acted-on"])?;
    let opened = change.open_pull_request()?;

    // Assert
    assert!(text(&first).contains("Answer the rest too: 1.2."), "{}", text(&first));
    assert!(text(&last).contains("Every finding has an answer now, so rerun"), "{}", text(&last));
    assert!(opened.status.success(), "{}", text(&opened));
    let bodies = change.opened()?;
    let line = "## Adversarial review\n\n- Declined 1.1, \"The empty flag panics\", found by antigravity/gemini-pro: The \
                parser refuses an empty flag.";
    assert!(matches!(bodies.as_slice(), [body] if body.contains(line) && !body.contains("1.2")), "{bodies:?}");
    Ok(())
}

#[test]
fn a_finding_without_an_answer_keeps_the_pull_request_closed() -> TestResult {
    // Setup
    let change = Change::start("review-unanswered", "enabled = true\n")?;
    change.review(1, &WITH_FINDINGS)?;
    let refused_answers = [
        ("1.9", vec!["--acted-on"], "have no finding 1.9"),
        ("1.1", vec!["--declined", "  "], "--declined needs a reason"),
        ("1.1", vec!["--declined", "Ask @octocat."], "write the name without its `@`"),
        ("1.1", vec!["--declined", "This fixes #12."], "without the closing keyword"),
    ];

    // Execute
    let answers: Vec<Output> = refused_answers
        .iter()
        .map(|(finding, decision, _)| change.answer_finding(finding, decision))
        .collect::<TestResult<_>>()?;
    let opened = change.open_pull_request()?;

    // Assert
    for (answer, (.., why)) in answers.iter().zip(&refused_answers) {
        assert!(!answer.status.success() && text(answer).contains(why), "{why}: {}", text(answer));
    }
    assert!(!opened.status.success() && text(&opened).contains("no answer: 1.1, 1.2"), "{}", text(&opened));
    assert_eq!(change.opened()?.len(), 0);
    Ok(())
}

#[test]
fn a_skip_ends_every_later_review_and_the_pull_request_says_that_nobody_reviewed_the_change() -> TestResult {
    for reports in [0, 1] {
        // Setup
        let change = Change::start("review-skip", "enabled = true\nreviews = 3\n")?;
        if reports == 1 {
            change.review(1, &WITH_FINDINGS)?;
            change.answer_finding("1.1", &["--acted-on"])?;
            change.answer_finding("1.2", &["--acted-on"])?;
        }
        assert!(change.as_author(&["review", "request", "7"])?.status.success());
        change.start_reviewer(reports + 1)?;
        change.ledger()?.end_review(&Change::id(reports + 1)?, UnreportedEnd::Skipped, 20)?;

        // Execute
        let late = change.as_reviewer(&["review", "submit", "7", "--no-findings"])?;
        let requested = change.as_author(&["review", "request", "7"])?;
        let opened = change.open_pull_request()?;

        // Assert
        assert!(!late.status.success() && text(&late).contains("is no longer open"), "{}", text(&late));
        assert!(!requested.status.success() && text(&requested).contains("reviews have ended"), "{}", text(&requested));
        assert!(opened.status.success(), "{}", text(&opened));
        let commit = git(&change.factory.root.join("wt"), &["rev-parse", "HEAD"])?;
        let said = if reports == 0 {
            "The operator skipped this review. No other agent reviewed this change.".to_owned()
        } else {
            format!("The operator skipped review 2 and every later one. Review 1 covered commit `{commit}`.")
        };
        let bodies = change.opened()?;
        assert!(matches!(bodies.as_slice(), [body] if body.contains(&said)), "{said}: {bodies:?}");
    }
    Ok(())
}

#[test]
fn a_review_covers_the_committed_work_of_a_change_and_only_one_is_open_at_a_time() -> TestResult {
    // Setup
    let change = Change::start("review-request", "enabled = true\n")?;
    let wt = change.factory.root.join("wt");

    // Execute
    fs::write(wt.join("flag.txt"), "on\n")?;
    let dirty = change.as_author(&["review", "request", "7"])?;
    git(&wt, &["reset", "--quiet", "--hard", "origin/main"])?;
    fs::remove_file(wt.join("flag.txt"))?;
    let empty = change.as_author(&["review", "request", "7"])?;
    git(&wt, &["commit", "--quiet", "--allow-empty", "-m", "add the flag"])?;
    let first = change.as_author(&["review", "request", "7"])?;
    let repeated = change.as_author(&["review", "request", "7"])?;

    // Assert
    for (refused, why) in [(dirty, "uncommitted changes"), (empty, "has no commit of its own")] {
        assert!(!refused.status.success() && text(&refused).contains(why), "{why}: {}", text(&refused));
    }
    assert!(text(&first).contains("Requested review 1 of #7 at commit"), "{}", text(&first));
    assert!(text(&repeated).contains("Review 1 of #7 is already open"), "{}", text(&repeated));
    let reviews = change.reviews()?;
    let [review] = reviews.as_slice() else { return Err(format!("{reviews:?}").into()) };
    assert_eq!((review.state, &review.branch), (ReviewState::Requested, &"egregore/issue-7".to_owned()));
    assert_eq!(review.commit, git(&wt, &["rev-parse", "HEAD"])?);
    assert_eq!(review.author, AgentModel { harness: "claude".to_owned(), model: Some("opus".to_owned()) });
    Ok(())
}

#[test]
fn a_reviewer_cannot_request_a_review_answer_a_finding_or_resolve_the_issue() -> TestResult {
    // Setup
    let change = Change::start("review-access", "enabled = true\n")?;
    change.review(1, &WITH_FINDINGS)?;
    let calls = [
        vec!["review", "request", "7"],
        vec!["review", "answer", "7", "--finding", "1.1", "--acted-on"],
        vec!["issue", "resolve", "7", "--file", "../sandbox/text.md"],
        vec!["spec", "submit", "7", "--file", "../sandbox/text.md"],
    ];

    // Execute
    let outputs: Vec<Output> = calls.iter().map(|call| change.as_reviewer(call)).collect::<TestResult<_>>()?;

    // Assert
    for (output, call) in outputs.iter().zip(&calls) {
        assert!(!output.status.success() && text(output).contains("only"), "{call:?}: {}", text(output));
    }
    assert_eq!(change.factory.writes().len(), 0);
    assert!(change.reviews()?[0].findings.iter().all(|finding| finding.answer.is_none()));
    Ok(())
}

#[test]
fn an_implementing_agent_cannot_submit_a_report() -> TestResult {
    // Setup
    let change = Change::start("review-own", "enabled = true\n")?;
    assert!(change.as_author(&["review", "request", "7"])?.status.success());
    change.start_reviewer(1)?;

    // Execute
    let submitted = change.as_author(&["review", "submit", "7", "--no-findings"])?;

    // Assert
    assert!(!submitted.status.success() && text(&submitted).contains("only the reviewer"), "{}", text(&submitted));
    assert_eq!(change.reviews()?[0].state, ReviewState::Running);
    Ok(())
}

#[test]
fn a_later_answer_replaces_the_first_until_the_pull_request_opens() -> TestResult {
    // Setup
    let change = Change::start("review-replace", "enabled = true\n")?;
    change.review(1, &WITH_FINDINGS)?;
    change.answer_finding("1.1", &["--declined", "Not now."])?;

    // Execute
    let replaced = change.answer_finding("1.1", &["--acted-on"])?;

    // Assert
    assert!(replaced.status.success(), "{}", text(&replaced));
    assert_eq!(change.reviews()?[0].findings[0].answer, Some(FindingAnswer::ActedOn));
    Ok(())
}

#[test]
fn a_reviewer_can_report_a_snag_through_its_socket() -> TestResult {
    // Setup
    let change = Change::start("review-snag", "enabled = true\n")?;

    // Execute
    let output = change.as_reviewer(&["snag", "--kind", "repair", "node is missing from PATH"])?;

    // Assert
    assert!(output.status.success() && text(&output).contains("filed acme/app #9"), "{}", text(&output));
    Ok(())
}

//! The reviews of a change before its pull request opens, through whole passes.

use egregore_factory_rules::adversarial_review::{
    AgentModel, ChangeReview, ClaimedChange, FindingAnswer, FindingId, ReportedFinding, ReviewCase, ReviewId,
    ReviewState,
};
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::ports::{
    AgentLaunchSpec, ChangeReviewStore as _, CommittedChange, IssueId, LaunchRoom, ReviewAnswer, ReviewRequest,
    StateStore as _,
};

use crate::world::{Factory, TestResult, lock, red};

pub(crate) const MINUTE: u64 = 60;

/// Gives the harness that reviews the changes of `claude` one slot.
pub(crate) const ANTIGRAVITY: &str = "[harnesses.antigravity]\ndaytime_slots = 1\nnighttime_slots = 1\nstall_minutes = 30\n\
                           default_model = \"gemini-pro\"\n";

/// A factory whose agent on #42 has its change reviewed.
pub(crate) struct Reviewing {
    pub(crate) factory: Factory,
    pub(crate) author: String,
    pub(crate) now: u64,
}

impl Reviewing {
    /// Launches the implementing agent in a project that asks for `reviews` reviews of each change.
    pub(crate) fn new(machine: &str, reviews: u32) -> TestResult<Self> {
        let manifest = format!("[adversarial_review]\nenabled = true\nreviews = {reviews}\n");
        let factory = Factory::new(machine, &manifest)?;
        factory.app.file(42, "Load the manifest");
        factory.pass(1_000)?;
        let author = factory.herdr.agent("implement").ok_or("no agent launched")?;
        Ok(Self { factory, author, now: 1_000 })
    }

    /// Returns a factory whose agent asked for the first of `reviews` reviews and ended its turn.
    fn requested(machine: &str, reviews: u32) -> TestResult<Self> {
        let reviewing = Self::new(machine, reviews)?;
        reviewing.request(1, "c1")?;
        Ok(reviewing)
    }

    /// Returns a factory whose reviewer reads the change.
    pub(crate) fn started() -> TestResult<Self> {
        let mut reviewing = Self::requested(ANTIGRAVITY, 1)?;
        reviewing.pass()?;
        reviewing.reviewer()?;
        Ok(reviewing)
    }

    pub(crate) fn change(&self) -> ClaimedChange {
        ClaimedChange { repo: self.factory.app.repo.clone(), issue: IssueId::GitLab(42), episode: 0 }
    }

    /// Asks for review `number` of `commit` and ends the author's turn, as `egregore review request` has the author do.
    fn request(&self, number: u32, commit: &str) -> TestResult {
        let request = ReviewRequest {
            id: ReviewId { change: self.change(), number },
            change: CommittedChange {
                branch: "egregore/issue-42".to_owned(),
                commit: commit.to_owned(),
                author: AgentModel { harness: "claude".to_owned(), model: None },
            },
        };
        self.factory.ledger.request_review(&request, self.now)?;
        self.factory.herdr.turn(&self.author, "done");
        Ok(())
    }

    /// Stores the report on review `number` with one finding for each title, and ends the reviewer's turn.
    pub(crate) fn report(&self, number: u32, titles: &[&str]) -> TestResult {
        let finding = |title: &&str| ReportedFinding { title: (*title).to_owned(), text: "In lib.rs:7.".to_owned() };
        let findings: Vec<ReportedFinding> = titles.iter().map(finding).collect();
        self.factory.ledger.record_report(&ReviewId { change: self.change(), number }, &findings, self.now)?;
        self.factory.herdr.turn(&self.reviewer()?, "done");
        Ok(())
    }

    /// Runs a pass a minute after the last one.
    pub(crate) fn pass(&mut self) -> TestResult {
        self.pass_after(MINUTE)
    }

    pub(crate) fn pass_after(&mut self, seconds: u64) -> TestResult {
        self.now += seconds;
        self.factory.pass(self.now)?;
        Ok(())
    }

    /// Returns the name of the live reviewer.
    pub(crate) fn reviewer(&self) -> TestResult<String> {
        Ok(self.factory.herdr.agent("review").ok_or("no reviewer runs")?)
    }

    pub(crate) fn launched_reviewers(&self) -> Vec<AgentLaunchSpec> {
        self.factory.herdr.launches().into_iter().filter(|launch| launch.work.kind == "review").collect()
    }

    pub(crate) fn told_author(&self) -> Vec<String> {
        self.factory.herdr.take_sent(&self.author)
    }

    pub(crate) fn reviews(&self) -> TestResult<Vec<ChangeReview>> {
        Ok(self.factory.ledger.reviews_of(&self.change())?)
    }

    fn state(&self) -> TestResult<ReviewState> {
        Ok(self.reviews()?.last().ok_or("no review")?.state)
    }

    /// Returns the case of each question asked, with where it stands.
    pub(crate) fn questions(&self) -> TestResult<Vec<(ReviewCase, ReviewAnswer)>> {
        Ok(lock(&self.factory.specs.review_questions).iter().map(|(inquiry, answer)| (inquiry.case, *answer)).collect())
    }

    /// Returns the condition of each wait that the ledger holds.
    pub(crate) fn waits(&self) -> TestResult<Vec<String>> {
        Ok(self.factory.ledger.waits(&self.factory.app.repo)?.into_iter().map(|wait| wait.condition).collect())
    }

    /// Replaces the `[adversarial_review]` table of the project.
    fn set_project(&mut self, table: &str) -> TestResult {
        self.factory.app.config.adversarial_review =
            ProjectConfig::parse(&format!("[adversarial_review]\n{table}"))?.adversarial_review;
        Ok(())
    }

    fn set_machine(&mut self, machine: &str) -> TestResult {
        self.factory.config = Factory::new(machine, "")?.config;
        Ok(())
    }
}

#[test]
fn a_requested_review_starts_a_reviewer_in_a_copy_and_its_findings_reach_the_author() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::requested(ANTIGRAVITY, 1)?;
    reviewing.factory.worktrees.take_journal();

    // Execute
    reviewing.pass()?;
    let at_review = (reviewing.waits()?, reviewing.told_author());
    let reviewer = reviewing.reviewer()?;
    reviewing.report(1, &["The empty manifest panics"])?;
    reviewing.pass()?;
    reviewing.pass()?;

    // Assert
    let launches = reviewing.launched_reviewers();
    let [launch] = launches.as_slice() else { return Err(format!("{launches:?}").into()) };
    let copy = "/reviews/acme__app-issue-42-0-1";
    assert_eq!((launch.harness.as_str(), launch.model.as_str()), ("antigravity", "gemini-pro"));
    assert_eq!((launch.name.as_str(), launch.worktree.to_str()), ("issue-42-review-1", Some(copy)));
    assert_eq!((launch.room, &launch.fingerprint, &launch.shared_target_dir), (LaunchRoom::Reviewer, &None, &None));
    assert!(launch.prompt.contains("`git diff base-on-main c1`"), "{}", launch.prompt);
    assert_eq!(at_review, (Vec::new(), Vec::new()), "a running review is no wait, and the author hears nothing");
    let journal = reviewing.factory.worktrees.take_journal();
    let expected = [
        format!("copy c1 to {copy}"),
        "launch review".to_owned(),
        format!("close t-{reviewer}"),
        format!("remove {copy}"),
        format!("send t-{}", reviewing.author),
    ];
    assert_eq!(journal, expected);
    let told = reviewing.told_author();
    let [message] = told.as_slice() else { return Err(format!("{told:?}").into()) };
    assert!(message.contains("## 1.1 The empty manifest panics\n\nIn lib.rs:7."), "{message}");
    assert!(message.contains("antigravity/gemini-pro read commit c1"), "{message}");
    assert!(message.contains("open the pull request with `egregore pr open`."), "{message}");
    Ok(())
}

#[test]
fn a_review_without_findings_tells_the_author_to_open_the_pull_request() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::started()?;
    reviewing.report(1, &[])?;

    // Execute
    reviewing.pass()?;

    // Assert
    let told = reviewing.told_author();
    let [message] = told.as_slice() else { return Err(format!("{told:?}").into()) };
    assert!(message.contains("read commit c1 and found no problem. Open the pull request with"), "{message}");
    Ok(())
}

#[test]
fn the_second_reviewer_reads_the_commit_that_answers_the_first_report() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::requested(ANTIGRAVITY, 2)?;
    reviewing.pass()?;
    reviewing.report(1, &["The empty manifest panics"])?;
    reviewing.pass()?;
    let told = reviewing.told_author().join("\n");
    let answered = FindingId { review: 1, number: 1 };
    reviewing.factory.ledger.answer_finding(&reviewing.change(), answered, &FindingAnswer::ActedOn)?;
    reviewing.request(2, "c2")?;

    // Execute
    reviewing.pass()?;

    // Assert
    assert!(told.contains("run `egregore review request 42` for review 2, and end your turn."), "{told}");
    let journal = reviewing.factory.worktrees.take_journal();
    assert!(journal.contains(&"copy c2 to /reviews/acme__app-issue-42-0-2".to_owned()), "{journal:?}");
    assert_eq!(reviewing.launched_reviewers().len(), 2);
    Ok(())
}

#[test]
fn a_stalled_reviewer_is_nudged_then_stopped_and_the_operator_is_asked() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::started()?;
    let reviewer = reviewing.reviewer()?;
    reviewing.factory.herdr.turn(&reviewer, "done");
    reviewing.pass()?;

    // Execute
    reviewing.pass_after(31 * MINUTE)?;
    let nudge = reviewing.factory.herdr.take_sent(&reviewer).join("\n");
    reviewing.pass_after(31 * MINUTE)?;
    let is_stopped = reviewing.factory.herdr.agent("review").is_none();
    for _ in 0..3 {
        reviewing.pass()?;
    }

    // Assert
    assert!(nudge.contains("no report for review 1") && nudge.contains("egregore review submit 42"), "{nudge}");
    assert!(is_stopped);
    assert_eq!(reviewing.questions()?, [(ReviewCase::Stalled, ReviewAnswer::Unanswered)]);
    assert_eq!(reviewing.waits()?, ["review_with_operator"]);
    assert_eq!(reviewing.told_author(), Vec::<String>::new(), "the author waits and does not stall");
    assert_eq!(reviewing.launched_reviewers().len(), 1);
    Ok(())
}

#[test]
fn a_new_reviewer_reads_the_same_commit_once_the_operator_asks_for_one() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::started()?;
    reviewing.factory.herdr.close(&reviewing.reviewer()?);
    reviewing.pass()?;
    let asked = reviewing.questions()?;
    reviewing.factory.specs.answer_review_questions(ReviewAnswer::GoOn)?;

    // Execute
    for _ in 0..3 {
        reviewing.pass()?;
    }

    // Assert
    assert_eq!(asked, [(ReviewCase::ClosedWithoutReport, ReviewAnswer::Unanswered)]);
    let journal = reviewing.factory.worktrees.take_journal();
    assert_eq!(journal.iter().filter(|entry| entry.starts_with("copy c1 ")).count(), 2, "{journal:?}");
    assert_eq!(reviewing.questions()?.len(), 1);
    reviewing.reviewer()?;
    Ok(())
}

#[test]
fn a_reviewer_that_does_not_start_in_two_passes_leaves_the_review_to_the_operator() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::requested(ANTIGRAVITY, 1)?;
    reviewing.factory.herdr.hang_at_start(&["antigravity"]);

    // Execute
    reviewing.pass()?;
    let after_one = reviewing.questions()?;
    for _ in 0..4 {
        reviewing.pass()?;
    }

    // Assert
    assert_eq!(after_one, []);
    assert_eq!(reviewing.questions()?, [(ReviewCase::DidNotStart, ReviewAnswer::Unanswered)]);
    assert_eq!(reviewing.launched_reviewers().len(), 2);
    Ok(())
}

#[test]
fn a_tracker_that_cannot_be_read_delays_the_reviewer_without_a_question() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::requested(ANTIGRAVITY, 1)?;
    reviewing.factory.app.tracker.fail_lookups_with(Some("HTTP 502"));
    for _ in 0..3 {
        reviewing.pass()?;
    }
    let launched_meanwhile = reviewing.launched_reviewers().len();
    reviewing.factory.app.tracker.fail_lookups_with(None);

    // Execute
    reviewing.pass()?;

    // Assert
    assert_eq!(launched_meanwhile, 0);
    assert_eq!(reviewing.questions()?, []);
    reviewing.reviewer()?;
    Ok(())
}

#[test]
fn a_reviewer_at_a_question_for_a_person_waits_for_the_operator_until_its_report_is_in() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::started()?;
    let reviewer = reviewing.reviewer()?;
    reviewing.factory.herdr.turn(&reviewer, "blocked");

    // Execute
    reviewing.pass()?;
    reviewing.pass_after(90 * MINUTE)?;
    let at_question = (reviewing.waits()?, reviewing.factory.herdr.take_sent(&reviewer), reviewing.reviewer()?);
    reviewing.report(1, &[])?;
    reviewing.factory.herdr.turn(&reviewer, "blocked");
    reviewing.pass()?;

    // Assert
    assert_eq!(at_question, (vec!["reviewer_awaits_operator".to_owned()], Vec::new(), reviewer));
    assert_eq!(reviewing.questions()?, []);
    assert_eq!(reviewing.factory.herdr.agent("review"), None, "nobody needs the answer after the report");
    Ok(())
}

#[test]
fn a_pull_request_from_another_branch_for_the_same_issue_leaves_the_review_open() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::requested(ANTIGRAVITY, 1)?;
    reviewing.factory.app.open_pull_request(9, 42);
    reviewing.factory.app.rewrite_all("someone/manifest", "Closes #42");

    // Execute
    reviewing.pass()?;

    // Assert
    assert_eq!(reviewing.state()?, ReviewState::Running);
    Ok(())
}

#[test]
fn a_usage_limit_holds_the_review_until_the_reset_and_the_operator_can_skip_it() -> TestResult {
    // Setup
    for answer in [ReviewAnswer::Unanswered, ReviewAnswer::GoOn, ReviewAnswer::Skip] {
        let mut before = Reviewing::requested(ANTIGRAVITY, 1)?;
        before.factory.herdr.refuse_launches("Usage limit reached");
        before.pass()?;
        let reset = *before.factory.runtime.cooldowns().last().ok_or("no cooldown")?;
        before.factory.runtime.cool("antigravity", reset);
        let mut during = Reviewing::started()?;
        let reviewer = during.reviewer()?;
        during.factory.herdr.rest_at_limit(&reviewer, during.now, Some(during.now + 60 * MINUTE));

        for reviewing in [&mut before, &mut during] {
            // Execute
            for _ in 0..3 {
                reviewing.pass()?;
            }
            let asked = reviewing.questions()?;
            if answer != ReviewAnswer::Unanswered {
                reviewing.factory.specs.answer_review_questions(answer)?;
            }
            for _ in 0..3 {
                reviewing.pass()?;
            }

            // Assert
            assert_eq!(asked, [(ReviewCase::UsageLimit, ReviewAnswer::Unanswered)]);
            assert_eq!(reviewing.questions()?.len(), 1, "{answer:?}");
            let told = reviewing.told_author().join("\n");
            if answer == ReviewAnswer::Skip {
                assert_eq!(reviewing.state()?, ReviewState::Skipped);
                assert!(told.contains("The operator skipped it") && told.contains("egregore pr open"), "{told}");
                assert_eq!(reviewing.factory.herdr.agent("review"), None);
            } else {
                assert!(reviewing.state()?.is_open(), "{answer:?}");
                assert_eq!(told, "", "{answer:?}");
            }
        }
    }
    Ok(())
}

#[test]
fn a_reviewer_starts_by_itself_after_the_reset_and_the_question_closes() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::requested(ANTIGRAVITY, 1)?;
    let reset = reviewing.now + 60 * MINUTE;
    reviewing.factory.runtime.cool("antigravity", reset);
    reviewing.pass()?;
    let asked = reviewing.questions()?;

    // Execute
    reviewing.pass_after(61 * MINUTE)?;
    reviewing.pass()?;

    // Assert
    assert_eq!(asked, [(ReviewCase::UsageLimit, ReviewAnswer::Unanswered)]);
    assert_eq!(reviewing.questions()?, [(ReviewCase::UsageLimit, ReviewAnswer::Withdrawn)]);
    reviewing.reviewer()?;
    Ok(())
}

#[test]
fn ten_passes_at_one_usage_limit_post_one_question() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::requested(ANTIGRAVITY, 1)?;
    reviewing.factory.runtime.cool("antigravity", reviewing.now + 600 * MINUTE);

    // Execute
    for _ in 0..10 {
        reviewing.pass()?;
    }

    // Assert
    assert_eq!(reviewing.questions()?.len(), 1);
    Ok(())
}

#[test]
fn a_question_about_missing_slots_is_withdrawn_when_slots_or_another_reviewer_arrive() -> TestResult {
    let gives_slots: fn(&mut Reviewing) -> TestResult = |reviewing| reviewing.set_machine(ANTIGRAVITY);
    let names_another: fn(&mut Reviewing) -> TestResult =
        |reviewing| reviewing.set_project("enabled = true\n[adversarial_review.claude]\nby = \"claude\"\n");
    for (arrives, harness) in [(gives_slots, "antigravity"), (names_another, "claude")] {
        // Setup
        let mut reviewing = Reviewing::requested("", 1)?;
        reviewing.pass()?;
        let asked = reviewing.questions()?;

        // Execute
        arrives(&mut reviewing)?;
        reviewing.pass()?;
        reviewing.pass()?;

        // Assert
        assert_eq!(asked, [(ReviewCase::NoSlots, ReviewAnswer::Unanswered)]);
        assert_eq!(reviewing.questions()?, [(ReviewCase::NoSlots, ReviewAnswer::Withdrawn)]);
        let harnesses: Vec<String> = reviewing.launched_reviewers().into_iter().map(|launch| launch.harness).collect();
        assert_eq!(harnesses, [harness]);
    }
    Ok(())
}

#[test]
fn a_new_case_replaces_the_open_question() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::requested("", 1)?;
    reviewing.pass()?;
    reviewing.set_machine(ANTIGRAVITY)?;
    reviewing.factory.runtime.cool("antigravity", reviewing.now + 600 * MINUTE);

    // Execute
    for _ in 0..3 {
        reviewing.pass()?;
    }

    // Assert
    let expected = [(ReviewCase::NoSlots, ReviewAnswer::Withdrawn), (ReviewCase::UsageLimit, ReviewAnswer::Unanswered)];
    assert_eq!(reviewing.questions()?, expected);
    Ok(())
}

#[test]
fn a_skip_after_one_report_leaves_its_findings_to_answer_and_starts_no_later_review() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::requested(ANTIGRAVITY, 3)?;
    reviewing.pass()?;
    reviewing.report(1, &["The empty manifest panics"])?;
    reviewing.pass()?;
    let answered = FindingId { review: 1, number: 1 };
    reviewing.factory.ledger.answer_finding(&reviewing.change(), answered, &FindingAnswer::ActedOn)?;
    reviewing.request(2, "c2")?;
    reviewing.told_author();
    reviewing.factory.runtime.cool("antigravity", reviewing.now + 600 * MINUTE);
    reviewing.pass()?;
    reviewing.factory.specs.answer_review_questions(ReviewAnswer::Skip)?;

    // Execute
    reviewing.pass()?;
    reviewing.pass()?;

    // Assert
    let states: Vec<ReviewState> = reviewing.reviews()?.iter().map(|review| review.state).collect();
    assert_eq!(states, [ReviewState::Reported, ReviewState::Skipped]);
    let told = reviewing.told_author().join("\n");
    assert!(told.contains("every later review of this change. Open the pull request with"), "{told}");
    Ok(())
}

#[test]
fn a_step_that_is_turned_off_during_a_review_closes_the_reviewer_and_tells_the_author() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::started()?;
    reviewing.set_project("enabled = false\n")?;

    // Execute
    reviewing.pass()?;
    reviewing.pass()?;

    // Assert
    assert_eq!((reviewing.state()?, reviewing.factory.herdr.agent("review")), (ReviewState::Withdrawn, None));
    let told = reviewing.told_author().join("\n");
    assert!(told.contains("The project no longer asks for it. Open the pull request with"), "{told}");
    Ok(())
}

#[test]
fn a_review_whose_issue_closed_ends_without_a_message() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::started()?;
    reviewing.factory.app.tracker.close(42);

    // Execute
    reviewing.pass()?;
    reviewing.pass()?;

    // Assert
    assert_eq!((reviewing.state()?, reviewing.factory.herdr.agent("review")), (ReviewState::Withdrawn, None));
    assert!(reviewing.told_author().iter().all(|message| !message.contains("review 1")));
    assert_eq!(reviewing.questions()?, []);
    Ok(())
}

#[test]
fn a_push_a_repair_and_a_comment_on_an_open_pull_request_start_no_review() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::started()?;
    reviewing.report(1, &[])?;
    reviewing.pass()?;
    reviewing.factory.app.open_pull_request(7, 42);
    reviewing.pass()?;

    // Execute
    reviewing.factory.app.forge.push_all("def5678");
    reviewing.factory.app.forge.finish_ci(&red());
    reviewing.factory.app.forge.give_feedback(1, 7, "Name the store.", reviewing.now);
    for _ in 0..3 {
        reviewing.pass_after(20 * MINUTE)?;
    }

    // Assert
    assert_eq!(reviewing.launched_reviewers().len(), 1);
    assert_eq!(reviewing.reviews()?.len(), 1);
    assert_eq!(reviewing.questions()?, []);
    Ok(())
}

#[test]
fn a_report_reaches_a_new_implementing_agent_when_the_first_one_is_gone() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::started()?;
    reviewing.report(1, &["The empty manifest panics"])?;
    reviewing.factory.herdr.close(&reviewing.author);

    // Execute
    reviewing.pass()?;
    reviewing.pass()?;

    // Assert
    let launches = reviewing.factory.herdr.launches();
    let takers: Vec<&AgentLaunchSpec> =
        launches.iter().filter(|launch| launch.work.kind == "implement").skip(1).collect();
    let [taker] = takers.as_slice() else { return Err(format!("{takers:?}").into()) };
    assert!(taker.prompt.contains("### 1.1 The empty manifest panics\n\nAnswer: no answer yet"), "{}", taker.prompt);
    assert_eq!(taker.branch, "egregore/issue-42");
    let review = reviewing.reviews()?.remove(0);
    assert!(!review.holds_change(), "{review:?}");
    Ok(())
}

#[test]
fn a_reviewer_that_the_ledger_does_not_name_is_closed() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::started()?;
    let reviewer = reviewing.reviewer()?;
    reviewing.factory.herdr.double(&reviewer, "stray");

    // Execute
    reviewing.pass()?;

    // Assert
    let journal = reviewing.factory.worktrees.take_journal();
    assert!(journal.contains(&"close t-stray".to_owned()), "{journal:?}");
    assert_eq!(reviewing.reviewer()?, reviewer);
    Ok(())
}

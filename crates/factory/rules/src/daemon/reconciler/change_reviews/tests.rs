use std::collections::BTreeMap;
use std::path::PathBuf;

use super::ChangeReviews;
use crate::adversarial_review::{
    AgentModel, ChangeReview, ClaimedChange, Finding, FindingId, ReportedFinding, ReviewCase, ReviewId, ReviewQuestion,
    ReviewState,
};
use crate::config::ProjectConfig;
use crate::daemon::effect::{Effect, Intent, LaunchIntent, MessagePurpose};
use crate::daemon::overrule::is_overruled;
use crate::daemon::reconciler::Reconciler;
use crate::daemon::review_moves::{Hearing, ReviewMove, ReviewStep};
use crate::daemon::world::testing::{branch_fingerprint, empty_project, passed_pr, paused_issue, queued_issue};
use crate::daemon::world::{
    FINGERPRINT_LABEL, HARNESS_LABEL, ISSUE_LABEL, LedgerSnapshot, Observed, PassOverlay, ProjectWorld, REPO_LABEL,
    STAGE_LABEL, WorldDiff, WorldSnapshot, WorldView,
};
use crate::daemon::{DaemonConfig, Stage};
use crate::ports::{
    AgentObservation, AgentStage, Checkout, IssueId, PullRequestOrigin, RepoId, ReviewAnswer, ReviewInquiry, RunWork,
    StallRecord, StalledRun, TerminalActivity, TerminalInfo, UnreportedEnd,
};

const NOW: u64 = 10_000;
const BRANCH: &str = "egregore/issue-7";
const SLOTS: &str = "[harnesses.claude]\ndaytime_slots = 2\nnighttime_slots = 2\ndefault_model = \"sonnet\"\n\
                     [harnesses.antigravity]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"gemini\"\n";

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

fn issue() -> IssueId {
    IssueId::GitHub(7)
}

fn review(number: u32, state: ReviewState) -> ChangeReview {
    let has_started = state != ReviewState::Requested;
    ChangeReview {
        id: ReviewId { change: ClaimedChange { repo: repo(), issue: issue(), episode: 0 }, number },
        branch: BRANCH.to_owned(),
        commit: "abc1234".to_owned(),
        author: AgentModel { harness: "claude".to_owned(), model: None },
        reviewer: has_started
            .then(|| AgentModel { harness: "antigravity".to_owned(), model: Some("flash".to_owned()) }),
        terminal: has_started.then(|| "reviewer".to_owned()),
        state,
        failed_starts: 0,
        question: None,
        answered_case: None,
        delivered_at: None,
        closed_at: None,
        findings: Vec::new(),
    }
}

fn terminal(address: &str, stage: &str, status: &str) -> TerminalInfo {
    TerminalInfo {
        address: address.to_owned(),
        name: Some(address.to_owned()),
        cwd: PathBuf::from(format!("/{address}")),
        status_state: status.to_owned(),
        labels: BTreeMap::from([
            (HARNESS_LABEL.to_owned(), "antigravity".to_owned()),
            (REPO_LABEL.to_owned(), repo().to_string()),
            (ISSUE_LABEL.to_owned(), issue().to_string()),
            (STAGE_LABEL.to_owned(), stage.to_owned()),
        ]),
        activity: TerminalActivity::default(),
    }
}

fn reviewer(status: &str) -> TerminalInfo {
    terminal("reviewer", "review", status)
}

/// The agent that implements #7, at rest in its worktree.
fn author() -> TerminalInfo {
    let mut author = terminal("author", "implement", "idle");
    author.labels.insert(FINGERPRINT_LABEL.to_owned(), branch_fingerprint(BRANCH).to_string());
    author
}

/// The project acme/app, whose claimed issue #7 has a change in review.
struct Scene {
    config: DaemonConfig,
    project: ProjectWorld,
    terminals: Vec<TerminalInfo>,
    ledger: LedgerSnapshot,
    overlay: PassOverlay,
}

impl Scene {
    fn new(review: ChangeReview) -> Self {
        let mut ledger = LedgerSnapshot { change_reviews: vec![review], ..LedgerSnapshot::default() };
        ledger.claim_episodes.insert((repo(), issue()), 1);
        ledger.fingerprints.insert((repo(), issue()), branch_fingerprint(BRANCH));
        let checkout = Checkout {
            path: PathBuf::from("/author"),
            branch: BRANCH.to_owned(),
            head: "abc1234".to_owned(),
            fingerprint: Some(branch_fingerprint(BRANCH)),
        };
        let project = ProjectWorld {
            issues: Observed::Fresh(vec![queued_issue(repo(), issue(), Stage::InProgress)]),
            checkouts: Observed::Fresh(vec![checkout]),
            ..empty_project(repo())
        };
        let scene =
            Self { config: machine(SLOTS), project, terminals: Vec::new(), ledger, overlay: PassOverlay::default() };
        scene.asking_for(1)
    }

    fn requested() -> Self {
        Self::new(review(1, ReviewState::Requested))
    }

    fn running(reviewer: TerminalInfo) -> Self {
        Self::new(review(1, ReviewState::Running)).terminal(reviewer)
    }

    /// Sets the most reviews that the project asks for.
    fn asking_for(mut self, reviews: u32) -> Self {
        let manifest = format!("[adversarial_review]\nenabled = true\nreviews = {reviews}\n");
        self.project.adversarial_review = ProjectConfig::parse(&manifest).expect("manifest").adversarial_review;
        self
    }

    fn terminal(mut self, terminal: TerminalInfo) -> Self {
        self.terminals.push(terminal);
        self
    }

    fn cooling(mut self) -> Self {
        self.overlay.cooling_harnesses.insert("antigravity".to_owned(), NOW + 600);
        self
    }

    fn with_review(mut self, change: impl FnOnce(&mut ChangeReview)) -> Self {
        change(&mut self.ledger.change_reviews[0]);
        self
    }

    /// Has the operator asked about `case`, with `answer` so far.
    fn asked(mut self, case: ReviewCase, answer: ReviewAnswer) -> Self {
        self.ledger.review_answers.insert("thr-1".to_owned(), answer);
        self.with_review(|review| review.question = Some(ReviewQuestion { thread: "thr-1".to_owned(), case }))
    }

    fn see<T>(&self, look: impl FnOnce(&WorldView<'_>) -> T) -> T {
        let snapshot = WorldSnapshot {
            projects: vec![self.project.clone()],
            terminals: self.terminals.clone(),
            current_hour: 14,
            now_epoch_secs: NOW,
        };
        look(&WorldView {
            config: &self.config,
            snapshot: &snapshot,
            diff: &WorldDiff::default(),
            ledger: &self.ledger,
            overlay: &self.overlay,
        })
    }

    fn intents(&self) -> Vec<Intent> {
        self.see(|world| ChangeReviews.reconcile(world))
    }

    /// Returns the steps that the pass plans for reviews, and nothing else that it plans.
    fn steps(&self) -> Vec<ReviewStep> {
        let step =
            |intent: Intent| if let Effect::AdvanceReview(moved) = intent.effect { Some(moved.step) } else { None };
        self.intents().into_iter().filter_map(step).collect()
    }

    fn inquiry(&self) -> Option<ReviewInquiry> {
        match self.steps().pop() {
            Some(ReviewStep::Ask(inquiry)) => Some(inquiry),
            _ => None,
        }
    }

    fn starts_reviewer(&self) -> bool {
        self.intents().iter().any(|intent| {
            matches!(&intent.effect, Effect::LaunchAgent(launch) if matches!(**launch, LaunchIntent::Review(_)))
        })
    }

    /// Returns the terminals of the reviewers that the pass closes because no review names them.
    fn strays(&self) -> Vec<String> {
        let stray = |intent: Intent| {
            if let Effect::CloseStrayReviewer { terminal } = intent.effect { Some(terminal) } else { None }
        };
        self.intents().into_iter().filter_map(stray).collect()
    }
}

fn machine(toml: &str) -> DaemonConfig {
    DaemonConfig::parse(toml).expect("machine config")
}

fn stalled_reviewer() -> StalledRun {
    StalledRun {
        id: 1,
        run: AgentObservation {
            repo: repo(),
            work: RunWork::Issue(issue().to_string()),
            stage: AgentStage::Review,
            agent: "issue-7-review-1".to_owned(),
            terminal: "reviewer".to_owned(),
            harness: "antigravity".to_owned(),
            model: None,
            effort: None,
            worktree: "/reviewer".to_owned(),
            branch: None,
            state: "idle".to_owned(),
            status_message: None,
            fingerprint: None,
            session: None,
        },
        stall: StallRecord {
            reason: "idle 31m".to_owned(),
            next_step: String::new(),
            report: String::new(),
            last_message: None,
            head_sha: None,
        },
        session_stalls: Vec::new(),
        unanswered_replacements: 0,
        resume_timeouts: 0,
        resume_failure: None,
        thread: None,
        is_sent_back: false,
    }
}

#[test]
fn each_case_that_holds_a_review_asks_the_operator_about_it_by_name() {
    // Setup
    let mut stalled = Scene::new(review(1, ReviewState::Running));
    stalled.ledger.stalled_runs.push(stalled_reviewer());
    let mut without_slots = Scene::requested();
    without_slots.config = machine("");
    let cases = [
        (
            stalled,
            ReviewCase::Stalled,
            "the reviewer stalled",
            "The reviewer antigravity/flash stopped making progress.",
        ),
        (
            Scene::new(review(1, ReviewState::Running)),
            ReviewCase::ClosedWithoutReport,
            "the reviewer ended without a report",
            "The reviewer antigravity/flash ended before it submitted a report.",
        ),
        (
            Scene::requested().with_review(|review| review.failed_starts = 2),
            ReviewCase::DidNotStart,
            "the reviewer does not start",
            "The reviewer antigravity/gemini did not start in 2 passes in a row.",
        ),
        (
            Scene::requested().cooling(),
            ReviewCase::UsageLimit,
            "the reviewer is at its usage limit",
            "The reviewer antigravity/gemini is at its usage limit until 1970-01-01T02:56:40Z.",
        ),
        (
            without_slots,
            ReviewCase::NoSlots,
            "the reviewer has no slots",
            "The settings name antigravity as the reviewer of changes by claude, and that harness has no slots",
        ),
    ];

    for (scene, case, headline, held) in cases {
        // Execute
        let inquiry = scene.inquiry().unwrap_or_else(|| panic!("no question about {case:?}"));

        // Assert
        assert_eq!((inquiry.case, inquiry.title), (case, format!("Review 1 of acme/app #7: {headline}")));
        assert!(inquiry.body.starts_with(held), "{}", inquiry.body);
        let options =
            [case.first_option(), "Skip the review"].map(|option| inquiry.body.contains(&format!("- `{option}`")));
        assert_eq!(options, [true, true], "{}", inquiry.body);
    }
}

#[test]
fn a_review_that_can_go_on_starts_its_reviewer_or_waits_for_it_without_a_question() {
    // Setup
    let after_one_failure = Scene::requested().with_review(|review| review.failed_starts = 1);
    let running = Scene::running(reviewer("working"));

    // Execute
    let planned =
        [Scene::requested(), after_one_failure, running].map(|scene| (scene.starts_reviewer(), scene.steps()));

    // Assert
    assert_eq!(planned, [(true, Vec::new()), (true, Vec::new()), (false, Vec::new())]);
}

#[test]
fn neither_a_shell_in_the_terminal_of_a_reviewer_nor_another_terminal_counts_as_the_reviewer() {
    // Setup
    let shell = Scene::running(reviewer(""));
    let another = Scene::running(author());

    // Execute
    let cases = [shell, another].map(|scene| scene.inquiry().map(|inquiry| inquiry.case));

    // Assert
    assert_eq!(cases, [Some(ReviewCase::ClosedWithoutReport); 2]);
}

#[test]
fn the_answer_of_the_operator_decides_how_a_held_review_goes_on() {
    // Setup
    let closed = |answer| Scene::new(review(1, ReviewState::Running)).asked(ReviewCase::ClosedWithoutReport, answer);
    let limited = |answer| Scene::requested().cooling().asked(ReviewCase::UsageLimit, answer);
    let skipped =
        ReviewStep::End { end: UnreportedEnd::Skipped, why: "The operator skipped it.", hearing: Hearing::Owed };

    // Execute
    let steps = [
        closed(ReviewAnswer::Unanswered),
        closed(ReviewAnswer::GoOn),
        closed(ReviewAnswer::Skip),
        limited(ReviewAnswer::GoOn),
        limited(ReviewAnswer::GoOn).with_review(|review| {
            review.question = None;
            review.answered_case = Some(ReviewCase::UsageLimit);
        }),
    ]
    .map(|scene| scene.steps());

    // Assert
    let expected = [
        Vec::new(),
        vec![ReviewStep::Restart],
        vec![skipped],
        vec![ReviewStep::KeepWaiting(ReviewCase::UsageLimit)],
        Vec::new(),
    ];
    assert_eq!(steps, expected);
}

#[test]
fn an_unanswered_question_closes_with_the_reason_once_its_case_is_over() {
    // Setup
    let over = [
        (ReviewCase::UsageLimit, "The reviewer is no longer at a usage limit, so the review goes on."),
        (ReviewCase::NoSlots, "The settings now name a reviewer whose harness has slots, so the review goes on."),
        (ReviewCase::DidNotStart, "The review no longer waits for this answer."),
    ];

    for (case, why) in over {
        // Execute
        let steps = Scene::requested().asked(case, ReviewAnswer::Unanswered).steps();

        // Assert
        assert_eq!(steps, [ReviewStep::WithdrawQuestion { why }], "{case:?}");
    }
}

#[test]
fn only_a_pull_request_of_the_project_on_the_branch_of_the_change_ends_its_review() {
    // Setup
    let with_pull_request = |head_ref: &str, origin| {
        let mut scene = Scene::running(reviewer("working"));
        let mut pr = passed_pr(9, head_ref);
        pr.body = "Closes #7".to_owned();
        pr.origin = origin;
        scene.project.open_prs = Observed::Fresh(vec![pr]);
        scene
    };
    let scenes = [
        with_pull_request(BRANCH, PullRequestOrigin::SameRepository),
        with_pull_request(BRANCH, PullRequestOrigin::Fork),
        with_pull_request("someone/fix", PullRequestOrigin::SameRepository),
    ];

    // Execute
    let steps = scenes.map(|scene| scene.steps());

    // Assert
    let ended = ReviewStep::End {
        end: UnreportedEnd::Withdrawn,
        why: "The change has a pull request, so it needs no review before one.",
        hearing: Hearing::NotNeeded,
    };
    assert_eq!(steps, [vec![ended], Vec::new(), Vec::new()]);
}

#[test]
fn a_review_beyond_the_number_that_the_project_asks_for_now_is_withdrawn() {
    // Setup
    let second = || Scene::new(review(2, ReviewState::Running)).terminal(reviewer("working"));

    // Execute
    let steps = [second().asking_for(1), second().asking_for(2), second().asking_for(3)].map(|scene| scene.steps());

    // Assert
    let withdrawn = ReviewStep::End {
        end: UnreportedEnd::Withdrawn,
        why: "The project now asks for fewer reviews of each change.",
        hearing: Hearing::Owed,
    };
    assert_eq!(steps, [vec![withdrawn], Vec::new(), Vec::new()]);
}

#[test]
fn a_reviewer_waits_while_every_slot_of_its_harness_is_taken() {
    // Setup
    let another = terminal("another", "implement", "working");

    // Execute
    let starts = [Scene::requested(), Scene::requested().terminal(another)].map(|scene| scene.starts_reviewer());

    // Assert
    assert_eq!(starts, [true, false]);
}

#[test]
fn the_stall_of_a_reviewer_ends_once_its_review_no_longer_runs() {
    // Setup
    let stalled = |state| {
        let mut scene = Scene::new(review(1, state));
        scene.ledger.stalled_runs.push(stalled_reviewer());
        scene
    };

    // Execute
    let ends = [ReviewState::Running, ReviewState::Reported]
        .map(|state| stalled(state).intents().iter().any(|intent| matches!(intent.effect, Effect::EndStall(_))));

    // Assert
    assert_eq!(ends, [false, true]);
}

#[test]
fn a_review_takes_one_step_in_a_pass() {
    // Setup
    let mut scene = Scene::requested();
    scene.overlay.advanced_reviews.insert(review(1, ReviewState::Requested).id);

    // Execute
    let intents = scene.intents();

    // Assert
    assert_eq!(intents, []);
}

#[test]
fn the_implementing_agent_hears_of_a_report_with_the_number_of_the_review_that_follows() {
    let next_of = |reviews| {
        // Setup
        let mut finding = Scene::new(review(1, ReviewState::Reported)).asking_for(reviews).terminal(author());
        finding.ledger.change_reviews[0].findings = vec![Finding {
            id: FindingId { review: 1, number: 1 },
            reported: ReportedFinding { title: "Panics".to_owned(), text: "lib.rs:7".to_owned() },
            answer: None,
        }];

        // Execute
        finding.intents().into_iter().find_map(|intent| {
            if let Effect::MessageAgent { purpose: MessagePurpose::ReviewOutcome(outcome), .. } = intent.effect {
                Some(outcome.next)
            } else {
                None
            }
        })
    };

    // Assert
    assert_eq!([next_of(1), next_of(2)], [Some(None), Some(Some(2))]);
}

#[test]
fn a_reviewer_that_no_review_names_is_closed_and_no_other_terminal_is() {
    // Setup
    let mut elsewhere = terminal("elsewhere", "review", "working");
    elsewhere.labels.insert(REPO_LABEL.to_owned(), "acme/other".to_owned());
    let mut without_issue = terminal("without-issue", "review", "working");
    without_issue.labels.remove(ISSUE_LABEL);
    let launched = terminal("launched", "review", "working");
    let mut scene = Scene::running(reviewer("working"));
    scene.overlay.launched_agents.push(launched.clone());
    scene.terminals.extend([terminal("stray", "review", "working"), elsewhere, without_issue, launched, author()]);

    // Execute
    let strays = scene.strays();

    // Assert
    assert_eq!(strays, ["stray"]);
}

#[test]
fn a_reviewer_is_closed_after_its_report_once_it_rests_or_waits_for_a_person() {
    // Setup
    let reported = |status| Scene::new(review(1, ReviewState::Reported)).terminal(reviewer(status));

    // Execute
    let closes =
        ["working", "idle", "blocked"].map(|status| reported(status).steps().contains(&ReviewStep::CloseReviewer));

    // Assert
    assert_eq!(closes, [false, true, true]);
}

#[test]
fn a_pause_after_the_plan_forbids_the_steps_that_wait_for_a_resume_and_no_others() {
    // Setup
    let end = |hearing| ReviewStep::End { end: UnreportedEnd::Withdrawn, why: "", hearing };
    let steps = [
        ReviewStep::Restart,
        ReviewStep::KeepWaiting(ReviewCase::UsageLimit),
        ReviewStep::WithdrawQuestion { why: "" },
        end(Hearing::Owed),
        end(Hearing::NotNeeded),
        ReviewStep::CloseReviewer,
        ReviewStep::Settle,
    ];
    let scene = Scene::running(reviewer("working"));
    let forbidden_by = |paused: IssueId| {
        steps.clone().map(|step| {
            let intent = Intent::advance_review(ReviewMove { review: review(1, ReviewState::Running), step });
            scene.see(|world| is_overruled(world, &paused_issue(repo(), paused.clone()), &BTreeMap::new(), &intent))
        })
    };

    // Execute
    let (own, another) = (forbidden_by(issue()), forbidden_by(IssueId::GitHub(8)));

    // Assert
    assert_eq!(own, [true, true, true, true, false, false, false]);
    assert_eq!(another, [false; 7]);
}

#[test]
fn a_reused_terminal_address_with_other_labels_is_not_mistaken_for_the_reviewer() {
    // Setup
    let reused = terminal("reviewer", "implement", "working");
    let scene = Scene::running(reused);

    // Execute
    let steps = scene.steps();

    // Assert
    assert!(
        matches!(steps.as_slice(), [ReviewStep::Ask(ReviewInquiry { case: ReviewCase::ClosedWithoutReport, .. })]),
        "{steps:?}"
    );
}

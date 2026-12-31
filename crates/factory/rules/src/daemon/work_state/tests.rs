use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use super::{
    Condition, PullRequestHold, Repair, Step, WaitsOn, WorkState, WorkStates, blocking_requests, issue_of_agent,
    pull_requests_held_for_operator, state_of, work_states,
};
use crate::aeon::{AEON_ROLE_LABEL, AEON_ROLE_VALUE, AEON_TERMINAL_NAME};
use crate::config::{AutoMergeMode, ForgeKind};
use crate::daemon::effect::{Effect, EffectKind, Intent, MessagePurpose, spec_review_request_key};
use crate::daemon::operator_send_back::send_back_refusal;
use crate::daemon::overrule::is_overruled;
use crate::daemon::reconciler::LintHolds;
use crate::daemon::reconciler::{CiRepair, Dispatch, Reconciler, SpecHandover, forecast_dispatch};
use crate::daemon::roles::Role;
use crate::daemon::slots::{HoldReason, SkippedEntry, SlotUse};
use crate::daemon::world::testing::{ci_verdict, empty_project, passed_pr, queued_issue};
use crate::daemon::world::{
    FINGERPRINT_LABEL, HARNESS_LABEL, HeadReview, HoldRelease, ISSUE_LABEL, LedgerSnapshot, LintRequirement,
    MODEL_LABEL, Observed, PassOverlay, ProjectWorld, REPO_LABEL, STAGE_LABEL, SourceFailure, StackedPullRequest,
    SubmittedSpec, WorktreeState, WorldDiff, WorldSnapshot, WorldView,
};
use crate::daemon::{DaemonConfig, QueuedIssue, Stage};
use crate::fingerprint::{Fingerprint, with_marker};
use crate::labels::Priority;
use crate::ports::{
    AnswerFrom, Approval, ArchonWorktree, AskedQuestion, BlockingRequest, BranchPullRequest, BranchPullRequestState,
    BranchUpdate, Checkout, ChosenIssue, CiFailure, ClosedPullRequest, CommentKind, CommentTarget, CommitStatus,
    ForgeComment, HeadCi, IssueAction, IssueChoice, IssueId, Letter, Mergeability, OpenIssueQuestion, OpenPullRequest,
    OpenRequest, PullRequestAction, PullRequestBranchState, PullRequestChange, PullRequestChangeState,
    PullRequestOrigin, RepoId, RequestKind, ShownPullRequest, SpecReview, SpecRuling, SpecVerdict, StatusVerdict,
    StopRequest, TerminalActivity, TerminalInfo,
};
use egregore_contracts::DaemonPollingState;

const BRANCH: &str = "egregore/issue-5";
const WORKTREE: &str = "/repo/.agents/worktrees/issue-5";
const NOW: u64 = 10_000;
const TWO_SLOTS: &str = "[harnesses.claude]\ndaytime_slots = 2\nnighttime_slots = 2\ndefault_model = \"sonnet\"\n";

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

fn fingerprint() -> Fingerprint {
    Fingerprint::parse("i5-aaaaaa").expect("fingerprint")
}

fn config(toml: &str) -> DaemonConfig {
    DaemonConfig::parse(toml).expect("config")
}

fn issue(number: u64, stage: Stage) -> QueuedIssue {
    QueuedIssue {
        title: format!("Issue {number}"),
        priority: Priority::Position(2),
        ..queued_issue(repo(), IssueId::GitHub(number), stage)
    }
}

fn project(issues: Vec<QueuedIssue>) -> ProjectWorld {
    ProjectWorld {
        auto_merge: AutoMergeMode::Squash,
        issues: Observed::Fresh(issues),
        lint_reports: Observed::Skipped,
        ..empty_project(repo())
    }
}

fn checkout(carried: Option<Fingerprint>) -> Checkout {
    Checkout {
        path: PathBuf::from(WORKTREE),
        branch: BRANCH.to_owned(),
        head: "sha-50".to_owned(),
        fingerprint: carried,
    }
}

fn worktree(pull_request: PullRequestBranchState) -> WorktreeState {
    WorktreeState { worktree: checkout(Some(fingerprint())), pull_request, dirty: false }
}

fn agent(stage: &str, status: &str) -> TerminalInfo {
    TerminalInfo {
        address: "t5".to_owned(),
        name: Some("issue-5".to_owned()),
        cwd: PathBuf::from(WORKTREE),
        status_state: status.to_owned(),
        labels: BTreeMap::from([
            (HARNESS_LABEL.to_owned(), "claude".to_owned()),
            (REPO_LABEL.to_owned(), repo().to_string()),
            (ISSUE_LABEL.to_owned(), "#5".to_owned()),
            (STAGE_LABEL.to_owned(), stage.to_owned()),
            (FINGERPRINT_LABEL.to_owned(), fingerprint().to_string()),
        ]),
        activity: TerminalActivity::default(),
    }
}

/// An agent on other work, which only holds a slot.
fn other_agent() -> TerminalInfo {
    let mut other = agent("implement", "working");
    other.address = "t9".to_owned();
    other.name = Some("issue-9".to_owned());
    other.cwd = PathBuf::from("/elsewhere");
    other.labels.remove(FINGERPRINT_LABEL);
    other.labels.insert(ISSUE_LABEL.to_owned(), "#9".to_owned());
    other
}

fn aeon() -> TerminalInfo {
    TerminalInfo {
        address: "t-aeon".to_owned(),
        name: Some(AEON_TERMINAL_NAME.to_owned()),
        cwd: PathBuf::from("/repo"),
        status_state: "working".to_owned(),
        labels: BTreeMap::from([(AEON_ROLE_LABEL.to_owned(), AEON_ROLE_VALUE.to_owned())]),
        activity: TerminalActivity::default(),
    }
}

fn failure() -> CiFailure {
    CiFailure {
        workflow_name: "CI".to_owned(),
        run_url: "https://ci.example/1".to_owned(),
        run_id: None,
        failed_at_epoch_secs: 100,
        has_newer_run: false,
    }
}

fn verdict(state: &str) -> StatusVerdict {
    ci_verdict(state, "Classifier held diff")
}

/// Issue #5's pull request, which passed CI and review triage and merges cleanly.
fn pull_request() -> OpenPullRequest {
    OpenPullRequest {
        title: "Fix 5".to_owned(),
        review_triage: Some(verdict("success")),
        body: with_marker("", &fingerprint()),
        ..passed_pr(50, BRANCH)
    }
}

fn ruled(verdict: SpecVerdict) -> SpecReview {
    SpecReview::Ruled(SpecRuling { verdict, by: "aeon".to_owned(), reason: String::new(), at: 900 })
}

/// One project as a pass sees it, with issue #5 in it.
struct Scene {
    config: DaemonConfig,
    project: ProjectWorld,
    terminals: Vec<TerminalInfo>,
    ledger: LedgerSnapshot,
    overlay: PassOverlay,
}

impl Scene {
    fn of(project: ProjectWorld) -> Self {
        Self {
            config: config(TWO_SLOTS),
            project,
            terminals: Vec::new(),
            ledger: LedgerSnapshot::default(),
            overlay: PassOverlay::default(),
        }
    }

    /// Issue #5 claimed by no one and passed by issue triage.
    fn dispatchable() -> Self {
        let mut scene = Self::queued();
        scene.overlay.pass_triage(&repo(), &IssueId::GitHub(5));
        scene
    }

    /// Issue #5 as [`Scene::dispatchable`] has it, with a pull request from its branch.
    fn unclaimed_with_pull_request() -> Self {
        let mut scene = Self::dispatchable();
        scene.project.open_prs = Observed::Fresh(vec![pull_request()]);
        scene
    }

    fn launches(&self) -> bool {
        let intents = self.view_at(NOW, |view| Dispatch.reconcile(view));
        intents.iter().any(|intent| matches!(intent.effect, Effect::LaunchAgent(_)))
    }

    fn queued() -> Self {
        Self::of(project(vec![issue(5, Stage::Triage)]))
    }

    /// Issue #5 claimed, with its fingerprint stored and its worktree checked out.
    fn claimed() -> Self {
        let mut scene = Self::of(project(vec![issue(5, Stage::InProgress)]));
        scene.ledger.fingerprints.insert((repo(), IssueId::GitHub(5)), fingerprint());
        scene.project.checkouts = Observed::Fresh(vec![checkout(Some(fingerprint()))]);
        scene
    }

    fn with_pull_request(edit: impl FnOnce(&mut OpenPullRequest)) -> Self {
        let mut scene = Self::claimed();
        let mut pr = pull_request();
        edit(&mut pr);
        scene.project.open_prs = Observed::Fresh(vec![pr]);
        scene.project.worktrees = Observed::Fresh(vec![worktree(PullRequestBranchState::Open)]);
        scene
    }

    fn red() -> Self {
        Self::with_pull_request(|pr| pr.ci = HeadCi::Failed(failure()))
    }

    /// A pull request that review triage held, whose verdict its agent has yet to hear.
    fn held_by_triage() -> Self {
        let mut scene = Self::with_pull_request(|pr| pr.review_triage = Some(verdict("failure")));
        let status =
            CommitStatus { verdict: verdict("failure"), target_url: String::new(), created_at_epoch_secs: 900 };
        scene.project.triage_statuses = Observed::Fresh(BTreeMap::from([(50, status)]));
        scene
    }

    fn specced(review: SpecReview) -> Self {
        let mut scene = Self::claimed();
        scene.project.spec_enabled = true;
        scene.config = config(&format!("[aeon]\n\n{TWO_SLOTS}"));
        let spec = SubmittedSpec { episode: 1, revision: 1, review, delivered: BTreeSet::new() };
        scene.ledger.awaiting_handover.insert((repo(), IssueId::GitHub(5)), spec);
        scene
    }

    fn agent(mut self, stage: &str, status: &str) -> Self {
        self.terminals.push(agent(stage, status));
        self
    }

    fn terminal(mut self, terminal: TerminalInfo) -> Self {
        self.terminals.push(terminal);
        self
    }

    /// Adds issue #5's agent, which was asked to stop.
    fn asked_to_stop(mut self, stage: &str, status: &str) -> Self {
        self.ledger.stop_requests.push(StopRequest::of(&agent(stage, status), 500));
        self.agent(stage, status)
    }

    fn ask(mut self, kind: RequestKind) -> Self {
        self.ledger.open_requests.push(OpenRequest {
            id: "q-3".to_owned(),
            agent: "issue-5".to_owned(),
            asked_at: 500,
            kind,
        });
        self
    }

    fn view_at<T>(&self, now_epoch_secs: u64, read: impl FnOnce(&WorldView<'_>) -> T) -> T {
        let snapshot = WorldSnapshot {
            projects: vec![self.project.clone()],
            terminals: self.terminals.clone(),
            current_hour: 14,
            now_epoch_secs,
        };
        let diff = WorldDiff::default();
        read(&WorldView {
            config: &self.config,
            snapshot: &snapshot,
            diff: &diff,
            ledger: &self.ledger,
            overlay: &self.overlay,
        })
    }

    /// Returns the state of issue #5 without what it waits for while paused, which [`Scene::paused`] reads.
    fn state_at(&self, now_epoch_secs: u64) -> Option<WorkState> {
        let state = self.full_state_at(now_epoch_secs)?;
        Some(WorkState { standby_conditions: Vec::new(), ..state })
    }

    fn full_state_at(&self, now_epoch_secs: u64) -> Option<WorkState> {
        self.view_at(now_epoch_secs, |view| state_of(view, &repo(), &IssueId::GitHub(5)))
    }

    /// Returns the conditions of issue #5 while the daemon is paused.
    fn paused(&self) -> Vec<Condition> {
        self.full_state_at(NOW).expect("issue #5 has a state").standby_conditions
    }

    fn spec_handover(&self) -> Vec<Intent> {
        self.view_at(NOW, |view| SpecHandover.reconcile(view))
    }

    fn state(&self) -> WorkState {
        self.state_at(NOW).expect("issue #5 has a state")
    }
}

fn at(step: Step, conditions: impl IntoIterator<Item = Condition>) -> WorkState {
    let pull_request = (step == Step::PullRequest).then_some(50);
    WorkState { step, conditions: conditions.into_iter().collect(), standby_conditions: Vec::new(), pull_request }
}

fn question(with: AnswerFrom) -> RequestKind {
    RequestKind::Question(AskedQuestion {
        repo: "acme/app".to_owned(),
        issue: "5".to_owned(),
        question: "Which one?".to_owned(),
        why: "Two fit.".to_owned(),
        with,
    })
}

fn claude_full() -> HoldReason {
    HoldReason::HarnessFull { harness: "claude".to_owned(), slots: SlotUse { held: 1, planned: 0, limit: 1 } }
}

const ONE_SLOT: &str = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"sonnet\"\n";

#[test]
fn each_step_is_named_by_the_words_status_shows_and_the_ledger_stores() {
    // Setup
    let steps = [Step::Queued, Step::Spec, Step::SpecReview, Step::Implementation, Step::PullRequest, Step::Merged];

    // Execute
    let words = steps.map(Step::as_str);

    // Assert
    assert_eq!(words, ["queued", "spec", "spec review", "implementation", "pull request", "merged"]);
}

#[test]
fn a_queued_issue_that_nothing_holds_has_no_conditions() {
    assert_eq!(Scene::queued().state(), at(Step::Queued, []));
}

#[test]
fn a_queued_issue_waits_on_its_open_blockers_and_the_red_default_branch_at_once() {
    // Setup
    let mut scene = Scene::queued();
    let blocked = QueuedIssue { open_blockers: vec!["#2".to_owned()], ..issue(5, Stage::Triage) };
    scene.project.issues = Observed::Fresh(vec![blocked]);
    scene.project.default_branch_failure = Observed::Fresh(Some("https://ci.example/9".to_owned()));

    // Execute
    let state = scene.state();

    // Assert
    let expected = [Condition::DefaultBranchRed, Condition::OpenBlockers(vec!["#2".to_owned()])];
    assert_eq!(state, at(Step::Queued, expected));
}

#[test]
fn a_queued_issue_waits_while_its_project_runs_its_max_concurrent() {
    let mut scene = Scene::queued().terminal(other_agent());
    scene.config = config(&format!("[projects.\"acme/app\"]\npath = \"/repo\"\nmax_concurrent = 1\n\n{TWO_SLOTS}"));

    assert_eq!(scene.state(), at(Step::Queued, [Condition::ProjectFull { limit: 1 }]));
}

#[test]
fn a_queued_issue_waits_for_a_slot_and_gives_no_time_while_the_pool_is_full() {
    let mut scene = Scene::queued().terminal(other_agent());
    scene.config = config(ONE_SLOT);

    let state = scene.state();

    let skipped = vec![SkippedEntry { entry: "claude/sonnet".to_owned(), reason: claude_full() }];
    let waits = Condition::NoFreeSlot { role: Role::Implementation, skipped };
    assert_eq!(waits.until(), None);
    assert_eq!(state, at(Step::Queued, [waits]));
}

#[test]
fn a_slot_wait_whose_every_entry_cools_down_ends_with_the_earliest_cooldown() {
    // Setup
    let mut scene = Scene::queued();
    scene.config = config(
        "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"sonnet\"\n\
         [harnesses.codex]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"gpt\"\n",
    );
    scene.ledger.cooling_harnesses = BTreeMap::from([("claude".to_owned(), 30_000), ("codex".to_owned(), 20_000)]);

    // Execute
    let state = scene.state();

    // Assert
    assert_eq!(state.conditions.iter().map(Condition::until).collect::<Vec<_>>(), [Some(20_000)]);
}

#[test]
fn an_entry_under_two_cooldowns_waits_for_the_later_one() {
    let mut scene = Scene::queued();
    scene.ledger.cooling_harnesses.insert("claude".to_owned(), NOW + 300);
    scene.ledger.cooling_models.insert(("claude".to_owned(), "sonnet".to_owned()), NOW + 3_600);

    let ends: Vec<Option<u64>> = scene.state().conditions.iter().map(Condition::until).collect();

    assert_eq!(ends, [Some(NOW + 3_600)]);
}

#[test]
fn a_queued_issue_waits_while_an_agent_carrying_its_fingerprint_is_live() {
    let mut scene = Scene::queued().agent("implement", "idle");
    scene.ledger.fingerprints.insert((repo(), IssueId::GitHub(5)), fingerprint());

    let live = Condition::FingerprintLive { terminal: "t5".to_owned() };
    assert_eq!(scene.state(), at(Step::Queued, [live]));
}

#[test]
fn an_errored_agent_that_carries_a_queued_issues_fingerprint_waits_for_whoever_closes_it() {
    // Setup
    let queued = || {
        let mut scene = Scene::queued();
        scene.ledger.fingerprints.insert((repo(), IssueId::GitHub(5)), fingerprint());
        scene
    };
    let idle = TerminalInfo { address: "t6".to_owned(), ..agent("implement", "idle") };
    let without_aeon = queued().agent("implement", "error");
    let with_aeon = queued().agent("implement", "error").terminal(aeon());
    let beside_an_idle_one = queued().terminal(idle).agent("implement", "error");

    // Execute
    let states = [without_aeon.state(), with_aeon.state(), beside_an_idle_one.state()];

    // Assert
    let waits = |with| at(Step::Queued, [Condition::AgentErrored { terminal: "t5".to_owned(), with }]);
    assert_eq!(states, [waits(AnswerFrom::Operator), waits(AnswerFrom::Aeon), waits(AnswerFrom::Operator)]);
}

#[test]
fn a_queued_issue_waits_while_its_worktree_carries_the_fingerprint_of_other_work() {
    let mut scene = Scene::queued();
    let other = Fingerprint::parse("thr-bbbbbb").expect("fingerprint");
    scene.ledger.fingerprints.insert((repo(), IssueId::GitHub(5)), fingerprint());
    scene.project.checkouts = Observed::Fresh(vec![checkout(Some(other.clone()))]);

    let carries = Condition::WorktreeCarriesOther { path: PathBuf::from(WORKTREE), fingerprint: other };
    assert_eq!(scene.state(), at(Step::Queued, [carries]));
}

#[test]
fn a_listed_issue_at_another_stage_is_not_ready() {
    let scene = Scene::of(project(vec![issue(5, Stage::UnderSpecified)]));

    assert_eq!(scene.state(), at(Step::Queued, [Condition::NotReady { stage: Stage::UnderSpecified }]));
}

#[test]
fn an_offered_issue_with_an_open_question_waits_on_the_operator_and_takes_no_slot() {
    // Setup
    let mut scene = Scene::queued();
    let question =
        OpenIssueQuestion { thread: "thr-7".to_owned(), repo: "acme/app".to_owned(), issue: "#5".to_owned() };
    scene.ledger.issue_questions.push(question);

    // Execute
    let (waiting, dispatched) = (scene.state(), scene.view_at(NOW, |view| forecast_dispatch(view).dispatched));
    scene.overlay.withdraw_question("thr-7");
    let withdrawn = scene.state();

    // Assert
    assert_eq!(waiting, at(Step::Queued, [Condition::StartWithOperator { thread: "thr-7".to_owned() }]));
    assert!(dispatched.is_empty(), "{dispatched:?}");
    assert_eq!(withdrawn, at(Step::Queued, []));
}

#[test]
fn a_listed_issue_that_left_the_triage_stage_in_this_pass_has_no_state_and_is_not_launched() {
    // Setup
    let mut scene = Scene::queued();
    scene.overlay.leave_triage_stage(&repo(), &IssueId::GitHub(5));

    // Execute
    let (state, launches) = (scene.state_at(NOW), scene.launches());

    // Assert
    assert_eq!(state, None);
    assert!(!launches);
}

#[test]
fn an_issue_marked_ready_by_someone_else_waits_on_the_operator() {
    let ready = QueuedIssue { stage_actor: Some("mallory".to_owned()), ..issue(5, Stage::Ready) };
    let scene = Scene::of(project(vec![ready]));

    assert_eq!(scene.state(), at(Step::Queued, [Condition::UntrustedReady { actor: "mallory".to_owned() }]));
}

#[test]
fn a_claimed_issue_is_implementing_while_its_agent_lives() {
    let busy = Scene::claimed().agent("implement", "working");
    let resting = Scene::claimed().agent("implement", "idle");

    let expected = at(Step::Implementation, [Condition::Implementing]);
    assert_eq!((busy.state(), resting.state()), (expected.clone(), expected));
}

#[test]
fn a_claimed_issue_no_agent_runs_waits_on_the_live_aeon_and_else_on_the_operator() {
    let with_aeon = Scene::claimed().terminal(aeon());
    let without = Scene::claimed();

    let waits = |with| at(Step::Implementation, [Condition::NoAgent { with }]);
    assert_eq!((with_aeon.state(), without.state()), (waits(AnswerFrom::Aeon), waits(AnswerFrom::Operator)));
}

#[test]
fn a_claimed_issue_that_egregore_never_dispatched_has_no_state() {
    let by_a_person = Scene::of(project(vec![issue(5, Stage::InProgress)]));

    let state = by_a_person.view_at(NOW, |view| state_of(view, &repo(), &IssueId::GitHub(5)));

    assert_eq!(state, None);
}

#[test]
fn a_claimed_issue_without_a_fingerprint_is_implementing_while_its_branch_has_a_managed_worktree() {
    let mut scene = Scene::of(project(vec![issue(5, Stage::InProgress)]));
    scene.project.worktrees = Observed::Fresh(vec![worktree(PullRequestBranchState::None)]);

    assert_eq!(scene.state().step, Step::Implementation);
}

#[test]
fn an_errored_agent_waits_on_the_live_aeon_and_else_on_the_operator() {
    let with_aeon = Scene::claimed().agent("implement", "error").terminal(aeon());
    let without = Scene::claimed().agent("implement", "error");

    let waits = |with| at(Step::Implementation, [Condition::AgentErrored { terminal: "t5".to_owned(), with }]);
    assert_eq!((with_aeon.state(), without.state()), (waits(AnswerFrom::Aeon), waits(AnswerFrom::Operator)));
}

#[test]
fn a_resting_agent_with_an_open_question_waits_on_whoever_has_it_and_is_not_implementing() {
    let state = |with| Scene::claimed().agent("implement", "idle").ask(question(with)).state();

    let waits = |with| at(Step::Implementation, [Condition::Question { id: "q-3".to_owned(), with }]);
    assert_eq!(state(AnswerFrom::Aeon), waits(AnswerFrom::Aeon));
    assert_eq!(state(AnswerFrom::Operator), waits(AnswerFrom::Operator));
}

#[test]
fn a_file_request_waits_on_the_operator() {
    let request = RequestKind::Approval { title: "Approve 1 file".to_owned() };
    let scene = Scene::claimed().agent("implement", "idle").ask(request);

    let waits = Condition::FileRequest { id: "q-3".to_owned(), title: "Approve 1 file".to_owned() };
    assert_eq!(scene.state(), at(Step::Implementation, [waits]));
}

#[test]
fn a_specced_claim_without_a_spec_is_writing_it() {
    let mut scene = Scene::claimed().agent("spec", "working");
    scene.project.spec_enabled = true;
    scene.ledger.unspecced.insert((repo(), IssueId::GitHub(5)), 1);

    assert_eq!(scene.state(), at(Step::Spec, [Condition::WritingSpec]));
}

#[test]
fn a_spec_agent_still_working_after_it_submitted_is_writing_the_spec() {
    let scene = Scene::specced(SpecReview::WithAeon).agent("spec", "working");

    assert_eq!(scene.state(), at(Step::SpecReview, [Condition::WritingSpec]));
}

#[test]
fn a_submitted_spec_waits_on_the_aeon_and_for_one_to_start() {
    let with_aeon = Scene::specced(SpecReview::WithAeon).agent("spec", "done").terminal(aeon());
    let without = Scene::specced(SpecReview::WithAeon).agent("spec", "done");

    assert_eq!(with_aeon.state(), at(Step::SpecReview, [Condition::SpecWithAeon]));
    assert_eq!(without.state(), at(Step::SpecReview, [Condition::NoLiveAeon]));
}

#[test]
fn a_spec_to_approve_waits_on_the_operator() {
    let on_the_board = Scene::specced(SpecReview::WithOperator);
    let mut no_aeon = Scene::specced(SpecReview::WithAeon);
    no_aeon.config = config(TWO_SLOTS);

    let expected = at(Step::SpecReview, [Condition::SpecWithOperator]);
    assert_eq!((on_the_board.state(), no_aeon.state()), (expected.clone(), expected));
}

#[test]
fn an_approved_spec_stays_in_review_with_what_holds_the_implementing_agent() {
    let mut scene = Scene::specced(ruled(SpecVerdict::Approved)).terminal(other_agent());
    scene.config = config(ONE_SLOT);

    let skipped = vec![SkippedEntry { entry: "claude/sonnet".to_owned(), reason: claude_full() }];
    let waits = Condition::NoFreeSlot { role: Role::Implementation, skipped };
    assert_eq!(scene.state(), at(Step::SpecReview, [waits]));
}

#[test]
fn an_errored_implementing_agent_holds_the_spec_hand_over_and_an_errored_spec_agent_does_not() {
    // Setup
    let implementer = Scene::specced(ruled(SpecVerdict::Approved)).agent("implement", "error");
    let writer = Scene::specced(ruled(SpecVerdict::Approved)).agent("spec", "error");

    // Execute
    let (held, handed_over) = (implementer.spec_handover(), writer.spec_handover());

    // Assert
    let errored = Condition::AgentErrored { terminal: "t5".to_owned(), with: AnswerFrom::Operator };
    assert_eq!((implementer.state(), held), (at(Step::SpecReview, [errored]), Vec::new()));
    assert_eq!((writer.state(), handed_over.len()), (at(Step::SpecReview, []), 1));
}

#[test]
fn a_spec_that_waits_for_a_ruling_shows_beside_what_its_open_pull_request_waits_for() {
    // Setup
    let beside_ci = |review| {
        let mut scene = Scene::specced(review);
        scene.project.open_prs =
            Observed::Fresh(vec![OpenPullRequest { ci: HeadCi::Unfinished, ..hand_opened_pull_request() }]);
        scene
    };
    let with_operator = beside_ci(SpecReview::WithOperator).agent("spec", "done");
    let with_aeon = beside_ci(SpecReview::WithAeon).agent("spec", "done").terminal(aeon());
    let without_aeon = beside_ci(SpecReview::WithAeon).agent("spec", "done");
    let still_writing = beside_ci(SpecReview::WithAeon).agent("spec", "working");

    // Execute
    let states = [with_operator.state(), with_aeon.state(), without_aeon.state(), still_writing.state()];

    // Assert
    let beside_ci = |conditions: &[Condition]| at(Step::PullRequest, [conditions, &[Condition::Ci]].concat());
    assert_eq!(
        states,
        [
            beside_ci(&[Condition::SpecWithOperator]),
            beside_ci(&[Condition::SpecWithAeon]),
            beside_ci(&[Condition::NoLiveAeon]),
            beside_ci(&[Condition::NoLiveAeon, Condition::WritingSpec]),
        ]
    );
}

/// Issue #5 with a spec before the operator, and a pull request that review triage holds.
fn specced_beside_a_held_pull_request() -> Scene {
    let mut scene = Scene::specced(SpecReview::WithOperator);
    let held = OpenPullRequest { review_triage: Some(verdict("failure")), ..pull_request() };
    scene.project.open_prs = Observed::Fresh(vec![held]);
    scene
}

#[test]
fn an_agent_on_the_pull_request_hides_neither_the_ruling_a_spec_waits_for_nor_its_own_work() {
    // Setup
    let working = specced_beside_a_held_pull_request().agent("implement", "working");
    let errored = specced_beside_a_held_pull_request().agent("implement", "error");

    // Execute
    let (working, errored) = (working.state().conditions, errored.state().conditions);

    // Assert
    let held = Condition::HeldByReviewTriage { reason: "Classifier held diff".to_owned() };
    for expected in [
        Condition::SpecWithOperator,
        held.clone(),
        Condition::AnsweringReview,
        Condition::FingerprintLive { terminal: "t5".to_owned() },
    ] {
        assert!(working.contains(&expected), "no {expected:?} in {working:?}");
    }
    let stopped = Condition::AgentErrored { terminal: "t5".to_owned(), with: AnswerFrom::Operator };
    for expected in [Condition::SpecWithOperator, held, stopped] {
        assert!(errored.contains(&expected), "no {expected:?} in {errored:?}");
    }
}

#[test]
fn a_spec_agent_that_repairs_the_pull_request_does_not_hide_the_ruling_its_spec_waits_for() {
    // Setup
    let mut scene = Scene::specced(SpecReview::WithOperator).agent("spec", "working");
    let red = OpenPullRequest { ci: HeadCi::Failed(failure()), ..pull_request() };
    scene.project.open_prs = Observed::Fresh(vec![red]);

    // Execute
    let conditions = scene.state().conditions;

    // Assert
    assert!(conditions.contains(&Condition::SpecWithOperator), "{conditions:?}");
}

#[test]
fn an_agent_asked_to_stop_beside_a_waiting_spec_waits_for_a_resume() {
    // Setup
    let mut scene = Scene::specced(SpecReview::WithOperator).asked_to_stop("implement", "idle");
    let unfinished = OpenPullRequest { ci: HeadCi::Unfinished, ..pull_request() };
    scene.project.open_prs = Observed::Fresh(vec![unfinished]);

    // Execute
    let conditions = scene.paused();

    // Assert
    assert!(conditions.contains(&Condition::PollingPaused), "{conditions:?}");
}

#[test]
fn a_denied_spec_goes_back_to_the_spec_step() {
    let scene = Scene::specced(ruled(SpecVerdict::Denied)).agent("spec", "done");

    assert_eq!(scene.state(), at(Step::Spec, [Condition::WritingSpec]));
}

#[test]
fn a_spec_for_an_issue_claimed_before_fingerprints_existed_waits_on_the_operator() {
    let mut scene = Scene::specced(SpecReview::WithAeon);
    scene.ledger.fingerprints.clear();

    assert_eq!(scene.state(), at(Step::SpecReview, [Condition::NoFingerprint]));
}

#[test]
fn an_unfinished_run_waits_on_ci() {
    let scene = Scene::with_pull_request(|pr| pr.ci = HeadCi::Unfinished);

    assert_eq!(scene.state(), at(Step::PullRequest, [Condition::Ci]));
}

#[test]
fn a_run_that_ended_neither_way_waits_on_the_operator() {
    let scene = Scene::with_pull_request(|pr| pr.ci = HeadCi::Other("cancelled".to_owned()));

    let waits = Condition::CiInconclusive { conclusion: "cancelled".to_owned() };
    assert_eq!(scene.state(), at(Step::PullRequest, [waits]));
}

#[test]
fn a_red_head_gives_when_its_repair_starts_and_is_fixing_ci_from_then_on() {
    // Setup
    let mut scene = Scene::red();
    scene.project.ci.repair_delay_minutes = 10;

    // Execute
    let before = scene.state_at(699).expect("state");
    let after = scene.state_at(700).expect("state");

    // Assert
    let delay = Condition::CiRepairDelay { starts_at: 700 };
    assert_eq!(delay.until(), Some(700));
    assert_eq!(before, at(Step::PullRequest, [delay]));
    assert_eq!(after, at(Step::PullRequest, [Condition::FixingCi]));
}

#[test]
fn a_red_head_whose_earlier_head_failed_too_counts_the_repair_delay_from_the_first_failure() {
    // Setup
    let mut scene = Scene::red();
    scene.project.ci.repair_delay_minutes = 10;
    scene.project.failing_since = Observed::Fresh(BTreeMap::from([(50, 40)]));

    // Execute
    let before = scene.state_at(639).expect("state");
    let after = scene.state_at(640).expect("state");

    // Assert
    assert_eq!(before, at(Step::PullRequest, [Condition::CiRepairDelay { starts_at: 640 }]));
    assert_eq!(after, at(Step::PullRequest, [Condition::FixingCi]));
}

#[test]
fn a_red_head_with_no_attempts_left_waits_on_the_operator() {
    let mut scene = Scene::red();
    let attempts = scene.project.ci.max_repair_attempts;
    scene.ledger.ci_repair_attempts.insert((repo(), 50, "sha-50".to_owned()), attempts);

    let used_up = Condition::RepairAttemptsUsedUp { repair: Repair::Ci, attempts: u64::from(attempts) };
    assert_eq!(scene.state(), at(Step::PullRequest, [used_up]));
}

/// Issue #5's pull request, whose head `sha-50` review triage sent back.
fn sent_back() -> Scene {
    Scene::with_pull_request(|pr| {
        pr.review_triage = Some(ci_verdict("failure", "Sent back to the agent: diff (different)"));
    })
}

#[test]
fn a_change_that_review_triage_sent_back_goes_to_an_agent_once_and_then_waits_on_the_operator() {
    // Setup
    let mut scene = sent_back().agent("implement", "idle");

    // Execute
    let sent = scene.view_at(NOW, |view| CiRepair.reconcile(view));
    let due = scene.state();
    scene.ledger.sent_back_heads.insert((repo(), 50), BTreeSet::from(["sha-50".to_owned()]));
    let sent_again = scene.view_at(NOW, |view| CiRepair.reconcile(view));
    let left_as_it_is = scene.state();

    // Assert
    let [Intent { effect: Effect::MessageAgent { purpose, .. }, .. }] = sent.as_slice() else {
        panic!("one message to the agent: {sent:?}");
    };
    assert!(purpose.message().contains("diff (different)"), "{}", purpose.message());
    assert!(sent_again.is_empty(), "{sent_again:?}");
    let reason = "Sent back to the agent: diff (different)".to_owned();
    assert_eq!(due, at(Step::PullRequest, [Condition::AnsweringReview]));
    assert_eq!(left_as_it_is, at(Step::PullRequest, [Condition::HeldByReviewTriage { reason }]));
}

#[test]
fn an_agent_told_of_a_sent_back_change_signs_its_comments_with_its_model_and_its_marker() {
    // Setup
    let mut implementing = agent("implement", "idle");
    implementing.labels.insert(MODEL_LABEL.to_owned(), "opus".to_owned());
    let scene = sent_back().terminal(implementing);

    // Execute
    let sent = scene.view_at(NOW, |view| CiRepair.reconcile(view));

    // Assert
    let [Intent { effect: Effect::MessageAgent { purpose, .. }, .. }] = sent.as_slice() else {
        panic!("one message to the agent: {sent:?}");
    };
    let signature = "this text:\n\n```\nWritten by opus.\n\n<!-- egregore:agent issue-5 -->\n```";
    assert!(purpose.message().ends_with(signature), "{}", purpose.message());
}

#[test]
fn send_backs_run_out_over_all_heads_of_a_pull_request_and_apart_from_its_ci_repairs() {
    // Setup
    let mut scene = sent_back();
    let limit = scene.project.ci.max_repair_attempts;
    scene.ledger.ci_repair_attempts.insert((repo(), 50, "sha-50".to_owned()), limit);
    let mut switched_off = sent_back();
    switched_off.project.ci.max_repair_attempts = 0;

    // Execute
    let after_spent_ci_repairs = scene.state();
    scene.ledger.sent_back_heads.insert((repo(), 50), (0..limit).map(|head| format!("old-{head}")).collect());
    let after_spent_send_backs = scene.state();
    let with_no_attempts = switched_off.state();

    // Assert
    let used_up = |attempts| Condition::RepairAttemptsUsedUp { repair: Repair::SendBack, attempts };
    assert_eq!(after_spent_ci_repairs, at(Step::PullRequest, [Condition::AnsweringReview]));
    assert_eq!(after_spent_send_backs, at(Step::PullRequest, [used_up(u64::from(limit))]));
    assert_eq!(with_no_attempts, at(Step::PullRequest, [used_up(0)]));
}

#[test]
fn a_sent_back_change_that_the_maintainer_approved_goes_to_no_agent() {
    let mut scene = sent_back();
    let open_prs = scene.project.open_prs.as_ref().expect("read").iter().cloned();
    scene.project.open_prs =
        Observed::Fresh(open_prs.map(|pr| OpenPullRequest { approval: Approval::Maintainer, ..pr }).collect());

    let repairs = scene.view_at(NOW, |view| CiRepair.reconcile(view));

    assert!(repairs.is_empty(), "{repairs:?}");
}

#[test]
fn a_red_head_that_review_triage_holds_shows_no_wait_on_the_operator() {
    let scene = Scene::with_pull_request(|pr| {
        pr.ci = HeadCi::Failed(failure());
        pr.review_triage = Some(verdict("failure"));
    });

    assert_eq!(scene.state(), at(Step::PullRequest, [Condition::FixingCi]));
}

#[test]
fn a_passed_head_without_a_final_verdict_waits_on_review_triage() {
    let none = Scene::with_pull_request(|pr| pr.review_triage = None);
    let pending = Scene::with_pull_request(|pr| pr.review_triage = Some(verdict("pending")));

    let expected = at(Step::PullRequest, [Condition::ReviewTriage]);
    assert_eq!((none.state(), pending.state()), (expected.clone(), expected));
}

#[test]
fn a_held_verdict_waits_on_the_operator_and_a_working_agent_is_answering_it() {
    let resting = Scene::with_pull_request(|pr| pr.review_triage = Some(verdict("failure")));
    let answering =
        Scene::with_pull_request(|pr| pr.review_triage = Some(verdict("failure"))).agent("implement", "working");

    let held = Condition::HeldByReviewTriage { reason: "Classifier held diff".to_owned() };
    assert_eq!(resting.state(), at(Step::PullRequest, [held.clone()]));
    assert_eq!(answering.state(), at(Step::PullRequest, [held, Condition::AnsweringReview]));
}

#[test]
fn an_archon_has_a_verdict_to_hear_until_it_heard_it_and_a_barred_one_holds_it() {
    // Setup: no configured archon is called `gone`.
    let scene = |archon: &str| {
        let mut scene = Scene::held_by_triage();
        let projects = "[projects.\"acme/app\"]\npath = \"/repo\"\n[archons.herald]\nimplement_in = [\"acme/app\"]\n";
        scene.config = config(&format!("{TWO_SLOTS}{projects}"));
        scene.ledger.archon_worktrees.push(ArchonWorktree {
            repo: repo(),
            branch: BRANCH.to_owned(),
            archon: archon.to_owned(),
            path: PathBuf::from(WORKTREE),
            fingerprint: fingerprint(),
        });
        scene
    };
    let heard = |archon: &str| {
        let mut scene = scene(archon);
        scene.ledger.handed_over_verdicts.insert((repo(), 50, "sha-50".to_owned()), verdict("failure"));
        scene
    };
    let held = Condition::HeldByReviewTriage { reason: "Classifier held diff".to_owned() };
    let barred = Condition::BarredArchon { archon: "gone".to_owned(), repo: repo() };

    // Execute
    let paused = [scene("herald"), heard("herald"), scene("gone"), heard("gone")].map(|scene| scene.paused());

    // Assert
    let expected =
        [vec![held.clone(), Condition::PollingPaused], vec![held.clone()], vec![held.clone(), barred], vec![held]];
    assert_eq!(paused, expected);
}

#[test]
fn a_held_head_from_an_updated_approved_branch_waits_for_a_fresh_approval() {
    let mut scene = Scene::with_pull_request(|pr| pr.review_triage = Some(verdict("failure")));
    scene.ledger.reapproval_heads.insert((repo(), 50, "sha-50".to_owned()));

    assert_eq!(scene.state(), at(Step::PullRequest, [Condition::AwaitsReapproval]));
}

#[test]
fn an_unresolved_thread_is_answered_by_an_agent() {
    let scene = Scene::with_pull_request(|pr| pr.unresolved_threads = true).agent("implement", "idle");

    assert_eq!(scene.state(), at(Step::PullRequest, [Condition::AnsweringReview]));
}

fn comment(target: CommentTarget) -> ForgeComment {
    ForgeComment {
        id: 1,
        kind: CommentKind::Comment,
        target,
        author: "acme".to_owned(),
        author_can_write: true,
        body: "Please rename this.".to_owned(),
        url: String::new(),
        location: None,
        created_at_epoch_secs: 500,
    }
}

#[test]
fn an_unhandled_comment_is_answered_by_an_agent() {
    let mut scene = Scene::with_pull_request(|_| {}).agent("implement", "idle");
    scene.project.comments = Observed::Fresh(vec![comment(CommentTarget::PullRequest(50))]);

    let expected = [Condition::AnsweringReview, Condition::Merge];
    assert_eq!(scene.state(), at(Step::PullRequest, expected));
}

#[test]
fn a_busy_agent_on_a_pull_request_with_nothing_to_answer_is_implementing() {
    let scene = Scene::with_pull_request(|_| {}).agent("implement", "working");

    let expected = [Condition::Implementing, Condition::Merge];
    assert_eq!(scene.state(), at(Step::PullRequest, expected));
}

#[test]
fn a_passed_pull_request_waits_on_egregore_for_the_merge() {
    let clean = Scene::with_pull_request(|_| {});
    let computing = Scene::with_pull_request(|pr| pr.mergeable = Mergeability::Unknown);

    let expected = at(Step::PullRequest, [Condition::Merge]);
    assert_eq!((clean.state(), computing.state()), (expected.clone(), expected));
}

#[test]
fn a_passed_pull_request_that_egregore_does_not_merge_says_why() {
    let mut by_hand = Scene::with_pull_request(|_| {});
    by_hand.project.auto_merge = AutoMergeMode::Off;
    let mut red_branch = Scene::with_pull_request(|_| {});
    red_branch.project.default_branch_failure = Observed::Fresh(Some("https://ci.example/9".to_owned()));
    let blocked = Scene::with_pull_request(|pr| pr.mergeable = Mergeability::Blocked);
    let stacked = Scene::with_pull_request(|pr| pr.base_ref = "egregore/issue-4".to_owned());

    let waits = |condition| at(Step::PullRequest, [condition]);
    assert_eq!(by_hand.state(), waits(Condition::MergeByHand));
    assert_eq!(red_branch.state(), waits(Condition::DefaultBranchRed));
    assert_eq!(blocked.state(), waits(Condition::MergeBlocked));
    assert_eq!(stacked.state(), waits(Condition::StackedOn { base: "egregore/issue-4".to_owned() }));
}

#[test]
fn a_conflicting_head_is_resolved_by_an_agent_until_its_attempts_run_out() {
    let mut scene = Scene::with_pull_request(|pr| pr.mergeable = Mergeability::Conflicting);
    let resolving = scene.state();
    let attempts = u64::from(scene.project.ci.max_repair_attempts);
    scene.ledger.conflict_repair_attempts.insert((repo(), 50, "sha-50".to_owned()), attempts);

    let used_up = Condition::RepairAttemptsUsedUp { repair: Repair::Conflict, attempts };
    assert_eq!(resolving, at(Step::PullRequest, [Condition::ResolvingConflict]));
    assert_eq!(scene.state(), at(Step::PullRequest, [used_up]));
}

#[test]
fn a_conflict_on_a_branch_without_a_managed_worktree_waits_on_an_agent_while_attempts_are_left() {
    let mut scene = Scene::with_pull_request(|pr| pr.mergeable = Mergeability::Conflicting);
    scene.project.worktrees = Observed::Fresh(Vec::new());

    assert_eq!(scene.state(), at(Step::PullRequest, [Condition::ResolvingConflict]));
}

#[test]
fn a_comment_on_a_claimed_issue_no_agent_runs_is_taken_by_a_new_agent_once_a_slot_is_free() {
    // Setup
    let mut scene = Scene::claimed();
    scene.project.comments = Observed::Fresh(vec![comment(CommentTarget::Issue(5))]);

    // Execute
    let free = scene.state();
    scene.config = config(ONE_SLOT);
    scene.terminals.push(other_agent());
    let full = scene.state();

    // Assert
    assert_eq!(free, at(Step::Implementation, [Condition::Implementing]));
    let names: Vec<&str> = full.conditions.iter().map(Condition::name).collect();
    assert_eq!(names, ["no_free_slot"]);
}

#[test]
fn a_repair_waits_while_its_branch_is_checked_out_without_its_fingerprint() {
    let mut scene = Scene::red();
    scene.project.checkouts = Observed::Fresh(vec![checkout(None)]);

    let elsewhere = Condition::CheckedOutElsewhere { branch: BRANCH.to_owned(), path: PathBuf::from(WORKTREE) };
    assert_eq!(scene.state(), at(Step::PullRequest, [elsewhere]));
}

#[test]
fn a_repair_for_a_resting_agent_waits_for_its_slot() {
    let mut scene = Scene::red().agent("implement", "idle").terminal(other_agent());
    scene.config = config(ONE_SLOT);

    let waits = Condition::AgentWithoutSlot { terminal: "t5".to_owned(), reason: claude_full() };
    assert_eq!(scene.state(), at(Step::PullRequest, [waits]));
}

#[test]
fn a_denial_waits_for_its_spec_agents_slot_and_once_told_the_agent_is_writing() {
    // Setup
    let mut scene = Scene::specced(ruled(SpecVerdict::Denied)).agent("spec", "done");
    scene.config = config(&format!("[aeon]\n\n{ONE_SLOT}"));
    let told = scene.spec_handover();
    scene.terminals.push(other_agent());

    // Execute
    let held = scene.state();
    for spec in scene.ledger.awaiting_handover.values_mut() {
        spec.delivered.extend(told.iter().filter_map(|intent| intent.key.clone()));
    }
    let heard = scene.state();

    // Assert
    let waits = Condition::AgentWithoutSlot { terminal: "t5".to_owned(), reason: claude_full() };
    assert_eq!((held, heard), (at(Step::Spec, [waits]), at(Step::Spec, [Condition::WritingSpec])));
}

#[test]
fn an_unclaimed_issue_whose_factory_pull_request_is_open_shows_it_and_gets_no_second_agent() {
    // Setup
    let mut in_worktree = Scene::unclaimed_with_pull_request();
    in_worktree.project.worktrees = Observed::Fresh(vec![worktree(PullRequestBranchState::Open)]);
    let mut fingerprinted = Scene::unclaimed_with_pull_request();
    fingerprinted.ledger.fingerprints.insert((repo(), IssueId::GitHub(5)), fingerprint());

    // Execute
    let states = [in_worktree.state().step, fingerprinted.state().step];
    let launches = [in_worktree.launches(), fingerprinted.launches()];

    // Assert
    assert_eq!((states, launches), ([Step::PullRequest; 2], [false; 2]));
}

#[test]
fn an_unclaimed_issue_with_only_a_hand_opened_pull_request_stays_queued_for_dispatch() {
    let scene = Scene::unclaimed_with_pull_request();

    assert_eq!((scene.state(), scene.launches()), (at(Step::Queued, []), true));
}

/// A pull request that a person opened for issue #5, which passed CI and review triage.
fn hand_opened_pull_request() -> OpenPullRequest {
    OpenPullRequest {
        body: "Closes #5".to_owned(),
        review_triage: Some(verdict("success")),
        ..passed_pr(50, "fix-five")
    }
}

/// Issue #5 unclaimed and passing the filter, with a pull request opened by hand that `edit` changes.
fn hand_opened(edit: impl FnOnce(&mut OpenPullRequest)) -> Scene {
    let mut scene = Scene::dispatchable();
    let mut pr = hand_opened_pull_request();
    edit(&mut pr);
    scene.project.open_prs = Observed::Fresh(vec![pr]);
    scene.project.pickup_issues = Observed::Fresh(BTreeSet::from([IssueId::GitHub(5)]));
    scene
}

#[test]
fn dispatch_leaves_an_issue_to_the_agent_repairing_its_hand_opened_pull_request_and_takes_it_beside_a_green_one() {
    // Setup
    let red = hand_opened(|pr| pr.ci = HeadCi::Failed(failure()));
    let green = hand_opened(|_| {});

    // Execute
    let repairs = red.view_at(NOW, |view| CiRepair.reconcile(view));
    let dispatched = [red.launches(), green.launches()];

    // Assert
    assert!(matches!(repairs.as_slice(), [Intent { effect: Effect::LaunchAgent(_), .. }]), "{repairs:?}");
    assert_eq!(dispatched, [false, true]);
}

#[test]
fn a_hand_opened_pull_request_in_the_filter_waits_on_an_agent_until_its_attempts_run_out() {
    // Setup
    let mut red = hand_opened(|pr| pr.ci = HeadCi::Failed(failure()));
    let mut conflicting = hand_opened(|pr| pr.mergeable = Mergeability::Conflicting);
    let limit = red.project.ci.max_repair_attempts;
    let head = (repo(), 50, "sha-50".to_owned());

    // Execute
    let repairing = [red.state(), conflicting.state()];
    red.ledger.ci_repair_attempts.insert(head.clone(), limit);
    conflicting.ledger.conflict_repair_attempts.insert(head, u64::from(limit));
    let used_up = [red.state(), conflicting.state()];

    // Assert
    let working = [Condition::FixingCi, Condition::ResolvingConflict];
    assert_eq!(repairing, working.map(|condition| at(Step::PullRequest, [condition])));
    for state in used_up {
        assert!(
            matches!(state.conditions.as_slice(), [Condition::RepairAttemptsUsedUp { .. }])
                && state.conditions[0].waits_on() == WaitsOn::Operator,
            "{state:?}"
        );
    }
}

#[test]
fn an_issue_waits_for_dispatch_only_while_none_of_its_pull_requests_has_a_fingerprint() {
    // Setup
    let mut scene = hand_opened(|_| {});
    let second = OpenPullRequest { body: "Closes #5".to_owned(), ..passed_pr(51, "fix-five-again") };
    let project = &mut scene.project;
    project.open_prs =
        Observed::Fresh(project.open_prs.as_ref().into_iter().flatten().cloned().chain([second]).collect());
    let underway =
        |scene: &Scene| scene.view_at(NOW, |view| super::issues_with_factory_pull_request(view, &scene.project));

    // Execute
    let before = underway(&scene);
    let own = Fingerprint::parse("pull-bbbbbb").expect("fingerprint");
    scene.ledger.pull_request_fingerprints.insert((repo(), 51), own);
    let after = underway(&scene);

    // Assert
    assert_eq!((before, after), (BTreeSet::new(), BTreeSet::from([IssueId::GitHub(5)])));
}

#[test]
fn an_issue_follows_its_own_pull_request_then_one_with_a_worktree_then_one_to_repair_then_the_lowest_number() {
    // Setup
    let own = Fingerprint::parse("issue-aaaaaa").expect("fingerprint");
    let closing = |number, branch: &str| OpenPullRequest { body: "Closes #5".to_owned(), ..passed_pr(number, branch) };
    let red = OpenPullRequest { ci: HeadCi::Failed(failure()), ..closing(52, "red") };
    let marked = OpenPullRequest { body: own.marker(), ..closing(55, "marked") };
    let mut open_prs = vec![
        closing(50, "first"),
        closing(51, "second"),
        red,
        closing(53, "with-worktree"),
        closing(54, "egregore/issue-5"),
        marked,
    ];
    let mut scene = hand_opened(|_| {});
    scene.ledger.fingerprints.insert((repo(), IssueId::GitHub(5)), own);
    let mut with_worktree = worktree(PullRequestBranchState::Open);
    with_worktree.worktree.branch = "with-worktree".to_owned();
    scene.project.worktrees = Observed::Fresh(vec![with_worktree]);

    // Execute
    let mut followed = Vec::new();
    while !open_prs.is_empty() {
        scene.project.open_prs = Observed::Fresh(open_prs.clone());
        let number = scene.view_at(NOW, |view| {
            super::pull_requests_by_issue(view, &scene.project).get(&IssueId::GitHub(5)).map(|pr| pr.number)
        });
        let number = number.expect("the issue has an open pull request");
        followed.push(number);
        open_prs.retain(|pr| pr.number != number);
    }

    // Assert
    assert_eq!(followed, [54, 55, 53, 52, 50, 51]);
}

#[test]
fn a_question_from_the_agent_repairing_a_hand_opened_pull_request_shows_on_its_issue() {
    // Setup
    let mut scene = hand_opened(|pr| pr.ci = HeadCi::Failed(failure()));
    let own = Fingerprint::parse("pull-bbbbbb").expect("fingerprint");
    scene.ledger.pull_request_fingerprints.insert((repo(), 50), own.clone());
    let closed = Fingerprint::parse("pull-aaaaaa").expect("fingerprint");
    scene.ledger.pull_request_fingerprints.insert((repo(), 40), closed);
    let mut repairing = agent("repair", "idle");
    repairing.labels.remove(ISSUE_LABEL);
    repairing.labels.insert(FINGERPRINT_LABEL.to_owned(), own.to_string());
    let scene = scene.terminal(repairing.clone()).ask(question(AnswerFrom::Operator));

    // Execute
    let state = scene.state();
    let issue = scene.view_at(NOW, |view| issue_of_agent(view, &repairing));

    // Assert
    let asked = Condition::Question { id: "q-3".to_owned(), with: AnswerFrom::Operator };
    assert!(state.conditions.contains(&asked), "{state:?}");
    assert_eq!(issue, Some((repo(), IssueId::GitHub(5))));
}

#[test]
fn a_claimed_issue_says_why_no_agent_repairs_its_pull_request() {
    // Setup
    let red = |edit: fn(&mut Scene)| {
        let mut scene = hand_opened(|pr| pr.ci = HeadCi::Failed(failure()));
        scene.project.issues = Observed::Fresh(vec![issue(5, Stage::InProgress)]);
        edit(&mut scene);
        scene.state()
    };

    // Execute
    let outside = red(|scene| scene.project.pickup_issues = Observed::Fresh(BTreeSet::new()));
    let unread = red(|scene| scene.project.pickup_issues = Observed::Skipped);
    let forked = red(|scene| {
        let Observed::Fresh(open_prs) = &mut scene.project.open_prs else { return };
        open_prs.iter_mut().for_each(|pr| pr.origin = PullRequestOrigin::Fork);
    });

    // Assert
    let waits = [outside, unread, forked].map(|state| {
        let first = state.conditions.first().cloned();
        first.map(|condition| (condition.waits_on(), condition))
    });
    let expected = [
        (WaitsOn::Operator, Condition::OutsideFilter),
        (WaitsOn::Egregore, Condition::FilterUnread),
        (WaitsOn::Operator, Condition::FromFork),
    ];
    assert_eq!(waits, expected.map(Some));
}

#[test]
fn dispatch_launches_nothing_while_the_open_pull_requests_are_unread() {
    let mut scene = Scene::dispatchable();
    assert!(scene.launches(), "the issue is dispatched while the pull requests are read");
    let failure = SourceFailure { call: "list pull requests", message: "HTTP 502".to_owned() };
    scene.project.open_prs = Observed::Failed(failure);
    let unblocked = scene.launches();
    scene.project.default_branch_failure = Observed::Fresh(Some("https://ci.example/9".to_owned()));

    assert!(!unblocked);
    assert_eq!(scene.state(), at(Step::Queued, [Condition::DefaultBranchRed]));
}

#[test]
fn an_unclaimed_issue_with_a_pull_request_gets_no_agent_while_the_worktrees_are_unread() {
    let mut scene = Scene::unclaimed_with_pull_request();
    scene.project.worktrees =
        Observed::Failed(SourceFailure { call: "list worktrees", message: "exit 128".to_owned() });

    assert!(!scene.launches());
}

#[test]
fn a_reopened_issue_whose_new_spec_waits_is_in_review_although_its_old_pull_request_merged() {
    let mut scene = Scene::specced(SpecReview::WithOperator);
    scene.project.worktrees = Observed::Fresh(vec![worktree(PullRequestBranchState::Merged)]);

    assert_eq!(scene.state(), at(Step::SpecReview, [Condition::SpecWithOperator]));
}

#[test]
fn an_unresolved_thread_no_agent_can_answer_waits_on_whoever_starts_one() {
    let without = Scene::with_pull_request(|pr| pr.unresolved_threads = true);
    let errored = Scene::with_pull_request(|pr| pr.unresolved_threads = true).agent("implement", "error");

    let no_agent = Condition::NoAgent { with: AnswerFrom::Operator };
    let stopped = Condition::AgentErrored { terminal: "t5".to_owned(), with: AnswerFrom::Operator };
    assert_eq!(without.state(), at(Step::PullRequest, [no_agent]));
    assert_eq!(errored.state(), at(Step::PullRequest, [stopped]));
}

#[test]
fn an_unlisted_issue_with_an_open_pull_request_still_has_a_state() {
    let mut scene = Scene::with_pull_request(|_| {});
    scene.project.issues = Observed::Fresh(Vec::new());

    assert_eq!(scene.state(), at(Step::PullRequest, [Condition::Merge]));
}

#[test]
fn a_merged_pull_request_ends_the_issue_unless_an_agent_still_works_under_its_fingerprint() {
    // Setup
    let mut resting = Scene::claimed().agent("implement", "idle");
    resting.project.issues = Observed::Fresh(Vec::new());
    resting.project.worktrees = Observed::Fresh(vec![worktree(PullRequestBranchState::Merged)]);
    let mut closed = Scene::claimed();
    closed.project.closed_prs = Observed::Fresh(vec![ClosedPullRequest {
        number: 50,
        title: "Load the manifest".to_owned(),
        url: String::new(),
        head_ref: BRANCH.to_owned(),
        base_ref: "main".to_owned(),
        labels: Vec::new(),
        merged: true,
        closed_at_epoch_secs: 900,
        body: String::new(),
    }]);
    let mut reopened = Scene::claimed().agent("implement", "working");
    reopened.project.worktrees = Observed::Fresh(vec![worktree(PullRequestBranchState::Merged)]);

    // Execute
    let states = (resting.state(), closed.state(), reopened.state());

    // Assert
    let merged = at(Step::Merged, []);
    assert_eq!(states, (merged.clone(), merged, at(Step::Implementation, [Condition::Implementing])));
}

#[test]
fn an_issue_the_pass_shows_nothing_of_has_no_state() {
    assert_eq!(Scene::of(project(Vec::new())).state_at(NOW), None);
}

#[test]
fn an_entry_under_two_cooldowns_names_the_harness_one_unless_the_model_one_ends_later() {
    // Setup
    let conditions = |harness_until, model_until| {
        let mut scene = Scene::queued();
        scene.ledger.cooling_harnesses.insert("claude".to_owned(), harness_until);
        scene.ledger.cooling_models.insert(("claude".to_owned(), "sonnet".to_owned()), model_until);
        scene.state().conditions
    };

    // Execute
    let (model_first, together) = (conditions(NOW + 3_600, NOW + 300), conditions(NOW + 300, NOW + 300));

    // Assert
    let cooling = |until| {
        let reason = HoldReason::HarnessCooling { harness: "claude".to_owned(), until };
        let skipped = vec![SkippedEntry { entry: "claude/sonnet".to_owned(), reason }];
        vec![Condition::NoFreeSlot { role: Role::Implementation, skipped }]
    };
    assert_eq!((model_first, together), (cooling(NOW + 3_600), cooling(NOW + 300)));
}

#[test]
fn a_cooldown_of_another_model_on_the_harness_holds_nothing() {
    let mut scene = Scene::queued();
    scene.ledger.cooling_models.insert(("claude".to_owned(), "opus".to_owned()), NOW + 300);

    assert_eq!(scene.state(), at(Step::Queued, []));
}

#[test]
fn a_queued_issue_whose_worktree_carries_its_own_fingerprint_is_dispatched_again() {
    let mut scene = Scene::dispatchable();
    scene.ledger.fingerprints.insert((repo(), IssueId::GitHub(5)), fingerprint());
    scene.project.checkouts = Observed::Fresh(vec![checkout(Some(fingerprint()))]);

    assert_eq!((scene.state(), scene.launches()), (at(Step::Queued, []), true));
}

#[test]
fn an_implementing_agent_launched_earlier_in_the_pass_takes_over_the_approved_spec() {
    let mut scene = Scene::specced(ruled(SpecVerdict::Approved));
    scene.overlay.launched_agents.push(agent("implement", "working"));

    assert_eq!(scene.state(), at(Step::Implementation, [Condition::Implementing]));
}

#[test]
fn a_claim_whose_spec_was_handed_over_is_implementing_in_a_project_with_the_spec_stage() {
    let mut scene = Scene::claimed().agent("implement", "working");
    scene.project.spec_enabled = true;

    assert_eq!(scene.state(), at(Step::Implementation, [Condition::Implementing]));
}

#[test]
fn an_agent_carrying_the_issues_fingerprint_works_for_it_without_an_issue_label() {
    let mut unlabelled = agent("repair", "working");
    unlabelled.labels.remove(ISSUE_LABEL);
    let scene = Scene::claimed().terminal(unlabelled);

    assert_eq!(scene.state(), at(Step::Implementation, [Condition::Implementing]));
}

#[test]
fn an_agent_works_for_the_issue_that_holds_its_fingerprint_else_for_the_one_its_label_names() {
    // Setup
    let scene = Scene::claimed();
    let mut relabelled = agent("repair", "working");
    relabelled.labels.insert(ISSUE_LABEL.to_owned(), "#9".to_owned());

    // Execute
    let issues = scene.view_at(NOW, |view| [&relabelled, &other_agent()].map(|agent| issue_of_agent(view, agent)));

    // Assert
    assert_eq!(issues, [5, 9].map(|number| Some((repo(), IssueId::GitHub(number)))));
}

#[test]
fn of_two_pull_requests_for_an_issue_the_one_with_a_managed_worktree_gives_the_state() {
    let mut scene = Scene::with_pull_request(|_| {});
    scene.ledger.fingerprints.clear();
    let by_hand = OpenPullRequest {
        number: 40,
        head_ref: "fix-five".to_owned(),
        body: "Closes #5".to_owned(),
        ci: HeadCi::Unfinished,
        ..pull_request()
    };
    scene.project.open_prs = Observed::Fresh(vec![by_hand, pull_request()]);

    assert_eq!(scene.state(), at(Step::PullRequest, [Condition::Merge]));
}

#[test]
fn an_unlisted_issue_that_still_owes_a_spec_has_a_state() {
    // Setup
    let mut scene = Scene::of(project(Vec::new()));
    scene.ledger.unspecced.insert((repo(), IssueId::GitHub(7)), 1);

    // Execute
    let states = scene.view_at(NOW, |view| work_states(view, &forecast_dispatch(view)));

    // Assert
    assert_eq!(states.into_keys().collect::<Vec<_>>(), [(repo(), IssueId::GitHub(7))]);
}

/// Issue #5 as `scene` has it, with its implementing agent resting while another agent holds the only slot.
fn resting_without_a_slot(scene: Scene) -> Scene {
    let mut scene = scene.agent("implement", "idle").terminal(other_agent());
    scene.config = config(ONE_SLOT);
    scene
}

fn letter() -> Letter {
    Letter {
        id: "l-1".to_owned(),
        subject: "q-3".to_owned(),
        about: "approved by acme".to_owned(),
        text: "Go ahead.".to_owned(),
        addressees: BTreeSet::new(),
    }
}

fn without_a_slot() -> Condition {
    Condition::AgentWithoutSlot { terminal: "t5".to_owned(), reason: claude_full() }
}

#[test]
fn a_resting_agent_waits_for_a_slot_only_while_something_is_due_to_it() {
    // Setup
    let quiet = resting_without_a_slot(Scene::claimed());
    let mut other_issue = resting_without_a_slot(Scene::claimed());
    let other = Fingerprint::parse("i9-bbbbbb").expect("fingerprint");
    other_issue.ledger.fingerprints.insert((repo(), IssueId::GitHub(9)), other);
    other_issue.project.comments = Observed::Fresh(vec![comment(CommentTarget::Issue(9))]);
    let mut commented = resting_without_a_slot(Scene::claimed());
    commented.project.comments = Observed::Fresh(vec![comment(CommentTarget::Issue(5))]);
    let mut told = resting_without_a_slot(Scene::claimed());
    told.ledger.letters.insert("issue-5".to_owned(), vec![letter()]);

    // Execute
    let states = [quiet, other_issue, commented, told].map(|scene| scene.state());

    // Assert
    let working = at(Step::Implementation, [Condition::Implementing]);
    let waiting = at(Step::Implementation, [without_a_slot()]);
    assert_eq!(states, [working.clone(), working, waiting.clone(), waiting]);
}

#[test]
fn a_resting_agent_on_a_pull_request_waits_for_a_slot_only_while_a_message_is_due() {
    // Setup
    let quiet = resting_without_a_slot(Scene::with_pull_request(|_| {}));
    let mut told = resting_without_a_slot(Scene::with_pull_request(|_| {}));
    told.ledger.letters.insert("issue-5".to_owned(), vec![letter()]);

    // Execute
    let states = [quiet.state(), told.state()];

    // Assert
    let waiting = at(Step::PullRequest, [Condition::Merge, without_a_slot()]);
    assert_eq!(states, [at(Step::PullRequest, [Condition::Merge]), waiting]);
}

#[test]
fn a_verdict_for_a_resting_agent_waits_for_its_slot() {
    // Setup
    let held = Scene::with_pull_request(|pr| pr.review_triage = Some(verdict("failure")));
    let mut scene = resting_without_a_slot(held);
    let status = CommitStatus { verdict: verdict("failure"), target_url: String::new(), created_at_epoch_secs: 900 };
    scene.project.triage_statuses = Observed::Fresh(BTreeMap::from([(50, status)]));

    // Execute
    let state = scene.state();

    // Assert
    let held = Condition::HeldByReviewTriage { reason: "Classifier held diff".to_owned() };
    assert_eq!(state, at(Step::PullRequest, [held, without_a_slot()]));
}

#[test]
fn a_denial_for_a_spec_agent_with_an_open_question_waits_only_on_the_question() {
    let scene = Scene::specced(ruled(SpecVerdict::Denied)).agent("spec", "idle").ask(question(AnswerFrom::Operator));

    let waits = Condition::Question { id: "q-3".to_owned(), with: AnswerFrom::Operator };
    assert_eq!(scene.state(), at(Step::Spec, [waits]));
}

#[test]
fn a_comment_reaches_the_pull_request_that_only_its_fingerprint_ties_to_the_issue() {
    let mut scene =
        Scene::with_pull_request(|pr| pr.head_ref = "load-the-manifest".to_owned()).agent("implement", "idle");
    scene.project.comments = Observed::Fresh(vec![comment(CommentTarget::PullRequest(50))]);

    assert_eq!(scene.state(), at(Step::PullRequest, [Condition::AnsweringReview, Condition::Merge]));
}

#[test]
fn each_step_reads_as_the_words_status_shows() {
    let steps = [Step::Queued, Step::Spec, Step::SpecReview, Step::Implementation, Step::PullRequest, Step::Merged];

    let shown = steps.map(|step| step.to_string());

    assert_eq!(shown, ["queued", "spec", "spec review", "implementation", "pull request", "merged"]);
}

#[test]
fn the_word_stored_for_who_acts_reads_back_and_shows_with_its_article() {
    // Setup
    let all = [WaitsOn::Operator, WaitsOn::Aeon, WaitsOn::Agent, WaitsOn::Egregore];

    // Execute
    let stored = all.map(WaitsOn::as_str);

    // Assert
    assert_eq!(stored, ["operator", "aeon", "agent", "egregore"]);
    assert_eq!(stored.map(WaitsOn::parse), all.map(Some));
    assert_eq!(all.map(|who| who.to_string()), ["the operator", "the aeon", "an agent", "egregore"]);
}

#[test]
fn a_used_up_repair_and_a_review_triage_hold_say_what_is_known_about_them() {
    // Setup
    let conditions = [
        Condition::RepairAttemptsUsedUp { repair: Repair::Ci, attempts: 3 },
        Condition::RepairAttemptsUsedUp { repair: Repair::Conflict, attempts: 3 },
        Condition::HeldByReviewTriage { reason: String::new() },
        Condition::HeldByReviewTriage { reason: "Classifier held diff".to_owned() },
    ];

    // Execute
    let shown = conditions.map(|condition| condition.to_string());

    // Assert
    let expected = [
        "its CI repair attempts are used up (3)",
        "its conflict repair attempts are used up (3)",
        "review triage holds it",
        "review triage holds it: Classifier held diff",
    ];
    assert_eq!(shown, expected);
}

#[test]
fn the_waits_table_keeps_no_row_for_an_agents_own_work_or_for_ci() {
    let conditions = [Condition::NoFingerprint, Condition::DefaultBranchRed, Condition::FixingCi, Condition::Ci];

    assert_eq!(conditions.map(|condition| condition.is_recorded()), [true, true, false, false]);
}

#[test]
fn work_that_nothing_holds_waits_for_a_resume_in_place_of_what_would_start_it() {
    // Setup
    let scenes = [
        Scene::queued(),
        Scene::specced(ruled(SpecVerdict::Approved)),
        Scene::specced(SpecReview::WithAeon).terminal(aeon()),
        Scene::specced(ruled(SpecVerdict::Denied)).agent("spec", "idle"),
        Scene::red().agent("implement", "idle"),
        Scene::with_pull_request(|_| {}),
    ];

    // Execute
    let paused = scenes.map(|scene| scene.paused());

    // Assert
    assert_eq!(paused, std::array::from_fn(|_| vec![Condition::PollingPaused]));
}

#[test]
fn a_pull_request_closed_unmerged_or_stacked_on_a_merged_one_waits_for_a_resume() {
    // Setup
    let mut closed = Scene::claimed().agent("implement", "working");
    closed.project.closed_prs = Observed::Fresh(vec![ClosedPullRequest {
        number: 50,
        title: "Load the manifest".to_owned(),
        url: String::new(),
        head_ref: BRANCH.to_owned(),
        base_ref: "main".to_owned(),
        labels: Vec::new(),
        merged: false,
        closed_at_epoch_secs: 900,
        body: "Closes #5".to_owned(),
    }]);
    let mut stacked = Scene::with_pull_request(|pr| pr.base_ref = "egregore/issue-4".to_owned());
    stacked.project.stacked_prs = Observed::Fresh(vec![StackedPullRequest {
        pr_number: 50,
        recorded_base: "egregore/issue-4".to_owned(),
        underneath: Some(BranchPullRequest {
            number: 40,
            base_ref: "main".to_owned(),
            state: BranchPullRequestState::Merged { merge_commit_sha: "merged".to_owned() },
        }),
    }]);

    // Execute
    let paused = [closed, stacked].map(|scene| scene.paused());

    // Assert
    let stacked_on = Condition::StackedOn { base: "egregore/issue-4".to_owned() };
    assert_eq!(
        paused,
        [vec![Condition::PollingPaused, Condition::Implementing], vec![Condition::PollingPaused, stacked_on]]
    );
}

#[test]
fn an_issue_that_something_else_holds_or_whose_agent_works_does_not_wait_for_a_resume() {
    // Setup
    let mut blocked = Scene::queued();
    let mut issue = issue(5, Stage::Triage);
    issue.open_blockers = vec!["#4".to_owned()];
    blocked.project.issues = Observed::Fresh(vec![issue]);
    let mut full = Scene::specced(ruled(SpecVerdict::Approved)).terminal(other_agent());
    full.config = config(ONE_SLOT);
    let mut asked = Scene::specced(SpecReview::WithAeon).terminal(aeon());
    let key = spec_review_request_key(&repo(), &IssueId::GitHub(5), (1, 1), "t-aeon");
    let spec = asked.ledger.awaiting_handover.get_mut(&(repo(), IssueId::GitHub(5))).expect("spec");
    spec.delivered.insert(key);
    let scenes = [
        blocked,
        full,
        asked,
        Scene::claimed().agent("implement", "working"),
        Scene::claimed().agent("implement", "idle"),
        Scene::red().agent("implement", "working"),
    ];

    // Execute
    let states = scenes.map(|scene| (scene.paused(), scene.state().conditions));

    // Assert
    for (paused, polling) in states {
        assert_eq!(paused, polling);
    }
}

/// Returns issue #5 at each kind of agent's work, with that agent asked to stop and in `status`.
fn asked_at_each_kind_of_work(status: &str) -> [Scene; 5] {
    let mut writing = Scene::claimed();
    writing.project.spec_enabled = true;
    writing.ledger.unspecced.insert((repo(), IssueId::GitHub(5)), 1);
    let conflicting = Scene::with_pull_request(|pr| pr.mergeable = Mergeability::Conflicting);
    [
        Scene::claimed().asked_to_stop("implement", status),
        writing.asked_to_stop("spec", status),
        Scene::specced(SpecReview::WithOperator).asked_to_stop("spec", status),
        Scene::red().asked_to_stop("implement", status),
        conflicting.asked_to_stop("implement", status),
    ]
}

/// Returns what the agent of each [`asked_at_each_kind_of_work`] scene does.
fn each_kind_of_work() -> [Vec<Condition>; 5] {
    [
        vec![Condition::Implementing],
        vec![Condition::WritingSpec],
        vec![Condition::WritingSpec],
        vec![Condition::FixingCi],
        vec![Condition::ResolvingConflict],
    ]
}

#[test]
fn an_agent_that_rests_after_being_asked_to_stop_waits_for_a_resume_in_place_of_its_work() {
    // Setup
    let scenes = asked_at_each_kind_of_work("idle");

    // Execute
    let states = scenes.map(|scene| (scene.paused(), scene.state().conditions));

    // Assert
    let (paused, polling): (Vec<_>, Vec<_>) = states.into_iter().unzip();
    assert_eq!(paused, std::array::from_fn::<_, 5, _>(|_| vec![Condition::PollingPaused]));
    assert_eq!(polling, each_kind_of_work());
}

#[test]
fn an_agent_that_was_asked_to_stop_and_still_works_keeps_its_condition_in_every_polling_state() {
    // Setup
    let scenes = asked_at_each_kind_of_work("working");

    // Execute
    let states = scenes.map(|scene| (scene.paused(), scene.state().conditions));

    // Assert
    let (paused, polling): (Vec<_>, Vec<_>) = states.into_iter().unzip();
    assert_eq!(paused, each_kind_of_work());
    assert_eq!(polling, each_kind_of_work());
}

#[test]
fn a_rested_agent_does_not_wait_for_a_resume_while_another_on_its_issue_works_or_once_it_was_told_to_continue() {
    // Setup
    let mut second = agent("implement", "working");
    second.address = "t6".to_owned();
    let beside_a_working_agent = Scene::claimed().asked_to_stop("implement", "idle").terminal(second);
    let mut told = Scene::claimed().asked_to_stop("implement", "idle");
    told.overlay.messaged_terminals.insert("t5".to_owned());

    // Execute
    let paused = [beside_a_working_agent, told].map(|scene| scene.paused());

    // Assert
    assert_eq!(paused, std::array::from_fn(|_| vec![Condition::Implementing]));
}

#[test]
fn a_rested_agent_that_has_no_slot_to_continue_in_waits_only_for_the_slot() {
    // Setup
    let mut scene = Scene::claimed().asked_to_stop("implement", "idle").terminal(other_agent());
    scene.config = config(ONE_SLOT);

    // Execute
    let (paused, polling) = (scene.paused(), scene.state().conditions);

    // Assert
    assert!(matches!(polling.as_slice(), [Condition::AgentWithoutSlot { .. }]), "{polling:?}");
    assert_eq!(paused, polling);
}

#[test]
fn a_verdict_a_branch_update_and_news_from_the_board_for_a_resting_agent_wait_for_a_resume() {
    // Setup
    let by_hand = |mut scene: Scene| {
        scene.project.auto_merge = AutoMergeMode::Off;
        scene.agent("implement", "idle")
    };
    let verdict_due = by_hand(Scene::held_by_triage());
    let mut update_due = by_hand(Scene::with_pull_request(|_| {}));
    let update = BranchUpdate {
        pr_number: 50,
        old_head_sha: "sha-49".to_owned(),
        default_tip_sha: "tip".to_owned(),
        updated_at: 900,
        prior_approval: Approval::None,
    };
    update_due.ledger.pending_branch_updates.insert(repo(), vec![update]);
    let mut answered = by_hand(Scene::with_pull_request(|_| {}));
    answered.ledger.letters.insert("issue-5".to_owned(), vec![letter()]);
    let mut spec_agent_answered = Scene::specced(SpecReview::WithOperator).agent("spec", "idle");
    spec_agent_answered.ledger.letters.insert("issue-5".to_owned(), vec![letter()]);

    // Execute
    let paused = [verdict_due, update_due, answered, spec_agent_answered].map(|scene| scene.paused());

    // Assert
    let held = Condition::HeldByReviewTriage { reason: "Classifier held diff".to_owned() };
    let by_hand = || vec![Condition::MergeByHand, Condition::PollingPaused];
    assert_eq!(
        paused,
        [
            vec![held, Condition::PollingPaused],
            by_hand(),
            by_hand(),
            vec![Condition::SpecWithOperator, Condition::PollingPaused],
        ]
    );
}

#[test]
fn a_state_gives_its_standby_conditions_to_a_paused_and_to_a_stopped_daemon() {
    // Setup
    let state = Scene::dispatchable().full_state_at(NOW).expect("issue #5 has a state");

    // Execute
    let read = [DaemonPollingState::Polling, DaemonPollingState::Paused, DaemonPollingState::Stopped]
        .map(|polling| state.conditions_while(polling).to_vec());

    // Assert
    assert_eq!(read, [Vec::new(), vec![Condition::PollingPaused], vec![Condition::PollingPaused]]);
}

#[test]
fn a_denial_for_an_agent_with_an_open_question_never_says_that_the_agent_writes() {
    // Setup
    let mut scene =
        Scene::specced(ruled(SpecVerdict::Denied)).agent("spec", "idle").ask(question(AnswerFrom::Operator));
    let told = scene.spec_handover();

    // Execute
    let unheard = (scene.paused(), scene.state().conditions);
    for spec in scene.ledger.awaiting_handover.values_mut() {
        spec.delivered.extend(told.iter().filter_map(|intent| intent.key.clone()));
    }
    let heard = (scene.paused(), scene.state().conditions);

    // Assert
    let asked = Condition::Question { id: "q-3".to_owned(), with: AnswerFrom::Operator };
    assert_eq!(unheard, (vec![Condition::PollingPaused, asked.clone()], vec![asked.clone()]));
    assert_eq!(heard, (vec![asked.clone()], vec![asked]));
}

#[test]
fn news_for_a_working_agent_of_another_issue_makes_no_resting_issue_wait_for_a_resume() {
    // Setup
    let mut scene = Scene::claimed().agent("implement", "idle").terminal(other_agent());
    scene.ledger.letters.insert("issue-9".to_owned(), vec![letter()]);

    // Execute
    let paused = scene.paused();

    // Assert
    assert_eq!(paused, [Condition::Implementing]);
}

#[test]
fn what_holds_a_pull_request_stays_beside_the_resume_that_a_rested_asked_agent_waits_for() {
    // Setup
    let scene = Scene::held_by_triage().asked_to_stop("implement", "idle");

    // Execute
    let paused = scene.paused();

    // Assert
    let held = Condition::HeldByReviewTriage { reason: "Classifier held diff".to_owned() };
    assert_eq!(paused, [held, Condition::PollingPaused]);
}

/// Returns issue #5's pull request on a forge whose review triage the daemon starts, with no verdict yet.
fn awaiting_triage(edit: impl FnOnce(&mut OpenPullRequest)) -> Scene {
    let mut scene = Scene::with_pull_request(|pr| {
        pr.review_triage = None;
        edit(pr);
    });
    scene.project.forge = ForgeKind::Forgejo;
    scene
}

#[test]
fn lints_that_run_with_a_review_triage_the_daemon_has_yet_to_start_wait_for_a_resume() {
    // Setup
    let mut scene = awaiting_triage(|_| {});
    scene.project.lints = LintRequirement::Required;

    // Execute
    let (paused, polling) = (scene.paused(), scene.state().conditions);

    // Assert
    assert_eq!(polling, [Condition::ReviewTriage, Condition::Lints]);
    assert_eq!(paused, [Condition::PollingPaused]);
}

#[test]
fn a_review_triage_due_on_a_head_that_failed_ci_waits_for_a_resume_beside_what_holds_the_repair() {
    // Setup
    let mut scene = awaiting_triage(|pr| pr.ci = HeadCi::Failed(failure()));
    scene.ledger.ci_repair_attempts.insert((repo(), 50, "sha-50".to_owned()), 3);

    // Execute
    let paused = scene.paused();

    // Assert
    let used_up = Condition::RepairAttemptsUsedUp { repair: Repair::Ci, attempts: 3 };
    assert_eq!(paused, [used_up, Condition::PollingPaused]);
}

/// Returns the `Lints` status on a head that the lints hold.
fn held_lints() -> CommitStatus {
    let verdict = ci_verdict("pending", "Held for the operator: comments");
    CommitStatus { verdict, target_url: String::new(), created_at_epoch_secs: 900 }
}

#[test]
fn a_pull_request_that_lints_hold_waits_for_the_operator_and_not_for_a_resume() {
    // Setup
    let mut scene = Scene::with_pull_request(|pr| {
        pr.lints = Some(held_lints());
    });
    scene.project.lints = LintRequirement::Required;

    // Execute
    let (paused, polling) = (scene.paused(), scene.state().conditions);

    // Assert
    let held = Condition::HeldByLints { reason: "Held for the operator: comments".to_owned() };
    assert_eq!(polling, std::slice::from_ref(&held));
    assert_eq!(paused, [held]);
}

#[test]
fn a_lint_hold_blocks_the_work_in_every_state_of_ci_on_its_head_and_not_on_a_head_without_a_status() {
    // Setup
    let states = [
        HeadCi::Passed,
        HeadCi::Unfinished,
        HeadCi::Failed(failure()),
        HeadCi::Failed(CiFailure { has_newer_run: true, ..failure() }),
        HeadCi::Other("cancelled".to_owned()),
    ];
    let held = held_lints();
    let blocking = |ci: &HeadCi, lints: Option<&CommitStatus>| {
        let mut scene = Scene::with_pull_request(|pr| {
            pr.ci = ci.clone();
            pr.lints = lints.cloned();
        });
        scene.project.lints = LintRequirement::Required;
        scene.view_at(NOW, |view| blocking_requests(view, &work_states(view, &forecast_dispatch(view))))
    };

    // Execute
    let on_held_head = states.each_ref().map(|ci| blocking(ci, Some(&held)));
    let on_new_head = states.each_ref().map(|ci| blocking(ci, None));

    // Assert
    let hold = || vec![BlockingRequest::LintHold { repo: repo(), pull_request: 50 }];
    assert_eq!(on_held_head, [hold(), hold(), hold(), hold(), hold()]);
    assert!(on_new_head.iter().all(Vec::is_empty), "{on_new_head:?}");
}

/// Returns the number and hold of each pull request that waits for the operator in `scene`.
fn held(scene: &Scene) -> Vec<(u64, PullRequestHold)> {
    scene.view_at(NOW, |view| {
        let project = view.project(&repo()).expect("project");
        let held = pull_requests_held_for_operator(view, project);
        held.iter().map(|held| (held.pull_request.number, held.hold)).collect()
    })
}

#[test]
fn every_pull_request_that_review_triage_holds_waits_for_the_operator_whether_or_not_it_names_an_issue() {
    // Setup
    let of_issue = OpenPullRequest { review_triage: Some(verdict("failure")), ..pull_request() };
    let second = OpenPullRequest { number: 51, ..of_issue.clone() };
    let of_no_issue = OpenPullRequest {
        number: 52,
        head_ref: "typo".to_owned(),
        body: String::new(),
        origin: PullRequestOrigin::Fork,
        ..of_issue.clone()
    };
    let mut scene = Scene::claimed();
    scene.project.open_prs = Observed::Fresh(vec![of_issue, second, of_no_issue]);

    // Execute
    let held = held(&scene);

    // Assert
    assert_eq!(held, [50, 51, 52].map(|number| (number, PullRequestHold::ReviewTriage)));
}

#[test]
fn a_change_that_review_triage_sent_back_waits_for_the_operator_only_once_no_agent_takes_it() {
    // Setup
    let with_agent = sent_back().agent("implement", "idle");
    let mut left_as_it_is = sent_back().agent("implement", "idle");
    left_as_it_is.ledger.sent_back_heads.insert((repo(), 50), BTreeSet::from(["sha-50".to_owned()]));
    let mut out_of_attempts = sent_back();
    out_of_attempts.project.ci.max_repair_attempts = 0;

    // Execute
    let held = [with_agent, left_as_it_is, out_of_attempts].map(|scene| held(&scene));

    // Assert
    let waits = vec![(50, PullRequestHold::ReviewTriage)];
    assert_eq!(held, [vec![], waits.clone(), waits]);
}

#[test]
fn a_head_that_egregore_updated_after_the_approval_waits_for_the_operator_to_approve_it_again() {
    // Setup
    let mut scene = Scene::with_pull_request(|pr| pr.review_triage = Some(verdict("failure")));
    scene.ledger.reapproval_heads.insert((repo(), 50, "sha-50".to_owned()));

    // Execute
    let held = held(&scene);

    // Assert
    assert_eq!(held, [(50, PullRequestHold::AwaitsReapproval)]);
}

#[test]
fn a_pull_request_that_waits_for_anything_but_an_approval_does_not_wait_for_the_operator() {
    // Setup
    let held_with_ci =
        |ci: HeadCi| Scene::with_pull_request(|pr| (pr.ci, pr.review_triage) = (ci, Some(verdict("failure"))));
    let mut judgement_due = Scene::held_by_triage();
    let review = HeadReview { release: Some(HoldRelease::Labelled), ..HeadReview::default() };
    judgement_due.project.head_reviews = Observed::Fresh(BTreeMap::from([(50, review)]));
    let mut held_by_lints = Scene::with_pull_request(|pr| {
        pr.lints = Some(held_lints());
    });
    held_by_lints.project.lints = LintRequirement::Required;
    let scenes = [
        ("CI runs", held_with_ci(HeadCi::Unfinished)),
        ("CI failed", held_with_ci(HeadCi::Failed(failure()))),
        ("review triage is due", awaiting_triage(|_| {})),
        ("a judgement is due", judgement_due),
        ("review triage sent it back", sent_back()),
        ("only its lints hold it", held_by_lints),
        ("review triage passed it", Scene::with_pull_request(|_| {})),
    ];

    for (why, scene) in scenes {
        // Execute
        let held = held(&scene);

        // Assert
        assert_eq!(held, [], "{why}");
    }
}

/// Adds the reviewer of issue #5's change.
fn with_reviewer(scene: Scene, status: &str) -> Scene {
    let mut reviewer = agent("review", status);
    reviewer.address = "t6".to_owned();
    reviewer.name = Some("issue-5-review-1".to_owned());
    reviewer.cwd = PathBuf::from("/state/egregore/reviews/1");
    reviewer.labels.remove(FINGERPRINT_LABEL);
    scene.terminal(reviewer)
}

#[test]
fn an_open_question_of_a_reviewer_holds_the_issue_whose_change_it_reviews() {
    // Setup
    let mut scene =
        with_reviewer(Scene::claimed().agent("implement", "idle"), "idle").ask(question(AnswerFrom::Operator));
    scene.ledger.open_requests[0].agent = "issue-5-review-1".to_owned();

    // Execute
    let state = scene.state();

    // Assert
    assert!(state.conditions.iter().any(|condition| matches!(condition, Condition::Question { .. })), "{state:?}");
}

#[test]
fn a_reviewer_is_not_taken_for_the_implementing_agent_of_its_issue() {
    // Setup
    let without = Scene::claimed();
    let with = with_reviewer(Scene::claimed(), "working");

    // Execute
    let agents = [without, with]
        .map(|scene| scene.view_at(NOW, |view| super::issue_agents(view, &repo(), &IssueId::GitHub(5)).count()));

    // Assert
    assert_eq!(agents, [0, 0]);
}

/// What the operator did to the head `sha-50` of pull request #50, applied at `applied_at` or still waiting.
fn operator_change(action: PullRequestAction, applied_at: Option<u64>) -> PullRequestChange {
    PullRequestChange {
        id: 7,
        pull_request: ShownPullRequest {
            repo: repo(),
            number: 50,
            head_sha: "sha-50".to_owned(),
            issue: Some(IssueId::GitHub(5)),
        },
        action,
        undo_until_ms: 10_004_500,
        undo_ms: 10_000,
        applied_at,
        state: applied_at.map_or(PullRequestChangeState::Waiting, |_| PullRequestChangeState::Applied),
    }
}

impl Scene {
    fn changed(mut self, action: PullRequestAction, applied_at: Option<u64>) -> Self {
        self.ledger.pull_request_changes.insert((repo(), 50), operator_change(action, applied_at));
        self
    }

    /// Records that an agent took the operator's change.
    fn taken(mut self) -> Self {
        self.ledger.taken_send_backs.insert(7);
        self
    }

    fn chosen(mut self, action: IssueAction) -> Self {
        let chosen = ChosenIssue { choice: IssueChoice::default().after(action, 900), change: None };
        self.ledger.issue_choices.insert((repo(), IssueId::GitHub(5)), chosen);
        self
    }

    fn with_head(mut self, edit: impl Fn(&mut OpenPullRequest)) -> Self {
        let mut open_prs = self.project.open_prs.as_ref().expect("read").clone();
        open_prs.iter_mut().for_each(edit);
        self.project.open_prs = Observed::Fresh(open_prs);
        self
    }

    fn repairs(&self) -> Vec<Intent> {
        self.view_at(NOW, |view| CiRepair.reconcile(view))
    }
}

/// Pull request #50, which review triage held and which the operator sent back before the pass.
fn sent_back_by_operator() -> Scene {
    Scene::held_by_triage().changed(PullRequestAction::SendBack, Some(9_000))
}

/// The state of issue #5 while its agent has the pull request that the operator sent back.
fn implementing() -> WorkState {
    WorkState { pull_request: Some(50), ..at(Step::Implementation, [Condition::Implementing]) }
}

#[test]
fn a_pull_request_that_the_operator_sent_back_is_at_implementation_until_its_agent_pushes_or_rests() {
    // Setup
    let with_agent = |status| sent_back_by_operator().taken().agent("implement", status);
    let due = sent_back_by_operator().agent("implement", "idle");
    let pushed = with_agent("working").with_head(|pr| pr.head_sha = "sha-51".to_owned());
    let scenes = [due, with_agent("working"), pushed, with_agent("idle")];

    // Execute
    let seen = scenes.map(|scene| (scene.state().step, held(&scene).len()));

    // Assert
    let (with_its_agent, with_the_operator) = ((Step::Implementation, 0), (Step::PullRequest, 1));
    assert_eq!(seen, [with_its_agent, with_its_agent, with_the_operator, with_the_operator]);
}

#[test]
fn a_pull_request_whose_agent_stopped_on_an_error_cannot_be_sent_back_and_stays_with_the_operator() {
    // Setup
    let scene = sent_back_by_operator().agent("implement", "error");

    // Execute
    let refusal = scene.view_at(NOW, |view| {
        let project = view.project(&repo()).expect("project");
        send_back_refusal(view, project, project.open_pull_request(50).expect("pull request"))
    });

    // Assert
    assert!(matches!(refusal, Some(Condition::AgentErrored { .. })), "{refusal:?}");
    assert_eq!((scene.state().step, held(&scene).len()), (Step::PullRequest, 1));
}

#[test]
fn a_lint_hold_goes_on_the_board_only_while_the_pull_request_is_not_sent_back() {
    // Setup
    let with_lint_hold = |mut scene: Scene| {
        scene.project.lint_reports = Observed::Fresh(BTreeMap::from([(50, None)]));
        scene.with_head(|pr| pr.lints = Some(held_lints()))
    };
    let scenes = [Scene::held_by_triage(), sent_back_by_operator()].map(with_lint_hold);

    // Execute
    let told = scenes.map(|scene| scene.view_at(NOW, |view| LintHolds.reconcile(view).len()));

    // Assert
    assert_eq!(told, [1, 0]);
}

#[test]
fn a_sent_back_pull_request_stays_with_an_agent_that_waits_for_an_answer_or_whose_issue_is_paused() {
    // Setup
    let resting = || sent_back_by_operator().taken().agent("implement", "idle");
    let asking = resting().ask(question(AnswerFrom::Operator));
    let paused = resting().chosen(IssueAction::Pause);

    // Execute
    let states = [asking.state(), paused.state()];

    // Assert
    let asked = Condition::Question { id: "q-3".to_owned(), with: AnswerFrom::Operator };
    assert_eq!(states[0], WorkState { conditions: vec![asked, Condition::Implementing], ..implementing() });
    assert_eq!(states[1], WorkState { conditions: vec![Condition::PausedByOperator], ..implementing() });
    assert_eq!([held(&asking), held(&paused)], [vec![], vec![]]);
    assert!(asking.repairs().is_empty(), "the agent has it already");
}

#[test]
fn an_approval_on_the_forge_ends_the_send_back_of_a_triage_hold_and_not_that_of_the_operators_own_hold() {
    // Setup
    let approve = |pr: &mut OpenPullRequest| pr.approval = Approval::Maintainer;
    let held_by_triage = sent_back_by_operator().with_head(approve);
    let held_by_operator =
        Scene::with_pull_request(approve).changed(PullRequestAction::SendBack, Some(9_000)).chosen(IssueAction::Hold);

    // Execute
    let states = [held_by_triage.state(), held_by_operator.state()];

    // Assert
    assert_eq!(states, [at(Step::PullRequest, [Condition::Merge]), implementing()]);
}

#[test]
fn a_send_back_goes_once_to_a_resting_agent_an_archon_or_a_new_agent_after_every_repair_attempt_is_spent() {
    // Setup
    let mut of_archon = sent_back_by_operator();
    of_archon.config = config(&format!(
        "[projects.\"acme/app\"]\npath = \"/repo\"\n[archons.herald]\nimplement_in = [\"acme/app\"]\n{TWO_SLOTS}"
    ));
    of_archon.ledger.archon_worktrees.push(ArchonWorktree {
        repo: repo(),
        branch: BRANCH.to_owned(),
        archon: "herald".to_owned(),
        path: PathBuf::from(WORKTREE),
        fingerprint: fingerprint(),
    });
    let scenes = [sent_back_by_operator().agent("implement", "idle"), of_archon, sent_back_by_operator()];

    for mut scene in scenes {
        let limit = scene.project.ci.max_repair_attempts;
        scene.ledger.ci_repair_attempts.insert((repo(), 50, "sha-50".to_owned()), limit);
        scene.ledger.sent_back_heads.insert((repo(), 50), (0..limit).map(|head| format!("old-{head}")).collect());

        // Execute
        let sent = scene.repairs();
        let sent_again = scene.taken().repairs();

        // Assert
        let [intent] = sent.as_slice() else { panic!("one hand-over: {sent:?}") };
        let key = intent.key.as_ref().expect("a key");
        assert_eq!((key.kind, key.event.as_str()), (EffectKind::OperatorSendBack, "7"));
        assert!(sent_again.is_empty(), "{sent_again:?}");
    }
}

#[test]
fn an_agent_told_of_a_send_back_reads_what_review_triage_said_and_signs_its_comments() {
    // Setup
    let of_triage = sent_back_by_operator().agent("implement", "idle");
    let of_operator = Scene::with_pull_request(|_| {})
        .changed(PullRequestAction::SendBack, Some(9_000))
        .chosen(IssueAction::Hold)
        .agent("implement", "idle");

    // Execute
    let messages = [of_triage, of_operator].map(|scene| match scene.repairs().as_slice() {
        [Intent { effect: Effect::MessageAgent { purpose: purpose @ MessagePurpose::CiRepair { .. }, .. }, .. }] => {
            purpose.message()
        }
        other => panic!("one message to the agent: {other:?}"),
    });

    // Assert
    assert!(messages[0].contains("back to you at sha-50"), "{}", messages[0]);
    assert!(messages[0].contains("said about this version: Classifier held diff."), "{}", messages[0]);
    assert!(messages[0].ends_with("<!-- egregore:agent issue-5 -->\n```"), "{}", messages[0]);
    assert!(messages[1].contains("said about this version: nothing against it."), "{}", messages[1]);
}

#[test]
fn what_the_operator_did_since_the_pass_shows_in_place_of_the_hold() {
    // Setup
    let scenes = [Scene::held_by_triage(), Scene::with_pull_request(|_| {}).chosen(IssueAction::Hold)];
    let key = (repo(), IssueId::GitHub(5));

    for scene in scenes {
        let published = scene.view_at(NOW, |view| WorkStates::read(view, &forecast_dispatch(view)).unchosen);
        let changed = |action, applied_at| {
            let change = operator_change(action, applied_at);
            let state = published[&key].under(scene.ledger.issue_choices.get(&key), Some(&change), NOW);
            let state = state.expect("issue #5 has a state");
            (state.step, state.conditions, state.standby_conditions)
        };

        // Execute
        let approved = [None, Some(NOW)].map(|applied_at| changed(PullRequestAction::Approve, applied_at));
        let sent_back = [None, Some(NOW)].map(|applied_at| changed(PullRequestAction::SendBack, applied_at));

        // Assert
        let approving = |until| {
            let conditions = vec![Condition::Approving { until }];
            (Step::PullRequest, conditions.clone(), conditions)
        };
        assert_eq!(approved, [approving(Some(10_005)), approving(None)]);
        let implementing = (Step::Implementation, vec![Condition::Implementing], vec![Condition::PollingPaused]);
        assert_eq!(sent_back, [implementing.clone(), implementing]);
    }
}

#[test]
fn a_change_of_another_head_or_one_that_was_not_applied_leaves_the_pull_request_with_the_operator() {
    // Setup
    let refused = PullRequestChangeState::NotApplied { reason: "HTTP 422".to_owned() };
    let mut not_applied = Scene::held_by_triage();
    let change = PullRequestChange { state: refused, ..operator_change(PullRequestAction::Approve, None) };
    not_applied.ledger.pull_request_changes.insert((repo(), 50), change);
    let of_another_head = PullRequestAction::ALL.map(|action| {
        Scene::held_by_triage().changed(action, Some(NOW)).with_head(|pr| pr.head_sha = "sha-51".to_owned())
    });
    let scenes = of_another_head.into_iter().chain([not_applied]);

    for scene in scenes {
        // Execute
        let state = scene.state();

        // Assert
        let reason = "Classifier held diff".to_owned();
        assert_eq!(state, at(Step::PullRequest, [Condition::HeldByReviewTriage { reason }]));
        assert_eq!(held(&scene), [(50, PullRequestHold::ReviewTriage)]);
    }
}

#[test]
fn a_head_that_the_operator_approved_through_the_window_waits_for_review_triage_and_not_for_the_operator() {
    // Setup
    let mut updated = Scene::held_by_triage();
    updated.ledger.reapproval_heads.insert((repo(), 50, "sha-50".to_owned()));
    let scenes = [Scene::held_by_triage(), updated];

    // Execute
    let seen = scenes.map(|scene| {
        let scene = scene.changed(PullRequestAction::Approve, Some(9_000));
        (scene.state(), held(&scene))
    });

    // Assert
    let waits = (at(Step::PullRequest, [Condition::ReviewTriage]), vec![]);
    assert_eq!(seen, [waits.clone(), waits]);
}

#[test]
fn a_send_back_reaches_its_agent_unless_the_operator_replaced_it_during_the_pass() {
    // Setup
    let scenes = [sent_back_by_operator().agent("implement", "idle"), sent_back_by_operator()];
    let mut approved = scenes[0].ledger.pull_request_changes.clone();
    let approval = PullRequestChange { id: 8, ..operator_change(PullRequestAction::Approve, None) };
    approved.insert((repo(), 50), approval.clone());
    let mut approved_another = scenes[0].ledger.pull_request_changes.clone();
    approved_another.insert((repo(), 51), approval);

    for scene in scenes {
        // Execute
        let overruled = [&approved_another, &approved].map(|changes_now| {
            scene.view_at(NOW, |view| {
                let intents = CiRepair.reconcile(view);
                let is_overruled = |intent| is_overruled(view, &view.ledger.issue_choices, changes_now, intent);
                intents.iter().map(is_overruled).collect::<Vec<_>>()
            })
        });

        // Assert
        assert_eq!(overruled, [[false], [true]]);
    }
}

#[test]
fn a_send_back_from_a_fork_reaches_no_agent_and_stays_with_the_operator() {
    let scene = sent_back_by_operator().with_head(|pr| pr.origin = PullRequestOrigin::Fork);

    assert!(scene.repairs().is_empty());
    assert_eq!(held(&scene), [(50, PullRequestHold::ReviewTriage)]);
}

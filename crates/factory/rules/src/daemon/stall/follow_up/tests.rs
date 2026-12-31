use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::path::PathBuf;

use proptest::prelude::*;
use proptest::sample::select;

use super::{StallFollowUp, StalledWork, follow_up};
use crate::config::TrackerKind;
use crate::daemon::effect::{Effect, LaunchIntent, ReplacedWork};
use crate::daemon::operator_send_back::send_back_refusal;
use crate::daemon::overrule::is_overruled;
use crate::daemon::reconciler::{Reconciler as _, StalledRuns};
use crate::daemon::stall::{earlier_agent_report, resume_message, send_back_comment, stall_question};
use crate::daemon::work_state::{Condition, KeptUntil, state_of};
use crate::daemon::world::testing::{empty_project, passed_pr, paused_issue, queued_issue};
use crate::daemon::world::{
    LedgerSnapshot, Observed, PassOverlay, ProjectWorld, STAGE_LABEL, SourceFailure, SubmittedSpec, WorldDiff,
    WorldSnapshot, WorldView,
};
use crate::daemon::{DaemonConfig, QueuedIssue, Stage};
use crate::fingerprint::Fingerprint;
use crate::ports::{
    AgentObservation, AgentSession, AgentStage, Checkout, ClosedPullRequest, CommentKind, CommentTarget, ForgeComment,
    IssueId, OpenPullRequest, PullRequestOrigin, RepoId, RunWork, SessionStall, SpecReview, SpecRuling, SpecVerdict,
    StallAnswer, StallOutcome, StallRecord, StalledRun, TerminalActivity, TerminalInfo,
};

const WORKTREE: &str = "/repo/.agents/worktrees/issue-21";
const CLAUDE_ONLY: &str = "[projects.\"acme/app\"]\npath = \"/repo\"\n\
                           [harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n";
const CLAUDE_AND_PI: &str = "[projects.\"acme/app\"]\npath = \"/repo\"\n\
                             [harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\
                             [harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 1\n";

const TWO_CLAUDE_MODELS: &str = "[projects.\"acme/app\"]\npath = \"/repo\"\n\
                                 [harnesses.claude]\ndaytime_slots = 2\nnighttime_slots = 2\n\
                                 [[role_slots]]\nrole = \"implementation\"\nharness = \"claude\"\nmodel = \"opus\"\n\
                                 daytime_slots = 1\nnighttime_slots = 1\n\
                                 [[role_slots]]\nrole = \"implementation\"\nharness = \"claude\"\nmodel = \"sonnet\"\n\
                                 daytime_slots = 1\nnighttime_slots = 1\n";

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

fn fingerprint() -> Fingerprint {
    Fingerprint::parse("i21-aaaaaa").expect("fingerprint")
}

/// An open stall of the implementing agent on the claimed issue #21, whose worktree is still there.
#[derive(Clone)]
struct Scene {
    config: DaemonConfig,
    project: ProjectWorld,
    terminals: Vec<TerminalInfo>,
    stalled: StalledRun,
    answer: Option<StallAnswer>,
    ledger: LedgerSnapshot,
    overlay: PassOverlay,
}

impl Scene {
    fn new() -> Self {
        let issue = queued_issue(repo(), IssueId::GitHub(21), Stage::InProgress);
        let checkout = Checkout {
            path: PathBuf::from(WORKTREE),
            branch: "egregore/issue-21".to_owned(),
            head: "abc1234".to_owned(),
            fingerprint: Some(fingerprint()),
        };
        let run = AgentObservation {
            repo: repo(),
            work: RunWork::Issue("#21".to_owned()),
            stage: AgentStage::Implement,
            agent: "dflg".to_owned(),
            terminal: "t-dflg".to_owned(),
            harness: "claude".to_owned(),
            model: None,
            effort: None,
            worktree: WORKTREE.to_owned(),
            branch: None,
            state: "idle".to_owned(),
            status_message: None,
            fingerprint: Some(fingerprint()),
            session: Some(AgentSession {
                harness: "claude".to_owned(),
                session_id: "s1".to_owned(),
                transcript: PathBuf::from("/transcripts/s1.jsonl"),
            }),
        };
        let stall = StallRecord {
            reason: "idle 31m".to_owned(),
            next_step: "Open the pull request.".to_owned(),
            report: String::new(),
            last_message: None,
            head_sha: Some("sha-7".to_owned()),
        };
        let mut ledger = LedgerSnapshot::default();
        ledger.fingerprints.insert((repo(), IssueId::GitHub(21)), fingerprint());
        Self {
            config: DaemonConfig::parse(CLAUDE_AND_PI).expect("config"),
            project: ProjectWorld {
                issues: Observed::Fresh(vec![issue]),
                checkouts: Observed::Fresh(vec![checkout]),
                ..empty_project(repo())
            },
            terminals: Vec::new(),
            stalled: StalledRun {
                id: 1,
                run,
                session_stalls: vec![SessionStall { at: 500, reason: stall.reason.clone() }],
                stall,
                unanswered_replacements: 1,
                resume_timeouts: 0,
                resume_failure: None,
                thread: None,
                is_sent_back: false,
            },
            answer: None,
            ledger,
            overlay: PassOverlay::default(),
        }
    }

    /// Moves the stall to a repair agent on pull request #7, whose head has not moved since.
    fn on_pull_request() -> Self {
        let mut scene = Self::new();
        scene.stalled.run.work = RunWork::PullRequest(7);
        scene.stalled.run.stage = AgentStage::Repair;
        scene.project.open_prs = Observed::Fresh(vec![passed_pr(7, "egregore/issue-21")]);
        scene
    }

    fn stalled_times(mut self, count: usize) -> Self {
        self.stalled.session_stalls = vec![self.stalled.session_stalls[0].clone(); count];
        self
    }

    fn answered(mut self, answer: StallAnswer) -> Self {
        self.stalled.thread = Some("thr-1".to_owned());
        self.answer = Some(answer);
        self
    }

    /// Opens a terminal that carries the fingerprint at `address`, started at `started_at`.
    fn with_carrier(mut self, address: &str, started_at: Option<u64>) -> Self {
        self.terminals.push(TerminalInfo {
            address: address.to_owned(),
            name: Some("dflg".to_owned()),
            cwd: PathBuf::from(WORKTREE),
            status_state: "working".to_owned(),
            labels: [("egregore.fingerprint".to_owned(), fingerprint().to_string())].into(),
            activity: TerminalActivity { started_at_epoch_secs: started_at, ..TerminalActivity::default() },
        });
        self
    }

    fn look<T>(&self, read: impl FnOnce(&WorldView<'_>, &StalledRun) -> T) -> T {
        let mut ledger = self.ledger.clone();
        ledger.stalled_runs.push(self.stalled.clone());
        ledger.stall_answers.extend(self.stalled.thread.clone().zip(self.answer.clone()));
        let snapshot = WorldSnapshot {
            projects: vec![self.project.clone()],
            terminals: self.terminals.clone(),
            current_hour: 14,
            now_epoch_secs: 1_000,
        };
        let diff = WorldDiff::default();
        let view = WorldView {
            config: &self.config,
            snapshot: &snapshot,
            diff: &diff,
            ledger: &ledger,
            overlay: &self.overlay,
        };
        read(&view, &ledger.stalled_runs[0])
    }

    /// Returns the name of what follows the stall, or `None` while it cannot be told.
    fn follow_up(&self) -> Option<&'static str> {
        self.look(|world, stalled| {
            follow_up(world, stalled).map(|next| match next {
                StallFollowUp::End => "end",
                StallFollowUp::WaitForOperator => "wait",
                StallFollowUp::Ask(_) => "ask",
                StallFollowUp::Resume(..) => "resume",
                StallFollowUp::Replace(..) => "replace",
                StallFollowUp::SendBack(..) => "send back",
            })
        })
    }

    /// Returns the launch that the pass plans for the stall.
    fn launch(&self) -> Option<LaunchIntent> {
        self.look(|world, _| {
            StalledRuns.reconcile(world).into_iter().find_map(|intent| {
                let Effect::LaunchAgent(launch) = intent.effect else { return None };
                Some(*launch)
            })
        })
    }

    fn conditions(&self) -> Vec<Condition> {
        self.look(|world, _| state_of(world, &repo(), &IssueId::GitHub(21)).expect("state").conditions)
    }

    /// Returns the harness of the agent the pass starts, and what the issue waits for.
    fn launch_and_conditions(&self) -> (Option<String>, Vec<Condition>) {
        self.look(|world, _| {
            let harness = StalledRuns.reconcile(world).into_iter().find_map(|intent| {
                let Effect::LaunchAgent(launch) = intent.effect else { return None };
                let LaunchIntent::Resume { entry, .. } = *launch else { return None };
                Some(entry.harness)
            });
            (harness, state_of(world, &repo(), &IssueId::GitHub(21)).expect("state").conditions)
        })
    }
}

fn unread<T>() -> Observed<T> {
    Observed::Failed(SourceFailure { call: "list", message: "down".to_owned() })
}

#[test]
fn a_session_goes_on_below_the_limit_and_the_operator_is_asked_at_it() {
    // Setup
    let limits = [(1, 1), (1, 2), (2, 2), (2, 3), (3, 3)];

    // Execute
    let next = limits.map(|(stalls, limit)| {
        let mut scene = Scene::new().stalled_times(stalls);
        scene.config.max_session_stalls = NonZeroU32::new(limit).expect("limit");
        scene.follow_up()
    });

    // Assert
    assert_eq!(next, [Some("ask"), Some("resume"), Some("ask"), Some("resume"), Some("ask")]);
}

#[test]
fn a_new_agent_starts_when_the_session_the_harness_or_the_worktree_is_gone_or_the_resume_failed() {
    // Setup
    let changes: [fn(&mut Scene); 4] = [
        |scene| scene.stalled.run.session = None,
        |scene| scene.stalled.resume_failure = Some("it never worked".to_owned()),
        |scene| scene.stalled.run.harness = "antigravity".to_owned(),
        |scene| scene.project.checkouts = Observed::Fresh(Vec::new()),
    ];

    // Execute
    let next = changes.map(|change| {
        let mut scene = Scene::new();
        change(&mut scene);
        scene.follow_up()
    });

    // Assert
    assert_eq!(next, [Some("replace"); 4]);
}

#[test]
fn a_pause_during_a_pass_overrules_the_question_about_its_own_stalled_agent_and_about_no_other() {
    // Setup
    let mut scene = Scene::new();
    scene.config.max_session_stalls = NonZeroU32::MIN;
    let paused = |number| paused_issue(repo(), IssueId::GitHub(number));

    // Execute
    let overruled = scene.look(|world, _| {
        let questions = StalledRuns.reconcile(world);
        [21, 22].map(|number| {
            questions.iter().map(|ask| is_overruled(world, &paused(number), &BTreeMap::new(), ask)).collect::<Vec<_>>()
        })
    });

    // Assert
    assert_eq!(overruled, [[true], [false]]);
}

#[test]
fn new_agents_that_stalled_in_a_row_as_often_as_the_limit_allows_ask_the_operator() {
    // Setup
    let mut scene = Scene::new();
    scene.stalled.run.session = None;
    scene.stalled.unanswered_replacements = 2;

    // Execute / Assert
    assert_eq!(scene.follow_up(), Some("ask"));
}

#[test]
fn a_stall_ends_with_its_work_but_not_while_the_listing_that_says_so_failed() {
    // Setup
    let mut unclaimed = Scene::new();
    unclaimed.project.issues = Observed::Fresh(Vec::new());
    let mut issues_unread = Scene::new();
    issues_unread.project.issues = unread();
    let mut closed = Scene::on_pull_request();
    closed.project.open_prs = Observed::Fresh(Vec::new());
    let mut pull_requests_unread = Scene::on_pull_request();
    pull_requests_unread.project.open_prs = unread();
    let taken_over = Scene::new().with_carrier("t-other", None);

    // Execute
    let next = [unclaimed, issues_unread, closed, pull_requests_unread, taken_over].map(|scene| scene.follow_up());

    // Assert
    assert_eq!(next, [Some("end"), None, Some("end"), None, Some("end")]);
}

#[test]
fn a_stalled_terminal_that_did_not_close_is_no_other_agent_and_one_reopened_at_its_address_is() {
    // Execute
    let left_open = Scene::new().with_carrier("t-dflg", Some(100)).follow_up();
    let started_as_it_stalled = Scene::new().with_carrier("t-dflg", Some(500)).follow_up();
    let reopened = Scene::new().with_carrier("t-dflg", Some(501)).follow_up();

    // Assert
    assert_eq!([left_open, started_as_it_stalled, reopened], [Some("resume"), Some("resume"), Some("end")]);
}

#[test]
fn a_session_waits_for_its_own_harness_while_another_has_a_free_slot() {
    // Setup
    let free = Scene::new();
    let mut cooling = Scene::new();
    cooling.ledger.cooling_harnesses.insert("claude".to_owned(), 2_000);

    // Execute
    let (launched, _) = free.launch_and_conditions();
    let (held, conditions) = cooling.launch_and_conditions();

    // Assert
    assert_eq!((launched, held), (Some("claude".to_owned()), None));
    assert!(matches!(conditions.as_slice(), [Condition::NoFreeSlot { .. }]), "{conditions:?}");
}

#[test]
fn a_pull_request_whose_stalled_work_the_operator_keeps_cannot_be_sent_back_to_an_agent() {
    // Setup
    let kept = StallAnswer::HandBack { note: String::new(), at: 600 };
    let scenes = [kept, StallAnswer::Unanswered].map(|answer| {
        let mut scene = Scene::on_pull_request().answered(answer);
        scene.ledger.fingerprints.insert((repo(), IssueId::GitHub(21)), fingerprint());
        let marked = OpenPullRequest { body: fingerprint().marker(), ..passed_pr(7, "egregore/issue-21") };
        scene.project.open_prs = Observed::Fresh(vec![marked]);
        scene
    });

    // Execute
    let refusals = scenes.map(|scene| {
        scene.look(|world, _| {
            let project = world.project(&repo()).expect("project");
            send_back_refusal(world, project, project.open_pull_request(7).expect("pull request"))
        })
    });

    // Assert
    assert_eq!(refusals, [Some(Condition::LeftToOperator { until: KeptUntil::PullRequestChange }), None]);
}

#[test]
fn a_question_about_a_pull_request_ends_once_its_head_moves_and_an_answer_keeps_the_head_that_was_asked_about() {
    // Setup
    let stopped_at = |head: Option<&str>, answer: Option<StallAnswer>| {
        let mut scene = Scene::on_pull_request();
        scene.stalled.stall.head_sha = head.map(str::to_owned);
        answer.into_iter().fold(scene, Scene::answered)
    };
    let kept = StallAnswer::HandBack { note: String::new(), at: 600 };
    let scenes = [
        stopped_at(Some("sha-7"), Some(kept.clone())),
        stopped_at(None, Some(kept.clone())),
        stopped_at(Some("sha-6"), Some(kept)),
        stopped_at(Some("sha-6"), Some(StallAnswer::Unanswered)),
        stopped_at(Some("sha-6"), None),
    ];

    // Execute
    let next = scenes.map(|scene| scene.follow_up());

    // Assert
    assert_eq!(next, [Some("wait"), Some("wait"), Some("end"), Some("end"), Some("resume")]);
}

#[test]
fn a_push_to_the_pull_request_of_a_stalled_implementing_agent_ends_the_question_about_its_issue_but_no_answer() {
    // Setup
    let note = "Split it.".to_owned();
    let stopped_at = |head: &str, answer: StallAnswer| {
        let mut scene = Scene::new().answered(answer);
        scene.stalled.stall.head_sha = Some(head.to_owned());
        let mut own = passed_pr(7, "egregore/issue-21");
        own.body = fingerprint().marker();
        scene.project.open_prs = Observed::Fresh(vec![own]);
        scene
    };
    let mut unread_pull_requests = stopped_at("sha-6", StallAnswer::Unanswered);
    unread_pull_requests.project.open_prs = unread();
    let scenes = [
        stopped_at("sha-7", StallAnswer::Unanswered),
        stopped_at("sha-6", StallAnswer::Unanswered),
        unread_pull_requests,
        stopped_at("sha-6", StallAnswer::StartAgent { note: note.clone() }),
        stopped_at("sha-6", StallAnswer::HandBack { note, at: 600 }),
    ];

    // Execute
    let next = scenes.map(|scene| scene.follow_up());

    // Assert
    assert_eq!(next, [Some("wait"), Some("end"), None, Some("replace"), Some("send back")]);
}

#[test]
fn a_new_agent_for_an_issue_with_an_open_pull_request_takes_over_the_pull_request() {
    // Setup
    let mut scene = Scene::new();
    scene.stalled.run.session = None;
    let mut own = passed_pr(7, "egregore/issue-21");
    own.body = fingerprint().marker();
    let without = scene.look(|world, stalled| {
        matches!(follow_up(world, stalled), Some(StallFollowUp::Replace(StalledWork::Issue(_), _)))
    });

    // Execute
    scene.project.open_prs = Observed::Fresh(vec![own]);
    let with = scene.look(|world, stalled| match follow_up(world, stalled) {
        Some(StallFollowUp::Replace(StalledWork::PullRequest(pr), _)) => Some(pr.number),
        _ => None,
    });

    // Assert
    assert_eq!((without, with), (true, Some(7)));
}

#[test]
fn an_answer_decides_what_follows_whatever_the_count_of_stalls() {
    // Setup
    let note = "Skip the slow test.".to_owned();
    let answers = [
        StallAnswer::Unanswered,
        StallAnswer::StartAgent { note: note.clone() },
        StallAnswer::HandBack { note, at: 600 },
    ];

    // Execute
    let next = answers.map(|answer| Scene::new().stalled_times(5).answered(answer).follow_up());

    // Assert
    assert_eq!(next, [Some("wait"), Some("replace"), Some("send back")]);
}

proptest! {
    #[test]
    fn no_session_that_reached_the_limit_is_ever_resumed(
        stalls in 1..6_usize,
        limit in 1..6_u32,
        replacements in 1..6_usize,
        has_session in any::<bool>(),
        failed in any::<bool>(),
        config in select(vec![CLAUDE_ONLY, CLAUDE_AND_PI]),
        harness in select(vec!["claude", "pi"]),
    ) {
        // Setup
        let mut scene = Scene::new().stalled_times(stalls);
        scene.config = DaemonConfig::parse(config).expect("config");
        scene.config.max_session_stalls = NonZeroU32::new(limit).expect("limit");
        scene.stalled.unanswered_replacements = replacements;
        scene.stalled.run.session = scene.stalled.run.session.filter(|_| has_session);
        scene.stalled.resume_failure = failed.then(|| "it never worked".to_owned());
        scene.stalled.run.harness = harness.to_owned();

        // Execute
        let next = scene.look(|world, stalled| match follow_up(world, stalled) {
            Some(StallFollowUp::Ask(StalledWork::Issue(_))) => "ask",
            Some(StallFollowUp::Resume(..)) => "resume",
            Some(StallFollowUp::Replace(..)) => "replace",
            _ => "other",
        });

        // Assert
        let reached = stalls.max(replacements) >= usize::try_from(limit).expect("limit");
        prop_assert_eq!(next == "ask", reached);
        let can_resume = has_session && !failed && (harness == "claude" || config == CLAUDE_AND_PI);
        prop_assert_eq!(next == "resume", !reached && can_resume);
    }
}

fn comment_on_pull_request(created_at_epoch_secs: u64) -> ForgeComment {
    ForgeComment {
        id: created_at_epoch_secs,
        kind: CommentKind::Comment,
        target: CommentTarget::PullRequest(7),
        author: "maintainer".to_owned(),
        author_can_write: true,
        body: "Please rename the flag.".to_owned(),
        url: String::new(),
        created_at_epoch_secs,
        location: None,
    }
}

fn reviewed(review: SpecReview) -> SubmittedSpec {
    SubmittedSpec { episode: 1, revision: 2, review, delivered: BTreeSet::new() }
}

fn denied() -> SpecReview {
    SpecReview::Ruled(SpecRuling {
        verdict: SpecVerdict::Denied,
        by: "aeon".to_owned(),
        reason: "Name the flag.".to_owned(),
        at: 400,
    })
}

/// Returns a stall of the spec agent on issue #21 with a spec whose review stands at `review`.
fn at_spec_stage(review: SpecReview) -> Scene {
    let mut scene = Scene::new();
    scene.stalled.run.stage = AgentStage::Spec;
    scene.ledger.awaiting_handover.insert((repo(), IssueId::GitHub(21)), reviewed(review));
    scene
}

#[test]
fn only_a_comment_after_the_answer_brings_an_agent_back_to_a_pull_request_that_the_operator_keeps() {
    // Setup
    let commented_at = |at: u64, marker: String| {
        let mut scene = Scene::on_pull_request().answered(StallAnswer::HandBack { note: String::new(), at: 600 });
        let mut pull_request = passed_pr(7, "egregore/issue-21");
        pull_request.body = marker;
        scene.project.open_prs = Observed::Fresh(vec![pull_request]);
        scene.project.comments = Observed::Fresh(vec![comment_on_pull_request(at)]);
        scene.follow_up()
    };
    let own = fingerprint().marker();
    let other = Fingerprint::parse("i22-bbbbbb").expect("fingerprint").marker();

    // Execute
    let next = [commented_at(599, own.clone()), commented_at(600, own.clone()), commented_at(601, own)];
    let on_other_work = commented_at(601, other);

    // Assert
    assert_eq!(next, [Some("wait"), Some("wait"), Some("end")]);
    assert_eq!(on_other_work, Some("wait"));
}

/// Returns a stall whose issue the operator sent back while its pull request #7 is open. The listing shows the issue at
/// `stage`, or for `None` leaves it out, as it does an issue in Backlog.
fn sent_back(stage: Option<Stage>) -> Scene {
    let mut scene = Scene::new().answered(StallAnswer::HandBack { note: String::new(), at: 600 });
    scene.stalled.is_sent_back = true;
    let mut own = passed_pr(7, "egregore/issue-21");
    own.body = fingerprint().marker();
    scene.project.open_prs = Observed::Fresh(vec![own]);
    let issue = stage.map(|stage| queued_issue(repo(), IssueId::GitHub(21), stage));
    scene.project.issues = Observed::Fresh(issue.into_iter().collect());
    scene
}

#[test]
fn an_issue_sent_back_keeps_agents_off_its_open_pull_request_until_the_maintainer_marks_it_ready() {
    // Setup
    let mut marked_by_a_stranger = sent_back(Some(Stage::Ready));
    marked_by_a_stranger.project.tracker = TrackerKind::Forgejo;
    let mut marked_by_the_maintainer = marked_by_a_stranger.clone();
    let mark = |scene: &mut Scene, actor: &str| {
        let ready = queued_issue(repo(), IssueId::GitHub(21), Stage::Ready);
        scene.project.issues = Observed::Fresh(vec![QueuedIssue { stage_actor: Some(actor.to_owned()), ..ready }]);
    };
    mark(&mut marked_by_a_stranger, "mallory");
    mark(&mut marked_by_the_maintainer, "acme");

    // Execute
    let held = [None, Some(Stage::UnderSpecified), Some(Stage::InProgress), Some(Stage::InReview)]
        .map(|stage| sent_back(stage).follow_up());
    let in_todo = sent_back(Some(Stage::Triage)).follow_up();

    // Assert
    assert_eq!(held, [Some("wait"); 4]);
    assert_eq!(in_todo, Some("end"));
    assert_eq!((marked_by_a_stranger.follow_up(), marked_by_the_maintainer.follow_up()), (Some("wait"), Some("end")));
}

#[test]
fn an_issue_sent_back_is_held_over_a_push_a_comment_and_another_agent_and_let_go_without_an_open_pull_request() {
    // Setup
    let changes: [fn(&mut Scene); 12] = [
        |taken_over| *taken_over = taken_over.clone().with_carrier("t-by-hand", Some(700)),
        |release_failed_after_the_move| release_failed_after_the_move.stalled.is_sent_back = false,
        |without_a_marker| {
            without_a_marker.project.open_prs = Observed::Fresh(vec![passed_pr(7, "egregore/issue-21")]);
        },
        |marked_twice| {
            let twice = [7, 8].map(|number| OpenPullRequest {
                body: fingerprint().marker(),
                ..passed_pr(number, "egregore/issue-21")
            });
            marked_twice.project.open_prs = Observed::Fresh(twice.to_vec());
        },
        |pushed| pushed.stalled.stall.head_sha = Some("sha-6".to_owned()),
        |commented| commented.project.comments = Observed::Fresh(vec![comment_on_pull_request(601)]),
        |closed| closed.project.open_prs = Observed::Fresh(Vec::new()),
        |of_other_work| of_other_work.project.open_prs = Observed::Fresh(vec![passed_pr(8, "typo")]),
        |opened_by_hand| {
            let body = "Closes #21".to_owned();
            opened_by_hand.project.open_prs = Observed::Fresh(vec![OpenPullRequest { body, ..passed_pr(8, "typo") }]);
        },
        |from_a_fork| {
            let (origin, body) = (PullRequestOrigin::Fork, fingerprint().marker());
            let copied = OpenPullRequest { origin, body, ..passed_pr(8, "egregore/issue-21") };
            from_a_fork.project.open_prs = Observed::Fresh(vec![copied]);
        },
        |pull_requests_unread| pull_requests_unread.project.open_prs = unread(),
        |issues_unread| issues_unread.project.issues = unread(),
    ];

    // Execute
    let next = changes.map(|change| {
        let mut scene = sent_back(None);
        change(&mut scene);
        scene.follow_up()
    });

    // Assert
    assert_eq!(next[..6], [Some("wait"); 6]);
    assert_eq!(next[6..], [Some("end"), Some("end"), Some("end"), Some("end"), None, None]);
}

#[test]
fn an_answer_that_sends_back_an_issue_whose_spec_was_submitted_since_ends_the_stall_beside_an_open_pull_request() {
    // Setup
    let answer = StallAnswer::HandBack { note: String::new(), at: 600 };
    let mut submitted = at_spec_stage(SpecReview::WithAeon).answered(answer);
    submitted.project.open_prs = sent_back(None).project.open_prs;

    // Execute
    let next = submitted.follow_up();

    // Assert
    assert_eq!(next, Some("end"));
}

#[test]
fn a_stalled_spec_agent_is_needed_only_while_its_last_spec_is_denied_and_an_implementing_agent_until_the_merge() {
    // Setup
    let mut merged = Scene::new();
    merged.project.closed_prs = Observed::Fresh(vec![ClosedPullRequest {
        number: 7,
        title: "Fix 7".to_owned(),
        url: String::new(),
        head_ref: "egregore/issue-21".to_owned(),
        base_ref: "main".to_owned(),
        labels: Vec::new(),
        merged: true,
        closed_at_epoch_secs: 900,
        body: format!("Closes #21\n\n{}", fingerprint().marker()),
    }]);

    // Execute
    let next = [at_spec_stage(denied()), at_spec_stage(SpecReview::WithAeon), merged].map(|scene| scene.follow_up());

    // Assert
    assert_eq!(next, [Some("resume"), Some("end"), Some("end")]);
}

#[test]
fn a_new_spec_agent_gets_the_denial_that_it_answers_and_the_note_of_the_operator_only_when_there_is_one() {
    // Setup
    let replaced = |note: &str| {
        let scene = at_spec_stage(denied()).answered(StallAnswer::StartAgent { note: note.to_owned() });
        let Some(LaunchIntent::Replace(replacement)) = scene.launch() else { panic!("no replacement") };
        *replacement
    };

    // Execute
    let (with_note, without_note) = (replaced("Skip the slow test."), replaced(""));

    // Assert
    assert_eq!((with_note.note.as_deref(), without_note.note), (Some("Skip the slow test."), None));
    let ReplacedWork::Issue { denial: Some(denial), plan } = with_note.work else { panic!("no denial") };
    assert_eq!((denial.revision, denial.ruling.reason.as_str()), (2, "Name the flag."));
    assert_eq!(plan.issue.issue_id, IssueId::GitHub(21));
}

#[test]
fn a_new_agent_for_a_pull_request_starts_in_the_checkout_that_carries_its_fingerprint_and_knows_its_issue() {
    // Setup
    let mut scene = Scene::on_pull_request();
    let mut own = passed_pr(7, "egregore/issue-21");
    own.body = fingerprint().marker();
    scene.project.open_prs = Observed::Fresh(vec![own]);
    scene.stalled.run.session = None;

    // Execute
    let launch = scene.launch();

    // Assert
    let Some(LaunchIntent::Replace(replacement)) = launch else { panic!("no replacement: {launch:?}") };
    let ReplacedWork::PullRequest { pr, issue, checkout, .. } = replacement.work else { panic!("no pull request") };
    assert_eq!((pr.number, issue), (7, Some(IssueId::GitHub(21))));
    assert_eq!(checkout, Some(PathBuf::from(WORKTREE)));
}

#[test]
fn a_resumed_session_keeps_its_issue_and_runs_on_the_entry_of_its_own_model_while_the_pool_has_one() {
    // Setup
    let resumed_on = |model: &str| {
        let mut scene = Scene::new();
        scene.config = DaemonConfig::parse(TWO_CLAUDE_MODELS).expect("config");
        scene.stalled.run.model = Some(model.to_owned());
        let Some(LaunchIntent::Resume { issue, title, entry, .. }) = scene.launch() else { panic!("no resume") };
        (issue, title, entry.model)
    };

    // Execute
    let [first, second, left_pool] = ["opus", "sonnet", "haiku"].map(resumed_on);

    // Assert
    let on = |model: &str| (Some(IssueId::GitHub(21)), "Issue #21".to_owned(), model.to_owned());
    assert_eq!([first, second, left_pool], [on("opus"), on("sonnet"), on("opus")]);
}

#[test]
fn what_an_earlier_step_of_the_pass_did_about_a_stall_decides_its_follow_up() {
    // Setup
    let after = |record: fn(&mut PassOverlay)| {
        let mut scene = Scene::new();
        record(&mut scene.overlay);
        scene
    };

    // Execute
    let ended = after(|overlay| overlay.end_stall(1, StallOutcome::Withdrawn));
    let asked = after(|overlay| overlay.ask_about_stall(1, "thr-9".to_owned()));
    let slow = after(|overlay| overlay.fail_resume("claude"));
    let lost = after(|overlay| overlay.lose_session(1));

    // Assert
    assert_eq!(ended.launch(), None);
    assert_eq!(asked.conditions(), [Condition::StalledWithOperator { thread: "thr-9".to_owned() }]);
    assert_eq!([asked, slow, lost].map(|scene| scene.follow_up()), [Some("wait"), Some("resume"), Some("replace")]);
}

#[test]
fn an_issue_counts_as_worked_on_in_the_pass_that_stopped_its_agent() {
    // Setup
    let mut scene = Scene::new().with_carrier("t-dflg", Some(100));
    scene.terminals[0].labels.insert(STAGE_LABEL.to_owned(), AgentStage::Implement.as_str().to_owned());
    scene.overlay.stop_stalled("t-dflg");
    // The ledger that the pass read has no stall yet.
    scene.stalled.run.fingerprint = Fingerprint::parse("i22-bbbbbb");

    // Execute / Assert
    assert_eq!(scene.conditions(), [Condition::Implementing]);
}

#[test]
fn a_stall_waits_for_the_operator_until_an_answer_and_after_it_on_a_kept_pull_request_or_an_issue_sent_back() {
    // Setup
    let kept = StallAnswer::HandBack { note: String::new(), at: 600 };
    let scenes = [
        Scene::new().answered(StallAnswer::Unanswered),
        Scene::on_pull_request().answered(kept.clone()),
        Scene::new().answered(kept),
        Scene::on_pull_request().answered(StallAnswer::StartAgent { note: String::new() }),
        sent_back(None),
    ];

    // Execute
    let waits = scenes.map(|scene| scene.look(|world, _| world.stall_with_operator(&world.ledger.stalled_runs[0])));

    // Assert
    let asked = Condition::StalledWithOperator { thread: "thr-1".to_owned() };
    let left = |until| Some(Condition::LeftToOperator { until });
    let kept = left(KeptUntil::PullRequestChange);
    let sent_back = left(KeptUntil::IssueReady);
    assert_eq!(waits, [Some(asked), kept, sent_back.clone(), None, sent_back]);
}

#[test]
fn a_resumed_session_reads_why_it_stopped_its_next_step_and_what_another_stall_does() {
    // Setup
    let limit = |limit: u32| NonZeroU32::new(limit).expect("limit");
    let stalled = Scene::new().stalled;

    // Execute
    let [last, not_last] = [2, 3].map(|allowed| resume_message(&stalled, limit(allowed)));

    // Assert
    for message in [&last, &not_last] {
        assert!(message.contains("you had been idle 31m and a nudge"), "{message}");
        assert!(message.contains("\n\nOpen the pull request.\n\n"), "{message}");
    }
    assert!(last.contains("the daemon stops it and asks the operator how the work goes on."), "{last}");
    assert!(not_last.contains("the daemon closes its terminal and resumes the session again."), "{not_last}");
}

#[test]
fn a_new_agent_reads_each_stall_the_failed_resume_and_the_last_words_of_the_earlier_one() {
    // Setup
    let mut written = Scene::new().stalled_times(2).stalled;
    written.stall.last_message = Some("I wait for CI.\n\nIt is slow.".to_owned());
    written.resume_failure = Some("the harness ended at once".to_owned());
    let mut unread = Scene::new().stalled;
    unread.run.status_message = Some("Running tests".to_owned());

    // Execute
    let (written, unread) = (earlier_agent_report(&written), earlier_agent_report(&unread));

    // Assert
    assert_eq!(
        written,
        "**Stalls:**\n\n- 1970-01-01T00:08:20Z: idle 31m\n- 1970-01-01T00:08:20Z: idle 31m\n\n\
         The session could not be resumed: the harness ended at once.\n\n\
         **The agent's last message:**\n\n> I wait for CI.\n>\n> It is slow."
    );
    assert!(unread.ends_with("could not be read. Its last status was \"Running tests\"."), "{unread}");
}

#[test]
fn an_issue_sent_back_gets_the_report_and_quotes_the_operator_only_when_they_wrote_something() {
    // Setup
    let mut stalled = Scene::new().stalled;
    stalled.stall.report = "- **Stage:** implement".to_owned();

    // Execute
    let (noted, silent) = (send_back_comment(&stalled, "Name the flag."), send_back_comment(&stalled, ""));

    // Assert
    for comment in [&noted, &silent] {
        assert!(comment.starts_with("Egregore stopped the implementing agent on this issue"), "{comment}");
        assert!(comment.contains("\n\n- **Stage:** implement\n\n"), "{comment}");
    }
    assert!(noted.contains("The operator wrote:\n\n> Name the flag.\n\n"), "{noted}");
    assert!(!silent.contains("The operator wrote"), "{silent}");
}

#[test]
fn a_stall_question_counts_the_stalls_of_the_session_or_the_new_agents_whichever_are_more() {
    // Setup
    let question = |stalls: usize, replacements: usize| {
        let mut scene = Scene::new().stalled_times(stalls);
        scene.stalled.unanswered_replacements = replacements;
        let Observed::Fresh(issues) = &scene.project.issues else { panic!("issues") };
        stall_question(&scene.stalled, StalledWork::Issue(&issues[0]))
    };

    // Execute
    let [once, twice, in_a_row] = [question(1, 1), question(2, 1), question(1, 2)];

    // Assert
    assert_eq!(once.title, "Stalled agent on acme/app#21: Issue #21");
    assert!(once.body.starts_with("The implementing agent stalled once in the same session."), "{}", once.body);
    assert!(twice.body.starts_with("The implementing agent stalled 2 times in the same session."), "{}", twice.body);
    assert!(in_a_row.body.starts_with("2 agents in a row stalled on this work"), "{}", in_a_row.body);
}

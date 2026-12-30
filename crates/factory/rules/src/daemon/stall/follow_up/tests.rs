use std::num::NonZeroU32;
use std::path::PathBuf;

use proptest::prelude::*;
use proptest::sample::select;

use super::{StallFollowUp, StalledWork, follow_up};
use crate::daemon::effect::{Effect, LaunchIntent};
use crate::daemon::reconciler::{Reconciler as _, StalledRuns};
use crate::daemon::work_state::{Condition, state_of};
use crate::daemon::world::testing::{empty_project, passed_pr, queued_issue};
use crate::daemon::world::{
    LedgerSnapshot, Observed, PassOverlay, ProjectWorld, SourceFailure, WorldDiff, WorldSnapshot, WorldView,
};
use crate::daemon::{DaemonConfig, Stage};
use crate::fingerprint::Fingerprint;
use crate::ports::{
    AgentObservation, AgentSession, AgentStage, Checkout, IssueId, RepoId, RunWork, SessionStall, StallAnswer,
    StallRecord, StalledRun, TerminalActivity, TerminalInfo,
};

const WORKTREE: &str = "/repo/.agents/worktrees/issue-21";
const CLAUDE_ONLY: &str = "[projects.\"acme/app\"]\npath = \"/repo\"\n\
                           [harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n";
const CLAUDE_AND_PI: &str = "[projects.\"acme/app\"]\npath = \"/repo\"\n\
                             [harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\
                             [harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 1\n";

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

fn fingerprint() -> Fingerprint {
    Fingerprint::parse("i21-aaaaaa").expect("fingerprint")
}

/// An open stall of the implementing agent on the claimed issue #21, whose worktree is still there.
struct Scene {
    config: DaemonConfig,
    project: ProjectWorld,
    terminals: Vec<TerminalInfo>,
    stalled: StalledRun,
    answer: Option<StallAnswer>,
    ledger: LedgerSnapshot,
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
                resume_failure: None,
                thread: None,
            },
            answer: None,
            ledger,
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
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        let view =
            WorldView { config: &self.config, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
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
    let reopened = Scene::new().with_carrier("t-dflg", Some(501)).follow_up();

    // Assert
    assert_eq!((left_open, reopened), (Some("resume"), Some("end")));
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

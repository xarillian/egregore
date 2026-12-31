use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use egregore_client::{
    rpc_bring_back_removed, rpc_change_issue, rpc_issue_changes, rpc_issues_outside_queue, rpc_send_issue_change_again,
    rpc_start_issue, rpc_undo_issue_change,
};
use egregore_contracts::issue_control::{IssueActionKind, IssueChangeState, IssueTriageGate, SlotGate};
use egregore_contracts::{
    DaemonPollingState, HARNESS_LABEL, REPO_LABEL, STAGE_LABEL, StopRequest, TerminalActivity, TerminalInfo,
    factory_capnp as fc,
};
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::daemon::effect::{CONTINUE_MESSAGE, STOP_REQUEST_MESSAGE};
use egregore_factory_rules::ports::{
    ChosenIssue, ISSUE_LABEL, IssueAction, IssueChoiceStore as _, IssueId, IssueState, LedgerStore as _, RepoId, Stage,
    StateStore as _, TrackedIssue, UndoTime,
};
use egregore_factory_workflows::work_registry::WorkRegistry;
use egregore_swarm_core::InMemorySwarmState;
use egregore_swarm_server::SwarmHandle;
use egregore_test_support::TempDatabase;
use tokio::task::LocalSet;

use super::{IssueControl, IssueControlSources, PausedAgents};
use crate::fake_terminals::FakeTerminals;
use crate::fake_work::{Unlogged, issue, listing, publish};

/// Long enough to act before it ends, however busy the machine is.
const UNDO_TIME: Duration = Duration::from_millis(900);
const NEVER: Duration = Duration::from_secs(3_600);
const QUEUED: &str = "acme/app#4";
const IN_PROGRESS: &str = "acme/app#5";
const OUTSIDE: &str = "acme/app#6";
const AGENT: &str = "address of issue-5";

/// A daemon that read the queued issue `#4` and the issue `#5` that an agent implements. The tracker also has `#6`, which
/// the pickup filter leaves out, and `#8`, for which it answers only after [`UNDO_TIME`].
struct Daemon {
    control: IssueControl,
    state: InMemorySwarmState,
    launcher: Arc<FakeTerminals>,
    agents: PausedAgents,
    database: TempDatabase,
}

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

fn agent_terminal() -> TerminalInfo {
    let labels = [(HARNESS_LABEL, "claude"), (REPO_LABEL, "acme/app"), (STAGE_LABEL, "implement"), (ISSUE_LABEL, "#5")];
    TerminalInfo {
        address: AGENT.to_owned(),
        name: Some("issue-5".to_owned()),
        cwd: PathBuf::from("/app"),
        status_state: "working".to_owned(),
        labels: BTreeMap::from(labels.map(|(key, value)| (key.to_owned(), value.to_owned()))),
        activity: TerminalActivity::default(),
    }
}

impl Daemon {
    fn new(undo_time: Duration) -> Self {
        let daemon = Self::before_first_pass(undo_time);
        let issues = vec![issue(&repo(), 4, Stage::Ready), issue(&repo(), 5, Stage::InProgress)];
        publish(&daemon.agents.registry, listing(&repo(), issues), vec![agent_terminal()]);
        daemon
    }

    fn before_first_pass(undo_time: Duration) -> Self {
        let database = TempDatabase::new("issue-control").expect("database");
        let tracked = |number: u64, title: &str, state| TrackedIssue {
            id: IssueId::GitHub(number),
            title: title.to_owned(),
            state,
            opened_at: number,
            closed_at: None,
            updated_at: number,
        };
        let issues = [
            tracked(4, "Load the manifest", IssueState::Open),
            tracked(6, "Store the tags", IssueState::Open),
            tracked(7, "Store the colors", IssueState::Closed),
        ];
        let ledger = SqliteLedger::open(&database).expect("ledger");
        ledger.observe_issues(&repo(), "github", &issues).expect("issues");
        let state = InMemorySwarmState::new();
        let swarm = SwarmHandle { state: state.clone(), undo_time: Arc::new(move || undo_time), ..SwarmHandle::idle() };
        let launcher = Arc::new(FakeTerminals::with(vec![agent_terminal()]));
        let agents = PausedAgents {
            registry: WorkRegistry::new(),
            db_path: database.to_path_buf(),
            launcher: Arc::<FakeTerminals>::clone(&launcher),
            log: Arc::new(Unlogged),
            messaging: Arc::default(),
        };
        let control = IssueControl::new(IssueControlSources {
            registry: agents.registry.clone(),
            swarm,
            db_path: database.to_path_buf(),
            issue_states: Arc::new(|repo, asked: &BTreeSet<IssueId>| {
                assert_eq!(*repo, self::repo());
                if asked.contains(&IssueId::GitHub(8)) {
                    std::thread::sleep(UNDO_TIME);
                }
                let open = [6, 8].map(|number| (IssueId::GitHub(number), IssueState::Open));
                let states = open.into_iter().chain([(IssueId::GitHub(7), IssueState::Closed)]);
                Ok(states.filter(|(issue, _)| asked.contains(issue)).collect())
            }),
            agents: agents.clone(),
        });
        Self { control, state, launcher, agents, database }
    }

    fn ledger(&self) -> SqliteLedger {
        SqliteLedger::open(&self.database).expect("ledger")
    }

    fn chosen(&self, number: u64) -> ChosenIssue {
        let mut chosen = self.ledger().chosen_issues().expect("choices");
        chosen.remove(&(repo(), IssueId::GitHub(number))).unwrap_or_default()
    }

    /// Returns what `drive` does with a client of the control, once the daemon takes actions.
    async fn serve<T>(&self, drive: impl AsyncFnOnce(fc::factory_service::Client) -> T) -> T {
        LocalSet::new()
            .run_until(async {
                self.control.open().await;
                drive(self.service()).await
            })
            .await
    }

    fn service(&self) -> fc::factory_service::Client {
        capnp_rpc::new_client(ControlOnly(self.control.client()))
    }

    /// Waits until the agent has got `count` messages, and returns them.
    async fn messages(&self, count: usize) -> Vec<String> {
        let mut heard = Vec::new();
        for _ in 0..200 {
            heard.extend(self.launcher.heard().into_iter().map(|(address, text)| {
                assert_eq!(address, AGENT);
                text
            }));
            if heard.len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        heard
    }
}

/// A factory service that hands out no capability but its `IssueControl`.
struct ControlOnly(fc::issue_control::Client);

impl fc::factory_service::Server for ControlOnly {
    async fn issue_control(
        self: capnp::capability::Rc<Self>,
        _params: fc::factory_service::IssueControlParams,
        mut results: fc::factory_service::IssueControlResults,
    ) -> capnp::Result<()> {
        results.get().set_control(self.0.clone());
        Ok(())
    }
}

/// Waits until the undo time is over and a pass can see it, which is at a whole second.
async fn after_undo_time() {
    tokio::time::sleep(UNDO_TIME + Duration::from_millis(1_400)).await;
}

fn refusal<T>(refused: egregore_contracts::Result<T>) -> String {
    refused.err().expect("refused").to_string()
}

#[tokio::test]
async fn a_start_and_a_resume_apply_only_when_their_undo_time_ends_and_not_once_undone() {
    // Setup
    let daemon = Daemon::new(UNDO_TIME);
    let paused = UndoTime { from_ms: 0, length_ms: 0 };
    daemon.ledger().change_issue(&repo(), &IssueId::GitHub(5), IssueAction::Pause, paused).expect("pause");

    // Execute
    let (early, late) = daemon
        .serve(async |service| {
            let undone = rpc_start_issue(&service, OUTSIDE, IssueTriageGate::Respected, SlotGate::Respected)
                .await
                .expect("start");
            rpc_undo_issue_change(&service, undone).await.expect("undo");
            let start =
                rpc_start_issue(&service, QUEUED, IssueTriageGate::Skipped, SlotGate::Respected).await.expect("start");
            rpc_change_issue(&service, IN_PROGRESS, IssueActionKind::Resume).await.expect("resume");
            let early = (daemon.chosen(4).choice.start, daemon.chosen(5).is_paused());
            after_undo_time().await;
            (early, refusal(rpc_undo_issue_change(&service, start).await))
        })
        .await;

    // Assert
    assert_eq!(early, (None, true));
    assert!(daemon.chosen(4).choice.start.is_some_and(|start| start.skips_triage() && !start.skips_slots()));
    assert!(!daemon.chosen(5).is_paused());
    assert!(!daemon.chosen(6).has_start());
    assert!(late.contains("This can no longer be undone."), "{late}");
}

#[tokio::test]
async fn every_other_action_applies_at_once_and_undo_reverses_it() {
    // Setup
    let daemon = Daemon::new(NEVER);
    let actions = [
        (QUEUED, 4, IssueActionKind::Hold),
        (QUEUED, 4, IssueActionKind::RemoveFromQueue),
        (IN_PROGRESS, 5, IssueActionKind::Pause),
        (OUTSIDE, 6, IssueActionKind::AddToQueue),
    ];

    // Execute
    let applied = daemon
        .serve(async |service| {
            let mut applied = Vec::new();
            for (id, number, action) in actions {
                let before = daemon.chosen(number).choice;
                let change = rpc_change_issue(&service, id, action).await.expect("change");
                let after = daemon.chosen(number).choice;
                rpc_undo_issue_change(&service, change).await.expect("undo");
                applied.push((before, after, daemon.chosen(number).choice));
            }
            rpc_change_issue(&service, QUEUED, IssueActionKind::Hold).await.expect("hold");
            let held = daemon.chosen(4).choice;
            let release = rpc_change_issue(&service, QUEUED, IssueActionKind::Release).await.expect("release");
            let released = daemon.chosen(4).choice;
            rpc_undo_issue_change(&service, release).await.expect("undo");
            applied.push((held, released, daemon.chosen(4).choice));
            applied
        })
        .await;

    // Assert
    for (before, after, undone) in applied {
        assert_ne!(before, after);
        assert_eq!(before, undone);
    }
}

#[tokio::test]
async fn a_pause_asks_the_agent_to_stop_while_the_daemon_is_paused_and_its_undo_or_a_resume_continues_it() {
    // Setup
    let daemon = Daemon::new(UNDO_TIME);
    daemon.state.set_polling_state(DaemonPollingState::Paused).expect("pause");
    let request = StopRequest::of(&agent_terminal(), 100);

    // Execute
    let (messages, while_paused) = daemon
        .serve(async |service| {
            let pause = rpc_change_issue(&service, IN_PROGRESS, IssueActionKind::Pause).await.expect("pause");
            let mut messages = daemon.messages(1).await;
            rpc_undo_issue_change(&service, pause).await.expect("undo");
            messages.extend(daemon.messages(1).await);
            rpc_change_issue(&service, IN_PROGRESS, IssueActionKind::Pause).await.expect("pause again");
            messages.extend(daemon.messages(1).await);
            let while_paused = daemon.agents.include(&request).expect("read");
            rpc_change_issue(&service, IN_PROGRESS, IssueActionKind::Resume).await.expect("resume");
            messages.extend(daemon.messages(1).await);
            (messages, while_paused)
        })
        .await;

    // Assert
    assert_eq!(messages, [STOP_REQUEST_MESSAGE, CONTINUE_MESSAGE, STOP_REQUEST_MESSAGE, CONTINUE_MESSAGE]);
    assert!(while_paused, "undoing a stop of the daemon would continue the agent of a paused issue");
    assert!(!daemon.agents.include(&request).expect("read"));
    assert_eq!(daemon.ledger().stop_requests().expect("requests"), []);
}

#[tokio::test]
async fn a_resume_that_a_later_action_settles_continues_the_agent() {
    // Setup
    let daemon = Daemon::new(NEVER);
    daemon.state.set_polling_state(DaemonPollingState::Paused).expect("pause");

    // Execute
    let messages = daemon
        .serve(async |service| {
            rpc_change_issue(&service, IN_PROGRESS, IssueActionKind::Pause).await.expect("pause");
            let mut messages = daemon.messages(1).await;
            rpc_change_issue(&service, IN_PROGRESS, IssueActionKind::Resume).await.expect("resume");
            rpc_change_issue(&service, IN_PROGRESS, IssueActionKind::Hold).await.expect("hold");
            messages.extend(daemon.messages(1).await);
            messages
        })
        .await;

    // Assert
    assert_eq!(messages, [STOP_REQUEST_MESSAGE, CONTINUE_MESSAGE]);
    assert!(!daemon.chosen(5).is_paused());
}

#[tokio::test]
async fn the_undo_time_of_an_addition_starts_once_the_tracker_answered() {
    // Setup
    let daemon = Daemon::new(UNDO_TIME);

    // Execute
    let undone = daemon
        .serve(async |service| {
            let change = rpc_change_issue(&service, "acme/app#8", IssueActionKind::AddToQueue).await.expect("add");
            rpc_undo_issue_change(&service, change).await
        })
        .await;

    // Assert
    undone.expect("undo");
    assert_eq!(daemon.chosen(8).choice.queue, None);
}

#[tokio::test]
async fn undoing_a_pause_leaves_an_agent_that_was_asked_to_stop_before_it() {
    // Setup
    let daemon = Daemon::new(NEVER);
    daemon.ledger().record_stop_request(&StopRequest::of(&agent_terminal(), 100)).expect("request");

    // Execute
    daemon
        .serve(async |service| {
            let pause = rpc_change_issue(&service, IN_PROGRESS, IssueActionKind::Pause).await.expect("pause");
            rpc_undo_issue_change(&service, pause).await.expect("undo");
            tokio::time::sleep(Duration::from_millis(300)).await;
        })
        .await;

    // Assert
    assert_eq!(daemon.launcher.heard(), []);
    assert_eq!(daemon.ledger().stop_requests().expect("requests").len(), 1);
}

#[tokio::test]
async fn a_daemon_that_stops_applies_what_waits_and_takes_nothing_more() {
    // Setup
    let daemon = Daemon::new(NEVER);

    // Execute
    let refused = daemon
        .serve(async |service| {
            let respected = (IssueTriageGate::Respected, SlotGate::Respected);
            rpc_start_issue(&service, QUEUED, respected.0, respected.1).await.expect("start");
            rpc_start_issue(&service, OUTSIDE, respected.0, respected.1).await.expect("start");
            daemon.control.finish().await;
            refusal(rpc_change_issue(&service, QUEUED, IssueActionKind::Hold).await)
        })
        .await;

    // Assert
    let started = [4, 6].map(|number| daemon.chosen(number).choice.start.is_some());
    assert_eq!(started, [true, true]);
    assert!(refused.contains("The daemon is stopping."), "{refused}");
}

#[tokio::test]
async fn a_start_that_a_crash_left_waiting_is_not_applied_until_it_is_sent_again() {
    // Setup
    let crashed = Daemon::new(NEVER);
    crashed
        .serve(async |service| {
            rpc_start_issue(&service, QUEUED, IssueTriageGate::Respected, SlotGate::Skipped).await.expect("start");
        })
        .await;

    // Execute
    let (left, sent) = crashed
        .serve(async |service| {
            let left = rpc_issue_changes(&service).await.expect("changes");
            rpc_send_issue_change_again(&service, left[0].id).await.expect("send again");
            (left, rpc_issue_changes(&service).await.expect("changes"))
        })
        .await;

    // Assert
    let states = |changes: &[egregore_client::RecentIssueChange]| {
        changes.iter().map(|change| (change.work.clone(), change.action, change.state)).collect::<Vec<_>>()
    };
    assert_eq!(states(&left), [(QUEUED.to_owned(), IssueActionKind::Start, IssueChangeState::NotApplied)]);
    assert_eq!(states(&sent), [(QUEUED.to_owned(), IssueActionKind::Start, IssueChangeState::Waiting)]);
    assert_eq!(crashed.chosen(4).choice.start, None);
}

#[tokio::test]
async fn an_action_that_an_issue_does_not_take_is_refused_with_the_reason() {
    // Setup
    let daemon = Daemon::new(NEVER);
    let refused = [
        (IN_PROGRESS, IssueActionKind::RemoveFromQueue, "egregore already started this issue. Pause it instead."),
        (IN_PROGRESS, IssueActionKind::Start, "Work on this issue has already begun."),
        (QUEUED, IssueActionKind::AddToQueue, "The queue lists this issue already."),
        ("acme/app#99", IssueActionKind::AddToQueue, "acme/app has no open issue #99."),
        ("acme/other#4", IssueActionKind::AddToQueue, "No project of the daemon has `acme/other#4`."),
    ];

    // Execute
    let refusals = daemon
        .serve(async |service| {
            let mut refusals = Vec::new();
            for (id, action, _) in refused {
                refusals.push(refusal(rpc_change_issue(&service, id, action).await));
            }
            refusals
        })
        .await;

    // Assert
    for (refusal, (.., reason)) in refusals.iter().zip(refused) {
        assert!(refusal.contains(reason), "{refusal}");
    }
    assert_eq!(daemon.ledger().chosen_issues().expect("choices").len(), 0);
}

#[tokio::test]
async fn nothing_is_taken_or_found_before_the_daemon_has_read_its_projects() {
    // Setup
    let daemon = Daemon::before_first_pass(NEVER);

    // Execute
    let (taken, found) = daemon
        .serve(async |service| {
            let taken = refusal(rpc_change_issue(&service, QUEUED, IssueActionKind::Hold).await);
            (taken, refusal(rpc_issues_outside_queue(&service, "").await))
        })
        .await;

    // Assert
    for refusal in [taken, found] {
        assert!(refusal.contains("the daemon has not read its projects yet"), "{refusal}");
    }
}

#[tokio::test]
async fn the_issues_outside_the_queue_are_the_open_ones_that_match_every_word_with_removed_ones_first() {
    // Setup
    let daemon = Daemon::new(NEVER);
    let of_an_earlier_tracker = TrackedIssue {
        id: IssueId::Linear("OPS-7".to_owned()),
        title: "Store the tags".to_owned(),
        state: IssueState::Open,
        opened_at: 1,
        closed_at: None,
        updated_at: 1,
    };
    daemon.ledger().observe_issues(&repo(), "linear", &[of_an_earlier_tracker]).expect("issues");

    // Execute
    let found = daemon
        .serve(async |service| {
            rpc_change_issue(&service, QUEUED, IssueActionKind::RemoveFromQueue).await.expect("remove");
            let mut found = Vec::new();
            for query in ["", "TAGS store", "#6", "tags manifest"] {
                let issues = rpc_issues_outside_queue(&service, query).await.expect("search");
                found.push(issues.into_iter().map(|issue| (issue.id, issue.is_removed)).collect::<Vec<_>>());
            }
            let back = rpc_bring_back_removed(&service, "acme/app").await.expect("bring back");
            assert_eq!(back.len(), 1);
            rpc_change_issue(&service, OUTSIDE, IssueActionKind::AddToQueue).await.expect("add");
            found.push(
                rpc_issues_outside_queue(&service, "")
                    .await
                    .expect("search")
                    .into_iter()
                    .map(|issue| (issue.id, issue.is_removed))
                    .collect(),
            );
            found
        })
        .await;

    // Assert
    let (removed, outside) = ((QUEUED.to_owned(), true), (OUTSIDE.to_owned(), false));
    let expected = [vec![removed, outside.clone()], vec![outside.clone()], vec![outside], vec![], vec![]];
    assert_eq!(found, expected);
    assert_eq!(daemon.chosen(4).choice.queue, None);
}

#[tokio::test]
async fn an_action_asks_a_paused_daemon_for_an_observation_and_a_polling_one_for_a_pass() {
    // Setup
    let paused = Daemon::new(NEVER);
    paused.state.set_polling_state(DaemonPollingState::Paused).expect("pause");
    let polling = Daemon::new(NEVER);
    let asked = async |daemon: &Daemon| {
        daemon
            .serve(async |service| {
                rpc_change_issue(&service, QUEUED, IssueActionKind::Hold).await.expect("hold");
            })
            .await;
        let pass = daemon.state.pass_requested().expect("pass");
        (pass, daemon.state.start_requested_observation().expect("observation"))
    };

    // Execute
    let requests = [asked(&paused).await, asked(&polling).await];

    // Assert
    assert_eq!(requests, [(false, true), (true, false)]);
}

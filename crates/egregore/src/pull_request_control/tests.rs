use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egregore_client::{
    rpc_change_pull_request, rpc_pull_request_changes, rpc_send_pull_request_change_again, rpc_undo_pull_request_change,
};
use egregore_contracts::factory_capnp as fc;
use egregore_contracts::pull_request_control::{PullRequestAction, PullRequestChangeState};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::daemon::world::{Observed, ProjectWorld};
use egregore_factory_rules::error::Error;
use egregore_factory_rules::ports::{
    IssueId, OpenPullRequest, PullRequestChangeStore as _, PullRequestOrigin, RepoId, Stage,
};
use egregore_factory_workflows::work_registry::WorkRegistry;
use egregore_swarm_server::SwarmHandle;
use egregore_test_support::TempDatabase;
use egregore_test_support::http::{MockHttpServer, MockResponse, RecordedRequest};
use serde_json::{Value, json};
use tokio::task::LocalSet;

use super::{DAEMON_STOPPED, PullRequestControl, PullRequestControlSources};
use crate::fake_work::{held_pull_request, issue, listing, publish};
use crate::operator_login::{HEAD_CHANGED, OperatorLogin};

/// Long enough to act before it ends, however busy the machine is.
const UNDO_TIME: Duration = Duration::from_millis(900);
const NEVER: Duration = Duration::from_secs(3_600);
const HELD: &str = "pull_request:acme/app#9";
const HEAD: &str = "abc";
const TOKEN: &str = "the-operators-token";
const REVIEWS: &str = "/repos/acme/app/pulls/9/reviews";

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

/// What the forge answers about pull request 9.
#[derive(Debug, Clone)]
struct Forge {
    login: &'static str,
    head_sha: &'static str,
    /// The status that answers a review, and the message of a refusal.
    review: (u16, &'static str),
    /// Whether the forge has the review of an earlier try, whose answer was lost.
    reviewed: Reviewed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reviewed {
    Never,
    Before,
}

const WILLING: Forge = Forge { login: "acme", head_sha: HEAD, review: (200, ""), reviewed: Reviewed::Never };

impl Forge {
    fn answer(&self, request: &RecordedRequest) -> MockResponse {
        let path = request.path.split('?').next().unwrap_or_default();
        match (request.method.as_str(), path) {
            ("GET", "/user") => MockResponse::json(200, json!({ "login": self.login, "type": "User" }).to_string()),
            ("GET", "/repos/acme/app/pulls/9") => MockResponse::json(200, self.pull_request()),
            ("GET", REVIEWS) => {
                let review = json!({
                    "id": 1, "user": { "login": "acme" }, "state": "APPROVED", "commit_id": HEAD, "body": "",
                    "submitted_at": "2026-12-07T00:00:00Z",
                });
                let reviews = if self.reviewed == Reviewed::Before { vec![review] } else { Vec::new() };
                MockResponse::json(200, json!(reviews).to_string())
            }
            ("POST", REVIEWS) => MockResponse::json(self.review.0, json!({ "message": self.review.1 }).to_string()),
            _ => MockResponse::json(404, "{}"),
        }
    }

    fn pull_request(&self) -> String {
        json!({
            "node_id": "PR_9", "number": 9, "title": "Load the plugins", "body": "",
            "head": { "sha": self.head_sha, "ref": "plugins", "repo": { "id": 1 } },
            "base": { "sha": "base", "ref": "main", "repo": { "id": 1 } },
            "user": { "login": "agent" }, "labels": [],
        })
        .to_string()
    }
}

/// A daemon that read pull request 9 of `acme/app`, which review triage held.
struct Daemon {
    control: PullRequestControl,
    registry: WorkRegistry,
    forge: Arc<Mutex<Forge>>,
    server: MockHttpServer,
    database: TempDatabase,
    failures: Arc<Mutex<Vec<String>>>,
    looks: Arc<AtomicU64>,
}

impl Daemon {
    fn new(undo_time: Duration, forge: Forge) -> Self {
        let database = TempDatabase::new("pull-request-control").expect("database");
        SqliteLedger::open(&database).expect("ledger");
        let forge = Arc::new(Mutex::new(forge));
        let answering = Arc::clone(&forge);
        let server = MockHttpServer::with_handler(move |request| answering.lock().expect("forge").answer(request))
            .expect("server");
        let (failures, looks) = (Arc::<Mutex<Vec<String>>>::default(), Arc::<AtomicU64>::default());
        let log = Arc::clone(&failures);
        let swarm = SwarmHandle {
            undo_time: Arc::new(move || undo_time),
            log_failure: Arc::new(move |_, error: &Error| log.lock().expect("log").push(error.to_string())),
            ..SwarmHandle::idle()
        };
        let (registry, base) = (WorkRegistry::new(), server.base_url());
        let asked = Arc::clone(&looks);
        let control = PullRequestControl::new(PullRequestControlSources {
            registry: registry.clone(),
            swarm,
            db_path: database.to_path_buf(),
            logins: Arc::new(move |repo| {
                asked.fetch_add(1, Ordering::Relaxed);
                let graphql = format!("{base}/graphql");
                let forge = Box::new(GitHubAdapter::with_urls(repo.clone(), base.clone(), graphql, TOKEN));
                Ok(OperatorLogin { forge, agents: None, maintainer: "acme".to_owned() })
            }),
        });
        let daemon = Self { control, registry, forge, server, database, failures, looks };
        daemon.read(HEAD, PullRequestOrigin::SameRepository);
        daemon
    }

    /// Publishes pull request 9 at `head_sha`, as a pass that reads it does.
    fn read(&self, head_sha: &str, origin: PullRequestOrigin) {
        let listing = listing(&repo(), vec![issue(&repo(), 4, Stage::Ready)]);
        let held = OpenPullRequest { body: "Closes #4".to_owned(), ..held_pull_request(9, head_sha, origin) };
        let project = ProjectWorld {
            open_prs: Observed::Fresh(vec![held]),
            pickup_issues: Observed::Fresh(BTreeSet::from([IssueId::GitHub(4)])),
            ..listing
        };
        publish(&self.registry, project, Vec::new());
    }

    fn reviews(&self) -> Vec<Value> {
        let requests = self.server.requests().into_iter();
        let reviews = requests.filter(|sent| sent.method == "POST" && sent.path == REVIEWS);
        reviews.map(|sent| serde_json::from_str(&sent.body).expect("JSON body")).collect()
    }

    fn state(&self) -> Option<PullRequestChangeState> {
        let changes = SqliteLedger::open(&self.database).expect("ledger").pull_request_changes().expect("changes");
        changes.into_values().next().map(|change| change.state)
    }

    async fn serve<T>(&self, drive: impl AsyncFnOnce(fc::factory_service::Client) -> T) -> T {
        LocalSet::new()
            .run_until(async {
                self.control.open().await;
                drive(capnp_rpc::new_client(ControlOnly(self.control.client()))).await
            })
            .await
    }

    /// Waits until the change is neither waiting nor being applied, and returns its state.
    async fn settled(&self) -> Option<PullRequestChangeState> {
        for _ in 0..500 {
            match self.state() {
                Some(PullRequestChangeState::Waiting | PullRequestChangeState::Applying) => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                settled => return settled,
            }
        }
        self.state()
    }
}

/// A factory service that hands out no capability but its `PullRequestControl`.
struct ControlOnly(fc::pull_request_control::Client);

impl fc::factory_service::Server for ControlOnly {
    async fn pull_request_control(
        self: capnp::capability::Rc<Self>,
        _params: fc::factory_service::PullRequestControlParams,
        mut results: fc::factory_service::PullRequestControlResults,
    ) -> capnp::Result<()> {
        results.get().set_control(self.0.clone());
        Ok(())
    }
}

fn not_applied(reason: &str) -> Option<PullRequestChangeState> {
    Some(PullRequestChangeState::NotApplied { reason: reason.to_owned() })
}

fn refusal<T>(refused: egregore_contracts::Result<T>) -> String {
    refused.err().expect("refused").to_string()
}

#[tokio::test]
async fn an_approval_posts_one_review_of_the_shown_head_and_only_once_its_undo_time_ends() {
    // Setup
    let daemon = Daemon::new(UNDO_TIME, WILLING);

    // Execute
    let (early, applied, late) = daemon
        .serve(async |service| {
            let change =
                rpc_change_pull_request(&service, HELD, HEAD, PullRequestAction::Approve).await.expect("taken");
            let early = (daemon.reviews(), daemon.state());
            let applied = daemon.settled().await;
            (early, applied, refusal(rpc_undo_pull_request_change(&service, change).await))
        })
        .await;

    // Assert
    assert_eq!(early, (Vec::new(), Some(PullRequestChangeState::Waiting)));
    assert_eq!(applied, Some(PullRequestChangeState::Applied));
    assert_eq!(daemon.reviews(), [json!({ "commit_id": HEAD, "event": "APPROVE" })]);
    assert!(late.contains("This can no longer be undone."), "{late}");
}

#[tokio::test]
async fn an_undone_approval_posts_nothing() {
    // Setup
    let daemon = Daemon::new(UNDO_TIME, WILLING);

    // Execute
    daemon
        .serve(async |service| {
            let change =
                rpc_change_pull_request(&service, HELD, HEAD, PullRequestAction::Approve).await.expect("taken");
            rpc_undo_pull_request_change(&service, change).await.expect("undone");
            tokio::time::sleep(UNDO_TIME * 2).await;
        })
        .await;

    // Assert
    assert_eq!((daemon.reviews(), daemon.state()), (Vec::new(), None));
}

#[tokio::test]
async fn a_send_back_applies_without_a_call_to_the_forge() {
    // Setup
    let daemon = Daemon::new(UNDO_TIME, WILLING);

    // Execute
    let applied = daemon
        .serve(async |service| {
            rpc_change_pull_request(&service, HELD, HEAD, PullRequestAction::SendBack).await.expect("taken");
            daemon.settled().await
        })
        .await;

    // Assert
    assert_eq!(applied, Some(PullRequestChangeState::Applied));
    assert_eq!((daemon.server.requests().len(), daemon.looks.load(Ordering::Relaxed)), (0, 0));
}

#[tokio::test]
async fn an_approval_that_the_forge_refuses_or_whose_head_moved_is_not_applied_nor_tried_again() {
    let own = "Can not approve your own pull request";
    for (forge, reviews, why) in
        [(Forge { review: (422, own), ..WILLING }, 1, own), (Forge { head_sha: "def", ..WILLING }, 0, HEAD_CHANGED)]
    {
        // Setup
        let daemon = Daemon::new(UNDO_TIME, WILLING);

        // Execute
        let (state, listed) = daemon
            .serve(async |service| {
                rpc_change_pull_request(&service, HELD, HEAD, PullRequestAction::Approve).await.expect("taken");
                *daemon.forge.lock().expect("forge") = forge;
                let state = daemon.settled().await;
                tokio::time::sleep(UNDO_TIME * 2).await;
                (state, rpc_pull_request_changes(&service).await.expect("changes"))
            })
            .await;

        // Assert
        let Some(PullRequestChangeState::NotApplied { reason }) = state.clone() else { panic!("{state:?}") };
        assert!(reason.contains(why), "{reason}");
        assert_eq!(listed.into_iter().map(|change| Some(change.state)).collect::<Vec<_>>(), [state]);
        assert_eq!(daemon.reviews().len(), reviews);
        let logged = daemon.failures.lock().expect("log").join("\n");
        assert!(logged.contains(why) && !logged.contains(TOKEN) && !reason.contains(TOKEN), "{logged}");
    }
}

#[tokio::test]
async fn a_press_that_cannot_be_applied_is_refused_and_recorded_nowhere() {
    // Setup
    let stranger = Daemon::new(NEVER, Forge { login: "mallory", ..WILLING });
    let moved = Daemon::new(NEVER, WILLING);
    moved.read("def", PullRequestOrigin::SameRepository);
    let fork = Daemon::new(NEVER, WILLING);
    fork.read(HEAD, PullRequestOrigin::Fork);
    let cases = [
        (&stranger, PullRequestAction::Approve, "Your login is `mallory`"),
        (&moved, PullRequestAction::Approve, HEAD_CHANGED),
        (&moved, PullRequestAction::SendBack, HEAD_CHANGED),
        (&fork, PullRequestAction::SendBack, "No agent can take it back: its pull request comes from a fork"),
    ];

    for (daemon, action, why) in cases {
        // Execute
        let refused =
            daemon.serve(async |service| refusal(rpc_change_pull_request(&service, HELD, HEAD, action).await)).await;

        // Assert
        assert!(refused.contains(why), "{refused}");
        assert_eq!((daemon.state(), daemon.reviews()), (None, Vec::new()), "{action:?}");
    }
}

#[tokio::test]
async fn a_change_whose_head_the_daemon_read_as_moved_before_its_undo_time_ended_is_not_applied() {
    for action in PullRequestAction::ALL {
        // Setup
        let daemon = Daemon::new(UNDO_TIME, WILLING);

        // Execute
        let state = daemon
            .serve(async |service| {
                rpc_change_pull_request(&service, HELD, HEAD, action).await.expect("taken");
                daemon.read("def", PullRequestOrigin::SameRepository);
                daemon.settled().await
            })
            .await;

        // Assert
        assert_eq!((state, daemon.reviews()), (not_applied(HEAD_CHANGED), Vec::new()), "{action:?}");
    }
}

#[tokio::test]
async fn sending_an_approval_again_after_its_answer_was_lost_posts_no_second_review() {
    // Setup
    let daemon = Daemon::new(UNDO_TIME, Forge { review: (502, "Bad Gateway"), ..WILLING });

    // Execute
    let states = daemon
        .serve(async |service| {
            let change =
                rpc_change_pull_request(&service, HELD, HEAD, PullRequestAction::Approve).await.expect("taken");
            let lost = daemon.settled().await;
            *daemon.forge.lock().expect("forge") = Forge { reviewed: Reviewed::Before, ..WILLING };
            rpc_send_pull_request_change_again(&service, change).await.expect("sent again");
            (lost, daemon.settled().await)
        })
        .await;

    // Assert
    assert!(matches!(states.0, Some(PullRequestChangeState::NotApplied { .. })), "{states:?}");
    assert_eq!((states.1, daemon.reviews().len()), (Some(PullRequestChangeState::Applied), 1));
}

#[tokio::test]
async fn an_approval_whose_head_moved_cannot_be_sent_again() {
    // Setup
    let daemon = Daemon::new(UNDO_TIME, Forge { review: (502, "Bad Gateway"), ..WILLING });

    // Execute
    let (lost, refused) = daemon
        .serve(async |service| {
            let change =
                rpc_change_pull_request(&service, HELD, HEAD, PullRequestAction::Approve).await.expect("taken");
            let lost = daemon.settled().await;
            daemon.read("def", PullRequestOrigin::SameRepository);
            (lost, refusal(rpc_send_pull_request_change_again(&service, change).await))
        })
        .await;

    // Assert
    assert!(refused.contains(HEAD_CHANGED), "{refused}");
    assert_eq!((daemon.state(), daemon.reviews().len()), (lost, 1));
}

#[tokio::test]
async fn a_normal_stop_applies_what_waits_and_takes_nothing_more() {
    // Setup
    let daemon = Daemon::new(NEVER, WILLING);

    // Execute
    let refused = daemon
        .serve(async |service| {
            rpc_change_pull_request(&service, HELD, HEAD, PullRequestAction::Approve).await.expect("taken");
            daemon.control.finish().await;
            refusal(rpc_change_pull_request(&service, HELD, HEAD, PullRequestAction::SendBack).await)
        })
        .await;

    // Assert
    assert_eq!((daemon.state(), daemon.reviews().len()), (Some(PullRequestChangeState::Applied), 1));
    assert!(refused.contains("The daemon is stopping."), "{refused}");
}

#[tokio::test]
async fn what_a_daemon_that_died_left_waiting_is_not_applied_and_can_be_sent_again() {
    // Setup
    let daemon = Daemon::new(UNDO_TIME, WILLING);
    let shown = daemon.registry.held_pull_request(HELD).flatten().expect("held").shown;
    let ledger = SqliteLedger::open(&daemon.database).expect("ledger");
    let undo = egregore_factory_rules::ports::UndoTime { from_ms: 0, length_ms: 0 };
    let left = ledger.change_pull_request(&shown, PullRequestAction::Approve, undo).expect("change");

    // Execute
    let (after_start, sent_again) = daemon
        .serve(async |service| {
            let after_start = daemon.state();
            rpc_send_pull_request_change_again(&service, left.id).await.expect("sent again");
            (after_start, daemon.settled().await)
        })
        .await;

    // Assert
    assert_eq!((after_start, sent_again), (not_applied(DAEMON_STOPPED), Some(PullRequestChangeState::Applied)));
}

#[tokio::test]
async fn a_change_that_the_ledger_refuses_to_conclude_for_a_while_is_concluded_once_it_can_be() {
    // Setup
    let daemon = Daemon::new(UNDO_TIME, WILLING);
    let ledger = rusqlite::Connection::open(&*daemon.database).expect("database");
    let refuse = "CREATE TRIGGER refuse BEFORE UPDATE ON pull_request_changes WHEN NEW.applied_at IS NOT NULL
                  BEGIN SELECT RAISE(ABORT, 'refused'); END";
    ledger.execute_batch(refuse).expect("trigger");

    // Execute
    let (refused, applied) = daemon
        .serve(async |service| {
            rpc_change_pull_request(&service, HELD, HEAD, PullRequestAction::Approve).await.expect("taken");
            tokio::time::sleep(super::RETRY * (super::LEDGER_TRIES + 1)).await;
            let refused = daemon.state();
            ledger.execute_batch("DROP TRIGGER refuse").expect("no trigger");
            (refused, daemon.settled().await)
        })
        .await;

    // Assert
    assert_eq!(refused, Some(PullRequestChangeState::Applying));
    assert_eq!(applied, Some(PullRequestChangeState::Applied));
    assert_eq!(daemon.reviews().len(), 1);
}

//! Times what the store holds: applies each waiting answer when its undo time ends, applies them all when the daemon
//! stops, and marks what an earlier daemon left waiting as not applied.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use egregore_contracts::error::{Error, Result};
use egregore_contracts::ids::ThreadId;
use egregore_divining_domain::{HeldAction, HeldAnswer, WorkReactionKind};
use egregore_divining_store::Application;

use crate::worker::StoreHandle;

const LEFT_BY_AN_EARLIER_DAEMON: &str = "The daemon stopped before it applied this.";

/// What [`HeldAnswers`] could not do with no caller to tell.
#[derive(Debug)]
pub enum HeldFailure<'a> {
    /// An answer the board does not have, and does not get unless the operator sends it again.
    NotApplied {
        thread_id: &'a ThreadId,
        reason: &'a str,
    },
    Store(&'a Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Taking {
    Starting,
    Open,
    Stopping,
}

/// The replies, answers, reactions, and reminders the daemon holds so that the operator can undo them. It runs on a `LocalSet`,
/// and takes none before [`Self::open`].
#[derive(Clone)]
pub struct HeldAnswers {
    store: StoreHandle,
    undo_time: Rc<dyn Fn() -> Duration>,
    report: Rc<dyn Fn(HeldFailure<'_>)>,
    taking: Rc<Cell<Taking>>,
}

impl std::fmt::Debug for HeldAnswers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeldAnswers").field("taking", &self.taking.get()).finish_non_exhaustive()
    }
}

impl HeldAnswers {
    /// Holds in `store`, each for what `undo_time` returns when it arrives, and tells `report` of each failure.
    #[must_use]
    pub fn new(
        store: StoreHandle,
        undo_time: impl Fn() -> Duration + 'static,
        report: impl Fn(HeldFailure<'_>) + 'static,
    ) -> Self {
        Self {
            store,
            undo_time: Rc::new(undo_time),
            report: Rc::new(report),
            taking: Rc::new(Cell::new(Taking::Starting)),
        }
    }

    /// Marks what an earlier daemon left waiting as not applied, then takes new actions. Call it only once no other
    /// daemon runs.
    pub async fn open(&self) {
        match self.store.mark_not_applied(LEFT_BY_AN_EARLIER_DAEMON.to_owned()).await {
            Ok(left) => {
                for held in left {
                    self.report_not_applied(&held.thread_id, LEFT_BY_AN_EARLIER_DAEMON);
                }
            }
            Err(error) => (self.report)(HeldFailure::Store(&error)),
        }
        self.taking.set(Taking::Open);
    }

    /// Takes no more actions, then applies every waiting answer, in the order their undo times end.
    pub async fn finish(&self) {
        // Set this before the first await. The store runs its jobs in order, so an answer it took earlier is among the
        // ones listed below.
        self.taking.set(Taking::Stopping);
        match self.store.waiting_ids().await {
            Ok(ids) => {
                for id in ids {
                    if let Err(error) = self.apply(id).await {
                        (self.report)(HeldFailure::Store(&error));
                    }
                }
            }
            Err(error) => (self.report)(HeldFailure::Store(&error)),
        }
    }

    /// Holds `action` for the undo time and returns its id.
    pub(crate) async fn hold(&self, action: HeldAction) -> Result<u64> {
        self.check_open()?;
        let undo_time = (self.undo_time)();
        let id = self.store.hold(action, undo_time).await?;
        self.start_timer(id, undo_time);
        Ok(id)
    }

    /// Holds the answer `id`, which was not applied, for a new undo time.
    pub(crate) async fn send_again(&self, id: u64) -> Result<()> {
        self.check_open()?;
        let undo_time = (self.undo_time)();
        self.store.send_again(id, undo_time).await?;
        self.start_timer(id, undo_time);
        Ok(())
    }

    pub(crate) async fn undo(&self, id: u64) -> Result<()> {
        self.store.undo_held(id).await
    }

    pub(crate) async fn list(&self) -> Result<Vec<HeldAnswer>> {
        self.store.held_answers().await
    }

    /// Records a reaction to `work` that can be undone for the undo time, and returns its id. It needs no timer, since the
    /// store keeps the reaction when that time ends.
    pub(crate) async fn react_to_work(&self, work: String, revision: String, kind: WorkReactionKind) -> Result<u64> {
        self.check_open()?;
        self.store.react_to_work(work, revision, kind, (self.undo_time)()).await
    }

    fn check_open(&self) -> Result<()> {
        match self.taking.get() {
            Taking::Open => Ok(()),
            Taking::Starting => Err(Error::Validation("The daemon is starting.".to_owned())),
            Taking::Stopping => Err(Error::Validation("The daemon is stopping.".to_owned())),
        }
    }

    fn start_timer(&self, id: u64, undo_time: Duration) {
        let held = self.clone();
        drop(tokio::task::spawn_local(async move {
            tokio::time::sleep(undo_time).await;
            // The store writes all of an answer or none of it, so one that failed can be tried again.
            while let Err(error) = held.apply(id).await {
                (held.report)(HeldFailure::Store(&error));
                tokio::time::sleep(undo_time).await;
            }
        }));
    }

    async fn apply(&self, id: u64) -> Result<()> {
        match self.store.apply_held(id, now_ms()).await? {
            Application::Refused { thread_id, reason } => self.report_not_applied(&thread_id, &reason),
            Application::Written(_) | Application::Gone => {}
        }
        Ok(())
    }

    fn report_not_applied(&self, thread_id: &ThreadId, reason: &str) {
        (self.report)(HeldFailure::NotApplied { thread_id, reason });
    }
}

/// Returns the time now, in milliseconds since the epoch.
#[must_use]
pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::time::Duration;

    use egregore_client::{
        WorkReactionKind, rpc_get_thread, rpc_hold, rpc_post_thread, rpc_ranked_feed, rpc_react_to_work,
        rpc_remove_reminder, rpc_remove_work_reaction, rpc_send_again, rpc_submit_verdict, rpc_undo,
        rpc_undo_work_reaction, rpc_waiting_answers,
    };
    use egregore_contracts::divining_capnp as dc;
    use egregore_contracts::ids::{BoardId, Cursor, ThreadId};
    use egregore_contracts::operator_name;
    use egregore_divining_domain::{
        AttachmentId, AttachmentPayload, AuthorRole, HeldAction, HeldState, NewAttachment, NewSpec, NewThread,
        NewVerdict, ReactionKind, ReactionTarget, RemindWhen, Reminder, RequestedFile, ThreadDetail, ThreadFilter,
        ThreadStatus, Urgency, VerdictKind,
    };
    use egregore_divining_store::DiviningStore;
    use egregore_ipc::rpc::connect_uds;
    use egregore_test_support::temp_socket_dir;
    use tokio::task::LocalSet;

    use super::{HeldAnswers, HeldFailure};
    use crate::{AgentDesks, BoardIdentity, StoreHandle, service_client, spawn_agent_uds_server};

    /// Long enough to check the board and undo before it ends, however busy the machine is.
    const UNDO_TIME: Duration = Duration::from_millis(700);
    const NEVER: Duration = Duration::from_secs(3600);

    /// A board whose service holds each action for what `undo_time` says, and the reasons it reported.
    struct Board {
        handle: StoreHandle,
        held: HeldAnswers,
        service: dc::divining_service::Client,
        undo_time: Rc<Cell<Duration>>,
        not_applied: Rc<RefCell<Vec<String>>>,
    }

    async fn board(undo: Duration) -> Board {
        board_on(DiviningStore::open_in_memory().expect("store"), undo).await
    }

    async fn board_on(store: DiviningStore, undo: Duration) -> Board {
        let handle = StoreHandle::spawn(store);
        let undo_time = Rc::new(Cell::new(undo));
        let not_applied = Rc::new(RefCell::new(Vec::new()));
        let (read, reasons) = (Rc::clone(&undo_time), Rc::clone(&not_applied));
        let held = HeldAnswers::new(
            handle.clone(),
            move || read.get(),
            move |failure| {
                if let HeldFailure::NotApplied { reason, .. } = failure {
                    reasons.borrow_mut().push(reason.to_owned());
                }
            },
        );
        held.open().await;
        let service = service_client(handle.clone(), held.clone());
        Board { handle, held, service, undo_time, not_applied }
    }

    fn file_request() -> AttachmentPayload {
        let file = RequestedFile { path: "Cargo.toml".to_owned(), reason: "add dep".to_owned(), change: None };
        AttachmentPayload::FileRequest { files: vec![file], fingerprint: None }
    }

    fn poll() -> AttachmentPayload {
        AttachmentPayload::Poll {
            question: "Which?".to_owned(),
            why_now: String::new(),
            options: vec!["forks".to_owned(), "clones".to_owned()],
            recommendation: String::new(),
        }
    }

    async fn spec_draft(board: &Board, issue: &str) -> AttachmentPayload {
        let saved = board
            .handle
            .save_spec(NewSpec {
                repo: "acme/app".to_owned(),
                issue: issue.to_owned(),
                episode: 0,
                commit_sha: String::new(),
                author_id: "servitor-1".to_owned(),
                body: "# Spec".to_owned(),
                created_at: 1_000,
            })
            .await
            .expect("save spec");
        AttachmentPayload::SpecDraft {
            repo: saved.repo,
            issue: saved.issue,
            episode: saved.episode,
            spec_id: saved.id,
            revision: saved.revision,
            spec_path: String::new(),
            commit_sha: String::new(),
        }
    }

    async fn post(board: &Board, payload: AttachmentPayload) -> ThreadDetail {
        let thread = NewThread {
            id: None,
            board_id: BoardId::parse("acme").expect("board"),
            author_id: "servitor-1".to_owned(),
            author_role: AuthorRole::Servitor,
            title: "Bump ureq?".to_owned(),
            body: "Needs you".to_owned(),
            urgency: Urgency::Normal,
            parent_ref: None,
            attachments: vec![NewAttachment { id: None, payload }],
            tags: Vec::new(),
            created_at: 1_000,
        };
        rpc_post_thread(&board.service, &thread).await.expect("post")
    }

    fn reply(thread: &ThreadId) -> HeldAction {
        HeldAction::Reply { thread_id: thread.clone(), parent_message_id: None, body: "Yes".to_owned() }
    }

    fn verdict(attachment: &AttachmentId, verdict: VerdictKind) -> HeldAction {
        HeldAction::Verdict { attachment_id: attachment.clone(), verdict, choice: None, note: String::new() }
    }

    /// Returns everything a reader of the board sees: the thread, its events, and the ranked feed with `read_at`.
    async fn seen(board: &Board, thread: &ThreadId) -> impl PartialEq + std::fmt::Debug {
        let detail = rpc_get_thread(&board.service, thread).await.expect("thread");
        let events = board.handle.events_since(Cursor::START, 0).await.expect("events");
        let feed = rpc_ranked_feed(&board.service, None, ThreadFilter::All, 2_000).await.expect("feed");
        (detail, events, feed)
    }

    async fn after(undo_time: Duration) {
        tokio::time::sleep(undo_time + Duration::from_millis(400)).await;
    }

    #[tokio::test]
    async fn each_kind_of_answer_reaches_the_board_as_the_operator_once_its_undo_time_ends() {
        LocalSet::new()
            .run_until(async {
                // Setup
                let board = board(UNDO_TIME).await;
                let approved = post(&board, file_request()).await;
                let refused = post(&board, file_request()).await;
                let spec_approved = spec_draft(&board, "#1").await;
                let spec_approved = post(&board, spec_approved).await;
                let spec_refused = spec_draft(&board, "#2").await;
                let spec_refused = post(&board, spec_refused).await;
                let revised = spec_draft(&board, "#3").await;
                let revised = post(&board, revised).await;
                let chosen = post(&board, poll()).await;
                let acked = post(&board, poll()).await;
                let replied = post(&board, poll()).await;
                let actions = [
                    (&approved, verdict(&approved.attachments[0].id, VerdictKind::Approve)),
                    (&refused, verdict(&refused.attachments[0].id, VerdictKind::Refuse)),
                    (&spec_approved, verdict(&spec_approved.attachments[0].id, VerdictKind::Approve)),
                    (
                        &spec_refused,
                        HeldAction::Verdict {
                            attachment_id: spec_refused.attachments[0].id.clone(),
                            verdict: VerdictKind::Refuse,
                            choice: None,
                            note: "too wide".to_owned(),
                        },
                    ),
                    (
                        &revised,
                        HeldAction::Revision {
                            attachment_id: revised.attachments[0].id.clone(),
                            body: "# Two".to_owned(),
                            note: String::new(),
                        },
                    ),
                    (
                        &chosen,
                        HeldAction::Verdict {
                            attachment_id: chosen.attachments[0].id.clone(),
                            verdict: VerdictKind::Choice,
                            choice: Some("forks".to_owned()),
                            note: String::new(),
                        },
                    ),
                    (&acked, verdict(&acked.attachments[0].id, VerdictKind::Ack)),
                ];

                // Execute
                for (_, action) in &actions {
                    rpc_hold(&board.service, action).await.expect("hold");
                }
                rpc_hold(&board.service, &reply(&replied.summary.id)).await.expect("hold");
                let early = rpc_get_thread(&board.service, &approved.summary.id).await.expect("thread");
                after(UNDO_TIME).await;

                // Assert
                assert_eq!(early.attachments[0].verdict, None);
                for (thread, action) in &actions {
                    let now = rpc_get_thread(&board.service, &thread.summary.id).await.expect("thread");
                    let given = now.attachments[0].verdict.as_ref().expect("a verdict");
                    assert_eq!(
                        (given.actor_id.as_str(), given.actor_role),
                        (operator_name().as_str(), AuthorRole::Operator)
                    );
                    assert_eq!(given.verdict.as_str(), action.name());
                }
                let messages = rpc_get_thread(&board.service, &replied.summary.id).await.expect("thread").messages;
                assert_eq!(messages.len(), 1);
                assert_eq!((messages[0].body.as_str(), messages[0].author_role), ("Yes", AuthorRole::Operator));
                assert_eq!(rpc_waiting_answers(&board.service).await.expect("held"), []);
            })
            .await;
    }

    #[tokio::test]
    async fn an_answer_the_store_failed_to_apply_is_applied_after_another_undo_time() {
        LocalSet::new()
            .run_until(async {
                // Setup: a trigger that fails the board write of a waiting answer, but not the check in `hold`.
                let dir = temp_socket_dir("held-retry");
                std::fs::create_dir_all(&dir).expect("dir");
                let path = dir.join("egregore.db");
                let board = board_on(DiviningStore::open(&path).expect("store"), UNDO_TIME).await;
                let thread = post(&board, poll()).await.summary.id;
                let database = rusqlite::Connection::open(&path).expect("database");
                database
                    .execute_batch(
                        "CREATE TRIGGER fail_apply BEFORE INSERT ON thread_events
                         WHEN EXISTS (SELECT 1 FROM held_answers WHERE state = 'waiting')
                         BEGIN SELECT RAISE(ABORT, 'disk full'); END",
                    )
                    .expect("trigger");
                rpc_hold(&board.service, &reply(&thread)).await.expect("hold");

                // Execute
                after(UNDO_TIME).await;
                let failed = rpc_waiting_answers(&board.service).await.expect("waiting").len();
                database.execute_batch("DROP TRIGGER fail_apply").expect("drop");
                after(UNDO_TIME).await;

                // Assert
                let detail = rpc_get_thread(&board.service, &thread).await.expect("thread");
                let left = rpc_waiting_answers(&board.service).await.expect("waiting").len();
                assert_eq!((failed, left, detail.messages.len()), (1, 0, 1));
                drop(std::fs::remove_dir_all(&dir));
            })
            .await;
    }

    #[tokio::test]
    async fn an_undone_answer_never_reaches_the_board_the_feed_or_an_agent() {
        LocalSet::new()
            .run_until(async {
                // Setup
                let dir = temp_socket_dir("div-held-agent");
                let sock = dir.join("aeon.sock");
                let board = board(UNDO_TIME).await;
                let thread = post(&board, file_request()).await;
                let agent = spawn_agent_uds_server(
                    &sock,
                    board.handle.clone(),
                    BoardIdentity::aeon("aeon".to_owned()),
                    AgentDesks::default(),
                )
                .expect("serve");
                let (agent_service, task) = connect_uds::<dc::divining_service::Client>(&sock).await.expect("connect");
                board.handle.news().await;
                let before = seen(&board, &thread.summary.id).await;
                let actions = [reply(&thread.summary.id), verdict(&thread.attachments[0].id, VerdictKind::Approve)];

                // Execute
                let mut ids = Vec::new();
                for action in &actions {
                    ids.push(rpc_hold(&board.service, action).await.expect("hold"));
                }
                let waiting = seen(&board, &thread.summary.id).await;
                let read_by_agent = rpc_get_thread(&agent_service, &thread.summary.id).await.expect("thread");
                let refused_to_agent = rpc_waiting_answers(&agent_service).await;
                for id in ids {
                    rpc_undo(&board.service, id).await.expect("undo");
                }
                after(UNDO_TIME).await;
                let undone = seen(&board, &thread.summary.id).await;
                let news = tokio::time::timeout(Duration::from_millis(50), board.handle.news()).await;

                // Assert
                assert_eq!(waiting, before);
                assert_eq!(undone, before);
                assert_eq!((read_by_agent.messages.len(), read_by_agent.attachments[0].verdict.clone()), (0, None));
                assert!(refused_to_agent.expect_err("FeedViewer").to_string().contains("does not grant FeedViewer"));
                assert!(news.is_err(), "undoing told the agents of something");
                task.abort();
                agent.shutdown().await;
                drop(std::fs::remove_dir_all(&dir));
            })
            .await;
    }

    #[tokio::test]
    async fn a_stop_applies_what_waits_and_refuses_what_comes_after() {
        LocalSet::new()
            .run_until(async {
                // Setup
                let board = board(NEVER).await;
                let thread = post(&board, file_request()).await;
                rpc_hold(&board.service, &reply(&thread.summary.id)).await.expect("hold");
                rpc_hold(&board.service, &verdict(&thread.attachments[0].id, VerdictKind::Approve))
                    .await
                    .expect("hold");

                // Execute
                board.held.finish().await;
                let late = rpc_hold(&board.service, &reply(&thread.summary.id)).await;
                let now = rpc_get_thread(&board.service, &thread.summary.id).await.expect("thread");

                // Assert
                assert!(late.expect_err("stopping").to_string().contains("The daemon is stopping."));
                assert_eq!((now.messages.len(), now.summary.status), (1, ThreadStatus::Resolved));
                assert_eq!(rpc_waiting_answers(&board.service).await.expect("held"), []);
            })
            .await;
    }

    #[tokio::test]
    async fn an_answer_is_refused_before_the_daemon_has_opened_the_held_answers() {
        LocalSet::new()
            .run_until(async {
                // Setup
                let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
                let held = HeldAnswers::new(handle.clone(), || NEVER, |_| {});
                let service = service_client(handle, held);

                // Execute
                let early = rpc_hold(&service, &reply(&ThreadId::parse("thr-1").expect("id"))).await;

                // Assert
                assert!(early.expect_err("starting").to_string().contains("The daemon is starting."));
            })
            .await;
    }

    #[tokio::test]
    async fn an_answer_the_operator_gave_elsewhere_first_is_not_applied_and_says_why() {
        LocalSet::new()
            .run_until(async {
                // Setup
                let board = board(UNDO_TIME).await;
                let thread = post(&board, file_request()).await;
                let attachment = &thread.attachments[0].id;
                let id = rpc_hold(&board.service, &verdict(attachment, VerdictKind::Approve)).await.expect("hold");
                let elsewhere = NewVerdict::by_operator(attachment.clone(), VerdictKind::Refuse, 2_000);
                rpc_submit_verdict(&board.service, &elsewhere).await.expect("verdict");

                // Execute
                after(UNDO_TIME).await;
                let held = rpc_waiting_answers(&board.service).await.expect("held");
                let again = rpc_send_again(&board.service, id).await;

                // Assert
                assert_eq!(held[0].state, HeldState::NotApplied);
                assert!(held[0].reason.contains("already has a verdict"), "{}", held[0].reason);
                assert_eq!(*board.not_applied.borrow(), [held[0].reason.clone()]);
                assert!(again.is_err());
            })
            .await;
    }

    #[tokio::test]
    async fn dismiss_lowers_the_rank_at_once_and_undo_restores_it_only_within_the_undo_time() {
        LocalSet::new()
            .run_until(async {
                // Setup
                let board = board(UNDO_TIME).await;
                let thread = post(&board, file_request()).await.summary.id;
                let dismiss = HeldAction::Reaction {
                    target: ReactionTarget::Thread(thread.clone()),
                    reaction: ReactionKind::Dismiss,
                };
                let score = async || {
                    rpc_ranked_feed(&board.service, None, ThreadFilter::OpenOnly, 2_000).await.expect("feed")[0].score
                };
                let before = score().await;

                // Execute
                let undone = rpc_hold(&board.service, &dismiss).await.expect("dismiss");
                let dismissed = score().await;
                rpc_undo(&board.service, undone).await.expect("undo");
                let restored = score().await;
                let kept = rpc_hold(&board.service, &dismiss).await.expect("dismiss again");
                after(UNDO_TIME).await;
                let late = rpc_undo(&board.service, kept).await;
                let stayed = score().await;

                // Assert
                assert!(dismissed < before, "{dismissed} {before}");
                assert!((restored - before).abs() < f64::EPSILON, "{restored} {before}");
                assert!(late.expect_err("too late").to_string().contains("This can no longer be undone."));
                assert!((stayed - dismissed).abs() < f64::EPSILON, "{stayed} {dismissed}");
            })
            .await;
    }

    #[tokio::test]
    async fn a_reminder_is_in_the_feed_at_once_and_its_removal_ends_it_and_its_undo() {
        LocalSet::new()
            .run_until(async {
                // Setup
                let board = board(NEVER).await;
                let thread_id = post(&board, file_request()).await.summary.id;
                let reminder = async || {
                    rpc_ranked_feed(&board.service, None, ThreadFilter::OpenOnly, 2_000).await.expect("feed")[0]
                        .reminder
                };
                let remind =
                    HeldAction::Reminder { thread_id: thread_id.clone(), when: RemindWhen::WhenSomethingChanges };

                // Execute
                let held = rpc_hold(&board.service, &remind).await.expect("remind");
                let set = reminder().await;
                rpc_remove_reminder(&board.service, &thread_id).await.expect("remove");
                let removed = reminder().await;
                let undone = rpc_undo(&board.service, held).await;

                // Assert
                assert_eq!((set, removed), (Some(Reminder { due_at: None }), None));
                assert!(undone.is_err(), "{undone:?}");
            })
            .await;
    }

    #[tokio::test]
    async fn a_reaction_to_work_stands_until_its_undo_by_id_or_its_removal_by_kind() {
        LocalSet::new()
            .run_until(async {
                // Setup
                let board = board(NEVER).await;
                let work = "pull_request:acme/app#9";
                let stored = async || -> Vec<_> {
                    let reactions = board.handle.work_reactions().await.expect("reactions");
                    reactions.into_iter().map(|stored| (stored.id, stored.work, stored.revision, stored.kind)).collect()
                };
                let expected = |id, kind| (id, work.to_owned(), "abc".to_owned(), kind);

                // Execute
                let react = async |kind| rpc_react_to_work(&board.service, work, "abc", kind).await.expect("react");
                let ids = [react(WorkReactionKind::Pin).await, react(WorkReactionKind::Dismiss).await];
                let both = stored().await;
                rpc_undo_work_reaction(&board.service, ids[1]).await.expect("undo");
                let undone = stored().await;
                rpc_remove_work_reaction(&board.service, work, WorkReactionKind::Pin).await.expect("remove");
                let removed = stored().await;

                // Assert
                let pin = expected(ids[0], WorkReactionKind::Pin);
                assert_eq!(both, [pin.clone(), expected(ids[1], WorkReactionKind::Dismiss)]);
                assert_eq!(undone, [pin]);
                assert_eq!(removed, []);
            })
            .await;
    }

    #[tokio::test]
    async fn an_edited_undo_time_applies_to_the_next_answer_and_not_to_a_waiting_one() {
        LocalSet::new()
            .run_until(async {
                // Setup
                let board = board(Duration::from_secs(8)).await;
                let thread = post(&board, file_request()).await.summary.id;
                rpc_hold(&board.service, &reply(&thread)).await.expect("hold");

                // Execute
                board.undo_time.set(Duration::from_secs(5));
                rpc_hold(&board.service, &reply(&thread)).await.expect("hold");
                let held = rpc_waiting_answers(&board.service).await.expect("held");

                // Assert
                assert_eq!(held.iter().map(|answer| answer.undo_ms).collect::<Vec<_>>(), [8_000, 5_000]);
            })
            .await;
    }
}

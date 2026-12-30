//! What a running daemon does with the answers it holds when it stops, and when it is killed.

use std::error::Error;
use std::thread;
use std::time::Duration;

use egregore_client::{rpc_hold, rpc_send_again, rpc_undo, rpc_waiting_answers};
use egregore_contracts::divining_capnp as dc;
use egregore_contracts::ids::{BoardId, Cursor};
use egregore_divining_domain::{
    AttachmentPayload, AuthorRole, HeldAction, HeldAnswer, HeldState, NewAttachment, NewThread, RequestedFile,
    ThreadDetail, ThreadEventBody, Urgency, VerdictKind,
};
use egregore_divining_store::DiviningStore;
use egregore_ipc::rpc::connect_uds;
use tokio::task::LocalSet;

use crate::processes::{Daemon, PATIENCE, wait_until};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// The shortest undo time, so that the test that waits for one to end is short.
const CONFIG: &str = "undo_secs = 5\n";

/// Puts a file request on the board in the database of `daemon`, before it starts.
fn file_request(daemon: &Daemon) -> TestResult<ThreadDetail> {
    let file = RequestedFile { path: "Cargo.toml".to_owned(), reason: "add dep".to_owned(), change: None };
    let thread = NewThread {
        id: None,
        board_id: BoardId::parse("acme-app")?,
        author_id: "servitor-1".to_owned(),
        author_role: AuthorRole::Servitor,
        title: "Add a dependency?".to_owned(),
        body: String::new(),
        urgency: Urgency::Blocking,
        parent_ref: None,
        tags: Vec::new(),
        attachments: vec![NewAttachment {
            id: None,
            payload: AttachmentPayload::FileRequest { files: vec![file], fingerprint: None },
        }],
        created_at: 5,
    };
    Ok(DiviningStore::open(&daemon.database())?.post_thread(&thread)?)
}

/// Runs `call` against the `divining.sock` of `daemon`.
fn ask<T>(daemon: &Daemon, call: impl AsyncFnOnce(dc::divining_service::Client) -> TestResult<T>) -> TestResult<T> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    LocalSet::new().block_on(&runtime, async {
        let (service, task) = connect_uds::<dc::divining_service::Client>(&daemon.divining_socket()).await?;
        let answered = call(service).await;
        task.abort();
        answered
    })
}

/// Has the daemon hold a reply to `thread` and then an approval of its file request.
fn answer(daemon: &Daemon, thread: &ThreadDetail) -> TestResult {
    let reply =
        HeldAction::Reply { thread_id: thread.summary.id.clone(), parent_message_id: None, body: "Yes".to_owned() };
    let approve = HeldAction::Verdict {
        attachment_id: thread.attachments[0].id.clone(),
        verdict: VerdictKind::Approve,
        choice: None,
        note: String::new(),
    };
    ask(daemon, async |service| {
        rpc_hold(&service, &reply).await?;
        rpc_hold(&service, &approve).await?;
        Ok(())
    })
}

fn held(daemon: &Daemon) -> TestResult<Vec<HeldAnswer>> {
    Ok(DiviningStore::open(&daemon.database())?.held_answers()?)
}

/// Returns what the operator wrote on the board, oldest first. The daemon answers an approval with a reply of its own.
fn written(daemon: &Daemon) -> TestResult<Vec<&'static str>> {
    let events = DiviningStore::open(&daemon.database())?.events_since(Cursor::START, 0)?;
    Ok(events
        .into_iter()
        .filter_map(|event| match event.body {
            ThreadEventBody::ReplyPosted(reply) => (reply.author_role == AuthorRole::Operator).then_some("reply"),
            ThreadEventBody::AttachmentResolved(_) => Some("verdict"),
            ThreadEventBody::ThreadPosted(_) => None,
        })
        .collect())
}

#[test]
fn a_usual_stop_applies_the_waiting_answers_first_in_the_order_they_were_given() -> TestResult {
    // Setup
    let mut daemon = Daemon::new("held-stop")?;
    let thread = file_request(&daemon)?;
    daemon.start(CONFIG)?;
    answer(&daemon, &thread)?;
    let before = written(&daemon)?;

    // Execute
    let stopped = daemon.terminate()?;

    // Assert
    assert!(stopped, "the daemon did not stop cleanly");
    assert_eq!(before, Vec::<&str>::new());
    assert_eq!(written(&daemon)?, ["reply", "verdict"]);
    assert_eq!(held(&daemon)?, []);
    Ok(())
}

#[test]
fn a_start_after_a_kill_reports_the_waiting_answers_as_not_applied_until_they_are_sent_again() -> TestResult {
    // Setup
    let mut daemon = Daemon::new("held-kill")?;
    let thread = file_request(&daemon)?;
    daemon.start(CONFIG)?;
    answer(&daemon, &thread)?;
    daemon.kill()?;

    // Execute
    daemon.start(CONFIG)?;
    // Past the undo time, so that a timer of either daemon would have applied them by now.
    thread::sleep(Duration::from_secs(6));
    let left = ask(&daemon, async |service| Ok(rpc_waiting_answers(&service).await?))?;
    let still_off_the_board = written(&daemon)?;
    ask(&daemon, async |service| {
        for answer in &left {
            rpc_send_again(&service, answer.id).await?;
        }
        Ok(())
    })?;
    let applied = wait_until(PATIENCE, || written(&daemon).is_ok_and(|events| events.len() == 2));

    // Assert
    assert_eq!(left.iter().map(|answer| answer.state).collect::<Vec<_>>(), [HeldState::NotApplied; 2]);
    assert_eq!(still_off_the_board, Vec::<&str>::new());
    daemon.wait_for_lines("Did not apply the operator's answer on thr-1", 2)?;
    assert!(applied, "sending them again did not apply them: {:?}", held(&daemon)?);
    Ok(())
}

#[test]
fn a_held_reply_mentions_no_one_until_it_is_applied_and_an_undone_one_never_does() -> TestResult {
    // Setup
    let mut daemon = Daemon::new("held-mention")?;
    let thread = file_request(&daemon)?;
    daemon.start(CONFIG)?;
    let reply = |body: &str| HeldAction::Reply {
        thread_id: thread.summary.id.clone(),
        parent_message_id: None,
        body: body.to_owned(),
    };

    // Execute
    ask(&daemon, async |service| {
        let undone = rpc_hold(&service, &reply("@aeon wait")).await?;
        rpc_undo(&service, undone).await?;
        rpc_hold(&service, &reply("@aeon go")).await?;
        Ok(())
    })?;
    let while_held = mentions(&daemon)?;
    let stopped = daemon.terminate()?;

    // Assert
    assert!(stopped, "the daemon did not stop cleanly");
    assert_eq!(while_held, Vec::<String>::new());
    assert_eq!(mentions(&daemon)?, ["@aeon go"]);
    Ok(())
}

/// Returns the text of each reply on the board that names an agent.
fn mentions(daemon: &Daemon) -> TestResult<Vec<String>> {
    let naming = DiviningStore::open(&daemon.database())?.operator_replies_naming_agents()?;
    Ok(naming
        .into_iter()
        .filter_map(|event| match event.body {
            ThreadEventBody::ReplyPosted(reply) => Some(reply.body),
            ThreadEventBody::ThreadPosted(_) | ThreadEventBody::AttachmentResolved(_) => None,
        })
        .collect())
}

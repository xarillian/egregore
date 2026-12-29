//! What mods have the daemon do. The reader thread sends each action once, on a socket of its own, and never again:
//! after a lost connection the daemon may already hold it.
use super::{
    Act, Failure,
    reader::{Socket, Sought},
};
use egregore_client::{
    AttachmentId, HeldAction, MessageId, ReactionKind, ReactionTarget, Result, ThreadId, VerdictKind,
    divining_capnp as dc, rpc_hold, rpc_send_again, rpc_undo,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::rc::Rc;
use tokio::sync::{Notify, mpsc};

/// One action, checked and ready to send.
pub(super) enum Action {
    Hold(HeldAction),
    Undo(u64),
    SendAgain(u64),
}

/// An action and where its answer goes.
pub(super) type Queued = (Action, async_channel::Sender<std::result::Result<Value, String>>);

/// The `answer` argument of the `answer` function.
#[derive(Deserialize)]
#[serde(tag = "verdict", rename_all = "lowercase")]
enum Answer {
    Approve { note: Option<String> },
    Refuse { note: Option<String> },
    Ack { note: Option<String> },
    Choice { choice: String, note: Option<String> },
    Revise { text: String, note: Option<String> },
}

/// The `target` argument of the `react` function.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    thread: Option<String>,
    message: Option<String>,
}

impl TryFrom<Act> for Action {
    type Error = String;

    fn try_from(act: Act) -> std::result::Result<Self, String> {
        Ok(match act {
            Act::Reply { thread, body, parent } => Self::Hold(HeldAction::Reply {
                thread_id: ThreadId::parse(&thread).map_err(reason_of)?,
                parent_message_id: parent.as_deref().map(MessageId::parse).transpose().map_err(reason_of)?,
                body,
            }),
            Act::Answer { attachment, answer } => Self::Hold(verdict(&attachment, answer)?),
            Act::React { target, reaction } => Self::Hold(HeldAction::Reaction {
                target: reaction_target(target)?,
                reaction: ReactionKind::parse(&reaction).map_err(reason_of)?,
            }),
            Act::Undo { id } => Self::Undo(held_id(&id)?),
            Act::SendAgain { id } => Self::SendAgain(held_id(&id)?),
        })
    }
}

fn verdict(attachment: &str, answer: Value) -> std::result::Result<HeldAction, String> {
    let attachment_id = AttachmentId::parse(attachment).map_err(reason_of)?;
    let answer = serde_json::from_value(answer).map_err(|error| format!("answer: {error}"))?;
    let (verdict, choice, note) = match answer {
        Answer::Approve { note } => (VerdictKind::Approve, None, note),
        Answer::Refuse { note } => (VerdictKind::Refuse, None, note),
        Answer::Ack { note } => (VerdictKind::Ack, None, note),
        Answer::Choice { choice, note } => (VerdictKind::Choice, Some(choice), note),
        Answer::Revise { text, note } => {
            return Ok(HeldAction::Revision { attachment_id, body: text, note: note.unwrap_or_else(String::new) });
        }
    };
    Ok(HeldAction::Verdict { attachment_id, verdict, choice, note: note.unwrap_or_else(String::new) })
}

fn reaction_target(target: Value) -> std::result::Result<ReactionTarget, String> {
    let target: Target = serde_json::from_value(target).map_err(|error| format!("target: {error}"))?;
    match (target.thread, target.message) {
        (Some(thread), None) => ThreadId::parse(&thread).map(ReactionTarget::Thread).map_err(reason_of),
        (None, Some(message)) => MessageId::parse(&message).map(ReactionTarget::Message).map_err(reason_of),
        _ => Err("target: give one of `thread` and `message`".to_owned()),
    }
}

fn held_id(id: &str) -> std::result::Result<u64, String> {
    id.parse().map_err(|_| format!("`{id}` is not the id of a held answer"))
}

/// Sends each queued action in turn, answers it, and tells `performed`, so that the reader reads what it changed.
pub(super) async fn perform_actions(mut queued: mpsc::UnboundedReceiver<Queued>, performed: Rc<Notify>) {
    let mut board = Socket::<dc::divining_service::Client>::new(Sought::Divining);
    while let Some((action, answer)) = queued.recv().await {
        let done = board.call(async |client| perform(&client, &action).await).await.map_err(rejection);
        // The copy that asked may be gone, which closes the channel. The daemon has the action either way.
        drop(answer.try_send(done));
        performed.notify_one();
    }
}

/// Returns what the action's function resolves with.
async fn perform(client: &dc::divining_service::Client, action: &Action) -> Result<Value> {
    match action {
        Action::Hold(held) => rpc_hold(client, held).await.map(with_id),
        Action::Undo(id) => rpc_undo(client, *id).await.map(|()| Value::Null),
        Action::SendAgain(id) => rpc_send_again(client, *id).await.map(|()| with_id(*id)),
    }
}

fn with_id(id: u64) -> Value {
    json!({ "id": id.to_string() })
}

fn rejection(failure: Failure) -> String {
    match failure {
        Failure::Refused(error) => reason(&error),
        Failure::Unanswered(error) => error,
    }
}

fn reason_of(error: egregore_client::Error) -> String {
    reason(&error.to_string())
}

/// Returns the reason in `error`, without what an RPC and its kind of error put around it.
fn reason(error: &str) -> String {
    error.rsplit_once("Validation error: ").map_or(error, |(_, reason)| reason).to_owned()
}

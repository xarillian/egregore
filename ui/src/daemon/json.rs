//! The daemon's answers in the shapes `egregore.d.ts` declares. Times become milliseconds since the epoch.
use egregore_client::{
    Attachment, AttachmentPayload, AttachmentVerdict, DaemonPollingState, HeldAnswer, HeldState, Message, RankedThread,
    RequestedFile, Result, ThreadDetail, ThreadSummary,
};
use serde_json::{Value, json};
use std::collections::HashMap;

pub(super) fn polling(state: DaemonPollingState) -> Value {
    match state {
        DaemonPollingState::Polling => json!("polling"),
        DaemonPollingState::Paused => json!("paused"),
        DaemonPollingState::Stopped => json!("stopped"),
    }
}

/// Returns the feed in its ranked order. It leaves out each score and its reasons: both change with the clock, so every
/// read would differ from the one before.
pub(super) fn inbox(feed: &[RankedThread]) -> Value {
    feed.iter()
        .map(|ranked| {
            let mut thread = summary(&ranked.summary);
            thread["replies"] = json!(ranked.summary.reply_count);
            thread["read_at"] = json!(ranked.read_at.map(millis));
            thread
        })
        .collect()
}

/// Returns one thread, taking the text of each spec draft from `specs` by spec id.
///
/// # Errors
///
/// Returns an error if a stored attachment does not decode.
pub(super) fn thread(detail: &ThreadDetail, specs: &HashMap<String, String>) -> Result<Value> {
    let mut thread = summary(&detail.summary);
    thread["messages"] = detail.messages.iter().map(message).collect();
    thread["attachments"] =
        detail.attachments.iter().map(|attached| attachment(attached, specs)).collect::<Result<Value>>()?;
    Ok(thread)
}

/// Returns what the daemon holds, in the order it gave. `undo_until` is already in milliseconds.
pub(super) fn waiting_answers(held: &[HeldAnswer]) -> Value {
    held.iter().map(waiting_answer).collect()
}

fn waiting_answer(held: &HeldAnswer) -> Value {
    json!({
        "id": held.id.to_string(),
        "thread": held.thread_id.as_str(),
        "title": held.thread_title,
        "attachment": held.action.attachment_id().map(|id| id.as_str()),
        "action": held.action.name(),
        "choice": held.action.choice(),
        "text": held.action.text(),
        "state": held.state.as_str(),
        "reason": (held.state == HeldState::NotApplied).then_some(&held.reason),
        "undo_until": held.undo_until_ms,
        "undo_ms": held.undo_ms,
    })
}

fn summary(thread: &ThreadSummary) -> Value {
    json!({
        "id": thread.id.as_str(),
        "board": thread.board_id.as_str(),
        "author": thread.author_id,
        "author_role": thread.author_role.as_str(),
        "title": thread.title,
        "body": thread.body,
        "status": thread.status.as_str(),
        "urgency": thread.urgency.as_str(),
        "parent_ref": thread.parent_ref,
        "tags": thread.tags,
        "created_at": millis(thread.created_at),
        "updated_at": millis(thread.updated_at),
        "last_activity_at": millis(thread.last_activity_at),
        "unresolved_attachments": thread.unresolved_attachments,
    })
}

fn message(message: &Message) -> Value {
    json!({
        "id": message.id.as_str(),
        "parent": message.parent_message_id.as_ref().map(|id| id.as_str()),
        "author": message.author_id,
        "author_role": message.author_role.as_str(),
        "body": message.body,
        "created_at": millis(message.created_at),
    })
}

fn attachment(attachment: &Attachment, specs: &HashMap<String, String>) -> Result<Value> {
    let mut value = match attachment.decode_payload()? {
        AttachmentPayload::FileRequest { files } => json!({ "files": files.iter().map(file).collect::<Value>() }),
        AttachmentPayload::SpecDraft { repo, issue, spec_id, revision, .. } => {
            json!({ "repo": repo, "issue": issue, "revision": revision, "text": specs.get(&spec_id) })
        }
        AttachmentPayload::Poll { question, why_now, options, recommendation } => {
            json!({ "question": question, "why_now": why_now, "options": options, "recommendation": recommendation })
        }
        AttachmentPayload::Note { text, context } => json!({ "text": text, "context": context }),
    };
    value["id"] = json!(attachment.id.as_str());
    value["message"] = json!(attachment.message_id.as_ref().map(|id| id.as_str()));
    value["kind"] = json!(attachment.kind.as_str());
    value["verdict"] = attachment.verdict.as_ref().map_or(Value::Null, verdict);
    Ok(value)
}

fn file(file: &RequestedFile) -> Value {
    let diff = file.change.as_ref().map(|change| change.diff());
    json!({ "path": file.path, "reason": file.reason, "diff": diff })
}

fn verdict(verdict: &AttachmentVerdict) -> Value {
    json!({
        "by": verdict.actor_id,
        "by_role": verdict.actor_role.as_str(),
        "verdict": verdict.verdict.as_str(),
        "choice": verdict.choice,
        "note": verdict.note,
        "at": millis(verdict.resolved_at),
    })
}

/// Returns the store's seconds as the milliseconds mods count in.
fn millis(secs: u64) -> u64 {
    secs.saturating_mul(1000)
}

#[cfg(test)]
mod tests;

//! Applies the file changes the operator approves. A `file_request` carries the whole new content of each file, so an
//! approval is the exact change: the daemon writes it into the requesting servitor's worktree from outside its sandbox,
//! once, and answers on the thread with what happened.

use std::path::PathBuf;
use std::sync::Arc;

use egregore_contracts::WORKTREE_LABEL;
use egregore_divining_domain::{
    AttachmentPayload, AuthorRole, NewReply, RequestedFile, ThreadDetail, ThreadEvent, ThreadEventBody, VerdictKind,
};
use egregore_divining_server::{
    StoreHandle, ThreadScope, rpc_ack_events, rpc_subscribe_since, thread_subscription_client,
};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_swarm_runtime::sandbox::{Applied, ApprovedChange, apply_approved};
use egregore_swarm_server::TerminalLister;
use tokio::sync::{mpsc, oneshot};

use crate::wiring::now_epoch_secs;

/// The `subscription_checkpoints` consumer whose watermark records the last thread event handled.
const CONSUMER: &str = "approvals";
/// Who the daemon's answers on the board come from.
const DAEMON: &str = "egregore";

/// Writes approved file changes and answers on their threads.
pub(crate) struct ApprovalWriter {
    store: StoreHandle,
    list_terminals: TerminalLister,
    log: Arc<dyn DaemonLog + Send + Sync>,
}

impl ApprovalWriter {
    pub(crate) fn new(
        store: StoreHandle,
        list_terminals: TerminalLister,
        log: Arc<dyn DaemonLog + Send + Sync>,
    ) -> Self {
        Self { store, list_terminals, log }
    }

    /// Applies approvals from the last checkpoint on, then live ones, until `stop` fires.
    pub(crate) async fn run(self, stop: oneshot::Receiver<()>) {
        if let Err(err) = self.follow(stop).await {
            self.report("apply approved file changes", &err);
        }
    }

    async fn follow(&self, mut stop: oneshot::Receiver<()>) -> Result<()> {
        let subscription = thread_subscription_client(self.store.clone(), ThreadScope::All);
        let cursor = self.store.subscription_checkpoint(CONSUMER.to_owned()).await?;
        let (events, mut received) = mpsc::unbounded_channel();
        rpc_subscribe_since(&subscription, cursor, events).await?;
        loop {
            tokio::select! {
                _ = &mut stop => return Ok(()),
                event = received.recv() => {
                    let Some(event) = event else { return Ok(()) };
                    if let Err(err) = self.handle(&event).await {
                        self.report("answer an approved file change", &err);
                    }
                    rpc_ack_events(&subscription, CONSUMER, event.seq).await?;
                }
            }
        }
    }

    /// Applies the change `event` approves, if it approves a `file_request`, and answers on its thread.
    async fn handle(&self, event: &ThreadEvent) -> Result<()> {
        let ThreadEventBody::AttachmentResolved(verdict) = &event.body else { return Ok(()) };
        if verdict.verdict != VerdictKind::Approve {
            return Ok(());
        }
        let Some(thread) = self.store.get_thread(event.thread_id.clone()).await? else { return Ok(()) };
        let Some(files) = requested_files(&thread, verdict.attachment_id.as_str()) else { return Ok(()) };
        let answer = match self.apply(&thread.summary.author_id, files).await {
            Ok(written) => written,
            Err(Error::Validation(why) | Error::Config(why)) => format!("Nothing was written: {why}."),
            Err(err) => format!("Nothing was written: {err}."),
        };
        let reply = NewReply {
            id: None,
            thread_id: thread.summary.id.clone(),
            parent_message_id: None,
            author_id: DAEMON.to_owned(),
            author_role: AuthorRole::System,
            body: answer,
            created_at: now_epoch_secs(),
        };
        self.store.add_reply(reply).await?;
        Ok(())
    }

    /// Writes `files` into `author`'s worktree and returns what to tell the thread.
    async fn apply(&self, author: &str, files: Vec<RequestedFile>) -> Result<String> {
        let worktree = self.worktree_of(author).await?;
        let applied = tokio::task::spawn_blocking(move || write_all(&worktree, &files))
            .await
            .map_err(|err| Error::Config(err.to_string()))??;
        Ok(applied)
    }

    /// Returns the worktree the daemon labelled `author`'s terminal with.
    async fn worktree_of(&self, author: &str) -> Result<PathBuf> {
        let list = Arc::clone(&self.list_terminals);
        let terminals =
            tokio::task::spawn_blocking(move || list()).await.map_err(|err| Error::Config(err.to_string()))??;
        let terminal = terminals
            .into_iter()
            .find(|terminal| terminal.name.as_deref() == Some(author))
            .ok_or_else(|| Error::Config(format!("{author} is no longer running")))?;
        terminal.labels.get(WORKTREE_LABEL).map(PathBuf::from).ok_or_else(|| {
            Error::Config(format!(
                "{author} was launched without a worktree label, so the daemon cannot place the change"
            ))
        })
    }

    fn report(&self, call: &str, error: &Error) {
        // A log that cannot record has nowhere left to report to.
        drop(self.log.record(&DaemonEvent::CallFailed { repo: None, call, error }));
    }
}

/// Returns the files of the `file_request` attachment `attachment_id` on `thread`.
fn requested_files(thread: &ThreadDetail, attachment_id: &str) -> Option<Vec<RequestedFile>> {
    let attachment = thread.attachments.iter().find(|attachment| attachment.id.as_str() == attachment_id)?;
    match attachment.decode_payload().ok()? {
        AttachmentPayload::FileRequest { files } => Some(files),
        AttachmentPayload::SpecDraft { .. } | AttachmentPayload::Poll { .. } | AttachmentPayload::Note { .. } => None,
    }
}

/// Writes every file's change into `worktree` and describes the result.
fn write_all(worktree: &std::path::Path, files: &[RequestedFile]) -> Result<String> {
    let changes = files
        .iter()
        .map(|file| {
            let change = file.change.as_ref().ok_or_else(|| {
                Error::Validation(format!("the request for `{}` carries no content. Post it again", file.path))
            })?;
            Ok(ApprovedChange { path: &file.path, before: change.before.as_deref(), after: &change.after })
        })
        .collect::<Result<Vec<_>>>()?;
    let applied = apply_approved(worktree, &changes)?;
    let lines: Vec<String> = files
        .iter()
        .zip(applied)
        .map(|(file, applied)| match applied {
            Applied::Written => format!("Wrote the approved `{}`.", file.path),
            Applied::AlreadyThere => format!("`{}` already held the approved content.", file.path),
        })
        .collect();
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests;

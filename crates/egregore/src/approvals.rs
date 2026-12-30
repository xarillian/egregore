//! Applies the file changes the operator approves. A `file_request` carries the whole new content of each file, so an
//! approval is the exact change: the daemon writes it into the requesting servitor's worktree from outside its sandbox,
//! once, and answers on the thread with what happened.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use egregore_contracts::WORKTREE_LABEL;
use egregore_divining_domain::{
    AttachmentPayload, AuthorRole, NewReply, RequestedFile, ThreadDetail, ThreadEvent, ThreadEventBody, ThreadSummary,
    VerdictKind,
};
use egregore_divining_server::StoreHandle;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::ArchonWorktree;
use egregore_swarm_runtime::sandbox::{Applied, ApprovedChange, FileMode, NewContent, apply_approved};
use egregore_swarm_server::TerminalLister;
use tokio::sync::oneshot;

use crate::board_follow::{follow_thread_events, list_terminals, terminal_of};
use crate::wiring::now_epoch_secs;

/// The `subscription_checkpoints` consumer whose watermark records the last thread event handled.
const CONSUMER: &str = "approvals";
/// Who the daemon's answers on the board come from.
const DAEMON: &str = "egregore";
/// How long the writer waits before it follows the board again after an approval it could not handle.
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// Lists the worktrees of this machine's archons.
pub(crate) type ArchonWorktreeLister = Arc<dyn Fn() -> Result<Vec<ArchonWorktree>> + Send + Sync>;

/// Writes approved file changes and answers on their threads.
pub(crate) struct ApprovalWriter {
    store: StoreHandle,
    list_terminals: TerminalLister,
    list_archon_worktrees: ArchonWorktreeLister,
    log: Arc<dyn DaemonLog + Send + Sync>,
}

impl ApprovalWriter {
    pub(crate) fn new(
        store: StoreHandle,
        list_terminals: TerminalLister,
        list_archon_worktrees: ArchonWorktreeLister,
        log: Arc<dyn DaemonLog + Send + Sync>,
    ) -> Self {
        Self { store, list_terminals, list_archon_worktrees, log }
    }

    /// Applies approvals from the last checkpoint on, then live ones, until `stop` fires. An approval it cannot handle
    /// keeps the checkpoint in place, and the writer follows the board again from it after [`RETRY_AFTER`]. A repeat
    /// is safe, since a file that already holds the approved content is left as it is.
    pub(crate) async fn run(self, mut stop: oneshot::Receiver<()>) {
        loop {
            match follow_thread_events(&self.store, CONSUMER, &mut stop, async |event| self.handle(event).await).await {
                Ok(()) => return,
                Err(err) => self.report("apply approved file changes", &err),
            }
            tokio::select! {
                _ = &mut stop => return,
                () = tokio::time::sleep(RETRY_AFTER) => {}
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
        let Some(request) = file_request(&thread, verdict.attachment_id.as_str()) else { return Ok(()) };
        let answer = match self.apply(&thread.summary, request).await {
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

    /// Writes the files of `request` into the worktree of the agent that posted `thread`, and returns what to tell the
    /// thread.
    async fn apply(&self, thread: &ThreadSummary, request: FileRequest) -> Result<String> {
        let FileRequest { files, fingerprint } = request;
        let worktree = if thread.author_role == AuthorRole::Archon {
            self.archon_worktree(&thread.author_id, fingerprint.as_deref()).await?
        } else {
            self.worktree_of(&thread.author_id).await?
        };
        let applied = tokio::task::spawn_blocking(move || write_all(&worktree, &files))
            .await
            .map_err(|err| Error::Config(err.to_string()))??;
        Ok(applied)
    }

    /// Returns the worktree of `archon` that carries `fingerprint`, as the ledger records it. An archon has several
    /// worktrees and no terminal label, and can write any fingerprint into its request, so only its own count.
    async fn archon_worktree(&self, archon: &str, fingerprint: Option<&str>) -> Result<PathBuf> {
        let list = Arc::clone(&self.list_archon_worktrees);
        let recorded =
            tokio::task::spawn_blocking(move || list()).await.map_err(|err| Error::Config(err.to_string()))??;
        let mut own = recorded.into_iter().filter(|owned| owned.archon == archon);
        own.find(|owned| Some(owned.fingerprint.as_str()) == fingerprint).map(|owned| owned.path).ok_or_else(|| {
            Error::Config(format!(
                "the request came from no worktree of archon {archon}. Post it from the worktree that holds the files"
            ))
        })
    }

    /// Returns the worktree the daemon labelled `author`'s terminal with.
    async fn worktree_of(&self, author: &str) -> Result<PathBuf> {
        let terminals = list_terminals(&self.list_terminals).await?;
        let terminal = terminal_of(&terminals, author)?;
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

/// What an agent asked to change, and the fingerprint of the worktree it asked from.
struct FileRequest {
    files: Vec<RequestedFile>,
    fingerprint: Option<String>,
}

/// Returns the `file_request` attachment `attachment_id` on `thread`.
fn file_request(thread: &ThreadDetail, attachment_id: &str) -> Option<FileRequest> {
    let attachment = thread.attachments.iter().find(|attachment| attachment.id.as_str() == attachment_id)?;
    match attachment.decode_payload().ok()? {
        AttachmentPayload::FileRequest { files, fingerprint } => Some(FileRequest { files, fingerprint }),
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
            let after = NewContent { bytes: change.after.as_bytes(), mode: FileMode::Keep };
            let before = change.before.as_deref().map(str::as_bytes);
            Ok(ApprovedChange { path: &file.path, before, after: Some(after) })
        })
        .collect::<Result<Vec<_>>>()?;
    let applied = apply_approved(worktree, &changes)?;
    let lines: Vec<String> = files
        .iter()
        .zip(applied)
        .map(|(file, applied)| match applied {
            Applied::Written => format!("Wrote the approved `{}`.", file.path),
            Applied::AlreadyThere => format!("`{}` already held the approved content.", file.path),
            Applied::Failed(why) => format!("Did not write `{}`, because {why}.", file.path),
        })
        .collect();
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests;

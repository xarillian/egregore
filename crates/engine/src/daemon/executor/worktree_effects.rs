//! Applies primitive effects emitted by pure reconcilers while isolating failures per `(reconciler, repo)`.

use std::path::{Path, PathBuf};

use egregore_domain::daemon::world::PassOverlay;
use egregore_domain::daemon_log::{CleanupReason, ClosedTerminal, DaemonEvent};
use egregore_domain::error::Error;
use egregore_domain::fingerprint::Fingerprint;
use egregore_domain::ports::{ManagedWorktree, RepoId};

use super::PassSummary;

use super::{Applied, Executor, Failure, Outcome, attempt};

impl Executor<'_> {
    pub(super) fn remove_worktree(
        &self,
        repo: &RepoId,
        worktree: &ManagedWorktree,
        reason: CleanupReason,
        terminals: &[ClosedTerminal],
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let project = self.project(repo)?;
        self.close_terminals(&worktree.path, terminals)?;
        let removed = self.deps.worktrees.remove_worktree(&project.path, &worktree.path, &worktree.branch);
        attempt("remove worktree", removed)?;
        self.log(&DaemonEvent::WorktreeRemoved {
            worktree: &worktree.path,
            branch: &worktree.branch,
            reason,
            closed: terminals,
        })?;
        overlay.remove_worktree(repo, &worktree.path, terminals);
        summary.cleaned_worktrees.push(worktree.path.clone());
        Ok(Applied::Done)
    }

    /// Closes each terminal in order. A failure names the terminal and those already closed, then aborts the cleanup.
    pub(super) fn close_terminals(&self, worktree: &Path, terminals: &[ClosedTerminal]) -> Outcome<()> {
        for (index, terminal) in terminals.iter().enumerate() {
            let closed = self.deps.launcher.kill_and_remove(&terminal.address);
            if let Err(error) = &closed {
                let closed = &terminals[..index];
                self.log(&DaemonEvent::TerminalCloseFailed { terminal, worktree, closed, error })?;
            }
            attempt("remove terminal", closed)?;
        }
        Ok(())
    }

    pub(super) fn fingerprint_worktree(&self, worktree: &Path, fingerprint: &Fingerprint) -> Outcome<PathBuf> {
        match attempt("read worktree fingerprint", self.deps.worktrees.read_fingerprint(worktree))? {
            None => {
                attempt("write worktree fingerprint", self.deps.worktrees.write_fingerprint(worktree, fingerprint))?
            }
            Some(carried) if carried == *fingerprint => {}
            Some(carried) => {
                let error = Error::Validation(format!(
                    "worktree {} carries fingerprint {carried}, not {fingerprint}, so no agent starts there",
                    worktree.display()
                ));
                return Err(Failure { call: "check worktree fingerprint", error });
            }
        }
        Ok(worktree.to_path_buf())
    }
}

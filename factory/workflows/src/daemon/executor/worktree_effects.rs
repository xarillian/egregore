//! Effects on agent worktrees: removing one with its terminals, and checking the fingerprint of the work it holds.

use std::path::{Path, PathBuf};

use egregore_factory_rules::config::WorktreeConfig;
use egregore_factory_rules::daemon::world::PassOverlay;
use egregore_factory_rules::daemon_log::{CleanupReason, ClosedTerminal, DaemonEvent};
use egregore_factory_rules::error::Error;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{ManagedWorktree, RepoId};

use super::{Applied, Executor, Failure, Outcome, PassSummary, attempt};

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
        self.tear_down(&project.config.worktree, &worktree.path)?;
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

    /// Runs the project's teardown command, when it has one. A failure is logged and does not stop the removal, since a
    /// worktree kept for a broken teardown would hold its branch and pile up.
    fn tear_down(&self, config: &WorktreeConfig, worktree: &Path) -> Outcome<()> {
        let Some(command) = &config.teardown_cmd else {
            return Ok(());
        };
        if let Err(error) = self.deps.worktrees.tear_down(worktree, command) {
            self.log(&DaemonEvent::WorktreeTeardownFailed { worktree, error: &error })?;
        }
        Ok(())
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

    /// Returns `worktree` once it carries `fingerprint`. A worktree without a fingerprint, such as one this launch
    /// created, takes it. One carrying other work refuses the launch, so no agent starts beside work that is not its own.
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

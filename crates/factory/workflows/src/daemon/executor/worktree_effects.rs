//! Effects on agent worktrees: removing one with its terminals, and checking the fingerprint of the work it holds.

use std::path::{Path, PathBuf};

use egregore_factory_rules::config::WorktreeConfig;
use egregore_factory_rules::daemon::world::PassOverlay;
use egregore_factory_rules::daemon_log::{CleanupReason, ClosedTerminal, DaemonEvent};
use egregore_factory_rules::error::Error;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{ArchonActivity, Checkout, RepoId};

use super::{Applied, Executor, Failure, Outcome, PassSummary, attempt};

impl Executor<'_> {
    pub(super) fn remove_worktree(
        &self,
        repo: &RepoId,
        worktree: &Checkout,
        reason: CleanupReason,
        terminals: &[ClosedTerminal],
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let project = self.project(repo)?;
        let archon = self.archon_in(repo, worktree)?;
        if let Some(archon) = &archon
            && !self.close_archon_terminal(archon)?
        {
            return Ok(Applied::Deferred);
        }
        self.close_terminals(terminals, reason.outcome())?;
        self.tear_down(&project.config.worktree, &worktree.path)?;
        let removed = self.deps.worktrees.remove_worktree(&project.path, &worktree.path, &worktree.branch);
        attempt("remove worktree", removed)?;
        if archon.is_some() {
            let forgotten = self.deps.ledger.forget_archon_worktree(repo, &worktree.branch);
            attempt("forget archon worktree", forgotten)?;
        }
        self.log(&DaemonEvent::WorktreeRemoved { repo, branch: &worktree.branch, reason })?;
        overlay.remove_worktree(repo, &worktree.path, terminals);
        summary.cleaned_worktrees.push(worktree.path.clone());
        Ok(Applied::Done)
    }

    /// Returns the archon whose worktree `worktree` is, or `None` for a servitor's.
    fn archon_in(&self, repo: &RepoId, worktree: &Checkout) -> Outcome<Option<String>> {
        let recorded = attempt("read archon worktrees", self.deps.ledger.archon_worktrees())?;
        let owned = recorded.into_iter().find(|owned| owned.repo == *repo && owned.path == worktree.path);
        Ok(owned.map(|owned| owned.archon))
    }

    /// Closes the terminal of `archon`, whose sandbox still mounts the worktree, and returns whether none is open now.
    fn close_archon_terminal(&self, archon: &str) -> Outcome<bool> {
        let Some(archons) = self.deps.archons else {
            return Ok(false);
        };
        let left = attempt("close the terminal of an archon", archons.close_terminal(archon))?;
        Ok(left == ArchonActivity::Resting)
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

    /// Closes each terminal in order. A failure names the terminal, then aborts the cleanup.
    pub(super) fn close_terminals(&self, terminals: &[ClosedTerminal], outcome: &str) -> Outcome<()> {
        for terminal in terminals {
            let closed = self.deps.launcher.kill_and_remove(&terminal.address);
            if let Err(error) = &closed {
                self.log(&DaemonEvent::TerminalCloseFailed { terminal, error })?;
            }
            attempt("remove terminal", closed)?;
            self.end_run(&terminal.address, outcome)?;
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

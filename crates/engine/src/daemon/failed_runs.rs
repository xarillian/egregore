//! Lines for failed triage workflow runs on tracked issues and pull requests, each logged once across passes. A run a
//! later verdict superseded is recorded without a line.

use egregore_domain::config::ForgeKind;
use egregore_domain::daemon::effect::{triage_run_key, triage_runs_unsupported_key};
use egregore_domain::daemon::triage_runs::{
    RunSubject, issue_verdict_after_run, run_subject, status_supersedes_run, verdict_on_run_head,
};
use egregore_domain::daemon::world::{ProjectWorld, WorldSnapshot};
use egregore_domain::daemon_log::DaemonEvent;
use egregore_domain::error::Result;
use egregore_domain::ports::{CodeForge, FailedTriageRun, RepoId};

use super::{DaemonDeps, ProjectHandle};
use crate::merge_rule::REVIEW_TRIAGE;

/// Logs each failed triage run in `snapshot` that ran for a tracked issue or pull request and that no earlier pass
/// logged.
///
/// A run that a later verdict superseded is recorded without a line. A run that matches nothing tracked, or whose
/// supersession the daemon could not check, is left unrecorded, so a later pass can still decide it.
///
/// # Errors
///
/// Returns an error if the ledger cannot be read or written, or the log cannot be written.
pub(super) fn log_failed_triage_runs(
    deps: &DaemonDeps<'_>,
    projects: &[ProjectHandle<'_>],
    snapshot: &WorldSnapshot,
) -> Result<()> {
    for (handle, project) in projects.iter().zip(&snapshot.projects) {
        let Some(runs) = project.failed_runs.as_ref() else {
            continue;
        };
        if project.forge == ForgeKind::GitLab {
            log_unsupported_once(deps, &project.repo, snapshot.now_epoch_secs)?;
            continue;
        }
        for run in runs {
            log_run_once(deps, handle.forge, project, run, snapshot.now_epoch_secs)?;
        }
    }
    Ok(())
}

fn log_run_once(
    deps: &DaemonDeps<'_>,
    forge: &dyn CodeForge,
    project: &ProjectWorld,
    run: &FailedTriageRun,
    now_epoch_secs: u64,
) -> Result<()> {
    let repo = &project.repo;
    let open_prs = project.open_prs.as_ref().map_or(&[][..], Vec::as_slice);
    let issues = project.issues.as_ref().map_or(&[][..], Vec::as_slice);
    let Some(subject) = run_subject(run, open_prs, issues) else {
        return Ok(());
    };
    let key = triage_run_key(repo, run.id);
    if deps.check(Some(repo), "read applied effects", deps.ledger.is_effect_applied(&key))? {
        return Ok(());
    }
    match superseded(deps, forge, repo, run, subject)? {
        None => return Ok(()),
        Some(true) => {
            return deps.check(Some(repo), "record triage run", deps.ledger.record_effect(&key, now_epoch_secs));
        }
        Some(false) => {}
    }
    let error = first_error_line(deps, forge, repo, run.id)?;
    let verdict = verdict_on_run_head(run, subject);
    deps.log.record(&DaemonEvent::TriageRunFailed { repo, run, subject, error: error.as_deref(), verdict })?;
    deps.check(Some(repo), "record triage run", deps.ledger.record_effect(&key, now_epoch_secs))
}

/// Returns whether a later verdict covers `run`, or `None` when the `Review triage` status on its head could not be
/// read, which is logged.
fn superseded(
    deps: &DaemonDeps<'_>,
    forge: &dyn CodeForge,
    repo: &RepoId,
    run: &FailedTriageRun,
    subject: RunSubject<'_>,
) -> Result<Option<bool>> {
    match subject {
        RunSubject::Issue(issue) => Ok(Some(issue_verdict_after_run(issue, run))),
        RunSubject::PullRequest(_) => review_status_supersedes(deps, forge, repo, run),
    }
}

fn review_status_supersedes(
    deps: &DaemonDeps<'_>,
    forge: &dyn CodeForge,
    repo: &RepoId,
    run: &FailedTriageRun,
) -> Result<Option<bool>> {
    match forge.commit_status(&run.head_sha, REVIEW_TRIAGE) {
        Ok(status) => Ok(Some(status.is_some_and(|status| status_supersedes_run(&status, run)))),
        Err(error) => {
            deps.log.record(&DaemonEvent::CallFailed {
                repo: Some(repo),
                call: "read review triage status",
                error: &error,
            })?;
            Ok(None)
        }
    }
}

/// Reads the run's first error line. A failed read is logged and leaves the line without one, since the run's line is
/// written only once.
fn first_error_line(
    deps: &DaemonDeps<'_>,
    forge: &dyn CodeForge,
    repo: &RepoId,
    run_id: u64,
) -> Result<Option<String>> {
    match forge.first_error_line(run_id) {
        Ok(line) => Ok(line),
        Err(error) => {
            deps.log.record(&DaemonEvent::CallFailed {
                repo: Some(repo),
                call: "read triage run log",
                error: &error,
            })?;
            Ok(None)
        }
    }
}

fn log_unsupported_once(deps: &DaemonDeps<'_>, repo: &RepoId, now_epoch_secs: u64) -> Result<()> {
    let key = triage_runs_unsupported_key(repo);
    if deps.check(Some(repo), "read applied effects", deps.ledger.is_effect_applied(&key))? {
        return Ok(());
    }
    deps.log.record(&DaemonEvent::TriageRunsUnsupported { repo })?;
    deps.check(Some(repo), "record triage run", deps.ledger.record_effect(&key, now_epoch_secs))
}

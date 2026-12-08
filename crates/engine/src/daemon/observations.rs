//! Lines for what a pass observed change on tracked issues, pull requests, and agents, logged before the pass acts.

use egregore_domain::daemon::world::{PrComments, ProjectDiff, WorldDiff};
use egregore_domain::daemon_log::DaemonEvent;
use egregore_domain::error::Result;
use egregore_domain::ports::DaemonLog;

/// Logs every change in `diff`, whether or not a reconciler acts on it.
///
/// # Errors
///
/// Returns an error if the log cannot be written.
pub(super) fn log_observations(log: &dyn DaemonLog, diff: &WorldDiff) -> Result<()> {
    for project in &diff.projects {
        log_project(log, project)?;
    }
    Ok(())
}

fn log_project(log: &dyn DaemonLog, project: &ProjectDiff) -> Result<()> {
    let repo = &project.repo;
    for change in &project.label_changes {
        log.record(&DaemonEvent::LabelChanged { repo, change })?;
    }
    for issue in &project.unlisted_issues {
        log.record(&DaemonEvent::IssueUnlisted { repo, issue })?;
    }
    // Skip a pull request seen for the first time, which has no earlier CI state to compare against.
    for (change, previous) in project.ci_changed.iter().filter_map(|c| c.previous.as_deref().map(|p| (c, p))) {
        log.record(&DaemonEvent::CiChanged { repo, change, previous })?;
    }
    for (change, verdict) in project.triage_changed.iter().filter_map(|c| c.current.as_ref().map(|v| (c, v))) {
        log.record(&DaemonEvent::TriageChanged { repo, pr_number: change.pr_number, verdict })?;
    }
    for PrComments { pr_number, comments, .. } in &project.new_comments {
        for comment in comments {
            log.record(&DaemonEvent::CommentPosted { repo, pr_number: *pr_number, author: &comment.author })?;
        }
    }
    for change in &project.agent_changes {
        log.record(&DaemonEvent::AgentStateChanged { change })?;
    }
    Ok(())
}

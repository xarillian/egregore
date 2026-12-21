//! Lines for what a pass observed change on tracked issues, pull requests, and agents, logged before the pass acts.

use egregore_factory_rules::daemon::world::{CiBaseline, ProjectDiff, WorldDiff};
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::daemon_log::DaemonLog;
use egregore_factory_rules::error::Result;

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
    for opened in &project.opened_prs {
        log.record(&DaemonEvent::PrOpened { opened })?;
    }
    for moved in &project.moved_heads {
        log.record(&DaemonEvent::PrHeadMoved { moved })?;
    }
    for change in &project.ci_changed {
        let previous = match &change.previous {
            // A pull request seen for the first time has no earlier CI state to compare against.
            CiBaseline::Unseen => continue,
            CiBaseline::OtherHead => None,
            CiBaseline::Head(key) => Some(key),
        };
        log.record(&DaemonEvent::CiChanged { repo, change, previous })?;
    }
    for (change, verdict) in project.triage_changed.iter().filter_map(|c| c.current.as_ref().map(|v| (c, v))) {
        log.record(&DaemonEvent::TriageChanged { repo, pr_number: change.pr_number, verdict })?;
    }
    for change in &project.agent_changes {
        log.record(&DaemonEvent::AgentStateChanged { change })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use egregore_factory_rules::daemon::world::{CiBaseline, PrCiChange, PrHeadMoved, PrOpened};
    use egregore_factory_rules::ports::{CiSummary, HeadCi, RepoId};

    use super::*;

    struct Lines(Mutex<Vec<String>>);

    impl DaemonLog for Lines {
        fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
            self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(event.describe(&|_| String::new()));
            Ok(())
        }
        fn local_time(&self, epoch_secs: u64) -> String {
            epoch_secs.to_string()
        }
        fn path(&self) -> Option<&std::path::Path> {
            None
        }
    }

    fn project_diff(opened: Vec<PrOpened>, moved: Vec<PrHeadMoved>, ci: Vec<PrCiChange>) -> WorldDiff {
        let repo = RepoId::parse("acme/green").expect("repo");
        let project = ProjectDiff {
            repo,
            closed_prs: Vec::new(),
            opened_prs: opened,
            moved_heads: moved,
            ci_changed: ci,
            triage_changed: Vec::new(),
            label_changes: Vec::new(),
            unlisted_issues: Vec::new(),
            agent_changes: Vec::new(),
        };
        WorldDiff { projects: vec![project] }
    }

    fn ci_change(previous: CiBaseline) -> PrCiChange {
        PrCiChange {
            pr_number: 167,
            head_sha: "b8c019eaa".to_owned(),
            head_ref: "egregore/issue-148".to_owned(),
            previous,
            current: HeadCi::Passed,
        }
    }

    fn logged(diff: &WorldDiff) -> Vec<String> {
        let log = Lines(Mutex::new(Vec::new()));
        log_observations(&log, diff).expect("log");
        log.0.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[test]
    fn a_moved_head_logs_the_move_before_the_ci_line_that_names_only_the_new_state() {
        let moved = PrHeadMoved { pr_number: 167, from: "7d1f6e0aa".to_owned(), to: "b8c019eaa".to_owned() };

        let lines = logged(&project_diff(Vec::new(), vec![moved], vec![ci_change(CiBaseline::OtherHead)]));

        assert!(lines[0].ends_with("Pull request #167 moved from 7d1f6e0 to b8c019e."), "{lines:?}");
        assert!(lines[1].ends_with("CI on acme/green pull request #167 at b8c019e is now passed."), "{lines:?}");
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn a_newly_opened_pull_request_logs_one_opened_line_and_no_ci_line() {
        let opened = PrOpened {
            pr_number: 168,
            head_ref: "egregore/issue-148".to_owned(),
            head_sha: "1a2b3c4d".to_owned(),
            issue: Some(148),
        };

        let lines = logged(&project_diff(vec![opened], Vec::new(), vec![ci_change(CiBaseline::Unseen)]));

        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].ends_with("Pull request #168 (egregore/issue-148) opened at 1a2b3c4 for #148."), "{lines:?}");
    }

    #[test]
    fn a_ci_change_on_the_same_head_keeps_its_was_clause() {
        let lines = logged(&project_diff(
            Vec::new(),
            Vec::new(),
            vec![ci_change(CiBaseline::Head(CiSummary::Failed { run_url: "https://ci.example/runs/1".to_owned() }))],
        ));

        assert!(lines[0].ends_with("is now passed (was failed)."), "{lines:?}");
    }
}

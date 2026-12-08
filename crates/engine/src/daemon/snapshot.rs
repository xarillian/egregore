//! Reads what one pass knows of the world, once, before any watcher decides. A failed read stops the pass.

use std::collections::BTreeSet;

use egregore_domain::daemon::snapshot::{ProjectSnapshot, Snapshot, WorktreeState};
use egregore_domain::daemon::{DaemonConfig, QueuedIssue};
use egregore_domain::error::Result;

use super::{DaemonDeps, ProjectHandle};

/// Reads the snapshot for a pass, then marks this pass as the one later passes count new comments and closed pull
/// requests from.
pub(super) fn read_for_pass(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    current_hour: u8,
    now_epoch_secs: u64,
) -> Result<Snapshot> {
    let since = deps.check(None, "read last pass time", deps.ledger.last_pass_at())?;
    let snapshot = read(config, projects, deps, since, current_hour, now_epoch_secs)?;
    deps.check(None, "record pass time", deps.ledger.record_pass(now_epoch_secs))?;
    Ok(snapshot)
}

/// Reads the live terminals, the harnesses in cooldown, and every project, with the comments and closed pull requests
/// that came after `since`, or none when `since` is `None`.
pub(crate) fn read(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    since: Option<u64>,
    current_hour: u8,
    now_epoch_secs: u64,
) -> Result<Snapshot> {
    let terminals = deps.check(None, "list terminals", deps.launcher.list_terminals())?;
    let cooling_harnesses = read_cooldowns(config, deps, now_epoch_secs)?;
    let projects = projects.iter().map(|project| read_project(project, deps, since)).collect::<Result<Vec<_>>>()?;
    Ok(Snapshot {
        projects,
        terminals,
        cooling_harnesses,
        current_hour,
        now_epoch_secs,
        launched_branches: BTreeSet::new(),
    })
}

fn read_cooldowns(config: &DaemonConfig, deps: &DaemonDeps<'_>, now_epoch_secs: u64) -> Result<BTreeSet<String>> {
    let mut cooling = BTreeSet::new();
    for pool in &config.harnesses {
        let cooldown = deps.ledger.is_harness_in_cooldown(&pool.name, now_epoch_secs);
        if deps.check(None, "read harness cooldown", cooldown)? {
            cooling.insert(pool.name.clone());
        }
    }
    Ok(cooling)
}

fn read_project(project: &ProjectHandle<'_>, deps: &DaemonDeps<'_>, since: Option<u64>) -> Result<ProjectSnapshot> {
    let (repo, forge) = (Some(&project.repo), project.forge);
    let failure = forge.default_branch_failure(&project.config.default_branch);
    let default_branch_failure = deps.check(repo, "read default branch CI", failure)?;
    let issues = read_issues(project, deps)?;
    let closed_issues = deps.check(repo, "list closed issues", project.tracker.list_closed_unreleased_issues())?;
    let open_prs = deps.check(repo, "list open pull requests", forge.list_open_pull_requests(since))?;
    let closed_prs = match since {
        Some(since) => deps.check(repo, "list closed pull requests", forge.list_closed_pull_requests(since))?,
        None => Vec::new(),
    };
    let worktrees = read_worktrees(project, deps)?;
    Ok(ProjectSnapshot {
        repo: project.repo.clone(),
        default_branch_failure,
        issues,
        closed_issues,
        open_prs,
        closed_prs,
        worktrees,
    })
}

fn read_issues(project: &ProjectHandle<'_>, deps: &DaemonDeps<'_>) -> Result<Vec<QueuedIssue>> {
    let mut issues = deps.check(Some(&project.repo), "list open issues", project.tracker.list_open_issues())?;
    // A tracker can serve several repositories, as a Linear team does, so the project that listed an issue owns it.
    for issue in &mut issues {
        issue.repo = project.repo.clone();
    }
    Ok(issues)
}

fn read_worktrees(project: &ProjectHandle<'_>, deps: &DaemonDeps<'_>) -> Result<Vec<WorktreeState>> {
    let repo = Some(&project.repo);
    let mut states = Vec::new();
    for worktree in deps.check(repo, "list worktrees", deps.worktrees.list_managed(&project.path))? {
        let pull_request =
            deps.check(repo, "read pull request state", project.forge.pr_state_for_branch(&worktree.branch))?;
        let dirty = deps.check(repo, "check worktree for changes", deps.worktrees.is_dirty(&worktree.path))?;
        states.push(WorktreeState { worktree, pull_request, dirty });
    }
    Ok(states)
}

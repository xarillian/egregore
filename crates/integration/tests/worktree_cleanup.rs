mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use egregore_adapters::github::GitHubAdapter;
use egregore_adapters::ledger::SqliteLedger;
use egregore_adapters::worktree::LocalWorktreeManager;
use egregore_domain::config::ProjectConfig;
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::daemon::world::{HARNESS_LABEL, STAGE_LABEL};
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{
    AgentLaunchSpec, DemiurgeLaunchSpec, HarnessLauncher, LaunchOutcome, NamedTab, RepoId, TabNaming, TerminalActivity,
    TerminalInfo, WorktreeManager,
};
use egregore_engine::daemon::{DaemonDeps, ProjectHandle, run_pass};
use support::{ClassifierSet, MockServer, TempRepo, daemon_log_in, logged_messages, write_standard_classifiers};

/// Lists fixed terminals and closes all of them, except one chosen address that fails.
struct ClosingLauncher {
    terminals: Vec<TerminalInfo>,
    refuses: Option<&'static str>,
}

impl HarnessLauncher for ClosingLauncher {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        Ok(self.terminals.clone())
    }

    fn launch(&self, _spec: &AgentLaunchSpec) -> Result<LaunchOutcome> {
        Ok(LaunchOutcome::Launched { terminal_address: "unused".to_owned(), tab: TabNaming::Named })
    }

    fn launch_demiurge(&self, _spec: &DemiurgeLaunchSpec) -> Result<LaunchOutcome> {
        Ok(LaunchOutcome::Launched { terminal_address: "unused".to_owned(), tab: TabNaming::Named })
    }

    fn send(&self, _address: &str, _text: &str) -> Result<()> {
        Ok(())
    }

    fn kill_and_remove(&self, address: &str) -> Result<()> {
        if self.refuses == Some(address) {
            return Err(Error::TerminalGone(format!("herdr refused to close {address}")));
        }
        Ok(())
    }

    fn name_pending_tabs(&self, _terminals: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
        Ok(Vec::new())
    }
}

fn agent_in(worktree: &Path, address: &str, sigil: &str, stage: &str) -> TerminalInfo {
    TerminalInfo {
        address: address.to_owned(),
        name: Some(sigil.to_owned()),
        cwd: worktree.to_path_buf(),
        status_state: "done".to_owned(),
        labels: BTreeMap::from([
            (HARNESS_LABEL.to_owned(), "claude".to_owned()),
            (STAGE_LABEL.to_owned(), stage.to_owned()),
        ]),
        activity: TerminalActivity::default(),
    }
}

/// What a pass left behind. The repositories live as long as it does, so the worktree check reads real directories.
struct CleanedPass {
    worktree: PathBuf,
    messages: Vec<String>,
    _repos: (TempRepo, TempRepo),
}

/// Runs one pass over a repository whose pull request for `issue-131` merged, and returns the worktree and the log.
fn clean_up_merged_worktree(
    terminals: impl FnOnce(&Path) -> Vec<TerminalInfo>,
    refuses: Option<&'static str>,
) -> Result<CleanedPass> {
    let origin = TempRepo::new("cleanup-origin")?;
    origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
    let work = TempRepo::new("cleanup-work")?;
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
    work.write("README.md", "ok\n")?;
    work.init_git_with_base("main")?;
    work.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
    work.git(&["push", "--quiet", "-u", "origin", "main"])?;
    let manager = LocalWorktreeManager;
    let worktree = manager.open_or_reuse(&work.path, "main", "issue-131", "egregore/issue-131")?;

    let server = MockServer::github(|req| {
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/xarillian/green/actions/runs?branch=main&per_page=20") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://github.example/runs/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        ("GET", p) if p.contains("/pulls") && p.contains("issue-131") => {
            (200, serde_json::json!([{ "state": "closed", "merged_at": "2026-12-04T01:00:00Z" }]).to_string())
        }
        ("GET", p) if p.contains("/pulls?state=open") => (200, "[]".to_owned()),
        ("GET", p) if p.contains("/issues?state=closed") => (200, "[]".to_owned()),
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            (200, serde_json::json!({ "data": { "repository": { "pullRequests": { "nodes": [] } } } }).to_string())
        }
        ("POST", "/graphql") => {
            (200, serde_json::json!({ "data": { "search": { "nodes": [] } } }).to_string())
        }
        _ => (404, "{}".to_owned()),
    }
    })?;
    let config = DaemonConfig::parse(&format!(
        "[[projects]]\nrepo = \"xarillian/green\"\npath = \"{}\"\n\n[[harnesses]]\nname = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 2\n",
        work.path.display()
    ))?;
    let repo = RepoId::parse("xarillian/green")?;
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let projects = [ProjectHandle {
        repo,
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path)?,
        tracker: &adapter,
        forge: &adapter,
    }];
    let launcher = ClosingLauncher { terminals: terminals(&worktree), refuses };
    let ledger = SqliteLedger::open(&work.path.join("ledger.db"))?;
    let log = daemon_log_in(&work.path)?;
    let deps = DaemonDeps {
        worktrees: &manager,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };

    run_pass(&config, &projects, &deps, 14, 1_700_000_000)?;

    let messages = logged_messages(&work.path)?;
    Ok(CleanedPass { worktree, messages, _repos: (origin, work) })
}

#[test]
fn removing_a_worktree_names_both_terminals_it_closed() {
    let pass = clean_up_merged_worktree(
        |wt| vec![agent_in(wt, "t13f", "lgbp", "implement"), agent_in(wt, "t13g", "sprtchkn", "spec")],
        None,
    )
    .expect("pass runs");
    let (worktree, messages) = (&pass.worktree, &pass.messages);

    let removal: Vec<&String> = messages.iter().filter(|message| message.starts_with("Removed worktree")).collect();
    assert_eq!(
        removal,
        [&format!(
            "Removed worktree {} (branch egregore/issue-131) because its pull request merged, closing implement agent \
             terminal t13f (lgbp) and spec agent terminal t13g (sprtchkn).",
            worktree.display()
        )]
    );
    assert!(!worktree.exists());
}

#[test]
fn a_terminal_that_will_not_close_is_named_and_keeps_the_worktree() {
    let pass = clean_up_merged_worktree(
        |wt| vec![agent_in(wt, "t13f", "lgbp", "implement"), agent_in(wt, "t13g", "sprtchkn", "spec")],
        Some("t13g"),
    )
    .expect("pass runs");
    let (worktree, messages) = (&pass.worktree, &pass.messages);

    let failure: Vec<&String> = messages.iter().filter(|message| message.starts_with("Could not close")).collect();
    assert_eq!(
        failure,
        [&format!(
            "Could not close spec agent terminal t13g (sprtchkn) in worktree {}: Terminal gone: herdr refused to \
             close t13g. Leaving the worktree in place. Already closed: implement agent terminal t13f (lgbp).",
            worktree.display()
        )]
    );
    assert!(messages.iter().all(|message| !message.starts_with("Removed worktree")), "{messages:?}");
    assert!(worktree.exists());
}

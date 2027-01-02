use crate::support;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::support::{ClassifierSet, MockServer, TempRepo, daemon_log_in, logged_messages, write_standard_classifiers};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::world::{HARNESS_LABEL, ISSUE_LABEL, REPO_LABEL, STAGE_LABEL};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    AeonLaunchSpec, AgentLaunchSpec, HarnessLauncher, LaunchOutcome, NamedTab, RepoId, TabNaming, TerminalActivity,
    TerminalInfo, WorktreeManager,
};
use egregore_factory_workflows::daemon::{DaemonDeps, PassContext, ProjectHandle, run_pass};
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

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

    fn launch_aeon(&self, _spec: &AeonLaunchSpec) -> Result<LaunchOutcome> {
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

    fn finished_at(&self, _: &str) -> Result<Option<u64>> {
        Ok(None)
    }

    fn last_message(&self, _: &egregore_contracts::AgentSession) -> Result<Option<String>> {
        Ok(None)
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
            (REPO_LABEL.to_owned(), "xarillian/green".to_owned()),
            (ISSUE_LABEL.to_owned(), "#131".to_owned()),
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
/// `teardown_cmd`, when given, is the TOML array the manifest's `[worktree] teardown_cmd` holds.
fn clean_up_merged_worktree(
    terminals: impl FnOnce(&Path) -> Vec<TerminalInfo>,
    refuses: Option<&'static str>,
    teardown_cmd: Option<&str>,
) -> Result<CleanedPass> {
    let origin = TempRepo::new("cleanup-origin")?;
    origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
    let work = TempRepo::new("cleanup-work")?;
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
    if let Some(command) = teardown_cmd {
        let manifest = std::fs::read_to_string(work.path.join(".agents/egregore.toml"))?;
        work.write(".agents/egregore.toml", &format!("{manifest}\n[worktree]\nteardown_cmd = {command}\n"))?;
    }
    work.write("README.md", "ok\n")?;
    work.init_git_with_base("main")?;
    work.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
    work.git(&["push", "--quiet", "-u", "origin", "main"])?;
    let manager = LocalWorktreeManager;
    let worktree = manager.open_or_reuse(&work.path, "main", "issue-131", "egregore/issue-131")?;

    let server = MockServer::github(|req| {
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/xarillian/green/actions/runs?branch=main&per_page=100") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://github.example/runs/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        ("GET", p) if p.contains("/pulls") && p.contains("issue-131") => {
            (200, serde_json::json!([{ "number": 131, "state": "closed", "merged_at": "2026-12-04T01:00:00Z", "merge_commit_sha": "merge-131", "base": { "ref": "main" } }]).to_string())
        }
        ("GET", p) if p.contains("/pulls?state=open") => (200, "[]".to_owned()),
        ("GET", p) if p.contains("/issues?state=closed") => (200, "[]".to_owned()),
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            (200, serde_json::json!({ "data": { "repository": { "pullRequests": { "pageInfo": { "hasNextPage": false }, "nodes": [] } } } }).to_string())
        }
        ("POST", "/graphql") => {
            (200, serde_json::json!({ "data": { "search": { "pageInfo": { "hasNextPage": false }, "nodes": [] } } }).to_string())
        }
        _ => (404, "{}".to_owned()),
    }
    })?;
    let config = DaemonConfig::parse(&format!(
        "[projects.\"xarillian/green\"]\npath = \"{}\"\n\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 2\n",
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
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &manager,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };

    run_pass(&config, &projects, &deps, 14, 1_700_000_000, &PassContext::default())?;

    let messages = logged_messages(&work.path)?;
    Ok(CleanedPass { worktree, messages, _repos: (origin, work) })
}

#[test]
fn removing_a_worktree_ends_the_run_of_each_terminal_it_closed() {
    // Execute
    let pass = clean_up_merged_worktree(
        |wt| vec![agent_in(wt, "t13f", "lgbp", "implement"), agent_in(wt, "t13g", "sprtchkn", "spec")],
        None,
        None,
    )
    .expect("pass runs");
    let (worktree, messages) = (&pass.worktree, &pass.messages);

    // Assert
    let removal =
        ["131/lgbp outcome: merged", "131/sprtchkn outcome: merged", "egregore/issue-131 worktree: removed (merged)"];
    for line in removal {
        assert!(messages.iter().any(|message| message.contains(line)), "no {line:?} in {messages:?}");
    }
    assert!(!worktree.exists());
}

#[test]
fn a_terminal_that_will_not_close_is_named_and_keeps_the_worktree() {
    // Execute
    let pass = clean_up_merged_worktree(
        |wt| vec![agent_in(wt, "t13f", "lgbp", "implement"), agent_in(wt, "t13g", "sprtchkn", "spec")],
        Some("t13g"),
        None,
    )
    .expect("pass runs");
    let (worktree, messages) = (&pass.worktree, &pass.messages);

    // Assert
    let failure = "sprtchkn fault: Terminal gone: herdr refused to close t13g";
    assert!(messages.iter().any(|message| message.starts_with("close ") && message.contains(failure)), "{messages:?}");
    assert!(messages.iter().all(|message| !message.contains("worktree: removed")), "{messages:?}");
    assert!(worktree.exists());
}

/// Returns a fresh path outside every repository for a teardown command to write to.
fn marker(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("egregore-teardown-{name}-{}", std::process::id()));
    drop(std::fs::remove_file(&path));
    path
}

#[test]
fn the_teardown_runs_in_the_worktree_before_the_worktree_is_removed() {
    // Setup
    let ran_in = marker("ran-in");
    let command = format!(r#"["sh", "-c", "pwd > \"$0\"; test -d .git || test -f .git", "{}"]"#, ran_in.display());

    // Execute
    let pass = clean_up_merged_worktree(|_| Vec::new(), None, Some(&command)).expect("pass runs");

    // Assert
    let recorded = std::fs::read_to_string(&ran_in).expect("the teardown ran");
    assert_eq!(recorded.trim(), pass.worktree.display().to_string());
    assert!(pass.messages.iter().all(|message| !message.starts_with("tear down ")), "{:?}", pass.messages);
    assert!(!pass.worktree.exists());
}

#[test]
fn a_failed_teardown_is_logged_with_its_output_and_the_worktree_is_still_removed() {
    // Setup
    let command = r#"["sh", "-c", "echo network egregore_409_default has active endpoints >&2; exit 3"]"#;

    // Execute
    let pass = clean_up_merged_worktree(|_| Vec::new(), None, Some(command)).expect("pass runs");

    // Assert
    let failure: Vec<&String> = pass.messages.iter().filter(|message| message.starts_with("tear down ")).collect();
    assert_eq!(failure.len(), 1, "{:?}", pass.messages);
    assert!(failure[0].contains("exit status: 3"), "{}", failure[0]);
    assert!(failure[0].contains("network egregore_409_default has active endpoints"), "{}", failure[0]);
    assert!(pass.messages.iter().any(|message| message.contains("worktree: removed")), "{:?}", pass.messages);
    assert!(!pass.worktree.exists());
}

//! Herdr shows each agent the daemon launches in a tab named with its servitor sigil, even when the Herdr app was
//! closed at launch.

mod support;

use std::fs;
use std::path::Path;
use std::time::Duration;

use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::ports::RepoId;
use egregore_factory_workflows::daemon::{DaemonDeps, PassSummary, ProjectHandle, run_pass};
use egregore_swarm_runtime::herdr::HerdrAdapter;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use support::{
    ClassifierSet, MockServer, TempRepo, create_executable_script, daemon_log_in, stamped_lines,
    write_standard_classifiers,
};

/// Fake `hc`: lists `terminals.json`, records each run, and reports every terminal as working in Herdr space
/// `sp-test`.
const FAKE_HC: &str = r#"#!/usr/bin/env sh
set -eu
dir=$(dirname "$0")
cmd=$1
shift
case "$cmd" in
  ls) if [ -f "$dir/terminals.json" ]; then cat "$dir/terminals.json"; else echo '{"terminals":[]}'; fi ;;
  get) echo '{"address":"t42","parent":null,"status":{"state":"working","msg":"active"},"labels":{"herdr.space":"sp-test"}}' ;;
  run) printf '%s\n' "$@" end-of-run >> "$dir/hc_runs" ;;
esac
"#;

/// Fake `herdr-app`: records each call. With no `app_open` file it answers as the real one does with no window;
/// otherwise `ls` prints `app_ls.json` and every command succeeds.
const FAKE_HERDR_APP: &str = r#"#!/usr/bin/env sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/app_calls"
if [ ! -f "$dir/app_open" ]; then
  echo "herdr-app: no Herdr window at $dir/herdr-app.sock: No such file or directory (os error 2)" >&2
  exit 2
fi
case "$1" in
  ls) cat "$dir/app_ls.json" ;;
  do) echo '{"ok": true}' ;;
esac
"#;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Factory {
    _origin: TempRepo,
    work: TempRepo,
    github: MockServer,
}

impl Factory {
    fn new(prefix: &str) -> TestResult<Self> {
        let origin = TempRepo::new(&format!("{prefix}-origin"))?;
        origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
        let work = TempRepo::new(prefix)?;
        write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
        work.write("README.md", "ok\n")?;
        work.init_git_with_base("main")?;
        work.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
        work.git(&["push", "--quiet", "-u", "origin", "main"])?;
        create_executable_script(&work.path, "fake_hc.sh", FAKE_HC)?;
        create_executable_script(&work.path, "fake_herdr_app.sh", FAKE_HERDR_APP)?;
        Ok(Self { _origin: origin, work, github: github_with_ready_issue()? })
    }

    fn pass(&self, ledger: &SqliteLedger) -> TestResult<PassSummary> {
        let config = DaemonConfig::parse(&format!(
            "[projects.\"acme/app\"]\npath = \"{}\"\n\n[harnesses.claude]\ndaytime_slots = 1\n\
             nighttime_slots = 1\ndefault_model = \"claude-opus\"\ndefault_effort = \"high\"\n",
            self.work.path.display()
        ))?;
        let repo = RepoId::parse("acme/app")?;
        let github = &self.github.base_url;
        let adapter = GitHubAdapter::with_urls(repo.clone(), github, format!("{github}/graphql"), "tok");
        let projects = [ProjectHandle {
            repo,
            path: self.work.path.clone(),
            config: ProjectConfig::load_from_repo(&self.work.path)?,
            tracker: &adapter,
            forge: &adapter,
        }];
        let launcher =
            HerdrAdapter::with_bin(self.script("fake_hc.sh"), Duration::from_secs(2), Duration::from_millis(20))
                .with_command_builder(support::default_harness_builder())
                .with_app_bin(self.script("fake_herdr_app.sh"))
                .inside_terminal("t1");
        let log = daemon_log_in(&self.work.path)?;
        let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
        let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger,
            runtime_state: &test_swarm,
            mirrors: &test_mirrors,
            specs: support::spec_store::empty_specs(),
            log: &log,
            decision_model: &|_| Ok(None),
        };
        Ok(run_pass(&config, &projects, &deps, 14, 1_700_000_000)?)
    }

    fn script(&self, name: &str) -> String {
        self.work.path.join(name).display().to_string()
    }

    fn open_app_with_tab(&self, id: &str, name: &str) -> TestResult {
        fs::write(self.work.path.join("app_open"), "")?;
        let tabs = serde_json::json!({ "spaces": [{ "id": "sp-test", "tabs": [{ "id": id, "name": name }] }] });
        fs::write(self.work.path.join("app_ls.json"), tabs.to_string())?;
        Ok(())
    }

    fn list_agent(&self, tab_id: &str) -> TestResult {
        let terminals = serde_json::json!({ "terminals": [{
            "address": "t42",
            "name": "fxbg",
            "cwd": self.work.path.join(".agents/worktrees/issue-11"),
            "status": "working",
            "labels": {
                "egregore.repo": "acme/app",
                "egregore.harness": "claude",
                "egregore.stage": "implement",
                "egregore.issue": "#11",
                "herdr.space": "sp-test",
                "herdr.tab": tab_id
            }
        }] });
        fs::write(self.work.path.join("terminals.json"), terminals.to_string())?;
        Ok(())
    }

    fn hc_runs(&self) -> TestResult<Vec<String>> {
        let runs = fs::read_to_string(self.work.path.join("hc_runs"))?;
        Ok(runs.split("end-of-run\n").filter(|run| !run.is_empty()).map(str::to_owned).collect())
    }

    fn renames(&self) -> TestResult<Vec<String>> {
        Ok(read_lines(&self.work.path.join("app_calls"))?
            .into_iter()
            .filter(|call| call.starts_with("do tab.rename"))
            .collect())
    }

    fn log_messages(&self) -> TestResult<Vec<String>> {
        let log_file = fs::read_to_string(self.work.path.join("state/egregore/daemon.log"))?;
        Ok(stamped_lines(&log_file).into_iter().map(|(_, message)| message).collect())
    }
}

fn read_lines(path: &Path) -> TestResult<Vec<String>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    Ok(fs::read_to_string(path)?.lines().map(str::to_owned).collect())
}

/// Serves issue #11 "Fix bug" in Todo, ready for an implementing agent, whose servitor sigil is `fxbg`.
fn github_with_ready_issue() -> std::io::Result<MockServer> {
    MockServer::github(|req| {
        if let Some(reply) = support::github_status_reply(req) {
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        ("GET", p) if p.contains("/pulls?") || p.contains("/issues?state=closed") || p.contains("/issues/comments?") => {
            (200, "[]".to_owned())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            (200, serde_json::json!({ "data": { "repository": { "pullRequests": { "nodes": [] } } } }).to_string())
        }
        ("POST", "/graphql") if req.body.contains("issue(number:") => (
            200,
            serde_json::json!({ "data": { "repository": { "issue": {
                "number": 11,
                "title": "Fix bug",
                "body": "Fix it.",
                "status": { "name": "Todo" },
                "labels": { "nodes": [] },
                "blockedBy": { "nodes": [] },
                "comments": { "nodes": [] }
            } } } })
            .to_string(),
        ),
        ("POST", "/graphql") => (
            200,
            serde_json::json!({ "data": { "search": { "nodes": [{
                "number": 11,
                "title": "Fix bug",
                "createdAt": "2026-12-02T00:00:00Z",
                "issueType": { "name": "Feature" },
                "status": { "name": "Todo" },
                "labels": { "nodes": [{ "name": "p1" }] },
                "blockedBy": { "nodes": [] }
            }] } } })
            .to_string(),
        ),
        _ => (404, "{}".to_owned()),
    }
    })
}

/// Returns the value that follows `--label` `<key>=` in one recorded `hc run`.
fn label<'a>(run: &'a str, key: &str) -> Option<&'a str> {
    run.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
}

#[test]
fn an_agent_launched_with_the_herdr_app_closed_gets_its_tab_named_by_a_later_pass() -> TestResult {
    let factory = Factory::new("herdr-tabs")?;
    let ledger = SqliteLedger::open(&factory.work.path.join("ledger.db"))?;

    // With the app closed, the agent still starts through hc, in a tab whose id the daemon chose.
    let launch = factory.pass(&ledger)?;

    assert_eq!(launch.launched.len(), 1);
    let runs = factory.hc_runs()?;
    let [run] = runs.as_slice() else { panic!("one launch: {runs:?}") };
    assert!(run.contains("--name\nfxbg\n"), "{run}");
    assert_eq!(label(run, "egregore.title"), Some("#11: Fix bug"));
    assert_eq!(label(run, "egregore.harness"), Some("claude"));
    assert_eq!(label(run, "egregore.stage"), Some("implement"));
    assert_eq!(label(run, "egregore.issue"), Some("#11"));
    assert_eq!(label(run, "herdr.space"), Some("sp-test"));
    let tab_id = label(run, "herdr.tab").ok_or("no herdr.tab label")?;
    assert!(tab_id.starts_with("tb-egregore-fxbg-"), "{tab_id}");
    assert!(run.contains("--name\n(#11) Fix bug\n"), "claude carries the heading: {run}");
    let calls = read_lines(&factory.work.path.join("app_calls"))?;
    assert_eq!(calls, [format!("do tab.rename --id {tab_id} --name fxbg")], "no agent had a tab to look up yet");
    let messages = factory.log_messages()?;
    assert!(
        messages
            .iter()
            .any(|m| m.starts_with("Herdr tab of terminal t42 (fxbg) is not named yet: herdr-app: no Herdr window")),
        "{messages:?}"
    );

    // Once the app answers and still shows the tab by its position, the next pass names it.
    factory.list_agent(tab_id)?;
    factory.open_app_with_tab(tab_id, "3")?;

    let naming = factory.pass(&ledger)?;

    assert!(naming.launched.is_empty(), "{naming:?}");
    let renames = factory.renames()?;
    assert_eq!(renames.len(), 2);
    assert_eq!(renames[1], format!("do tab.rename --id {tab_id} --name fxbg"));
    assert!(factory.log_messages()?.contains(&"Named the Herdr tab of terminal t42 fxbg.".to_owned()));

    // A named tab costs no further call.
    factory.open_app_with_tab(tab_id, "fxbg")?;

    factory.pass(&ledger)?;

    assert_eq!(factory.renames()?.len(), 2);
    Ok(())
}

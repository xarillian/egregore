mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use egregore_adapters::github::GitHubAdapter;
use egregore_adapters::gitlab::GitLabAdapter;
use egregore_adapters::herdr::HerdrAdapter;
use egregore_adapters::ledger::SqliteLedger;
use egregore_adapters::linear::{LinearAdapter, LinearAuth};
use egregore_adapters::worktree::LocalWorktreeManager;
use egregore_domain::config::{LinearStates, ProjectConfig};
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::daemon::effect::{CLAIM, EffectKey, issue_subject};
use egregore_domain::ports::{IssueId, IssueTracker, LedgerStore, RepoId};
use egregore_engine::daemon::{DaemonDeps, ProjectHandle, run_pass};
use egregore_engine::spec::SpecDesk;
use support::{
    ClassifierSet, MockServer, TempRepo, create_executable_script, daemon_log_in, logged_messages,
    write_standard_classifiers, written_field,
};

const DESCRIPTION: &str = "# Description\n\nAdd a flag.\n\n# Acceptance Criteria\n\n- The flag exists.";

/// Ledger holding the daemon's first claim of `issue`, as a dispatch pass leaves it.
fn ledger_with_claim(repo: &RepoId, issue: &IssueId) -> egregore_domain::error::Result<SqliteLedger> {
    let ledger = SqliteLedger::open_in_memory()?;
    let claim = EffectKey { kind: CLAIM, subject: issue_subject(repo, issue), event: "episode 0".to_owned() };
    ledger.record_effect(&claim, 1_700_000_000)?;
    Ok(ledger)
}

/// Description a mock tracker serves and lets a write replace.
fn stored(initial: &str) -> Arc<Mutex<String>> {
    Arc::new(Mutex::new(initial.to_owned()))
}

fn read(description: &Arc<Mutex<String>>) -> String {
    match description.lock() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

/// Submits a first spec, then a second one, then blocks: the trackers see the same three calls on every forge.
fn submit_twice_then_block(
    tracker: &dyn IssueTracker,
    repo: &RepoId,
    issue: &IssueId,
) -> Result<SqliteLedger, Box<dyn std::error::Error>> {
    let ledger = ledger_with_claim(repo, issue)?;
    let logs = TempRepo::new("spec-log")?;
    let log = daemon_log_in(&logs.path)?;
    let desk = SpecDesk { tracker, ledger: &ledger, log: &log };

    assert_eq!(desk.submit(repo, issue, "1. Old plan.", "aaa111")?, 0);
    assert_eq!(desk.submit(repo, issue, "1. Add `--flag`.\n2. Test it.", "bbb222")?, 0);
    desk.block(repo, issue, "The flag's default contradicts the config schema.")?;

    let messages = logged_messages(&logs.path)?;
    assert!(messages.iter().any(|m| m.ends_with("in claim episode 0, written against bbb222.")), "{messages:?}");
    assert!(messages.iter().any(|m| m.contains("back to under-specified: The flag's default")), "{messages:?}");
    Ok(ledger)
}

fn assert_one_details_spec(description: &str) {
    assert!(description.starts_with(DESCRIPTION), "the rest of the description stays: {description}");
    assert_eq!(description.matches("<summary>Spec</summary>").count(), 1, "{description}");
    assert!(!description.contains("Old plan"), "{description}");
    assert!(
        description.ends_with(
            "<!-- egregore:spec -->\n\n1. Add `--flag`.\n2. Test it.\n\n<!-- /egregore:spec -->\n\n</details>\n"
        ),
        "{description}"
    );
}

#[test]
fn a_github_spec_lands_collapsed_in_the_issue_body_and_a_blocked_spec_sends_the_issue_back() {
    let body = stored(DESCRIPTION);
    let served = Arc::clone(&body);
    let github = MockServer::github(move |req| {
        if let Some(reply) = support::github_status_reply(req) {
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/app/issues/21") => (200, serde_json::json!({ "body": read(&served) }).to_string()),
            ("PATCH", "/repos/acme/app/issues/21") => {
                *served.lock().expect("description") = written_field(req, "/body").expect("body");
                (200, "{}".to_owned())
            }
            ("GET", "/repos/acme/app/issues/21/comments?per_page=100") => (200, "[]".to_owned()),
            ("POST", "/repos/acme/app/issues/21/labels" | "/repos/acme/app/issues/21/comments") => {
                (201, "{}".to_owned())
            }
            _ => (404, "{}".to_owned()),
        }
    })
    .expect("github mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let tracker =
        GitHubAdapter::with_urls(repo.clone(), &github.base_url, format!("{}/graphql", github.base_url), "tok");

    let ledger = submit_twice_then_block(&tracker, &repo, &IssueId::GitHub(21)).expect("submit and block");

    assert_one_details_spec(&read(&body));
    assert!(ledger.spec_submitted(&repo, &IssueId::GitHub(21), 0).expect("ledger"));
    let requests = github.requests();
    assert_eq!(support::github_status_moves(&requests), [(21, "Backlog".to_owned())]);
    assert!(
        requests.iter().any(|r| r.path.ends_with("/issues/21/labels") && r.body.contains("egregore:under-specified")),
        "the issue is marked under-specified"
    );
    let comment =
        requests.iter().find(|r| r.path.ends_with("/issues/21/comments") && r.method == "POST").expect("comment");
    let comment = written_field(comment, "/body").expect("comment body");
    assert!(comment.contains("The spec agent moved this issue to Backlog and `egregore:under-specified`"), "{comment}");
    assert!(comment.contains("- The flag's default contradicts the config schema."), "{comment}");
    assert!(comment.ends_with("\n\n<!-- egregore:agent issue-21 -->"), "the watcher knows its own agent: {comment}");
    assert_eq!(requests.iter().filter(|r| r.method == "PATCH").count(), 2, "blocking writes no spec");
}

#[test]
fn a_gitlab_spec_lands_collapsed_in_the_issue_description_and_a_blocked_spec_sends_the_issue_back() {
    let description = stored(DESCRIPTION);
    let served = Arc::clone(&description);
    let gitlab = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/projects/acme%2Fapp/issues/21") => (
            200,
            serde_json::json!({
                "iid": 21,
                "title": "Add a flag",
                "description": read(&served),
                "labels": ["egregore:in-progress"],
                "created_at": "2026-12-04T00:00:00Z"
            })
            .to_string(),
        ),
        ("PUT", "/projects/acme%2Fapp/issues/21") => {
            if let Some(written) = written_field(req, "/description") {
                *served.lock().expect("description") = written;
            }
            (200, "{}".to_owned())
        }
        ("GET", "/projects/acme%2Fapp/issues/21/notes?per_page=100") => (200, "[]".to_owned()),
        ("POST", "/projects/acme%2Fapp/issues/21/notes") => (201, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("gitlab mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let tracker = GitLabAdapter::with_api_base(repo.clone(), &gitlab.base_url, "gl-tok");

    let ledger = submit_twice_then_block(&tracker, &repo, &IssueId::GitLab(21)).expect("submit and block");

    assert_one_details_spec(&read(&description));
    assert!(ledger.spec_submitted(&repo, &IssueId::GitLab(21), 0).expect("ledger"));
    let requests = gitlab.requests();
    let relabel = requests
        .iter()
        .filter(|r| r.method == "PUT")
        .find_map(|r| {
            serde_json::from_str::<serde_json::Value>(&r.body).ok().filter(|b| b.get("remove_labels").is_some())
        })
        .expect("label update");
    assert_eq!(relabel["add_labels"], "egregore:under-specified", "{relabel}");
    assert_eq!(relabel["remove_labels"], "egregore:triage,egregore:in-progress", "{relabel}");
    let note = requests.iter().find(|r| r.method == "POST").and_then(|r| written_field(r, "/body")).expect("note");
    assert!(note.contains("The spec agent moved this issue"), "{note}");
    assert!(note.ends_with("\n\n<!-- egregore:agent issue-21 -->"), "the watcher knows its own agent: {note}");
}

#[test]
fn a_linear_spec_lands_in_a_plus_block_and_a_blocked_spec_moves_the_issue_to_the_not_ready_state() {
    let states = LinearStates::default();
    let not_ready = states.not_ready.clone();
    let description = stored(DESCRIPTION);
    let served = Arc::clone(&description);
    let linear = MockServer::start(move |req| {
        let data = if req.body.contains("commentCreate") {
            serde_json::json!({ "commentCreate": { "success": true } })
        } else if req.body.contains("issueUpdate") {
            if let Some(written) = written_field(req, "/variables/input/description") {
                *served.lock().expect("description") = written;
            }
            serde_json::json!({ "issueUpdate": { "success": true } })
        } else {
            serde_json::json!({ "issue": {
                "id": "uuid-ops-7",
                "identifier": "OPS-7",
                "title": "Add a flag",
                "description": read(&served),
                "state": { "name": "In Progress" },
                "labels": { "nodes": [] },
                "comments": { "nodes": [] },
                "inverseRelations": { "nodes": [] },
                "team": { "id": "team-ops", "key": "OPS", "states": { "nodes": [
                    { "id": "st-in-progress", "name": "In Progress", "type": "started" },
                    { "id": "st-not-ready", "name": not_ready, "type": "unstarted" }
                ] } }
            } })
        };
        (200, serde_json::json!({ "data": data }).to_string())
    })
    .expect("linear mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let tracker =
        LinearAdapter::with_graphql_url(LinearAuth::ApiKey("lin_key".to_owned()), &linear.base_url, states.clone());
    let issue = IssueId::Linear("OPS-7".to_owned());

    let ledger = submit_twice_then_block(&tracker, &repo, &issue).expect("submit and block");

    assert_eq!(read(&description), format!("{DESCRIPTION}\n\n+++ Spec\n\n1. Add `--flag`.\n2. Test it.\n\n+++\n"));
    assert!(ledger.spec_submitted(&repo, &issue, 0).expect("ledger"));
    let requests = linear.requests();
    assert!(requests.iter().any(|r| r.body.contains("issueUpdate") && r.body.contains("st-not-ready")), "moved back");
    let comment = requests.iter().find(|r| r.body.contains("commentCreate")).expect("comment");
    let comment = written_field(comment, "/variables/body").expect("comment body");
    assert!(comment.starts_with(&format!("The spec agent moved this issue back to {}", states.not_ready)), "{comment}");
    assert!(comment.contains("\n\n<!-- egregore:agent issue-OPS-7 -->"), "{comment}");
}

#[test]
fn a_spec_for_an_issue_the_daemon_never_claimed_is_refused_before_the_tracker_is_touched() {
    let github = MockServer::github(|_req| (500, "{}".to_owned())).expect("github mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let tracker =
        GitHubAdapter::with_urls(repo.clone(), &github.base_url, format!("{}/graphql", github.base_url), "tok");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let logs = TempRepo::new("spec-unclaimed").expect("log dir");
    let log = daemon_log_in(&logs.path).expect("daemon log");
    let desk = SpecDesk { tracker: &tracker, ledger: &ledger, log: &log };

    let error = desk.submit(&repo, &IssueId::GitHub(21), "1. Plan.", "aaa111").expect_err("no claim");

    assert!(error.to_string().contains("has no claim in this ledger"), "{error}");
    assert!(github.requests().is_empty());
}

/// Fake `hc`: lists the terminals in `terminals.json`, records each run and each closed terminal, and reports every
/// launched agent as working.
const FAKE_HC: &str = r#"#!/usr/bin/env sh
set -eu
dir=$(dirname "$0")
cmd=$1
shift
case "$cmd" in
  ls) if [ -f "$dir/terminals.json" ]; then cat "$dir/terminals.json"; else echo '{"terminals":[]}'; fi ;;
  get) echo '{"address":"t-new","parent":null,"status":{"state":"working","msg":"active"},"labels":{}}' ;;
  run) printf '%s\n' "$@" end-of-run >> "$dir/hc_runs" ;;
  kill|rm) echo "$cmd $1" >> "$dir/hc_closed" ;;
esac
"#;

fn github_issue_node(number: u64, status: &str) -> serde_json::Value {
    serde_json::json!({
        "number": number,
        "title": "Add a flag",
        "createdAt": "2026-12-02T00:00:00Z",
        "issueType": { "name": "Feature" },
        "status": { "name": status },
        "labels": { "nodes": [{ "name": "p1" }] },
        "blockedBy": { "nodes": [] }
    })
}

fn hc_runs(work: &TempRepo) -> std::io::Result<Vec<String>> {
    let runs = std::fs::read_to_string(work.path.join("hc_runs"))?;
    Ok(runs.split("end-of-run\n").filter(|run| !run.is_empty()).map(str::to_owned).collect())
}

fn daemon_messages(work: &TempRepo) -> std::io::Result<Vec<String>> {
    logged_messages(&work.path)
}

#[test]
fn a_spec_agent_takes_a_ready_issue_and_its_submitted_spec_goes_to_one_implementing_agent_in_the_same_worktree() {
    let origin = TempRepo::new("spec-flow-origin").expect("bare");
    origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"]).expect("bare init");
    let work = TempRepo::new("spec-flow").expect("work repo");
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly).expect("classifiers");
    work.write(".agents/egregore.toml", "default_branch = \"main\"\n\n[spec]\nenabled = true\n").expect("manifest");
    work.init_git_with_base("main").expect("init base");
    work.git(&["remote", "add", "origin", &origin.path.display().to_string()]).expect("add origin");
    work.git(&["push", "--quiet", "-u", "origin", "main"]).expect("push main");
    create_executable_script(&work.path, "fake_hc.sh", FAKE_HC).expect("fake hc");

    let status = stored("Todo");
    let body = stored(DESCRIPTION);
    let (status_served, body_served) = (Arc::clone(&status), Arc::clone(&body));
    let github = MockServer::github(move |req| {
        if let Some(reply) = support::github_status_reply(req) {
            if let Some((_, moved)) = support::github_status_moves(std::slice::from_ref(req)).pop() {
                *status_served.lock().expect("status") = moved;
            }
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
        ("GET", "/repos/acme/app/issues/21") => (200, serde_json::json!({ "body": read(&body_served) }).to_string()),
        ("PATCH", "/repos/acme/app/issues/21") => {
            *body_served.lock().expect("body") = written_field(req, "/body").expect("body");
            (200, "{}".to_owned())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => (
            200,
            serde_json::json!({ "data": { "repository": { "pullRequests": { "nodes": [] } } } }).to_string(),
        ),
        ("POST", "/graphql") if req.body.contains("issue(number:") => (
            200,
            serde_json::json!({ "data": { "repository": { "issue": {
                "number": 21,
                "title": "Add a flag",
                "body": read(&body_served),
                "status": { "name": read(&status_served) },
                "labels": { "nodes": [] },
                "blockedBy": { "nodes": [] },
                "comments": { "nodes": [] }
            } } } })
            .to_string(),
        ),
        ("POST", "/graphql") => {
            let node = github_issue_node(21, &read(&status_served));
            (200, serde_json::json!({ "data": { "search": { "nodes": [node] } } }).to_string())
        }
        _ => (404, "{}".to_owned()),
    }})
    .expect("github mock");

    let daemon_cfg = DaemonConfig::parse(&format!(
        "[[projects]]\nrepo = \"acme/app\"\npath = \"{}\"\n\n[[harnesses]]\nname = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"claude-opus\"\ndefault_effort = \"high\"\n",
        work.path.display()
    ))
    .expect("daemon cfg");
    let repo = RepoId::parse("acme/app").expect("repo");
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &github.base_url, format!("{}/graphql", github.base_url), "tok");
    let projects = [ProjectHandle {
        repo: repo.clone(),
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path).expect("cfg"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let launcher = HerdrAdapter::with_bin(
        work.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(20),
    );
    let ledger_path = work.path.join("ledger.db");
    let log = daemon_log_in(&work.path).expect("daemon log");
    let pass = |ledger: &SqliteLedger| {
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger,
            log: &log,
            decision_model: &|_| Ok(None),
        };
        run_pass(&daemon_cfg, &projects, &deps, 14, 1_700_000_000).expect("run pass")
    };
    let ledger = SqliteLedger::open(&ledger_path).expect("ledger");

    // A Todo issue passes triage and goes to a spec agent, which claims it.
    let first = pass(&ledger);

    assert_eq!(first.launched.len(), 1);
    let runs = hc_runs(&work).expect("hc runs");
    let [spec_run] = runs.as_slice() else { panic!("one launch: {runs:?}") };
    assert!(spec_run.contains("egregore.stage=spec\n") && spec_run.contains("egregore.issue=#21\n"), "{spec_run}");
    assert!(spec_run.contains("egregore spec submit 21 --file <path>"), "{spec_run}");
    assert!(spec_run.contains("--name\n(#21) Add a flag\n"), "spec agent heading: {spec_run}");
    let cwd = |run: &str| run.lines().skip_while(|line| *line != "--cwd").nth(1).map(str::to_owned);
    let worktree = cwd(spec_run).expect("spec agent cwd");
    assert!(worktree.ends_with(".agents/worktrees/issue-21"), "{spec_run}");
    assert_eq!(read(&status), "In progress");
    assert!(
        daemon_messages(&work)
            .expect("daemon log")
            .iter()
            .any(|m| m.starts_with("Launched a spec agent for acme/app#21"))
    );

    // The spec agent submits and goes idle.
    let logs = TempRepo::new("spec-flow-cli").expect("cli log dir");
    let cli_log = daemon_log_in(&logs.path).expect("cli log");
    let desk = SpecDesk { tracker: &adapter, ledger: &ledger, log: &cli_log };
    desk.submit(&repo, &IssueId::GitHub(21), "1. Add `--flag`.", "abc123").expect("submit");
    work.write(
        "terminals.json",
        &serde_json::json!({ "terminals": [{
            "address": "t-spec",
            "name": "spec",
            "cwd": worktree,
            "status": "idle",
            "labels": {
                "egregore.repo": "acme/app",
                "egregore.issue": "#21",
                "egregore.stage": "spec",
                "egregore.harness": "claude"
            }
        }] })
        .to_string(),
    )
    .expect("terminals");

    // The next pass closes the spec agent and starts an implementing agent with the spec in its prompt.
    let second = pass(&ledger);

    assert_eq!(second.launched.len(), 1);
    let closed = std::fs::read_to_string(work.path.join("hc_closed")).expect("closed terminals");
    assert_eq!(closed, "kill t-spec\nrm t-spec\n");
    let runs = hc_runs(&work).expect("hc runs");
    let [_, implement_run] = runs.as_slice() else { panic!("two launches: {runs:?}") };
    assert!(implement_run.contains("egregore.stage=implement\n"), "{implement_run}");
    assert!(implement_run.contains("--name\n(#21) Add a flag\n"), "implementing agent heading: {implement_run}");
    assert_eq!(cwd(implement_run), Some(worktree.clone()), "same worktree: {implement_run}");
    assert!(implement_run.contains("<summary>Spec</summary>"), "{implement_run}");
    assert!(implement_run.contains("1. Add `--flag`."), "{implement_run}");
    assert!(implement_run.contains("- The flag exists."), "the description travels with the spec: {implement_run}");
    let handed = daemon_messages(&work).expect("daemon log");
    assert!(
        handed.iter().any(|m| m.starts_with(
            "Handed the spec of acme/app#21, closing spec agent terminal t-spec, to an implementing agent"
        )),
        "{handed:?}"
    );

    // A restarted daemon with no agent on the issue does not hand the same spec over again.
    drop(ledger);
    std::fs::remove_file(work.path.join("terminals.json")).expect("agents gone");
    let reopened = SqliteLedger::open(&ledger_path).expect("reopened ledger");

    let third = pass(&reopened);

    assert!(third.launched.is_empty(), "{third:?}");
    assert_eq!(hc_runs(&work).expect("hc runs").len(), 2);
}

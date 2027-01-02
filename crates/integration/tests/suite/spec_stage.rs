use crate::support;
use std::error::Error;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::support::spec_store::MemorySpecStore;
use crate::support::{
    ClassifierSet, MockServer, TempRepo, create_executable_script, daemon_log_in, logged_messages,
    write_standard_classifiers, written_field,
};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_forge::linear::{LinearAdapter, LinearAuth};
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::{LinearStates, ProjectConfig, SpecApproval};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::comment_handover::{AgentMarker, CommentSignature};
use egregore_factory_rules::daemon::effect::{EffectKey, EffectKind, issue_subject};
use egregore_factory_rules::ports::{IssueId, IssueTracker, LedgerStore, RepoId, SpecReview, SpecStore as _};
use egregore_factory_workflows::daemon::{DaemonDeps, PassContext, ProjectHandle, run_pass};
use egregore_factory_workflows::spec::SpecDesk;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

const DESCRIPTION: &str = "# Description\n\nAdd a flag.\n\n# Acceptance Criteria\n\n- The flag exists.";

/// Ledger holding the daemon's first claim of `issue`, as a dispatch pass leaves it.
fn ledger_with_claim(repo: &RepoId, issue: &IssueId) -> egregore_factory_rules::error::Result<SqliteLedger> {
    let ledger = SqliteLedger::open_in_memory()?;
    let claim =
        EffectKey { kind: EffectKind::Claim, subject: issue_subject(repo, issue), event: "episode 0".to_owned() };
    ledger.record_effect(&claim, 1_700_000_000)?;
    Ok(ledger)
}

/// Description a mock tracker serves and lets a write replace.
fn stored(initial: &str) -> Arc<Mutex<String>> {
    Arc::new(Mutex::new(initial.to_owned()))
}

/// Replaces what a mock tracker serves.
fn store(description: &Arc<Mutex<String>>, text: String) {
    match description.lock() {
        Ok(mut guard) => *guard = text,
        Err(poisoned) => *poisoned.into_inner() = text,
    }
}

fn read(description: &Arc<Mutex<String>>) -> String {
    match description.lock() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

/// Submits a first spec, then a second one, then blocks: the trackers see only `get_issue` on submit and the
/// block comment/move on block.
fn submit_twice_then_block(
    tracker: &dyn IssueTracker,
    repo: &RepoId,
    issue: &IssueId,
) -> Result<(SqliteLedger, MemorySpecStore), Box<dyn std::error::Error>> {
    let ledger = ledger_with_claim(repo, issue)?;
    let specs = MemorySpecStore::new();
    let logs = TempRepo::new("spec-log")?;
    let log = daemon_log_in(&logs.path)?;
    let desk = SpecDesk { tracker, ledger: &ledger, specs: &specs, log: &log, approval: SpecApproval::Aeon };

    assert_eq!(desk.submit(repo, issue, "1. Old plan.", "aaa111", 1_700_000_000)?, 0);
    assert_eq!(desk.submit(repo, issue, "1. Add `--flag`.\n2. Test it.", "bbb222", 1_700_000_000)?, 0);
    let signature = CommentSignature::new("Written by {{model}}.", Some("opus"), AgentMarker::for_issue(issue));
    desk.block(repo, issue, "The flag's default contradicts the config schema.", &signature)?;

    let messages = logged_messages(&logs.path)?;
    assert!(messages.iter().any(|m| m.contains("spec: submitted (claim episode 0, against bbb222)")), "{messages:?}");
    assert!(messages.iter().any(|m| m.contains("spec: sent back (The flag's default")), "{messages:?}");
    Ok((ledger, specs))
}

#[test]
fn a_github_spec_saves_in_spec_store_leaving_the_issue_untouched_and_blocked_sends_it_back() {
    let body = stored(DESCRIPTION);
    let served = Arc::clone(&body);
    let github = MockServer::github(move |req| {
        if let Some(reply) = support::github_status_reply(req) {
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/graphql") if req.body.contains("issue(number:") => (
                200,
                serde_json::json!({ "data": { "repository": { "issue": {
                    "number": 21,
                    "title": "Add a flag",
                    "body": read(&served),
                    "status": { "name": "In progress" },
                    "labels": { "nodes": [] },
                    "blockedBy": { "nodes": [] },
                    "comments": { "nodes": [] }
                } } } })
                .to_string(),
            ),
            ("GET", "/repos/acme/app/issues/21") => (200, serde_json::json!({ "body": read(&served) }).to_string()),
            ("PATCH", "/repos/acme/app/issues/21") => {
                *served.lock().expect("description") = written_field(req, "/body").expect("body");
                (200, "{}".to_owned())
            }
            ("GET", "/repos/acme/app/issues/21/comments?per_page=100&page=1") => (200, "[]".to_owned()),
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

    let (_ledger, specs) = submit_twice_then_block(&tracker, &repo, &IssueId::GitHub(21)).expect("submit and block");

    let saved = specs.latest_spec(&repo, &IssueId::GitHub(21), Some(0)).expect("lookup").expect("saved");
    assert_eq!(saved.body, "1. Add `--flag`.\n2. Test it.");
    assert_eq!(saved.revision, 2);
    assert_eq!(read(&body), DESCRIPTION);
    assert!(specs.spec_submitted(&repo, &IssueId::GitHub(21), 0).expect("submitted"));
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
    assert!(
        comment.ends_with("\n\nWritten by opus.\n\n<!-- egregore:agent issue-21 -->"),
        "the watcher knows its own agent: {comment}"
    );
    assert_eq!(
        requests.iter().filter(|r| r.method == "PATCH").count(),
        0,
        "submitting and blocking write no issue body"
    );
}

#[test]
fn a_gitlab_spec_saves_in_spec_store_leaving_the_description_untouched_and_blocked_sends_it_back() {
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
        ("GET", "/projects/acme%2Fapp/issues/21/notes?sort=asc&per_page=100&page=1") => (200, "[]".to_owned()),
        ("POST", "/projects/acme%2Fapp/issues/21/notes") => (201, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("gitlab mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let tracker = GitLabAdapter::with_api_base(repo.clone(), &gitlab.base_url, "gl-tok");

    let (_ledger, specs) = submit_twice_then_block(&tracker, &repo, &IssueId::GitLab(21)).expect("submit and block");

    let saved = specs.latest_spec(&repo, &IssueId::GitLab(21), Some(0)).expect("lookup").expect("saved");
    assert_eq!(saved.body, "1. Add `--flag`.\n2. Test it.");
    assert_eq!(read(&description), DESCRIPTION);
    assert!(specs.spec_submitted(&repo, &IssueId::GitLab(21), 0).expect("submitted"));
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
fn a_linear_spec_saves_in_spec_store_leaving_the_description_untouched_and_blocked_moves_to_not_ready() {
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

    let (_ledger, specs) = submit_twice_then_block(&tracker, &repo, &issue).expect("submit and block");

    let saved = specs.latest_spec(&repo, &issue, Some(0)).expect("lookup").expect("saved");
    assert_eq!(saved.body, "1. Add `--flag`.\n2. Test it.");
    assert_eq!(read(&description), DESCRIPTION);
    assert!(specs.spec_submitted(&repo, &issue, 0).expect("submitted"));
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
    let specs = MemorySpecStore::new();
    let logs = TempRepo::new("spec-unclaimed").expect("log dir");
    let log = daemon_log_in(&logs.path).expect("daemon log");
    let desk = SpecDesk { tracker: &tracker, ledger: &ledger, specs: &specs, log: &log, approval: SpecApproval::Aeon };

    let error = desk.submit(&repo, &IssueId::GitHub(21), "1. Plan.", "aaa111", 1_700_000_000).expect_err("no claim");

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
    support::recorded(&work.path.join("hc_runs"), "end-of-run\n")
}

fn daemon_messages(work: &TempRepo) -> std::io::Result<Vec<String>> {
    logged_messages(&work.path)
}

/// Gives the spec and implementation roles different context limits.
const ROLE_LIMITS: &str = "[[role_slots]]\nrole = \"spec\"\nharness = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n\
                           context_limit = 210000\n\n\
                           [[role_slots]]\nrole = \"implementation\"\nharness = \"claude\"\ndaytime_slots = 1\n\
                           nighttime_slots = 1\ncontext_limit = 220000\n";

/// What a daemon run of the spec stage leaves behind.
struct SpecFlow {
    spec_prompt: String,
    implement_prompt: String,
    issue_description: String,
    _checkout: TempRepo,
}

/// Runs a ready issue through a spec agent, a submitted spec, and hand-over to one implementing agent.
fn spec_flow(initial_description: &str) -> Result<SpecFlow, Box<dyn Error>> {
    let origin = TempRepo::new("spec-flow-origin")?;
    origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
    let work = TempRepo::new("spec-flow")?;
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
    work.write(".agents/egregore.toml", "default_branch = \"main\"\n\n[spec]\nenabled = true\n")?;
    work.init_git_with_base("main")?;
    work.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
    work.git(&["push", "--quiet", "-u", "origin", "main"])?;
    create_executable_script(&work.path, "fake_hc.sh", FAKE_HC)?;

    let status = stored("Todo");
    let body = stored(initial_description);
    let (status_served, body_served) = (Arc::clone(&status), Arc::clone(&body));
    let github = MockServer::github(move |req| {
        if let Some(reply) = support::github_status_reply(req) {
            if let Some((_, moved)) = support::github_status_moves(std::slice::from_ref(req)).pop() {
                store(&status_served, moved);
            }
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=100") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        ("GET", p) if p.contains("/pulls?") || p.contains("/issues?state=closed") || p.contains("/issues/comments?") => {
            (200, "[]".to_owned())
        }
        ("GET", "/repos/acme/app/issues/21") => (200, serde_json::json!({ "body": read(&body_served) }).to_string()),
        ("PATCH", "/repos/acme/app/issues/21") => {
            let Some(text) = written_field(req, "/body") else { return (400, "{}".to_owned()) };
            store(&body_served, text);
            (200, "{}".to_owned())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => (
            200,
            serde_json::json!({ "data": { "repository": { "pullRequests": { "pageInfo": { "hasNextPage": false }, "nodes": [] } } } }).to_string(),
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
            (200, serde_json::json!({ "data": { "search": { "pageInfo": { "hasNextPage": false }, "nodes": [node] } } }).to_string())
        }
        _ => (404, "{}".to_owned()),
    }
    })?;

    let daemon_cfg = DaemonConfig::parse(&format!(
        "[projects.\"acme/app\"]\npath = \"{}\"\n\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"claude-opus\"\ndefault_effort = \"high\"\n\n{ROLE_LIMITS}",
        work.path.display()
    ))?;
    let repo = RepoId::parse("acme/app")?;
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &github.base_url, format!("{}/graphql", github.base_url), "tok");
    let projects = [ProjectHandle {
        repo: repo.clone(),
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path)?,
        tracker: &adapter,
        forge: &adapter,
    }];
    let launcher = support::fake_hc_launcher(&work.path.join("fake_hc.sh"));
    let ledger_path = work.path.join("egregore.db");
    let specs = MemorySpecStore::new();
    let log = daemon_log_in(&work.path)?;
    let pass = |ledger: &SqliteLedger| {
        let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
        let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger,
            runtime_state: &test_swarm,
            mirrors: &test_mirrors,
            specs: &specs,
            board: &specs,
            log: &log,
            decision_model: &|_| Ok(None),
            review: None,
            archons: None,
            machine_templates: None,
        };
        Ok::<_, Box<dyn Error>>(run_pass(&daemon_cfg, &projects, &deps, 14, 1_700_000_000, &PassContext::default())?)
    };
    let ledger = SqliteLedger::open(&ledger_path)?;

    // A Todo issue passes triage and goes to a spec agent, which claims it.
    let first = pass(&ledger)?;

    assert_eq!(first.launched.len(), 1);
    let runs = hc_runs(&work)?;
    let [spec_run] = runs.as_slice() else { return Err(format!("one launch: {runs:?}").into()) };
    let spec_prompt = spec_run.clone();
    assert!(spec_run.contains("egregore.stage=spec\n") && spec_run.contains("egregore.issue=#21\n"), "{spec_run}");
    assert!(spec_run.contains("egregore spec submit 21 --file <path>"), "{spec_run}");
    assert!(spec_run.contains("--name\n(#21) Add a flag\n"), "spec agent heading: {spec_run}");
    let cwd = |run: &str| run.lines().skip_while(|line| *line != "--cwd").nth(1).map(str::to_owned);
    let worktree = cwd(spec_run).ok_or("spec agent cwd")?;
    assert!(worktree.ends_with(".agents/worktrees/issue-21"), "{spec_run}");
    assert_eq!(read(&status), "In progress");
    assert!(daemon_messages(&work)?.iter().any(|m| m.starts_with("#21/") && m.contains(" spec: working (")));

    // The spec agent submits and goes idle.
    let logs = TempRepo::new("spec-flow-cli")?;
    let cli_log = daemon_log_in(&logs.path)?;
    let desk =
        SpecDesk { tracker: &adapter, ledger: &ledger, specs: &specs, log: &cli_log, approval: SpecApproval::Aeon };
    let issue = IssueId::GitHub(21);
    desk.submit(&repo, &issue, "1. Add a flag somewhere.", "abc123", 1_700_000_000)?;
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
    )?;

    // With no aeon configured, the next pass puts the spec before the operator, who denies it.
    let sent = pass(&ledger)?;
    assert!(sent.launched.is_empty(), "{sent:?}");
    let submitted = specs.latest_spec(&repo, &issue, None)?.ok_or("submitted spec")?;
    assert_eq!(specs.spec_review(&submitted)?, SpecReview::WithOperator);
    desk.review_deny(&repo, &issue, "Name the config key.", "operator", 1_700_000_000)?;

    // The agent that wrote the spec is gone, so a new one starts with the denied spec and the reason.
    let spec_terminal = std::fs::read_to_string(work.path.join("terminals.json"))?;
    std::fs::remove_file(work.path.join("terminals.json"))?;
    let respecced = pass(&ledger)?;
    assert_eq!(respecced.launched.len(), 1);
    let runs = hc_runs(&work)?;
    let [_, respec_run] = runs.as_slice() else { return Err(format!("two launches: {runs:?}").into()) };
    assert!(respec_run.contains("egregore.stage=spec\n"), "{respec_run}");
    assert!(respec_run.contains("## Denied spec") && respec_run.contains("Name the config key."), "{respec_run}");
    assert!(respec_run.contains("1. Add a flag somewhere."), "{respec_run}");

    // The operator approves its revision, so the next pass closes the spec agent and starts an implementing agent with
    // the spec in its prompt.
    work.write("terminals.json", &spec_terminal)?;
    desk.submit(&repo, &issue, "1. Add `--flag`.", "abc123", 1_700_000_000)?;
    desk.review_approve(&repo, &issue, "operator", 1_700_000_000)?;
    let second = pass(&ledger)?;

    assert_eq!(second.launched.len(), 1);
    let closed = std::fs::read_to_string(work.path.join("hc_closed"))?;
    assert_eq!(closed, "kill t-spec\nrm t-spec\n");
    let runs = hc_runs(&work)?;
    let [_, _, implement_run] = runs.as_slice() else { return Err(format!("three launches: {runs:?}").into()) };
    let implement_prompt = implement_run.clone();
    assert!(implement_run.contains("egregore.stage=implement\n"), "{implement_run}");
    assert!(implement_run.contains("--name\n(#21) Add a flag\n"), "implementing agent heading: {implement_run}");
    assert_eq!(cwd(implement_run), Some(worktree.clone()), "same worktree: {implement_run}");
    assert!(implement_run.contains("1. Add `--flag`."), "{implement_run}");
    assert!(implement_run.contains("- The flag exists."), "the description travels with the spec: {implement_run}");
    let handed = daemon_messages(&work)?;
    assert!(handed.iter().any(|m| m == "#21/spec outcome: spec handed over [app]"), "{handed:?}");

    // A restarted daemon with no agent on the issue does not hand the same spec over again.
    drop(ledger);
    std::fs::remove_file(work.path.join("terminals.json"))?;
    let reopened = SqliteLedger::open(&ledger_path)?;

    let third = pass(&reopened)?;

    assert!(third.launched.is_empty(), "{third:?}");
    assert_eq!(hc_runs(&work)?.len(), 3);
    assert!(!Path::new(&worktree).join(".agents/specs").exists());
    Ok(SpecFlow { spec_prompt, implement_prompt, issue_description: read(&body), _checkout: work })
}

#[test]
fn a_spec_agent_takes_a_ready_issue_and_its_submitted_spec_reaches_the_implementing_agent() -> Result<(), Box<dyn Error>>
{
    let flow = spec_flow(DESCRIPTION)?;

    assert_eq!(flow.issue_description, DESCRIPTION, "the issue stays as the maintainer wrote it");
    assert!(flow.spec_prompt.contains("--autocompact\n210000\n"), "{}", flow.spec_prompt);
    assert!(flow.implement_prompt.contains("--autocompact\n220000\n"), "{}", flow.implement_prompt);
    assert!(flow.spec_prompt.contains("egregore.db"), "{}", flow.spec_prompt);
    assert!(flow.spec_prompt.contains("leaving the issue description as it is"), "{}", flow.spec_prompt);
    assert!(!flow.implement_prompt.contains("<summary>Spec</summary>"), "{}", flow.implement_prompt);
    assert!(flow.implement_prompt.contains("## Spec"), "{}", flow.implement_prompt);
    assert!(flow.implement_prompt.contains("1. Add `--flag`."), "{}", flow.implement_prompt);
    assert!(flow.implement_prompt.contains("- The flag exists."), "the description travels with the spec");
    Ok(())
}

#[test]
fn legacy_issue_spec_block_is_ignored_when_handing_over_a_stored_spec() -> Result<(), Box<dyn Error>> {
    let legacy = format!(
        "{DESCRIPTION}\n\n<details><summary>Spec</summary>\n\n<!-- egregore:spec -->\n\nLegacy plan.\n\n<!-- /egregore:spec -->\n\n</details>\n"
    );
    let flow = spec_flow(&legacy)?;

    assert_eq!(flow.issue_description, legacy, "legacy spec block stays untouched");
    let spec_section = flow.implement_prompt.split("## Issue description").next().unwrap_or(&flow.implement_prompt);
    assert!(spec_section.contains("1. Add `--flag`."), "{spec_section}");
    assert!(!spec_section.contains("Legacy plan."), "{spec_section}");
    Ok(())
}

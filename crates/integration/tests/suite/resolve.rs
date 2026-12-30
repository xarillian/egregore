use crate::support;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::support::{
    ClassifierSet, MockServer, RecordedRequest, TempRepo, create_executable_script, daemon_log_in, logged_messages,
    write_standard_classifiers,
};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_forge::linear::{LinearAdapter, LinearAuth};
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::{LinearStates, ProjectConfig, TrackerKind};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::effect::{EffectKey, EffectKind, issue_subject};
use egregore_factory_rules::ports::{IssueId, IssueTracker, LedgerStore, RepoId, Resolution, WorktreeManager};
use egregore_factory_workflows::daemon::{DaemonDeps, PassContext, ProjectHandle, run_pass};
use egregore_factory_workflows::resolve::ResolveDesk;
use egregore_factory_workflows::status::collect_status;
use egregore_swarm_runtime::herdr::HerdrAdapter;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

const COMMENT: &str = "AC1 holds: `src/flag.rs` adds `--flag` in abc123.";

fn record_claim(ledger: &SqliteLedger, repo: &RepoId, issue: &IssueId) -> egregore_factory_rules::error::Result<()> {
    let claim =
        EffectKey { kind: EffectKind::Claim, subject: issue_subject(repo, issue), event: "episode 0".to_owned() };
    ledger.record_effect(&claim, 1_700_000_000)
}

/// Ledger holding the daemon's first claim of `issue`, as a dispatch pass leaves it.
fn ledger_with_claim(repo: &RepoId, issue: &IssueId) -> egregore_factory_rules::error::Result<SqliteLedger> {
    let ledger = SqliteLedger::open_in_memory()?;
    record_claim(&ledger, repo, issue)?;
    Ok(ledger)
}

fn json_body(req: &RecordedRequest) -> serde_json::Value {
    serde_json::from_str(&req.body).unwrap_or(serde_json::Value::Null)
}

/// Resolves `issue` from branch `egregore/issue-21` and returns the ledger and the daemon log's messages.
fn resolve_claimed(
    tracker: &dyn IssueTracker,
    repo: &RepoId,
    issue: &IssueId,
) -> Result<(SqliteLedger, Vec<String>), Box<dyn std::error::Error>> {
    let ledger = ledger_with_claim(repo, issue)?;
    let logs = TempRepo::new("resolve-log")?;
    let log = daemon_log_in(&logs.path)?;
    let desk = ResolveDesk { tracker, ledger: &ledger, log: &log };

    assert_eq!(desk.resolve(repo, issue, "egregore/issue-21", COMMENT)?, 0);

    Ok((ledger, logged_messages(&logs.path)?))
}

fn position(requests: &[RecordedRequest], method: &str, path: &str) -> Option<usize> {
    requests.iter().position(|r| r.method == method && r.path == path)
}

#[test]
fn a_github_issue_is_commented_on_labelled_duplicate_and_closed_as_completed_in_that_order() {
    let github = MockServer::github(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/repos/acme/app/issues/21/comments" | "/repos/acme/app/issues/21/labels") => (201, "{}".to_owned()),
        ("PATCH", "/repos/acme/app/issues/21") => (200, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let tracker =
        GitHubAdapter::with_urls(repo.clone(), &github.base_url, format!("{}/graphql", github.base_url), "tok");

    let (ledger, messages) = resolve_claimed(&tracker, &repo, &IssueId::GitHub(21)).expect("resolve");

    let requests = github.requests();
    let comment = position(&requests, "POST", "/repos/acme/app/issues/21/comments").expect("comment");
    let label = position(&requests, "POST", "/repos/acme/app/issues/21/labels").expect("label");
    let close = position(&requests, "PATCH", "/repos/acme/app/issues/21").expect("close");
    assert!(comment < label && label < close, "{requests:?}");
    assert_eq!(json_body(&requests[comment])["body"], COMMENT);
    assert_eq!(json_body(&requests[label])["labels"], serde_json::json!(["duplicate"]));
    assert_eq!(json_body(&requests[close]), serde_json::json!({ "state": "closed", "state_reason": "completed" }));
    assert_eq!(
        ledger.resolution_on_branch(&repo, "egregore/issue-21", TrackerKind::GitHub).expect("ledger"),
        Some(Resolution { repo, issue: IssueId::GitHub(21), episode: 0, branch: "egregore/issue-21".to_owned() })
    );
    assert_eq!(messages, ["#21 stage: already solved [app]"]);
}

#[test]
fn a_gitlab_issue_gets_a_note_then_one_update_that_labels_and_closes_it() {
    let gitlab = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/projects/acme%2Fapp/issues/21/notes") => (201, "{}".to_owned()),
        ("PUT", "/projects/acme%2Fapp/issues/21") => (200, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("gitlab mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let tracker = GitLabAdapter::with_api_base(repo.clone(), &gitlab.base_url, "gl-tok");

    let (ledger, _) = resolve_claimed(&tracker, &repo, &IssueId::GitLab(21)).expect("resolve");

    let requests = gitlab.requests();
    let note = position(&requests, "POST", "/projects/acme%2Fapp/issues/21/notes").expect("note");
    let update = position(&requests, "PUT", "/projects/acme%2Fapp/issues/21").expect("update");
    assert!(note < update, "{requests:?}");
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(json_body(&requests[note])["body"], COMMENT);
    assert_eq!(json_body(&requests[update]), serde_json::json!({ "add_labels": "duplicate", "state_event": "close" }));
    let stored = ledger
        .resolution_on_branch(&repo, "egregore/issue-21", TrackerKind::GitLab)
        .expect("ledger")
        .expect("resolution");
    assert_eq!(stored.issue, IssueId::GitLab(21), "a GitLab issue reads back as GitLab");
}

/// Linear mock serving issue OPS-7 on team `team-ops` with `states`, and `labels` as the label lookup's answer.
fn linear_mock(
    states: serde_json::Value,
    labels: serde_json::Value,
    label_create: serde_json::Value,
) -> std::io::Result<MockServer> {
    MockServer::github(move |req| {
        let data = if req.body.contains("commentCreate") {
            serde_json::json!({ "commentCreate": { "success": true } })
        } else if req.body.contains("issueLabelCreate") {
            serde_json::json!({ "issueLabelCreate": label_create })
        } else if req.body.contains("issueLabels(") {
            serde_json::json!({ "issueLabels": { "nodes": labels } })
        } else if req.body.contains("issueUpdate") {
            serde_json::json!({ "issueUpdate": { "success": true } })
        } else {
            serde_json::json!({ "issue": {
                "id": "uuid-ops-7",
                "identifier": "OPS-7",
                "title": "Add a flag",
                "description": "Add a flag.",
                "state": { "name": "In Progress" },
                "labels": { "nodes": [] },
                "comments": { "nodes": [] },
                "inverseRelations": { "nodes": [] },
                "team": { "id": "team-ops", "key": "OPS", "states": { "nodes": states } }
            } })
        };
        (200, serde_json::json!({ "data": data }).to_string())
    })
}

/// The team's workflow states: `In Progress`, then one state of type `completed` for each name in `completed`.
fn team_states(completed: &[&str]) -> serde_json::Value {
    let started = serde_json::json!({ "id": "st-in-progress", "name": "In Progress", "type": "started" });
    let done = completed.iter().map(
        |name| serde_json::json!({ "id": format!("st-{}", name.to_lowercase()), "name": name, "type": "completed" }),
    );
    std::iter::once(started).chain(done).collect()
}

fn label_created() -> serde_json::Value {
    serde_json::json!({ "success": true, "issueLabel": { "id": "lbl-new" } })
}

fn linear_tracker(server: &MockServer) -> LinearAdapter {
    LinearAdapter::with_graphql_url(LinearAuth::ApiKey("lin_key".to_owned()), &server.base_url, LinearStates::default())
}

fn sent<'a>(requests: &'a [RecordedRequest], operation: &str) -> Vec<&'a RecordedRequest> {
    requests.iter().filter(|r| r.body.contains(operation)).collect()
}

#[test]
fn a_linear_issue_without_the_label_on_its_team_gets_it_created_there_then_moves_to_the_first_completed_state() {
    let other_team = serde_json::json!([{ "id": "lbl-eng", "team": { "id": "team-eng" } }]);
    let linear = linear_mock(team_states(&["Done", "Shipped"]), other_team, label_created()).expect("linear mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let issue = IssueId::Linear("OPS-7".to_owned());

    let (ledger, _) = resolve_claimed(&linear_tracker(&linear), &repo, &issue).expect("resolve");

    let requests = linear.requests();
    let [create] = sent(&requests, "issueLabelCreate")[..] else { panic!("one label create: {requests:?}") };
    assert_eq!(
        json_body(create)["variables"]["input"],
        serde_json::json!({
            "name": "duplicate",
            "color": "#cfd3d7",
            "description": "Issue was already solved on the default branch and closed without new work.",
            "teamId": "team-ops"
        })
    );
    let [update] = sent(&requests, "issueUpdate")[..] else { panic!("one update: {requests:?}") };
    assert_eq!(
        json_body(update)["variables"],
        serde_json::json!({ "id": "uuid-ops-7", "input": { "stateId": "st-done", "addedLabelIds": ["lbl-new"] } })
    );
    let comment = requests.iter().position(|r| r.body.contains("commentCreate")).expect("comment");
    let closed = requests.iter().position(|r| r.body.contains("issueUpdate")).expect("update");
    assert!(comment < closed, "the comment goes before the close: {requests:?}");
    assert_eq!(json_body(&requests[comment])["variables"]["body"], COMMENT);
    assert!(ledger.resolution_on_branch(&repo, "egregore/issue-21", TrackerKind::Linear).expect("ledger").is_some());
}

#[test]
fn a_linear_workspace_label_is_reused_without_creating_one() {
    let workspace = serde_json::json!([{ "id": "lbl-workspace", "team": null }]);
    let linear = linear_mock(team_states(&["Done", "Shipped"]), workspace, label_created()).expect("linear mock");
    let repo = RepoId::parse("acme/app").expect("repo");

    resolve_claimed(&linear_tracker(&linear), &repo, &IssueId::Linear("OPS-7".to_owned())).expect("resolve");

    let requests = linear.requests();
    assert!(sent(&requests, "issueLabelCreate").is_empty(), "{requests:?}");
    let [update] = sent(&requests, "issueUpdate")[..] else { panic!("one update: {requests:?}") };
    assert_eq!(json_body(update)["variables"]["input"]["addedLabelIds"], serde_json::json!(["lbl-workspace"]));
}

#[test]
fn a_linear_team_without_a_completed_state_is_refused_before_anything_is_written() {
    let linear = linear_mock(team_states(&[]), serde_json::json!([]), label_created()).expect("linear mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let issue = IssueId::Linear("OPS-7".to_owned());
    let ledger = ledger_with_claim(&repo, &issue).expect("ledger");
    let logs = TempRepo::new("resolve-linear-refused").expect("log dir");
    let log = daemon_log_in(&logs.path).expect("daemon log");
    let tracker = linear_tracker(&linear);
    let desk = ResolveDesk { tracker: &tracker, ledger: &ledger, log: &log };

    let error = desk.resolve(&repo, &issue, "ops-7", COMMENT).expect_err("no completed state");

    assert!(error.to_string().contains("Linear team OPS has no completed state"), "{error}");
    let requests = linear.requests();
    for write in ["commentCreate", "issueLabelCreate", "issueUpdate"] {
        assert!(sent(&requests, write).is_empty(), "{write} sent: {requests:?}");
    }
    assert_eq!(ledger.resolution_on_branch(&repo, "ops-7", TrackerKind::Linear).expect("ledger"), None);
}

#[test]
fn a_label_linear_refuses_to_create_leaves_no_comment_on_the_issue() {
    let refused = serde_json::json!({ "success": false, "issueLabel": null });
    let linear = linear_mock(team_states(&["Done"]), serde_json::json!([]), refused).expect("linear mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let issue = IssueId::Linear("OPS-7".to_owned());
    let ledger = ledger_with_claim(&repo, &issue).expect("ledger");
    let logs = TempRepo::new("resolve-linear-label-refused").expect("log dir");
    let log = daemon_log_in(&logs.path).expect("daemon log");
    let tracker = linear_tracker(&linear);
    let desk = ResolveDesk { tracker: &tracker, ledger: &ledger, log: &log };

    let error = desk.resolve(&repo, &issue, "ops-7", COMMENT).expect_err("label refused");

    assert!(error.to_string().contains("Linear refused creating label `duplicate` on team OPS"), "{error}");
    let requests = linear.requests();
    assert!(sent(&requests, "commentCreate").is_empty(), "a retry would post the comment again: {requests:?}");
    assert!(sent(&requests, "issueUpdate").is_empty(), "{requests:?}");
}

#[test]
fn an_unclaimed_issue_or_an_empty_comment_is_refused_before_the_tracker_is_touched() {
    let github = MockServer::github(|_req| (500, "{}".to_owned())).expect("github mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let tracker =
        GitHubAdapter::with_urls(repo.clone(), &github.base_url, format!("{}/graphql", github.base_url), "tok");
    let claimed = IssueId::GitHub(21);
    let ledger = ledger_with_claim(&repo, &claimed).expect("ledger");
    let logs = TempRepo::new("resolve-refused").expect("log dir");
    let log = daemon_log_in(&logs.path).expect("daemon log");
    let desk = ResolveDesk { tracker: &tracker, ledger: &ledger, log: &log };

    let unclaimed = desk.resolve(&repo, &IssueId::GitHub(22), "egregore/issue-22", COMMENT).expect_err("no claim");
    let empty = desk.resolve(&repo, &claimed, "egregore/issue-21", " \n").expect_err("empty comment");

    assert!(unclaimed.to_string().contains("has no claim in this ledger"), "{unclaimed}");
    assert!(empty.to_string().contains("the comment is empty"), "{empty}");
    assert!(github.requests().is_empty());
    assert_eq!(ledger.resolution_on_branch(&repo, "egregore/issue-21", TrackerKind::GitHub).expect("ledger"), None);
}

/// A work repository whose `main` is pushed to a bare origin, so worktrees branch from `origin/main`.
fn pushed_repo(prefix: &str) -> std::io::Result<(TempRepo, TempRepo)> {
    let origin = TempRepo::new(&format!("{prefix}-origin"))?;
    origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
    let work = TempRepo::new(prefix)?;
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
    work.init_git_with_base("main")?;
    work.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
    work.git(&["push", "--quiet", "-u", "origin", "main"])?;
    Ok((origin, work))
}

fn commit_in(work: &TempRepo, worktree: &Path) -> std::io::Result<String> {
    work.git(&["-C", &worktree.display().to_string(), "commit", "--quiet", "--allow-empty", "-m", "wip"])
}

#[test]
fn a_fresh_worktree_has_no_commits_beyond_the_default_branch_until_one_is_made() {
    let (_origin, work) = pushed_repo("ahead").expect("repo");
    let worktree = LocalWorktreeManager.open_or_reuse(&work.path, "main", "issue-5", "egregore/issue-5").expect("wt");

    let fresh = LocalWorktreeManager.has_commits_beyond(&worktree, "origin/main").expect("fresh");
    commit_in(&work, &worktree).expect("commit");
    let after_commit = LocalWorktreeManager.has_commits_beyond(&worktree, "origin/main").expect("after commit");

    assert!(!fresh);
    assert!(after_commit);
}

/// Fake `hc`: lists the terminals in `terminals.json`, and killing a terminal drops the list.
const FAKE_HC: &str = r#"#!/usr/bin/env sh
set -eu
dir=$(dirname "$0")
cmd=$1
shift
case "$cmd" in
  ls) if [ -f "$dir/terminals.json" ]; then cat "$dir/terminals.json"; else echo '{"terminals":[]}'; fi ;;
  get) printf '{"address":"%s","status":{"state":"idle"},"labels":{}}\n' "$2" ;;
  kill) echo "kill $1" >> "$dir/hc_closed"; rm -f "$dir/terminals.json" ;;
  rm) echo "rm $1" >> "$dir/hc_closed" ;;
esac
"#;

/// GitHub mock for `acme/app` where issue #21 is open and in progress until a PATCH closes it.
fn github_closing_issue_21(closed: Arc<AtomicBool>) -> std::io::Result<MockServer> {
    MockServer::github(move |req| {
        let is_closed = closed.load(Ordering::SeqCst);
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=100") => (
                200,
                serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
            ),
            ("GET", p) if p.contains("/pulls?") || p.contains("/issues/comments?") => (200, "[]".to_owned()),
            ("GET", p) if p.contains("/issues?state=closed") => (200, "[]".to_owned()),
            ("POST", "/repos/acme/app/issues/21/comments" | "/repos/acme/app/issues/21/labels") => {
                (201, "{}".to_owned())
            }
            ("PATCH", "/repos/acme/app/issues/21") => {
                closed.store(true, Ordering::SeqCst);
                (200, "{}".to_owned())
            }
            ("POST", "/graphql") if req.body.contains("pullRequests(") => (
                200,
                serde_json::json!({ "data": { "repository": { "pullRequests": { "pageInfo": { "hasNextPage": false }, "nodes": [] } } } }).to_string(),
            ),
            ("POST", "/graphql") => {
                let nodes = if is_closed {
                    serde_json::json!([])
                } else {
                    serde_json::json!([{
                        "number": 21,
                        "title": "Add a flag",
                        "createdAt": "2026-12-02T00:00:00Z",
                        "issueType": { "name": "Feature" },
                        "status": { "name": "In progress" },
                        "labels": { "nodes": [] },
                        "blockedBy": { "nodes": [] }
                    }])
                };
                (200, serde_json::json!({ "data": { "search": { "pageInfo": { "hasNextPage": false }, "nodes": nodes } } }).to_string())
            }
            _ => (404, "{}".to_owned()),
        }
    })
}

/// Daemon config managing `acme/app` in `work` with one Claude harness slot.
fn daemon_config(work: &TempRepo) -> egregore_factory_rules::error::Result<DaemonConfig> {
    DaemonConfig::parse(&format!(
        "[projects.\"acme/app\"]\npath = \"{}\"\n\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"claude-opus\"\ndefault_effort = \"high\"\n",
        work.path.display()
    ))
}

/// Herdr adapter driving the fake `hc` installed in `work`.
fn fake_herdr(work: &TempRepo) -> HerdrAdapter {
    support::fake_hc_launcher(&work.path.join("fake_hc.sh"))
}

/// GitHub mock for `acme/app` with no open issues, where only branch `egregore/issue-32` has a pull request, merged.
fn github_with_merged_issue_32() -> std::io::Result<MockServer> {
    MockServer::github(|req| {
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=100") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        ("GET", p) if p.contains("/pulls?head=") && p.contains("issue-32") => {
            (200, serde_json::json!([{ "number": 32, "state": "closed", "merged_at": "2026-12-08T00:00:00Z", "merge_commit_sha": "merge-32", "base": { "ref": "main" } }]).to_string())
        }
        ("GET", p) if p.contains("/pulls?") || p.contains("/issues/comments?") || p.contains("/issues?state=closed") => {
            (200, "[]".to_owned())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => (
            200,
            serde_json::json!({ "data": { "repository": { "pullRequests": { "pageInfo": { "hasNextPage": false }, "nodes": [] } } } }).to_string(),
        ),
        ("POST", "/graphql") => {
            (200, serde_json::json!({ "data": { "search": { "pageInfo": { "hasNextPage": false }, "nodes": [] } } }).to_string())
        }
        _ => (404, "{}".to_owned()),
    }
    })
}

#[test]
fn a_failed_comparison_with_the_default_branch_keeps_the_resolved_worktree_and_still_cleans_the_rest() {
    let (_origin, work) = pushed_repo("resolve-unknown-base").expect("repo");
    create_executable_script(&work.path, "fake_hc.sh", FAKE_HC).expect("fake hc");
    let resolved =
        LocalWorktreeManager.open_or_reuse(&work.path, "main", "issue-31", "egregore/issue-31").expect("wt 31");
    let merged =
        LocalWorktreeManager.open_or_reuse(&work.path, "main", "issue-32", "egregore/issue-32").expect("wt 32");
    work.git(&["update-ref", "-d", "refs/remotes/origin/main"]).expect("forget origin/main");
    let github = github_with_merged_issue_32().expect("github mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &github.base_url, format!("{}/graphql", github.base_url), "tok");
    let daemon_cfg = daemon_config(&work).expect("daemon cfg");
    let projects = [ProjectHandle {
        repo: repo.clone(),
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path).expect("cfg"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let launcher = fake_herdr(&work);
    let ledger = ledger_with_claim(&repo, &IssueId::GitHub(31)).expect("ledger");
    let resolution = Resolution {
        repo: repo.clone(),
        issue: IssueId::GitHub(31),
        episode: 0,
        branch: "egregore/issue-31".to_owned(),
    };
    ledger.record_resolution(&resolution).expect("resolution");
    let log = daemon_log_in(&work.path).expect("daemon log");
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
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

    let summary = run_pass(&daemon_cfg, &projects, &deps, 14, 1_700_000_000, &PassContext::default())
        .expect("the pass survives the failure");

    assert_eq!(summary.cleaned_worktrees, std::slice::from_ref(&merged));
    assert!(resolved.exists(), "an unknown comparison keeps the resolved worktree");
    let logged = logged_messages(&work.path).expect("daemon log").join("\n");
    assert!(logged.contains("compare worktree with the default branch"), "{logged}");
}

#[test]
fn a_resolved_issue_leaves_status_and_its_clean_worktree_goes_while_work_or_a_reopened_claim_keeps_a_worktree() {
    let (_origin, work) = pushed_repo("resolve-flow").expect("repo");
    create_executable_script(&work.path, "fake_hc.sh", FAKE_HC).expect("fake hc");
    let worktree = LocalWorktreeManager.open_or_reuse(&work.path, "main", "issue-21", "egregore/issue-21").expect("wt");
    let with_work =
        LocalWorktreeManager.open_or_reuse(&work.path, "main", "issue-22", "egregore/issue-22").expect("wt 22");
    commit_in(&work, &with_work).expect("commit on issue-22");
    let reclaimed =
        LocalWorktreeManager.open_or_reuse(&work.path, "main", "issue-23", "egregore/issue-23").expect("wt 23");
    work.write(
        "terminals.json",
        &serde_json::json!({ "terminals": [{
            "address": "t-impl",
            "name": "impl",
            "cwd": worktree,
            "status": "idle",
            "labels": {
                "egregore.repo": "acme/app",
                "egregore.issue": "#21",
                "egregore.stage": "implement",
                "egregore.harness": "claude"
            }
        }] })
        .to_string(),
    )
    .expect("terminals");

    let closed = Arc::new(AtomicBool::new(false));
    let github = github_closing_issue_21(Arc::clone(&closed)).expect("github mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &github.base_url, format!("{}/graphql", github.base_url), "tok");
    let daemon_cfg = daemon_config(&work).expect("daemon cfg");
    let projects = [ProjectHandle {
        repo: repo.clone(),
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path).expect("cfg"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let launcher = fake_herdr(&work);
    let ledger = SqliteLedger::open(&work.path.join("ledger.db")).expect("ledger");
    record_claim(&ledger, &repo, &IssueId::GitHub(21)).expect("claim 21");
    for number in [22, 23] {
        record_claim(&ledger, &repo, &IssueId::GitHub(number)).expect("first claim");
        ledger
            .record_resolution(&Resolution {
                repo: repo.clone(),
                issue: IssueId::GitHub(number),
                episode: 0,
                branch: format!("egregore/issue-{number}"),
            })
            .expect("resolved in the first claim");
    }
    // The maintainer reopened #23 and the daemon claimed it again, so its fresh worktree belongs to a new agent.
    let second_claim = EffectKey {
        kind: EffectKind::Claim,
        subject: issue_subject(&repo, &IssueId::GitHub(23)),
        event: "episode 1".to_owned(),
    };
    ledger.record_effect(&second_claim, 1_700_000_100).expect("second claim of 23");
    let log = daemon_log_in(&work.path).expect("daemon log");
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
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
    let status_mentions_21 = || {
        let status = collect_status(&daemon_cfg, &projects, &deps, 14, 1_700_000_000).expect("status");
        status.lines().into_iter().filter(|line| line.contains("#21")).collect::<Vec<_>>()
    };
    assert!(!status_mentions_21().is_empty(), "status lists the claimed issue before it is resolved");

    let cli_logs = TempRepo::new("resolve-flow-cli").expect("cli log dir");
    let cli_log = daemon_log_in(&cli_logs.path).expect("cli log");
    ResolveDesk { tracker: &adapter, ledger: &ledger, log: &cli_log }
        .resolve(&repo, &IssueId::GitHub(21), "egregore/issue-21", COMMENT)
        .expect("resolve");
    let summary =
        run_pass(&daemon_cfg, &projects, &deps, 14, 1_700_000_000, &PassContext::default()).expect("run pass");

    assert_eq!(summary.cleaned_worktrees, std::slice::from_ref(&worktree));
    assert!(!worktree.exists());
    assert!(work.git(&["show-ref", "--verify", "refs/heads/egregore/issue-21"]).is_err(), "branch deleted");
    assert!(with_work.exists(), "a resolved branch with commits stays");
    assert!(reclaimed.exists(), "a resolution from an earlier claim episode removes nothing");
    let hc_closed = std::fs::read_to_string(work.path.join("hc_closed")).expect("closed terminals");
    assert_eq!(hc_closed, "kill t-impl\nrm t-impl\n");
    let logged = logged_messages(&work.path).expect("daemon log").join("\n");
    assert!(logged.contains("#21/impl outcome: already solved [app]"), "{logged}");
    assert!(logged.contains("egregore/issue-21 worktree: removed (already solved) [app]"), "{logged}");
    let requests = github.requests();
    assert!(!requests.iter().any(|r| r.method == "DELETE"), "closing set Done, so no label is released");
    assert_eq!(support::github_status_moves(&requests), [], "closing set Done, so no status is written");
    assert_eq!(status_mentions_21(), Vec::<String>::new());
}

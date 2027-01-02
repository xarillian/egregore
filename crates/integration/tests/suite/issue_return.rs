//! The daemon moves an issue to the backlog when the pull request closing it closes without merging, and moves it back
//! to in progress when that pull request reopens. Each move happens once per event, across restarts too. On GitHub it
//! also moves an issue to In review while its pull request is open.

use crate::support;
use std::sync::{Arc, Mutex};

use crate::support::TestResult;
use crate::support::{
    ClassifierSet, MockServer, RecordedRequest, TempRepo, create_executable_script, daemon_log_in, logged_messages,
};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::reconciler::{DEFAULT_RECONCILERS, IssueReturn, Reconciler};
use egregore_factory_rules::ports::{CodeForge, IssueId, IssueTracker, MirrorStore, ProjectMirrorState, RepoId};
use egregore_factory_workflows::daemon::{DaemonDeps, PassContext, PassSummary, ProjectHandle, run_pass};
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

/// 2026-12-07T00:00:00Z, the closed pull request cursor a previous pass left.
const CURSOR: u64 = 1_796_601_600;
/// 2026-12-07T00:05:00Z, when pull request 74 closed.
const CLOSED_AT: &str = "2026-12-07T00:05:00Z";
const NOW: u64 = CURSOR + 600;

const IN_PROGRESS: &str = "egregore:in-progress";
const UNDER_SPECIFIED: &str = "egregore:under-specified";
const TRIAGE: &str = "egregore:triage";

const GITHUB_RETURNED_LINE: &str = "#53 stage: Backlog (PR 74 closed without merging) [app]";
const GITHUB_RECLAIMED_LINE: &str = "#53 stage: In progress (PR 74 reopened) [app]";
const GITHUB_REVIEW_LINE: &str = "#53 stage: In review (PR 74 waits for review) [app]";
const GITLAB_RETURNED_LINE: &str = "#53 stage: egregore:under-specified (PR 74 closed without merging) [app]";
const GITLAB_RECLAIMED_LINE: &str = "#53 stage: egregore:in-progress (PR 74 reopened) [app]";

/// GitHub's status ids for the double's repository.
const STATUSES: [(&str, &str); 5] = [
    ("S_backlog", "Backlog"),
    ("S_todo", "Todo"),
    ("S_progress", "In progress"),
    ("S_review", "In review"),
    ("S_done", "Done"),
];

#[derive(Clone, Copy)]
enum Forge {
    GitHub,
    GitLab,
}

/// How the forge lists pull request 74, which closes issue 53.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Listing {
    ClosedUnmerged,
    Open,
    Absent,
}

/// What the forge double serves: issue 53's GitHub status and labels, and pull request 74's listing.
struct Scene {
    status: &'static str,
    labels: Vec<&'static str>,
    pull_request: Listing,
}

/// A stage change the forge double received for issue 53.
#[derive(Debug, PartialEq, Eq)]
enum StageCall {
    Status(String),
    Labels(serde_json::Value),
}

struct Factory {
    work: TempRepo,
    _origin: TempRepo,
    server: MockServer,
    scene: Arc<Mutex<Scene>>,
    forge: Forge,
    swarm: egregore_swarm_core::InMemorySwarmState,
    mirrors: egregore_factory_workflows::daemon::InMemoryMirrorStore,
}

impl Factory {
    fn new(prefix: &str, forge: Forge) -> TestResult<Self> {
        let scene = Arc::new(Mutex::new(Scene {
            status: "In progress",
            labels: vec![IN_PROGRESS],
            pull_request: Listing::ClosedUnmerged,
        }));
        let served = Arc::clone(&scene);
        let server = match forge {
            Forge::GitHub => MockServer::github(move |req| github(req, &served))?,
            Forge::GitLab => MockServer::start(move |req| gitlab(req, &served))?,
        };
        let (origin, work) = setup_repo(prefix, forge)?;
        let factory = Self {
            work,
            _origin: origin,
            server,
            scene,
            forge,
            swarm: egregore_swarm_core::InMemorySwarmState::new(),
            mirrors: egregore_factory_workflows::daemon::InMemoryMirrorStore::new(),
        };
        factory.rewind_cursor()?;
        Ok(factory)
    }

    fn serve(&self, status: &'static str, labels: &[&'static str], pull_request: Listing) -> TestResult {
        let mut scene = self.scene.lock().map_err(|err| err.to_string())?;
        *scene = Scene { status, labels: labels.to_vec(), pull_request };
        Ok(())
    }

    /// Sets the closed pull request cursor before the close, as a pass left it. Rewinding after a pass lists the close
    /// again, as a daemon that crashed before committing its cursor would.
    fn rewind_cursor(&self) -> TestResult {
        let state = ProjectMirrorState {
            comments_cursor: None,
            closed_prs_cursor: Some(CURSOR),
            observed_prs: Vec::new(),
            watched: None,
        };
        self.mirrors.save_project_mirror(&RepoId::parse("acme/app")?, &state)?;
        Ok(())
    }

    /// Runs one pass with `reconcilers` against a ledger opened afresh, as a restarted daemon would, and returns the
    /// stage changes the pass made.
    fn pass(&self, reconcilers: &[&dyn Reconciler]) -> TestResult<(PassSummary, Vec<StageCall>)> {
        let before = self.server.requests().len();
        let config = DaemonConfig::parse(&format!(
            "[projects.\"acme/app\"]\npath = \"{}\"\n\n\
             [harnesses.claude]\ndaytime_slots = 2\nnighttime_slots = 2\n\
             default_model = \"sonnet\"\ndefault_effort = \"high\"\n",
            self.work.path.display()
        ))?;
        let repo = RepoId::parse("acme/app")?;
        let base = &self.server.base_url;
        let github = GitHubAdapter::with_urls(repo.clone(), base, format!("{base}/graphql"), "tok");
        let gitlab = GitLabAdapter::with_api_base(repo.clone(), format!("{base}/api/v4"), "glpat");
        let (tracker, forge): (&dyn IssueTracker, &dyn CodeForge) = match self.forge {
            Forge::GitHub => (&github, &github),
            Forge::GitLab => (&gitlab, &gitlab),
        };
        let projects = [ProjectHandle {
            repo,
            path: self.work.path.clone(),
            config: ProjectConfig::load_from_repo(&self.work.path)?,
            tracker,
            forge,
        }];
        let launcher = support::fake_hc_launcher(&self.work.path.join("fake_hc.sh"));
        let ledger = self.ledger()?;
        let log = daemon_log_in(&self.work.path)?;
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger: &ledger,
            runtime_state: &self.swarm,
            mirrors: &self.mirrors,
            specs: support::spec_store::empty_specs(),
            board: support::spec_store::empty_specs(),
            log: &log,
            decision_model: &|_| Ok(None),
            review: None,
            archons: None,
            machine_templates: None,
        };
        let summary =
            run_pass(&config, &projects, &deps, 14, NOW, &PassContext { reconcilers, ..PassContext::default() })?;
        let calls = self.server.requests().iter().skip(before).filter_map(stage_call).collect();
        Ok((summary, calls))
    }

    fn ledger(&self) -> TestResult<SqliteLedger> {
        Ok(SqliteLedger::open(&self.work.path.join("egregore.db"))?)
    }

    fn log_messages(&self) -> TestResult<Vec<String>> {
        Ok(logged_messages(&self.work.path)?)
    }
}

fn setup_repo(prefix: &str, forge: Forge) -> TestResult<(TempRepo, TempRepo)> {
    let origin = TempRepo::new(&format!("{prefix}-origin"))?;
    origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
    let work = TempRepo::new(prefix)?;
    support::write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
    if matches!(forge, Forge::GitLab) {
        work.write(
            ".agents/egregore.toml",
            "default_branch = \"main\"\n\n[forge]\nkind = \"gitlab\"\n\n[tracker]\nkind = \"gitlab\"\n",
        )?;
    }
    work.write("README.md", "ok\n")?;
    work.init_git_with_base("main")?;
    work.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
    work.git(&["push", "--quiet", "-u", "origin", "main"])?;
    create_executable_script(
        &work.path,
        "fake_hc.sh",
        r#"#!/usr/bin/env sh
set -eu
case "$1" in
  ls) echo '{"terminals":[]}' ;;
  run) printf '%s\n' "$@" >> "$(dirname "$0")/hc_runs" ;;
  get) echo '{"address":"t10","parent":null,"status":{"state":"working","msg":"active"},"labels":{}}' ;;
  kill|rm) exit 0 ;;
esac
"#,
    )?;
    Ok((origin, work))
}

fn stage_call(req: &RecordedRequest) -> Option<StageCall> {
    let body = serde_json::from_str::<serde_json::Value>(&req.body).unwrap_or(serde_json::Value::Null);
    match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/graphql") if req.body.contains("setIssueStatus") => {
            let id = body["variables"]["statusId"].as_str()?;
            STATUSES
                .iter()
                .find(|(status_id, _)| *status_id == id)
                .map(|(_, name)| StageCall::Status((*name).to_owned()))
        }
        ("PUT", "/api/v4/projects/acme%2Fapp/issues/53") => Some(StageCall::Labels(body)),
        _ => None,
    }
}

fn github(req: &RecordedRequest, scene: &Mutex<Scene>) -> (u16, String) {
    let Ok(scene) = scene.lock() else {
        return (500, "{}".to_owned());
    };
    let labels: Vec<_> = scene.labels.iter().map(|name| serde_json::json!({ "name": name })).collect();
    let issue = serde_json::json!({
        "id": "I_53",
        "number": 53,
        "title": "Add the flag",
        "body": "Add it.",
        "createdAt": "2026-12-02T00:00:00Z",
        "status": { "name": scene.status },
        "labels": { "nodes": labels },
        "blockedBy": { "nodes": [] },
        "comments": { "nodes": [] }
    });
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=100") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-06T00:00:00Z" }] })
                .to_string(),
        ),
        ("GET", p) if p.starts_with("/repos/acme/app/pulls?state=closed") => {
            let closed = (scene.pull_request == Listing::ClosedUnmerged).then(|| {
                serde_json::json!({
                    "number": 74,
                    "title": "Add the flag",
                    "head": { "ref": "feature/flag" },
                    "base": { "ref": "main" },
                    "labels": [],
                    "merged_at": null,
                    "closed_at": CLOSED_AT,
                    "body": "Adds the flag.\n\nCloses #53"
                })
            });
            (200, serde_json::Value::from(closed.into_iter().collect::<Vec<_>>()).to_string())
        }
        ("GET", p) if p.contains("/pulls?head=") || p.contains("/issues?state=closed") => (200, "[]".to_owned()),
        ("POST", "/graphql") if req.body.contains("setIssueStatus") => {
            (200, serde_json::json!({ "data": { "setIssueStatus": { "clientMutationId": null } } }).to_string())
        }
        ("POST", "/graphql") if req.body.contains("planningStatuses") => {
            let nodes: Vec<_> = STATUSES.iter().map(|(id, name)| serde_json::json!({ "id": id, "name": name })).collect();
            (200, serde_json::json!({ "data": { "repository": { "planningStatuses": { "nodes": nodes } } } }).to_string())
        }
        ("POST", "/graphql") if req.body.contains("search(") => {
            // The search excludes Backlog, as `-status:Backlog` does on GitHub.
            let nodes: Vec<_> = (scene.status != "Backlog").then_some(issue).into_iter().collect();
            (200, serde_json::json!({ "data": { "search": { "pageInfo": { "hasNextPage": false }, "nodes": nodes } } }).to_string())
        }
        ("POST", "/graphql") if req.body.contains("issue(number:") => {
            (200, serde_json::json!({ "data": { "repository": { "issue": issue } } }).to_string())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            let open = (scene.pull_request == Listing::Open).then(|| {
                serde_json::json!({
                    "number": 74,
                    "title": "Add the flag",
                    "body": "Adds the flag.\n\nCloses #53",
                    "headRefOid": "sha-74",
                    "isCrossRepository": false,
                    "headRefName": "feature/flag",
                    "baseRefName": "main",
                    "labels": { "nodes": [] },
                    "commits": { "nodes": [] }
                })
            });
            let nodes: Vec<_> = open.into_iter().collect();
            (200, serde_json::json!({ "data": { "repository": { "pullRequests": { "pageInfo": { "hasNextPage": false }, "nodes": nodes } } } }).to_string())
        }
        ("GET", "/repos/acme/app/issues/53") => {
            (200, serde_json::json!({ "number": 53, "state": "open" }).to_string())
        }
        ("DELETE", p) if p.starts_with("/repos/acme/app/issues/53/labels/") => (404, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    }
}

fn gitlab(req: &RecordedRequest, scene: &Mutex<Scene>) -> (u16, String) {
    let Ok(scene) = scene.lock() else {
        return (500, "{}".to_owned());
    };
    let project = "/api/v4/projects/acme%2Fapp";
    let Some(path) = req.path.strip_prefix(project) else {
        return (404, "{}".to_owned());
    };
    match (req.method.as_str(), path) {
        ("GET", p) if p.starts_with("/pipelines?") => (
            200,
            serde_json::json!([{ "id": 1, "status": "success", "web_url": "https://gitlab.example/p/1", "created_at": "2026-12-06T00:00:00Z" }]).to_string(),
        ),
        ("GET", p) if p.starts_with("/issues?state=opened&labels=") => {
            let carries = scene.labels.iter().any(|name| p.contains(&name.replace(':', "%3A")));
            let issue = carries.then(|| {
                serde_json::json!({
                    "iid": 53,
                    "title": "Add the flag",
                    "description": null,
                    "labels": scene.labels,
                    "issue_type": "issue",
                    "created_at": "2026-12-02T00:00:00Z"
                })
            });
            (200, serde_json::Value::from(issue.into_iter().collect::<Vec<_>>()).to_string())
        }
        ("GET", "/merge_requests?state=opened&with_merge_status_recheck=true&per_page=100&page=1") => {
            let open = (scene.pull_request == Listing::Open).then(|| {
                serde_json::json!({
                    "iid": 74,
                    "title": "Add the flag",
                    "sha": "sha-74",
                    "source_branch": "feature/flag",
                    "source_project_id": 1,
                    "target_project_id": 1,
                    "target_branch": "main",
                    "labels": [],
                    "description": "Adds the flag.\n\nCloses #53"
                })
            });
            (200, serde_json::Value::from(open.into_iter().collect::<Vec<_>>()).to_string())
        }
        ("GET", p) if p.starts_with("/merge_requests?state=all&updated_after=") => {
            let closed = (scene.pull_request == Listing::ClosedUnmerged).then(|| {
                serde_json::json!({
                    "iid": 74,
                    "title": "Add the flag",
                    "state": "closed",
                    "source_branch": "feature/flag",
                    "source_project_id": 1,
                    "target_project_id": 1,
                    "target_branch": "main",
                    "labels": [],
                    "merged_at": null,
                    "closed_at": CLOSED_AT,
                    "description": "Adds the flag.\n\nCloses #53"
                })
            });
            (200, serde_json::Value::from(closed.into_iter().collect::<Vec<_>>()).to_string())
        }
        ("GET", p)
            if p.starts_with("/issues?state=closed")
                || p.contains("/statuses")
                || p.ends_with("/links")
                || p.contains("/resource_label_events") =>
        {
            (200, "[]".to_owned())
        }
        ("GET", "/issues/53") => (
            200,
            serde_json::json!({
                "iid": 53,
                "title": "Add the flag",
                "description": null,
                "labels": scene.labels,
                "issue_type": "issue",
                "created_at": "2026-12-02T00:00:00Z"
            })
            .to_string(),
        ),
        ("PUT", "/issues/53") => (200, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    }
}

fn status(name: &str) -> StageCall {
    StageCall::Status(name.to_owned())
}

fn gitlab_moved(removed: &str, added: &str) -> StageCall {
    StageCall::Labels(serde_json::json!({ "add_labels": added, "remove_labels": removed }))
}

fn issue_53(id: IssueId) -> TestResult<Vec<(RepoId, IssueId)>> {
    Ok(vec![(RepoId::parse("acme/app")?, id)])
}

#[test]
fn github_moves_an_issue_to_the_backlog_once_when_its_pull_request_closes_without_merging() -> TestResult {
    let factory = Factory::new("return-github", Forge::GitHub)?;

    let (summary, calls) = factory.pass(&[&IssueReturn])?;

    assert_eq!(calls, vec![status("Backlog")]);
    assert_eq!(summary.moved_issues, issue_53(IssueId::GitHub(53))?);
    assert!(factory.log_messages()?.contains(&GITHUB_RETURNED_LINE.to_owned()), "{:?}", factory.log_messages()?);

    factory.rewind_cursor()?;
    let (again, calls) = factory.pass(&[&IssueReturn])?;

    assert_eq!(calls, Vec::new(), "the restarted daemon reads the same close again and moves nothing");
    assert!(again.moved_issues.is_empty());
    Ok(())
}

#[test]
fn github_moves_an_issue_in_review_to_the_backlog_when_its_pull_request_closes_without_merging() -> TestResult {
    let factory = Factory::new("return-github-review", Forge::GitHub)?;
    factory.serve("In review", &[], Listing::ClosedUnmerged)?;

    let (_, calls) = factory.pass(&[&IssueReturn])?;

    assert_eq!(calls, vec![status("Backlog")]);
    Ok(())
}

#[test]
fn github_leaves_a_returned_issue_alone_until_the_operator_moves_it_to_todo() -> TestResult {
    let factory = Factory::new("return-github-dispatch", Forge::GitHub)?;
    factory.pass(&[&IssueReturn])?;
    factory.serve("Backlog", &[], Listing::Absent)?;
    let (waiting, untouched) = factory.pass(&DEFAULT_RECONCILERS)?;
    factory.serve("Todo", &[], Listing::Absent)?;

    let (summary, calls) = factory.pass(&DEFAULT_RECONCILERS)?;

    assert!(waiting.launched.is_empty() && untouched.is_empty(), "{waiting:?} {untouched:?}");
    let launched: Vec<_> = summary.launched.iter().map(|plan| plan.issue.issue_id.clone()).collect();
    assert_eq!(launched, vec![IssueId::GitHub(53)]);
    assert_eq!(calls, vec![status("In progress")]);
    assert!(
        factory.log_messages()?.contains(&"#53 issue triage: ready [app]".to_owned()),
        "{:?}",
        factory.log_messages()?
    );
    Ok(())
}

#[test]
fn github_reclaims_a_returned_issue_once_when_its_pull_request_reopens_and_launches_no_agent() -> TestResult {
    let factory = Factory::new("return-github-reopen", Forge::GitHub)?;
    factory.pass(&[&IssueReturn])?;
    factory.serve("Backlog", &[], Listing::Open)?;

    let (summary, calls) = factory.pass(&DEFAULT_RECONCILERS)?;

    assert_eq!(calls, vec![status("In progress")]);
    assert_eq!(summary.moved_issues, issue_53(IssueId::GitHub(53))?);
    assert!(summary.launched.is_empty(), "the reclaimed issue must not get a new agent: {:?}", summary.launched);
    assert!(factory.log_messages()?.contains(&GITHUB_RECLAIMED_LINE.to_owned()), "{:?}", factory.log_messages()?);

    let (_, calls) = factory.pass(&[&IssueReturn])?;

    assert_eq!(calls, Vec::new(), "the same reopen moves the issue only once");
    Ok(())
}

#[test]
fn github_moves_an_issue_in_progress_to_in_review_while_its_pull_request_is_open() -> TestResult {
    let factory = Factory::new("return-github-in-review", Forge::GitHub)?;
    factory.serve("In progress", &[], Listing::Open)?;

    let (summary, calls) = factory.pass(&[&IssueReturn])?;

    assert_eq!(calls, vec![status("In review")]);
    assert_eq!(summary.moved_issues, issue_53(IssueId::GitHub(53))?);
    assert!(factory.log_messages()?.contains(&GITHUB_REVIEW_LINE.to_owned()), "{:?}", factory.log_messages()?);
    Ok(())
}

#[test]
fn gitlab_returns_an_issue_once_when_its_merge_request_closes_without_merging() -> TestResult {
    let factory = Factory::new("return-gitlab", Forge::GitLab)?;

    let (summary, calls) = factory.pass(&[&IssueReturn])?;

    assert_eq!(calls, vec![gitlab_moved(IN_PROGRESS, UNDER_SPECIFIED)]);
    assert_eq!(summary.moved_issues, issue_53(IssueId::GitLab(53))?);
    assert!(factory.log_messages()?.contains(&GITLAB_RETURNED_LINE.to_owned()), "{:?}", factory.log_messages()?);

    factory.rewind_cursor()?;
    let (_, calls) = factory.pass(&[&IssueReturn])?;

    assert_eq!(calls, Vec::new());
    Ok(())
}

#[test]
fn gitlab_takes_every_stage_label_off_a_returned_issue() -> TestResult {
    let factory = Factory::new("return-gitlab-triage", Forge::GitLab)?;
    factory.serve("", &[TRIAGE, IN_PROGRESS], Listing::ClosedUnmerged)?;

    let (_, calls) = factory.pass(&[&IssueReturn])?;

    assert_eq!(calls, vec![gitlab_moved("egregore:triage,egregore:in-progress", UNDER_SPECIFIED)]);
    Ok(())
}

#[test]
fn gitlab_reclaims_a_returned_issue_once_when_its_merge_request_reopens() -> TestResult {
    let factory = Factory::new("return-gitlab-reopen", Forge::GitLab)?;
    factory.pass(&[&IssueReturn])?;
    factory.serve("", &[UNDER_SPECIFIED], Listing::Open)?;

    let (_, calls) = factory.pass(&[&IssueReturn])?;

    assert_eq!(calls, vec![gitlab_moved(UNDER_SPECIFIED, IN_PROGRESS)]);
    assert!(factory.log_messages()?.contains(&GITLAB_RECLAIMED_LINE.to_owned()), "{:?}", factory.log_messages()?);

    let (_, calls) = factory.pass(&[&IssueReturn])?;

    assert_eq!(calls, Vec::new());
    Ok(())
}

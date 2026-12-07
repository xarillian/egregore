//! GitHub and GitLab report open pull requests with their head CI, review triage verdict, labels and new comments,
//! and the pull requests closed since the previous pass.

mod support;

use egregore_adapters::github::GitHubAdapter;
use egregore_adapters::gitlab::GitLabAdapter;
use egregore_domain::daemon::IssueStage;
use egregore_domain::ports::{CodeForge, CommentAuthorKind, HeadCi, IssueId, IssueTracker, RepoId, StatusVerdict};
use support::MockServer;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// 2026-12-04T12:00:00Z, the previous pass.
const SINCE: u64 = 1_796_385_600;

fn github(server: &MockServer) -> TestResult<GitHubAdapter> {
    let repo = RepoId::parse("acme/app")?;
    Ok(GitHubAdapter::with_urls(repo, &server.base_url, format!("{}/graphql", server.base_url), "tok"))
}

fn github_routes(path: &str) -> (u16, String) {
    let json = match path {
        "/repos/acme/app/pulls?state=open&per_page=50" => serde_json::json!([
            { "number": 7, "head": { "sha": "sha-7", "ref": "egregore/issue-7" }, "labels": [{ "name": "egregore:review" }] },
            { "number": 8, "head": { "sha": "sha-8", "ref": "egregore/issue-8" }, "labels": [] }
        ]),
        "/repos/acme/app/actions/runs?head_sha=sha-7&per_page=20" => serde_json::json!({ "workflow_runs": [
            { "name": "Review triage", "html_url": "https://ci.example/2", "conclusion": "failure", "created_at": "2026-12-04T11:59:00Z" },
            { "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-04T11:50:00Z" }
        ] }),
        "/repos/acme/app/actions/runs?head_sha=sha-8&per_page=20" => serde_json::json!({ "workflow_runs": [
            { "name": "CI", "html_url": "https://ci.example/3", "conclusion": "cancelled", "created_at": "2026-12-04T11:50:00Z" }
        ] }),
        "/repos/acme/app/commits/sha-7/status" => serde_json::json!({ "statuses": [
            { "context": "CI", "state": "success", "description": null },
            { "context": "Review triage", "state": "failure", "description": "Held diff" }
        ] }),
        "/repos/acme/app/commits/sha-8/status" => serde_json::json!({ "statuses": [] }),
        "/repos/acme/app/issues/comments?since=2026-12-04T12:00:00Z&per_page=100" => serde_json::json!([
            { "issue_url": "https://api.github.com/repos/acme/app/issues/7", "body": "Please rename it", "created_at": "2026-12-04T12:01:00Z", "user": { "login": "maintainer", "type": "User" } },
            { "issue_url": "https://api.github.com/repos/acme/app/issues/3", "body": "On an issue", "created_at": "2026-12-04T12:02:00Z", "user": { "login": "maintainer", "type": "User" } },
            { "issue_url": "https://api.github.com/repos/acme/app/issues/7", "body": "Triage held", "created_at": "2026-12-04T12:03:00Z", "user": { "login": "github-actions[bot]", "type": "Bot" } }
        ]),
        "/repos/acme/app/pulls?state=closed&sort=updated&direction=desc&per_page=50" => serde_json::json!([
            { "number": 5, "head": { "sha": "sha-5", "ref": "egregore/issue-5" }, "labels": [], "closed_at": "2026-12-04T12:30:00Z", "merged_at": "2026-12-04T12:30:00Z" },
            { "number": 4, "head": { "sha": "sha-4", "ref": "egregore/issue-4" }, "labels": [{ "name": "p1" }], "closed_at": "2026-12-04T12:10:00Z", "merged_at": null },
            { "number": 3, "head": { "sha": "sha-3", "ref": "egregore/issue-3" }, "labels": [], "closed_at": "2026-12-04T11:00:00Z", "merged_at": null }
        ]),
        _ => return (404, "{}".to_owned()),
    };
    (200, json.to_string())
}

#[test]
fn github_reads_each_open_pull_request_with_its_ci_triage_verdict_labels_and_new_comments() -> TestResult {
    let server = MockServer::start(|req| github_routes(&req.path))?;

    let prs = github(&server)?.list_open_pull_requests(Some(SINCE))?;

    let [reviewed, cancelled] = prs.as_slice() else {
        return Err(format!("expected two pull requests, got {prs:?}").into());
    };
    assert_eq!((reviewed.number, reviewed.head_ref.as_str()), (7, "egregore/issue-7"));
    assert_eq!(reviewed.labels, ["egregore:review"]);
    assert_eq!(reviewed.ci, HeadCi::Passed);
    assert_eq!(
        reviewed.review_triage,
        Some(StatusVerdict { state: "failure".to_owned(), description: "Held diff".to_owned() })
    );
    let comments: Vec<(&str, CommentAuthorKind)> =
        reviewed.new_comments.iter().map(|c| (c.body.as_str(), c.author_kind)).collect();
    assert_eq!(comments, [("Please rename it", CommentAuthorKind::Human), ("Triage held", CommentAuthorKind::Bot)]);
    assert_eq!(cancelled.ci, HeadCi::Other("cancelled".to_owned()));
    assert_eq!(cancelled.review_triage, None);
    assert!(cancelled.new_comments.is_empty());
    Ok(())
}

#[test]
fn github_reads_no_comments_before_the_first_pass() -> TestResult {
    let server = MockServer::start(|req| github_routes(&req.path))?;

    let prs = github(&server)?.list_open_pull_requests(None)?;

    assert!(prs.iter().all(|pr| pr.new_comments.is_empty()));
    assert!(server.requests().iter().all(|req| !req.path.contains("/issues/comments")));
    Ok(())
}

#[test]
fn github_lists_pull_requests_closed_since_the_previous_pass() -> TestResult {
    let server = MockServer::start(|req| github_routes(&req.path))?;

    let closed = github(&server)?.list_closed_pull_requests(SINCE)?;

    let seen: Vec<(u64, bool)> = closed.iter().map(|pr| (pr.number, pr.merged)).collect();
    assert_eq!(seen, [(5, true), (4, false)]);
    assert_eq!(closed[1].labels, ["p1"]);
    Ok(())
}

fn gitlab_routes(path: &str) -> (u16, String) {
    let json = match path {
        p if p.ends_with("/merge_requests?state=opened&per_page=50") => serde_json::json!([
            { "iid": 7, "sha": "sha-7", "source_branch": "egregore/issue-7", "labels": ["egregore:review"] }
        ]),
        p if p.ends_with("/pipelines?sha=sha-7&per_page=20") => serde_json::json!([
            { "status": "running", "web_url": "https://gl.example/p/2", "created_at": "2026-12-04T11:58:00Z" },
            { "status": "failed", "web_url": "https://gl.example/p/1", "created_at": "2026-12-04T11:40:00Z", "updated_at": "2026-12-04T11:45:00Z" }
        ]),
        p if p.contains("/repository/commits/sha-7/statuses?name=Review%20triage") => serde_json::json!([
            { "id": 1, "status": "failed", "description": "Held diff" },
            { "id": 2, "status": "success", "description": "Bypassed" }
        ]),
        p if p.contains("/merge_requests/7/notes?") => serde_json::json!([
            { "id": 3, "body": "Please rename it", "created_at": "2026-12-04T12:01:00Z", "system": false, "author": { "username": "maintainer", "bot": false } },
            { "id": 2, "body": "added 1 commit", "created_at": "2026-12-04T12:00:30Z", "system": true, "author": { "username": "maintainer", "bot": false } },
            { "id": 1, "body": "Earlier", "created_at": "2026-12-04T11:00:00Z", "system": false, "author": { "username": "maintainer", "bot": false } }
        ]),
        p if p.contains("/merge_requests?state=all&updated_after=2026-12-04T12%3A00%3A00Z") => serde_json::json!([
            { "iid": 5, "state": "merged", "source_branch": "egregore/issue-5", "labels": [], "merged_at": "2026-12-04T12:30:00Z", "closed_at": null },
            { "iid": 4, "state": "closed", "source_branch": "egregore/issue-4", "labels": [], "merged_at": null, "closed_at": "2026-12-04T12:10:00Z" },
            { "iid": 6, "state": "opened", "source_branch": "egregore/issue-6", "labels": [], "merged_at": null, "closed_at": null }
        ]),
        _ => return (404, "{}".to_owned()),
    };
    (200, json.to_string())
}

#[test]
fn gitlab_reads_each_open_merge_request_with_its_pipeline_triage_verdict_and_new_notes() -> TestResult {
    let server = MockServer::start(|req| gitlab_routes(&req.path))?;
    let forge = GitLabAdapter::with_api_base(RepoId::parse("acme/app")?, &server.base_url, "gl-tok");

    let prs = forge.list_open_pull_requests(Some(SINCE))?;

    let [mr] = prs.as_slice() else {
        return Err(format!("expected one merge request, got {prs:?}").into());
    };
    let HeadCi::Failed(failure) = &mr.ci else {
        return Err(format!("expected a failed pipeline, got {:?}", mr.ci).into());
    };
    assert_eq!((failure.run_url.as_str(), failure.has_newer_run), ("https://gl.example/p/1", true));
    assert_eq!(mr.review_triage.as_ref().map(|v| v.state.as_str()), Some("success"));
    let bodies: Vec<&str> = mr.new_comments.iter().map(|c| c.body.as_str()).collect();
    assert_eq!(bodies, ["Please rename it"]);
    assert_eq!(mr.labels, ["egregore:review"]);
    Ok(())
}

#[test]
fn gitlab_lists_merge_requests_closed_or_merged_since_the_previous_pass() -> TestResult {
    let server = MockServer::start(|req| gitlab_routes(&req.path))?;
    let forge = GitLabAdapter::with_api_base(RepoId::parse("acme/app")?, &server.base_url, "gl-tok");

    let closed = forge.list_closed_pull_requests(SINCE)?;

    let seen: Vec<(u64, bool)> = closed.iter().map(|pr| (pr.number, pr.merged)).collect();
    assert_eq!(seen, [(5, true), (4, false)]);
    Ok(())
}

#[test]
fn gitlab_lists_open_issues_at_every_stage_once_and_reads_blockers_only_for_ready_ones() -> TestResult {
    let server = MockServer::start(|req| {
        let issue = |iid: u64, labels: &[&str]| serde_json::json!({ "iid": iid, "title": format!("Issue {iid}"), "description": null, "labels": labels, "issue_type": "issue", "created_at": "2026-12-01T00:00:00Z" });
        let json = match req.path.as_str() {
            p if p.contains("labels=egregore%3Atriage&") => serde_json::json!([issue(1, &["egregore:triage"])]),
            p if p.contains("labels=egregore%3Aimplementation&") => {
                serde_json::json!([issue(2, &["egregore:implementation"])])
            }
            p if p.contains("labels=egregore%3Ain-progress&") => {
                serde_json::json!([issue(3, &["egregore:in-progress", "egregore:implementation"])])
            }
            p if p.contains("/issues?state=opened") => serde_json::json!([]),
            p if p.ends_with("/issues/2/links") => serde_json::json!([]),
            _ => return (404, "{}".to_owned()),
        };
        (200, json.to_string())
    })?;
    let tracker = GitLabAdapter::with_api_base(RepoId::parse("acme/app")?, &server.base_url, "gl-tok");

    let issues = tracker.list_open_issues()?;

    let stages: Vec<(IssueId, IssueStage)> = issues.into_iter().map(|issue| (issue.issue_id, issue.stage)).collect();
    assert_eq!(
        stages,
        [
            (IssueId::GitLab(1), IssueStage::Triage),
            (IssueId::GitLab(2), IssueStage::Ready),
            (IssueId::GitLab(3), IssueStage::InProgress)
        ]
    );
    let link_reads: Vec<String> =
        server.requests().into_iter().map(|req| req.path).filter(|path| path.ends_with("/links")).collect();
    assert_eq!(link_reads.len(), 1, "{link_reads:?}");
    Ok(())
}

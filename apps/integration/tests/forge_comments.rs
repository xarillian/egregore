//! The forges list new comments on the pull requests and issues the daemon watches, each with its author's write
//! access, and leave out what no agent should see.

mod support;

use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_rules::ports::{
    CodeForge, CodeLocation, CommentKind, CommentTarget, ForgeComment, RepoId, WatchedTargets,
};
use support::MockServer;

/// 2026-12-04T11:00:00Z.
const SINCE: u64 = 1_796_382_000;
const AFTER: &str = "2026-12-04T11:30:00Z";
const BEFORE: &str = "2026-12-04T10:00:00Z";

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The fields a test reads off each comment: id, kind, target, author, write access, and location.
type Seen = (u64, CommentKind, CommentTarget, String, bool, Option<CodeLocation>);

fn seen(comments: Vec<ForgeComment>) -> Vec<Seen> {
    comments.into_iter().map(|c| (c.id, c.kind, c.target, c.author, c.author_can_write, c.location)).collect()
}

fn at(path: &str, line: u64) -> Option<CodeLocation> {
    Some(CodeLocation { path: path.to_owned(), line: Some(line) })
}

fn github_conversation(id: u64, number: u64, author: Option<&str>, created_at: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "issue_url": format!("https://api.github.com/repos/acme/app/issues/{number}"),
        "html_url": format!("https://github.com/acme/app/issues/{number}#issuecomment-{id}"),
        "body": "text",
        "created_at": created_at,
        "user": author.map(|login| serde_json::json!({ "login": login }))
    })
}

fn github_server() -> std::io::Result<MockServer> {
    MockServer::start(|req| {
        let path = req.path.as_str();
        let since = "since=2026-12-04T11%3A00%3A00Z&sort=created&direction=asc&per_page=100";
        if path == format!("/repos/acme/app/issues/comments?{since}&page=1") {
            let unwatched: Vec<_> =
                (1..=100).map(|id| github_conversation(id, 99, Some("admin-user"), AFTER)).collect();
            return (200, serde_json::Value::from(unwatched).to_string());
        }
        if path == format!("/repos/acme/app/issues/comments?{since}&page=2") {
            let page = serde_json::json!([
                github_conversation(201, 30, Some("admin-user"), AFTER),
                github_conversation(202, 30, Some("admin-user"), BEFORE),
                github_conversation(203, 30, None, AFTER),
            ]);
            return (200, page.to_string());
        }
        if path == format!("/repos/acme/app/pulls/comments?{since}&page=1") {
            let inline = |id: u64, author: &str| {
                serde_json::json!({
                    "id": id,
                    "pull_request_url": "https://api.github.com/repos/acme/app/pulls/31",
                    "html_url": format!("https://github.com/acme/app/pull/31#discussion_r{id}"),
                    "body": "inline",
                    "created_at": AFTER,
                    "user": { "login": author },
                    "path": "src/old.rs",
                    "line": null,
                    "original_line": 9
                })
            };
            return (200, serde_json::json!([inline(301, "writer"), inline(302, "ghost-bot")]).to_string());
        }
        if path == "/repos/acme/app/pulls/31/reviews?per_page=100&page=1" {
            let review = |id: u64, body: &str, submitted: Option<&str>| {
                serde_json::json!({
                    "id": id,
                    "html_url": format!("https://github.com/acme/app/pull/31#pullrequestreview-{id}"),
                    "body": body,
                    "submitted_at": submitted,
                    "user": { "login": "reader" }
                })
            };
            let reviews = [
                review(401, "", Some(AFTER)),
                review(402, "Pending thoughts", None),
                review(403, "Looks off.", Some(AFTER)),
            ];
            return (200, serde_json::Value::from(reviews.to_vec()).to_string());
        }
        match path {
            "/repos/acme/app/collaborators/admin-user/permission" => (200, r#"{"permission":"admin"}"#.to_owned()),
            "/repos/acme/app/collaborators/writer/permission" => (200, r#"{"permission":"write"}"#.to_owned()),
            "/repos/acme/app/collaborators/reader/permission" => (200, r#"{"permission":"read"}"#.to_owned()),
            _ => (404, "{}".to_owned()),
        }
    })
}

#[test]
fn github_lists_watched_comments_from_every_page_with_each_authors_write_access() -> TestResult {
    let server = github_server()?;
    let forge = GitHubAdapter::with_urls(
        RepoId::parse("acme/app")?,
        &server.base_url,
        format!("{}/graphql", server.base_url),
        "tok",
    );
    let watched = WatchedTargets { pull_requests: vec![31], issues: vec![30] };

    let comments = forge.list_comments_since(SINCE, &watched)?;

    let issue = CommentTarget::Issue(30);
    let pull = CommentTarget::PullRequest(31);
    assert_eq!(
        seen(comments),
        [
            (201, CommentKind::Comment, issue, "admin-user".to_owned(), true, None),
            (301, CommentKind::Inline, pull, "writer".to_owned(), true, at("src/old.rs", 9)),
            (302, CommentKind::Inline, pull, "ghost-bot".to_owned(), false, at("src/old.rs", 9)),
            (403, CommentKind::Review, pull, "reader".to_owned(), false, None),
        ],
        "a comment from before the cursor, a deleted user, an empty review, and a pending review stay out"
    );
    let permission_reads = server.requests().iter().filter(|r| r.path.ends_with("/admin-user/permission")).count();
    assert_eq!(permission_reads, 1, "one author's access is read once per listing");
    Ok(())
}

#[test]
fn github_reads_no_pull_request_lists_when_only_issues_are_watched() -> TestResult {
    let server = github_server()?;
    let forge = GitHubAdapter::with_urls(
        RepoId::parse("acme/app")?,
        &server.base_url,
        format!("{}/graphql", server.base_url),
        "tok",
    );

    let comments = forge.list_comments_since(SINCE, &WatchedTargets { pull_requests: Vec::new(), issues: vec![30] })?;

    assert_eq!(comments.len(), 1);
    assert!(server.requests().iter().all(|r| !r.path.contains("/pulls/")), "{:?}", server.requests());
    Ok(())
}

fn gitlab_note(id: u64, kind: Option<&str>, author: u64, created_at: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "type": kind,
        "body": "note",
        "created_at": created_at,
        "system": false,
        "author": { "id": author, "username": format!("user-{author}") },
        "position": null
    })
}

fn gitlab_server() -> std::io::Result<MockServer> {
    MockServer::start(|req| match req.path.as_str() {
        "/api/v4/projects/acme%2Fapp/merge_requests/8/discussions?per_page=100&page=1" => {
            let mut removed_line = gitlab_note(501, Some("DiffNote"), 30, AFTER);
            removed_line["position"] =
                serde_json::json!({ "new_path": null, "new_line": null, "old_path": "src/gone.rs", "old_line": 5 });
            let mut system = gitlab_note(502, None, 30, AFTER);
            system["system"] = serde_json::Value::Bool(true);
            let discussions = serde_json::json!([
                { "individual_note": false, "notes": [removed_line, system] },
                { "individual_note": false, "notes": [gitlab_note(503, None, 30, BEFORE), gitlab_note(504, None, 30, AFTER)] },
            ]);
            (200, discussions.to_string())
        }
        "/api/v4/projects/acme%2Fapp/issues/3/discussions?per_page=100&page=1" => (
            200,
            serde_json::json!([
                { "individual_note": true, "notes": [gitlab_note(601, None, 20, AFTER)] },
                { "individual_note": true, "notes": [gitlab_note(602, None, 404, AFTER)] },
            ])
            .to_string(),
        ),
        "/api/v4/projects/acme%2Fapp/members/all/30" => (200, r#"{"access_level":30}"#.to_owned()),
        "/api/v4/projects/acme%2Fapp/members/all/20" => (200, r#"{"access_level":20}"#.to_owned()),
        _ => (404, "{}".to_owned()),
    })
}

#[test]
fn gitlab_lists_watched_notes_with_developer_access_as_the_write_line() -> TestResult {
    let server = gitlab_server()?;
    let forge =
        GitLabAdapter::with_api_base(RepoId::parse("acme/app")?, format!("{}/api/v4", server.base_url), "glpat");
    let watched = WatchedTargets { pull_requests: vec![8], issues: vec![3] };

    let comments = forge.list_comments_since(SINCE, &watched)?;

    let urls: Vec<String> = comments.iter().map(|c| c.url.clone()).collect();
    let mr = CommentTarget::PullRequest(8);
    let issue = CommentTarget::Issue(3);
    assert_eq!(
        seen(comments),
        [
            (501, CommentKind::Inline, mr, "user-30".to_owned(), true, at("src/gone.rs", 5)),
            (504, CommentKind::Discussion, mr, "user-30".to_owned(), true, None),
            (601, CommentKind::Comment, issue, "user-20".to_owned(), false, None),
            (602, CommentKind::Comment, issue, "user-404".to_owned(), false, None),
        ],
        "system notes and notes from before the cursor stay out, and Reporter access cannot write"
    );
    let base = &server.base_url;
    assert_eq!(urls[0], format!("{base}/acme/app/-/merge_requests/8#note_501"));
    assert_eq!(urls[2], format!("{base}/acme/app/-/issues/3#note_601"));
    Ok(())
}

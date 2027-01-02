//! What each code forge adapter writes and reads back for the lints and for triage feedback.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use egregore_contracts::work::LinesChanged;
use egregore_factory_rules::config::{LinearStates, TrackerKind, TriageOnFail};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{
    Approval, CiRun, CodeForge, CommitStatus, CommitStatusRequest, FeedbackVerdict, FinishedIssues, HeadCi, IssueId,
    IssueTracker, Membership, Mergeability, OpenPullRequest, PullRequestOrigin, RepoId, ReportComment, SentBackBy,
    StageStore, StatusSource, StatusState, StatusVerdict, TriageFeedback,
};
use egregore_factory_rules::stage::Stage;
use egregore_test_support::http::{MockHttpServer, MockResponse, RecordedRequest};

use crate::forgejo::{ForgejoAdapter, StagedForgejoTracker};
use crate::github::GitHubAdapter;
use crate::gitlab::GitLabAdapter;
use crate::linear::{LinearAdapter, LinearAuth};

const OPENING: &str = "<!-- egregore:lints ";

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

/// Starts a forge that answers each GET whose path starts as one of `reads` says and accepts every write.
fn serving(reads: &'static [(&'static str, &'static str)]) -> MockHttpServer {
    MockHttpServer::with_handler(move |request| {
        if request.method != "GET" && request.path != "/graphql" {
            return MockResponse::json(200, r#"{"id":1,"status":"success","created_at":"2026-12-13T01:00:00Z"}"#);
        }
        let read = reads.iter().find(|(path, _)| request.path.starts_with(path));
        read.map_or_else(|| MockResponse::json(404, "{}"), |(_, body)| MockResponse::json(200, *body))
    })
    .expect("mock forge")
}

/// Returns the method, path, and parsed body of every write `server` took.
fn writes(server: &MockHttpServer) -> Vec<(String, String, serde_json::Value)> {
    server
        .requests()
        .into_iter()
        .filter(|request| request.method != "GET" && request.path != "/graphql")
        .map(|RecordedRequest { method, path, body, .. }| {
            (method, path, serde_json::from_str(&body).unwrap_or(serde_json::Value::Null))
        })
        .collect()
}

fn written(server: &MockHttpServer) -> Vec<String> {
    writes(server)
        .into_iter()
        .map(|(method, path, body)| format!("{method} {path} {}", body["body"].as_str().unwrap_or_default()))
        .collect()
}

fn lints_status(state: StatusState) -> CommitStatusRequest {
    CommitStatusRequest {
        sha: "abc".to_owned(),
        context: "Lints".to_owned(),
        state,
        description: "Lints failed: comments".to_owned(),
        target_url: "https://ci.example/1".to_owned(),
    }
}

/// A status the daemon posts, which no CI run shows.
fn unlinked_status() -> CommitStatusRequest {
    CommitStatusRequest { target_url: String::new(), ..lints_status(StatusState::Success) }
}

fn report(id: u64, author: &str) -> ReportComment {
    ReportComment { id, author: author.to_owned(), body: format!("{OPENING}abc -->") }
}

fn read_status(state: &str, creator: Option<&str>) -> CommitStatus {
    CommitStatus {
        verdict: StatusVerdict {
            state: state.to_owned(),
            description: "Lints failed: comments".to_owned(),
            source: StatusSource::Forge(creator.map(str::to_owned)),
        },
        target_url: "https://ci.example/1".to_owned(),
        created_at_epoch_secs: 1_797_123_600,
    }
}

const GITHUB_OPEN: &str = r#"{"data":{"repository":{"pullRequests":{"pageInfo":{"hasNextPage":false},"nodes":[{
    "number":7,"title":"Seven","body":"","createdAt":"2026-12-13T01:00:00Z","headRefOid":"abc","headRefName":"egregore/7","baseRefName":"main",
    "isDraft":false,"mergeable":"MERGEABLE","reviewThreads":{"totalCount":0,"nodes":[]},"labels":{"nodes":[]},
    "labeled":{"nodes":[]},"unlabeled":{"nodes":[]},
    "commits":{"nodes":[{"commit":{"checkSuites":{"nodes":[]},"status":{"contexts":[
        {"context":"Review triage","state":"SUCCESS","description":"May merge on its own",
         "creator":{"__typename":"Bot","login":"github-actions"}},
        {"context":"Lints","state":"FAILURE","description":"Lints failed: comments",
         "targetUrl":"https://ci.example/1","createdAt":"2026-12-13T01:00:00Z",
         "creator":{"__typename":"Bot","login":"github-actions"}}
    ]}}}]}
}]}}}}"#;

#[test]
fn github_reads_lint_statuses_and_reports_and_writes_them_and_the_triage_feedback() {
    // Setup
    let server = serving(&[
        ("/graphql", GITHUB_OPEN),
        ("/user", r#"{"login":"dev","type":"User"}"#),
        (
            "/repos/acme/app/issues/7/comments",
            r#"[{"id":11,"body":"<!-- egregore:lints abc -->","user":{"login":"github-actions[bot]"}},
                {"id":12,"body":"unrelated","user":{"login":"dev"}},
                {"id":13,"body":"<!-- egregore:triage-feedback -->\nold","user":{"login":"dev"}}]"#,
        ),
    ]);
    let base = server.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok");

    // Execute
    let open = github.list_open_pull_requests().expect("open pull requests");
    let reports = github.report_comments(7, OPENING).expect("reports");
    github.edit_pull_request_comment(7, 11, "new report").expect("edit");
    github.create_commit_status(&lints_status(StatusState::Failure)).expect("status");
    github.mark_ready(&IssueId::GitHub(7), Some("note")).expect("ready");

    // Assert
    let [pr] = open.as_slice() else { panic!("one pull request, got {open:?}") };
    assert_eq!(pr.review_triage.as_ref().map(|v| v.state.as_str()), Some("success"));
    assert_eq!(pr.opened_at, Some(1_797_123_600));
    assert_eq!(pr.lints, Some(read_status("failure", Some("github-actions[bot]"))));
    assert_eq!(reports, [report(11, "github-actions[bot]")]);
    assert_eq!(github.pull_request_url(7), format!("{base}/acme/app/pull/7"));
    let [edit, status, unlabel, feedback] = writes(&server).try_into().expect("four writes");
    assert_eq!((edit.0.as_str(), edit.1.as_str()), ("PATCH", "/repos/acme/app/issues/comments/11"));
    assert_eq!((status.1.as_str(), &status.2["state"]), ("/repos/acme/app/statuses/abc", &"failure".into()));
    assert_eq!(unlabel.0, "DELETE");
    assert_eq!((feedback.0.as_str(), feedback.1.as_str()), ("PATCH", "/repos/acme/app/issues/comments/13"));
}

#[test]
fn gitlab_keeps_only_reports_by_members_who_may_write_and_writes_statuses_in_its_own_words() {
    // Setup
    let server = serving(&[
        (
            "/api/v4/projects/acme%2Fapp/merge_requests/7/discussions",
            r#"[{"individual_note":true,"notes":[
                {"id":11,"body":"<!-- egregore:lints abc -->","system":false,"author":{"id":1,"username":"writer"},
                 "created_at":"2026-12-13T01:00:00Z"},
                {"id":12,"body":"unrelated","system":false,"author":{"id":1,"username":"writer"},"created_at":"2026-12-13T01:00:00Z"},
                {"id":13,"body":"<!-- egregore:lints abc -->","system":false,"author":{"id":2,"username":"guest"},
                 "created_at":"2026-12-13T01:00:00Z"}
            ]}]"#,
        ),
        ("/api/v4/projects/acme%2Fapp/members/all/1", r#"{"access_level":30}"#),
        (
            "/api/v4/projects/acme%2Fapp/merge_requests?state=opened",
            r#"[{"iid":7,"title":"Seven","sha":"abc","source_branch":"egregore/7","target_branch":"main",
                "merge_status":"can_be_merged","created_at":"2026-12-13T01:00:00Z"}]"#,
        ),
        ("/api/v4/projects/acme%2Fapp/pipelines", "[]"),
        (
            "/api/v4/projects/acme%2Fapp/repository/commits/abc/statuses?name=Lints",
            r#"[{"id":1,"name":"Lints","status":"failed","description":"Lints failed: comments",
                "target_url":"https://ci.example/1","created_at":"2026-12-13T01:00:00Z"}]"#,
        ),
        ("/api/v4/projects/acme%2Fapp/repository/commits/abc/statuses", "[]"),
    ]);
    let base = server.base_url();
    let gitlab = GitLabAdapter::with_api_base(repo(), format!("{base}/api/v4"), "tok");

    // Execute
    let open = gitlab.list_open_pull_requests().expect("open merge requests");
    let reports = gitlab.report_comments(7, OPENING).expect("reports");
    gitlab.edit_pull_request_comment(7, 11, "new report").expect("edit");
    gitlab.create_commit_status(&lints_status(StatusState::Failure)).expect("status");
    gitlab.create_commit_status(&unlinked_status()).expect("status without a run");

    // Assert
    let [mr] = open.as_slice() else { panic!("one merge request, got {open:?}") };
    assert_eq!(mr.opened_at, Some(1_797_123_600));
    assert_eq!(mr.lints, Some(read_status("failed", None)));
    assert_eq!(reports, [report(11, "writer")]);
    assert_eq!(gitlab.pull_request_url(7), format!("{base}/acme/app/-/merge_requests/7"));
    let [edit, status, unlinked] = writes(&server).try_into().expect("three writes");
    assert_eq!(edit.1, "/api/v4/projects/acme%2Fapp/merge_requests/7/notes/11");
    assert_eq!((&status.2["name"], &status.2["state"]), (&"Lints".into(), &"failed".into()));
    assert_eq!(
        (status.2.get("target_url"), unlinked.2.get("target_url")),
        (Some(&"https://ci.example/1".into()), None)
    );
}

/// Stages kept in memory, standing in for the ledger.
#[derive(Debug, Default)]
pub(crate) struct Stages(Mutex<BTreeMap<IssueId, Stage>>);

impl StageStore for Stages {
    fn stages(&self, _: &RepoId, _: TrackerKind) -> Result<BTreeMap<IssueId, Stage>> {
        Ok(self.0.lock().map_or_else(|poisoned| poisoned.into_inner().clone(), |stages| stages.clone()))
    }

    fn set_stage(&self, _: &RepoId, issue: &IssueId, stage: Stage) -> Result<()> {
        if let Ok(mut stages) = self.0.lock() {
            stages.insert(issue.clone(), stage);
        }
        Ok(())
    }

    fn clear_stage(&self, _: &RepoId, issue: &IssueId) -> Result<()> {
        if let Ok(mut stages) = self.0.lock() {
            stages.remove(issue);
        }
        Ok(())
    }
}

#[test]
fn forgejo_reads_lint_statuses_and_reports_and_writes_them_and_the_triage_feedback() {
    // Setup
    let server = serving(&[
        ("/api/v1/user", r#"{"login":"dev"}"#),
        (
            "/api/v1/repos/acme/app/issues/7/comments",
            r#"[{"id":11,"body":"<!-- egregore:lints abc -->","created_at":"2026-12-13T01:00:00Z",
                 "user":{"login":"maintainer"}},
                {"id":12,"body":"unrelated","created_at":"2026-12-13T01:00:00Z","user":{"login":"dev"}},
                {"id":13,"body":"<!-- egregore:triage-feedback -->\nold","created_at":"2026-12-13T01:00:00Z",
                 "user":{"login":"dev"}}]"#,
        ),
        (
            "/api/v1/repos/acme/app/commits/abc/status",
            r#"{"statuses":[{"id":1,"status":"failure","context":"Lints","description":"Lints failed: comments",
                "target_url":"https://ci.example/1","created_at":"2026-12-13T01:00:00Z"}]}"#,
        ),
    ]);
    let base = server.base_url();
    let forgejo = ForgejoAdapter::new(repo(), format!("{base}/api/v1"), "tok");

    // Execute
    let status = forgejo.commit_status("abc", "Lints").expect("status");
    let reports = forgejo.report_comments(7, OPENING).expect("reports");
    forgejo.edit_pull_request_comment(7, 11, "new report").expect("edit");
    forgejo.create_commit_status(&lints_status(StatusState::Pending)).expect("status");
    forgejo.create_commit_status(&unlinked_status()).expect("status without a run");
    let url = forgejo.pull_request_url(7);
    let tracker = StagedForgejoTracker::new(forgejo, Arc::new(Stages::default()));
    let reasons = ["no acceptance criteria".to_owned()];
    tracker
        .mark_not_ready(&IssueId::Forgejo(7), SentBackBy::IssueTriage, &reasons, TriageOnFail::MoveAndComment)
        .expect("sent back");

    // Assert
    assert_eq!(status, Some(read_status("failure", None)));
    assert_eq!(reports, [report(11, "maintainer")]);
    assert_eq!(url, format!("{base}/acme/app/pulls/7"));
    let [edit, posted, unlinked, feedback] = writes(&server).try_into().expect("four writes");
    assert_eq!(
        (posted.2.get("target_url"), unlinked.2.get("target_url")),
        (Some(&"https://ci.example/1".into()), None)
    );
    assert_eq!(edit.1, "/api/v1/repos/acme/app/issues/comments/11");
    assert_eq!((posted.1.as_str(), &posted.2["state"]), ("/api/v1/repos/acme/app/statuses/abc", &"pending".into()));
    assert_eq!(feedback.1, "/api/v1/repos/acme/app/issues/comments/13");
    assert!(written(&server)[3].contains("no acceptance criteria"));
}

#[test]
fn github_reads_the_newest_ci_run_and_gitlab_and_forgejo_date_a_head_by_theirs() {
    // Setup
    let server = serving(&[
        (
            "/repos/acme/app/actions/runs?head_sha=abc&event=pull_request",
            r#"{"workflow_runs":[
                {"name":"Labeler","html_url":"u3","conclusion":"success","created_at":"2026-12-07T12:00:00Z"},
                {"name":"CI","html_url":"u1","conclusion":"failure","created_at":"2026-12-07T10:00:00Z"}
            ]}"#,
        ),
        (
            "/api/v4/projects/acme%2Fapp/pipelines?sha=abc",
            r#"[{"id":5,"status":"success","web_url":"u5","created_at":"2026-12-07T11:00:00Z"}]"#,
        ),
        ("/api/v4/projects/acme%2Fapp/pipelines?sha=new", "[]"),
        (
            "/api/v1/repos/acme/app/actions/runs?event=pull_request",
            r#"{"workflow_runs":[
                {"id":6,"commit_sha":"abc","status":"success","created":"2026-12-07T09:00:00Z"}
            ]}"#,
        ),
    ]);
    let base = server.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok");
    let gitlab = GitLabAdapter::with_api_base(repo(), format!("{base}/api/v4"), "tok");
    let forgejo = ForgejoAdapter::new(repo(), format!("{base}/api/v1"), "tok");

    // Execute
    let ci = github.latest_ci_run("abc").expect("runs");
    let on_gitlab = ["abc", "new"].map(|sha| gitlab.head_pushed_by(sha).expect("pipelines"));
    let on_forgejo = ["abc", "new"].map(|sha| forgejo.head_pushed_by(sha).expect("runs"));

    // Assert
    let failed = CiRun { conclusion: Some("failure".to_owned()), created_at: "2026-12-07T10:00:00Z".to_owned() };
    assert_eq!(ci, Some(failed));
    assert_eq!(on_gitlab, [Some("2026-12-07T11:00:00Z".to_owned()), None]);
    assert_eq!(on_forgejo, [Some("2026-12-07T09:00:00Z".to_owned()), None]);
}

/// A listed pull request that could not merge, so the listing on GitLab and Forgejo read no threads.
fn listed(number: u64) -> OpenPullRequest {
    OpenPullRequest {
        opened_at: None,
        number,
        title: "Seven".to_owned(),
        body: String::new(),
        head_sha: "abc".to_owned(),
        head_ref: "egregore/7".to_owned(),
        base_ref: "main".to_owned(),
        labels: Vec::new(),
        label_actors: Vec::new(),
        ci: HeadCi::Passed,
        review_triage: None,
        lints: None,
        mergeable: Mergeability::Clean,
        approval: Approval::None,
        origin: PullRequestOrigin::SameRepository,
        unresolved_threads: false,
    }
}

const RESOLVED: &str = r#"[{"notes":[{"resolvable":true,"resolved":true},{"resolvable":false}]}]"#;
const UNRESOLVED: &str = r#"[{"notes":[{"resolvable":true,"resolved":false}]}]"#;

#[test]
fn every_forge_tells_whether_a_listed_pull_request_has_an_unresolved_thread() {
    // Setup
    let server = serving(&[
        ("/api/v4/projects/acme%2Fapp/merge_requests/7/discussions", RESOLVED),
        ("/api/v4/projects/acme%2Fapp/merge_requests/8/discussions", UNRESOLVED),
        (
            "/api/v1/repos/acme/app/pulls/7/reviews/1/comments",
            r#"[{"id":1,"body":"Note","created_at":"2026-12-13T02:00:00Z","user":{"login":"dev"},
                "path":"src/lib.rs","position":5,"resolver":{"login":"dev"}}]"#,
        ),
        (
            "/api/v1/repos/acme/app/pulls/8/reviews/2/comments",
            r#"[{"id":2,"body":"Note","created_at":"2026-12-13T02:00:00Z","user":{"login":"dev"},
                "path":"src/lib.rs","position":5,"resolver":null}]"#,
        ),
        ("/api/v1/repos/acme/app/pulls/7/reviews", r#"[{"id":1,"state":"COMMENT"}]"#),
        ("/api/v1/repos/acme/app/pulls/8/reviews", r#"[{"id":2,"state":"COMMENT"}]"#),
    ]);
    let base = server.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok");
    let gitlab = GitLabAdapter::with_api_base(repo(), format!("{base}/api/v4"), "tok");
    let forgejo = ForgejoAdapter::new(repo(), format!("{base}/api/v1"), "tok");
    let unresolved = |forge: &dyn CodeForge, pr: &OpenPullRequest| forge.has_unresolved_threads(pr).expect("threads");

    // Execute
    let on_gitlab = [7, 8].map(|number| unresolved(&gitlab, &listed(number)));
    let on_forgejo = [7, 8].map(|number| unresolved(&forgejo, &listed(number)));
    let on_github = [false, true]
        .map(|unresolved_threads| unresolved(&github, &OpenPullRequest { unresolved_threads, ..listed(7) }));

    // Assert
    assert_eq!([on_gitlab, on_forgejo, on_github], [[false, true]; 3]);
}

#[test]
fn gitlab_lists_the_review_triage_verdict_and_an_unresolved_thread_only_where_it_passed() {
    // Setup
    let server = serving(&[
        (
            "/api/v4/projects/acme%2Fapp/merge_requests?state=opened",
            r#"[{"iid":7,"title":"Seven","sha":"passed","source_branch":"a","target_branch":"main"},
                {"iid":8,"title":"Eight","sha":"passed","source_branch":"b","target_branch":"main"},
                {"iid":9,"title":"Nine","sha":"held","source_branch":"c","target_branch":"main"}]"#,
        ),
        ("/api/v4/projects/acme%2Fapp/merge_requests/7/discussions", RESOLVED),
        ("/api/v4/projects/acme%2Fapp/merge_requests/8/discussions", UNRESOLVED),
        ("/api/v4/projects/acme%2Fapp/merge_requests/9/discussions", UNRESOLVED),
        ("/api/v4/projects/acme%2Fapp/pipelines", "[]"),
        (
            "/api/v4/projects/acme%2Fapp/repository/commits/passed/statuses?name=Review%20triage",
            r#"[{"id":1,"name":"Review triage","status":"success","description":"May merge on its own",
                "target_url":null,"created_at":"2026-12-13T01:00:00Z"}]"#,
        ),
        (
            "/api/v4/projects/acme%2Fapp/repository/commits/held/statuses?name=Review%20triage",
            r#"[{"id":2,"name":"Review triage","status":"failed","description":"Held",
                "target_url":null,"created_at":"2026-12-13T01:00:00Z"}]"#,
        ),
        ("/api/v4/projects/acme%2Fapp/repository/commits/", "[]"),
    ]);
    let gitlab = GitLabAdapter::with_api_base(repo(), format!("{}/api/v4", server.base_url()), "tok");

    // Execute
    let open = gitlab.list_open_pull_requests().expect("open merge requests");

    // Assert
    let read: Vec<_> = open
        .iter()
        .map(|mr| {
            let verdict = mr.review_triage.as_ref().map(|verdict| (verdict.passed(), verdict.description.as_str()));
            (mr.number, verdict, mr.unresolved_threads)
        })
        .collect();
    let passed = Some((true, "May merge on its own"));
    assert_eq!(read, [(7, passed, false), (8, passed, true), (9, Some((false, "Held")), false)]);
}

#[test]
fn github_dates_a_head_by_its_oldest_run_of_any_workflow() {
    // Setup
    let server = serving(&[(
        "/repos/acme/app/actions/runs?head_sha=abc&event=pull_request",
        r#"{"workflow_runs":[
            {"name":"Labeler","html_url":"u3","conclusion":"success","created_at":"2026-12-07T12:00:00Z"},
            {"name":"Tests","html_url":"u1","conclusion":"success","created_at":"2026-12-07T10:00:00Z"},
            {"name":"Docs","html_url":"u2","conclusion":"success","created_at":"2026-12-07T11:00:00Z"}
        ]}"#,
    )]);
    let base = server.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok");

    // Execute
    let pushed_by = github.head_pushed_by("abc").expect("runs");

    // Assert
    assert_eq!(pushed_by.as_deref(), Some("2026-12-07T10:00:00Z"));
    assert_eq!(github.latest_ci_run("abc").expect("runs"), None);
}

/// Returns the number and origin of each pull request `forge` lists, by number.
fn origins(forge: &dyn CodeForge) -> Vec<(u64, PullRequestOrigin)> {
    let mut open: Vec<_> = forge
        .list_open_pull_requests()
        .expect("open pull requests")
        .into_iter()
        .map(|pr| (pr.number, pr.origin))
        .collect();
    open.sort_by_key(|(number, _)| *number);
    open
}

#[test]
fn every_forge_lists_a_pull_request_as_a_fork_unless_it_names_this_repository_as_the_heads() {
    // Setup
    let server = serving(&[
        (
            "/graphql",
            r#"{"data":{"repository":{"pullRequests":{"pageInfo":{"hasNextPage":false},"nodes":[
                {"number":7,"title":"Own","headRefOid":"a","headRefName":"own","baseRefName":"main","isCrossRepository":false,
                 "labels":{"nodes":[]},"commits":{"nodes":[]}},
                {"number":8,"title":"Fork","headRefOid":"b","headRefName":"fork","baseRefName":"main","isCrossRepository":true,
                 "labels":{"nodes":[]},"commits":{"nodes":[]}},
                {"number":9,"title":"Unknown","headRefOid":"c","headRefName":"unknown","baseRefName":"main",
                 "labels":{"nodes":[]},"commits":{"nodes":[]}}
            ]}}}}"#,
        ),
        (
            "/api/v4/projects/acme%2Fapp/merge_requests?state=opened",
            r#"[{"iid":7,"title":"Own","sha":"a","source_branch":"own","target_branch":"main",
                 "source_project_id":1,"target_project_id":1},
                {"iid":8,"title":"Fork","sha":"b","source_branch":"fork","target_branch":"main",
                 "source_project_id":2,"target_project_id":1},
                {"iid":9,"title":"Deleted fork","sha":"c","source_branch":"gone","target_branch":"main",
                 "source_project_id":null,"target_project_id":1}]"#,
        ),
        ("/api/v4/projects/acme%2Fapp/", "[]"),
        (
            "/api/v1/repos/acme/app/pulls?state=open",
            r#"[{"number":7,"title":"Own","state":"open","head":{"ref":"own","sha":"a","repo_id":1},
                 "base":{"ref":"main","sha":"m","repo_id":1}},
                {"number":8,"title":"Fork","state":"open","head":{"ref":"fork","sha":"b","repo_id":2},
                 "base":{"ref":"main","sha":"m","repo_id":1}},
                {"number":9,"title":"Deleted fork","state":"open","head":{"ref":"gone","sha":"c"},
                 "base":{"ref":"main","sha":"m","repo_id":1}}]"#,
        ),
        ("/api/v1/repos/acme/app/actions/", r#"{"workflow_runs":[]}"#),
        ("/api/v1/repos/acme/app/", "[]"),
    ]);
    let base = server.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok");
    let gitlab = GitLabAdapter::with_api_base(repo(), format!("{base}/api/v4"), "tok");
    let forgejo = ForgejoAdapter::new(repo(), format!("{base}/api/v1"), "tok");

    // Execute
    let forges: [&dyn CodeForge; 3] = [&github, &gitlab, &forgejo];
    let listed = forges.map(origins);

    // Assert
    let expected = [(7, PullRequestOrigin::SameRepository), (8, PullRequestOrigin::Fork), (9, PullRequestOrigin::Fork)];
    assert_eq!(listed, [expected; 3]);
}

#[test]
fn github_lists_the_open_pull_requests_on_every_page() {
    // Setup
    let server = MockHttpServer::with_handler(|request| {
        let (number, next) = if request.body.contains("page-2") { (8, None) } else { (7, Some("page-2")) };
        let page = serde_json::json!({
            "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
            "nodes": [{
                "number": number, "title": "Open", "headRefOid": "a", "headRefName": "own", "baseRefName": "main",
                "isCrossRepository": false, "labels": { "nodes": [] }, "commits": { "nodes": [] }
            }]
        });
        let answer = serde_json::json!({ "data": { "repository": { "pullRequests": page } } });
        MockResponse::json(200, answer.to_string())
    })
    .expect("mock forge");
    let base = server.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok");

    // Execute
    let listed = origins(&github);

    // Assert
    assert_eq!(listed, [(7, PullRequestOrigin::SameRepository), (8, PullRequestOrigin::SameRepository)]);
}

#[test]
fn every_forge_names_the_default_branch_of_a_repository_that_has_one() {
    // Setup
    let names = |answer: &'static str| {
        let server = MockHttpServer::with_handler(move |request| match request.path.as_str() {
            "/repos/acme/app" | "/api/v4/projects/acme%2Fapp" | "/api/v1/repos/acme/app" => {
                MockResponse::json(200, answer)
            }
            path => MockResponse::text(404, format!("unhandled {path}")),
        })
        .expect("mock forge");
        let base = server.base_url();
        let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok");
        let gitlab = GitLabAdapter::with_api_base(repo(), format!("{base}/api/v4"), "tok");
        let forgejo = ForgejoAdapter::new(repo(), format!("{base}/api/v1"), "tok");
        let forges: [&dyn CodeForge; 3] = [&github, &gitlab, &forgejo];
        forges.map(|forge| forge.default_branch().ok())
    };

    // Execute
    let named = names(r#"{"default_branch":"trunk"}"#);
    let empty = names(r#"{"default_branch":null}"#);

    // Assert
    assert_eq!(named, ["trunk", "trunk", "trunk"].map(|branch| Some(branch.to_owned())));
    assert_eq!(empty, [None, None, None]);
}

/// Returns a forge whose default branch had one run of each of `outcomes`, newest first. Each outcome is the word that
/// GitHub and Forgejo use for it, then the word that GitLab uses.
fn serving_default_branch_runs(outcomes: &[(&str, &str)]) -> MockHttpServer {
    let (mut github, mut gitlab, mut forgejo) = (Vec::new(), Vec::new(), Vec::new());
    for (id, (word, gitlab_word)) in (1..=outcomes.len()).rev().zip(outcomes) {
        let (at, url) = (format!("2026-12-07T{id:02}:00:00Z"), format!("https://ci.example/{id}"));
        github.push(serde_json::json!({ "name": "CI", "html_url": url, "conclusion": word, "created_at": at }));
        gitlab.push(serde_json::json!({ "id": id, "status": gitlab_word, "web_url": url, "created_at": at }));
        forgejo.push(serde_json::json!({ "id": id, "status": word, "html_url": url, "created": at }));
    }
    let github = serde_json::json!({ "workflow_runs": github }).to_string();
    let gitlab = serde_json::Value::from(gitlab).to_string();
    let forgejo = serde_json::json!({ "workflow_runs": forgejo }).to_string();
    MockHttpServer::with_handler(move |request| match request.path.as_str() {
        "/repos/acme/app/actions/runs?branch=main&per_page=100" => MockResponse::json(200, github.clone()),
        path if path.starts_with("/api/v4/projects/acme%2Fapp/pipelines?ref=main") => {
            MockResponse::json(200, gitlab.clone())
        }
        path if path.starts_with("/api/v1/repos/acme/app/actions/runs?ref=main") => {
            MockResponse::json(200, forgejo.clone())
        }
        path => MockResponse::text(404, format!("unhandled {path}")),
    })
    .expect("mock forge")
}

/// Returns the failed run each forge reports on a default branch that had runs of `outcomes`, newest first.
fn default_branch_failures(outcomes: &[(&str, &str)]) -> [Option<String>; 3] {
    let server = serving_default_branch_runs(outcomes);
    let base = server.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok");
    let gitlab = GitLabAdapter::with_api_base(repo(), format!("{base}/api/v4"), "tok");
    let forgejo = ForgejoAdapter::new(repo(), format!("{base}/api/v1"), "tok");
    let forges: [&dyn CodeForge; 3] = [&github, &gitlab, &forgejo];
    forges.map(|forge| forge.default_branch_failure("main").expect("default branch runs"))
}

const PASSED: (&str, &str) = ("success", "success");
const FAILED: (&str, &str) = ("failure", "failed");
const CANCELLED: (&str, &str) = ("cancelled", "canceled");

#[test]
fn every_forge_judges_the_default_branch_by_its_newest_run_that_passed_or_failed() {
    // Setup
    let cancelled_after_a_pass = [CANCELLED, PASSED, FAILED];
    let cancelled_after_a_failure = [CANCELLED, CANCELLED, FAILED];

    // Execute
    let cancelled_after_a_pass = default_branch_failures(&cancelled_after_a_pass);
    let cancelled_after_a_failure = default_branch_failures(&cancelled_after_a_failure);
    let only_cancelled = default_branch_failures(&[CANCELLED]);

    // Assert
    assert_eq!(cancelled_after_a_pass, [None, None, None]);
    assert_eq!(cancelled_after_a_failure.each_ref().map(Option::as_deref), [Some("https://ci.example/1"); 3]);
    assert_eq!(only_cancelled, [None, None, None]);
}

#[test]
fn github_reports_a_default_branch_run_that_timed_out_or_could_not_start_as_failed() {
    // Setup
    let conclusions = ["timed_out", "startup_failure"];

    // Execute
    let failures = conclusions.map(|conclusion| {
        let [on_github, ..] = default_branch_failures(&[(conclusion, "failed"), PASSED]);
        on_github
    });

    // Assert
    assert_eq!(failures.each_ref().map(Option::as_deref), [Some("https://ci.example/2"); 2]);
}

#[test]
fn github_tells_a_default_branch_run_that_timed_out_from_a_cancelled_one_by_its_jobs_annotation() {
    // Setup
    const RUNS: &str = r#"{"workflow_runs":[
        {"name":"CI","html_url":"u3","conclusion":"cancelled","check_suite_node_id":"S3","created_at":"2026-12-07T12:00:00Z"},
        {"name":"CI","html_url":"u2","conclusion":"cancelled","check_suite_node_id":"S2","created_at":"2026-12-07T11:00:00Z"},
        {"name":"CI","html_url":"u1","conclusion":"success","check_suite_node_id":"S1","created_at":"2026-12-07T10:00:00Z"}
    ]}"#;
    const TIMED_OUT: &str = "The job running on runner 7 has exceeded the maximum execution time of 15 minutes.";
    let failure_with = |conclusion: &str, message: &str| {
        let suite = |id: &str, conclusion: &str, message: &str| {
            let job =
                serde_json::json!({ "conclusion": conclusion, "annotations": { "nodes": [{ "message": message }] } });
            serde_json::json!({ "id": id, "checkRuns": { "nodes": [job] } })
        };
        let superseded = suite("S3", "CANCELLED", "The operation was canceled.");
        let nodes = [superseded, suite("S2", conclusion, message), serde_json::Value::Null];
        let suites = serde_json::json!({ "data": { "nodes": nodes } }).to_string();
        let server = MockHttpServer::with_handler(move |request| match request.path.as_str() {
            "/graphql" => MockResponse::json(200, suites.clone()),
            _ => MockResponse::json(200, RUNS),
        })
        .expect("mock forge");
        let base = server.base_url();
        let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok");
        let failure = github.default_branch_failure("main").expect("default branch runs");
        let asked: Vec<_> = server.requests().into_iter().filter(|request| request.path == "/graphql").collect();
        let [asked] = asked.as_slice() else { panic!("one GraphQL request, got {asked:?}") };
        let asked: serde_json::Value = serde_json::from_str(&asked.body).expect("GraphQL request");
        (failure, asked["variables"]["suites"].clone())
    };

    // Execute
    let timed_out = failure_with("CANCELLED", TIMED_OUT);
    let superseded = failure_with("CANCELLED", "Canceling since a higher priority waiting request exists");
    let passed_job_with_the_words = failure_with("SUCCESS", TIMED_OUT);

    // Assert
    let newer_cancelled_runs = serde_json::json!(["S3", "S2"]);
    assert_eq!(timed_out, (Some("u2".to_owned()), newer_cancelled_runs.clone()));
    assert_eq!(superseded, (None, newer_cancelled_runs.clone()));
    assert_eq!(passed_job_with_the_words, (None, newer_cancelled_runs));
}

/// Starts a forge that lists `full` as the first page of every list and `last` as the second.
fn serving_two_pages(full: String, last: String) -> MockHttpServer {
    MockHttpServer::with_handler(move |request| {
        let is_second = request.path.contains("&page=2");
        MockResponse::json(200, if is_second { last.clone() } else { full.clone() })
    })
    .expect("mock forge")
}

fn list_of(count: usize, item: &str) -> String {
    format!("[{}]", vec![item; count].join(","))
}

#[test]
fn every_forge_gives_the_lines_that_a_pull_request_adds_and_removes_over_all_of_its_files() {
    // Setup
    let one_pull = serving(&[("/repos/acme/app/pulls/7", r#"{"number":7,"additions":1204,"deletions":86}"#)]);
    let file = r#"{"filename":"a.rs","status":"changed","additions":3,"deletions":1,"changes":4}"#;
    let files = serving_two_pages(list_of(50, file), list_of(2, file));
    let diff = r#"{"new_path":"a.rs","diff":"@@ -1,2 +1,3 @@\n fn a\n-old\n+new\n+newer\n"}"#;
    let diffs = serving_two_pages(list_of(100, diff), list_of(1, diff));
    let base = one_pull.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok");
    let forgejo = ForgejoAdapter::new(repo(), format!("{}/api/v1", files.base_url()), "tok");
    let gitlab = GitLabAdapter::with_api_base(repo(), format!("{}/api/v4", diffs.base_url()), "tok");

    // Execute
    let forges: [&dyn CodeForge; 3] = [&github, &forgejo, &gitlab];
    let sizes = forges.map(|forge| forge.pull_request_size(7).expect("size"));

    // Assert
    let size = |added, removed| Some(LinesChanged { added, removed });
    assert_eq!(sizes, [size(1204, 86), size(156, 52), size(202, 101)]);
}

#[test]
fn gitlab_gives_no_size_when_it_leaves_a_file_out_of_the_diff() {
    for left_out in ["collapsed", "too_large"] {
        // Setup
        let server = serving_two_pages(format!(r#"[{{"diff":"","{left_out}":true}}]"#), "[]".to_owned());
        let gitlab = GitLabAdapter::with_api_base(repo(), format!("{}/api/v4", server.base_url()), "tok");

        // Execute
        let size = gitlab.pull_request_size(7).expect("size");

        // Assert
        assert_eq!(size, None, "{left_out}");
    }
}

#[test]
fn gitlab_reads_the_marked_note_of_its_own_account_back_as_what_issue_triage_said_when_it_last_edited_it() {
    // Setup
    let server = serving(&[
        ("/api/v4/user", r#"{"username":"egregore"}"#),
        (
            "/api/v4/projects/acme%2Fapp/issues/7/notes",
            r#"[{"id":1,"body":"Issue triage was here:\n\n- not this","system":false,"author":{"username":"dev"},
                 "created_at":"2026-12-12T01:00:00Z"},
                {"id":2,"body":"<!-- egregore:triage-feedback -->\nIssue triage sent this back:\n\n- No criteria",
                 "system":false,"author":{"username":"egregore"},
                 "created_at":"2026-12-12T01:00:00Z","updated_at":"2026-12-13T01:00:00Z"},
                {"id":3,"body":"<!-- egregore:triage-feedback -->\nIssue triage sent this back:\n\n- Too long",
                 "system":false,"author":{"username":"dev"},"created_at":"2026-12-14T01:00:00Z"}]"#,
        ),
    ]);
    let gitlab = GitLabAdapter::with_api_base(repo(), format!("{}/api/v4", server.base_url()), "tok");

    // Execute
    let feedback = gitlab.triage_feedback(&IssueId::GitLab(7)).expect("feedback");

    // Assert
    let reasons = vec!["No criteria".to_owned()];
    let expected = TriageFeedback {
        verdict: FeedbackVerdict::SentBack { by: SentBackBy::IssueTriage, reasons },
        at: 1_797_123_600,
    };
    assert_eq!(feedback, Some(expected));
}

#[test]
fn forgejo_lists_an_issue_that_triage_sent_back_at_its_under_specified_status() {
    // Setup
    let server = MockHttpServer::with_handler(|request| {
        let listed = r#"[{"number":7,"title":"Seven","state":"open","labels":[],"created_at":"2026-12-13T01:00:00Z"}]"#;
        let is_listing = request.path.starts_with("/api/v1/repos/acme/app/issues?");
        MockResponse::json(200, if is_listing { listed } else { "[]" })
    })
    .expect("mock forge");
    let stages = Arc::new(Stages::default());
    stages.set_stage(&repo(), &IssueId::Forgejo(7), Stage::UnderSpecified).expect("stage");
    let forgejo = ForgejoAdapter::new(repo(), format!("{}/api/v1", server.base_url()), "tok");
    let tracker = StagedForgejoTracker::new(forgejo, stages);

    // Execute
    let related = tracker.list_blocking_relations(FinishedIssues::Blocking).expect("relations");

    // Assert
    let statuses: Vec<_> = related.iter().map(|issue| issue.status.as_str()).collect();
    assert_eq!(statuses, [tracker.under_specified_status()]);
}

#[test]
fn linear_lists_the_issues_of_every_page_and_each_blocker_from_another_team() {
    // Setup
    let issue = |key: &str, team: &str, blockers: &[serde_json::Value]| {
        serde_json::json!({
            "identifier": key, "title": "Load", "url": format!("https://linear.example/{key}"),
            "state": { "name": "Todo", "type": "unstarted" }, "project": null, "team": { "key": team },
            "inverseRelations": { "nodes": blockers }
        })
    };
    let relation = |kind: &str, issue: serde_json::Value| serde_json::json!({ "type": kind, "issue": issue });
    let related = [relation("blocks", issue("WEB-1", "WEB", &[])), relation("related", issue("WEB-2", "WEB", &[]))];
    let page = |issue: serde_json::Value, next: Option<&str>| {
        let info = serde_json::json!({ "hasNextPage": next.is_some(), "endCursor": next });
        serde_json::json!({ "data": { "issues": { "pageInfo": info, "nodes": [issue] } } }).to_string()
    };
    let (first, last) = (page(issue("OPS-7", "OPS", &related), Some("next")), page(issue("OPS-8", "OPS", &[]), None));
    let server = MockHttpServer::with_handler(move |request| {
        let asked = serde_json::from_str::<serde_json::Value>(&request.body).expect("GraphQL body");
        let is_last = asked["variables"]["after"] == "next";
        MockResponse::json(200, if is_last { last.clone() } else { first.clone() })
    })
    .expect("mock tracker");
    let auth = LinearAuth::ApiKey("lin_key".to_owned());
    let linear = LinearAdapter::with_graphql_url(auth, server.base_url(), LinearStates::default())
        .with_team_key(Some("OPS".to_owned()));

    // Execute
    let related = linear.list_blocking_relations(FinishedIssues::Blocking).expect("relations");

    // Assert
    let read: Vec<_> = related.iter().map(|issue| (issue.key.as_str(), issue.membership, &*issue.blocked_by)).collect();
    let blocker = ["WEB-1".to_owned()];
    assert_eq!(
        read,
        [
            ("OPS-7", Membership::Inside, &blocker[..]),
            ("OPS-8", Membership::Inside, &[]),
            ("WEB-1", Membership::Outside, &[])
        ]
    );
}

/// Returns a Linear server that answers every read with issue `OPS-7`, which has `comments`, and takes every write.
fn linear_with(comments: &serde_json::Value) -> MockHttpServer {
    let states = [("s-1", "Backlog"), ("s-2", "Parked")]
        .map(|(id, name)| serde_json::json!({ "id": id, "name": name, "type": "backlog" }));
    let issue = serde_json::json!({
        "id": "i-7", "identifier": "OPS-7", "title": "Seven", "state": { "name": "Backlog" },
        "labels": { "nodes": [] }, "comments": { "nodes": comments }, "inverseRelations": { "nodes": [] },
        "team": { "id": "t", "key": "OPS", "states": { "nodes": states } }
    });
    let taken = serde_json::json!({ "success": true });
    let data = serde_json::json!({ "issue": issue, "issueUpdate": taken, "commentCreate": taken });
    let reply = serde_json::json!({ "data": data }).to_string();
    MockHttpServer::with_handler(move |_| MockResponse::json(200, reply.clone())).expect("mock Linear")
}

fn linear(server: &MockHttpServer) -> LinearAdapter {
    let states = LinearStates { not_ready: "Parked".to_owned(), ..LinearStates::default() };
    LinearAdapter::with_graphql_url(LinearAuth::ApiKey("key".to_owned()), server.base_url(), states)
}

/// Returns a comment on Linear by the account that reads it.
fn own_comment(body: &str, created_at: &str) -> serde_json::Value {
    comment_by(&serde_json::json!({ "name": "egregore", "app": true, "isMe": true }), body, created_at)
}

fn comment_by(user: &serde_json::Value, body: &str, created_at: &str) -> serde_json::Value {
    serde_json::json!({ "body": body, "createdAt": created_at, "user": user })
}

#[test]
fn linear_reads_the_newest_comment_that_sent_the_issue_back() {
    // Setup
    let sent_back = |reason: &str| format!("Issue triage moved this issue back to Backlog:\n\n* {reason}\n\nFix it.");
    let server = linear_with(&serde_json::json!([
        own_comment(&sent_back("Too long"), "2026-12-11T01:00:00Z"),
        own_comment(&sent_back("Two features"), "2026-12-13T01:00:00Z"),
        own_comment(&sent_back("No criteria"), "2026-12-12T01:00:00Z"),
        own_comment("I split it.", "2026-12-14T01:00:00Z"),
    ]));

    // Execute
    let feedback = linear(&server).triage_feedback(&IssueId::Linear("OPS-7".to_owned())).expect("feedback");

    // Assert
    let reasons = vec!["Two features".to_owned()];
    let expected = TriageFeedback {
        verdict: FeedbackVerdict::SentBack { by: SentBackBy::IssueTriage, reasons },
        at: 1_797_123_600,
    };
    assert_eq!(feedback, Some(expected));
}

#[test]
fn linear_reads_a_pass_as_the_last_verdict_on_an_issue_that_was_sent_back_before() {
    // Setup
    let server = linear_with(&serde_json::json!([
        own_comment("Issue triage passed this issue.", "2026-12-13T01:00:00Z"),
        own_comment("Issue triage moved this issue back to Backlog:\n\n* No criteria", "2026-12-12T01:00:00Z"),
    ]));

    // Execute
    let feedback = linear(&server).triage_feedback(&IssueId::Linear("OPS-7".to_owned())).expect("feedback");

    // Assert
    assert_eq!(feedback, Some(TriageFeedback { verdict: FeedbackVerdict::Passed, at: 1_797_123_600 }));
}

#[test]
fn linear_reads_a_verdict_only_from_a_comment_of_its_own_account() {
    // Setup
    let accounts = [
        serde_json::json!({ "name": "dev", "app": false, "isMe": false }),
        serde_json::json!({ "name": "sync", "app": true, "isMe": false }),
        serde_json::Value::Null,
    ];
    let sent_back = "Issue triage moved this issue back to Backlog:\n\n* No criteria";
    let mut comments = accounts.map(|user| comment_by(&user, sent_back, "2026-12-14T01:00:00Z")).to_vec();
    let without_own = linear_with(&comments.clone().into());
    comments.push(own_comment("Issue triage passed this issue.", "2026-12-13T01:00:00Z"));
    let with_own = linear_with(&comments.into());

    // Execute
    let issue = IssueId::Linear("OPS-7".to_owned());
    let read = [without_own, with_own].map(|server| linear(&server).triage_feedback(&issue).expect("feedback"));

    // Assert
    let passed = TriageFeedback { verdict: FeedbackVerdict::Passed, at: 1_797_123_600 };
    assert_eq!(read, [None, Some(passed)]);
}

#[test]
fn linear_moves_an_issue_that_triage_sent_back_to_its_not_ready_state_and_comments_the_reasons() {
    // Setup
    let server = linear_with(&serde_json::json!([]));
    let reasons = ["No criteria".to_owned()];

    // Execute
    linear(&server)
        .mark_not_ready(
            &IssueId::Linear("OPS-7".to_owned()),
            SentBackBy::IssueTriage,
            &reasons,
            TriageOnFail::MoveAndComment,
        )
        .expect("sent back");

    // Assert
    let sent: Vec<serde_json::Value> =
        server.requests().iter().filter_map(|request| serde_json::from_str(&request.body).ok()).collect();
    let [_, moved, commented] = sent.try_into().expect("a read and two writes");
    assert_eq!(moved["variables"]["input"]["stateId"], "s-2");
    let body = commented["variables"]["body"].as_str().unwrap_or_default();
    assert!(body.contains("moved this issue back to Parked") && body.contains("No criteria"), "{body}");
}

#[test]
fn gitlab_edits_the_marked_note_when_triage_sends_the_issue_back_again() {
    // Setup
    let server = serving(&[
        ("/api/v4/user", r#"{"username":"egregore"}"#),
        (
            "/api/v4/projects/acme%2Fapp/issues/7/notes",
            r#"[{"id":2,"body":"<!-- egregore:triage-feedback -->\nold","system":false,"author":{"username":"egregore"},
                 "created_at":"2026-12-12T01:00:00Z"}]"#,
        ),
        ("/api/v4/projects/acme%2Fapp/issues/7", r#"{"iid":7,"title":"Seven","state":"opened","labels":[]}"#),
    ]);
    let gitlab = GitLabAdapter::with_api_base(repo(), format!("{}/api/v4", server.base_url()), "tok");
    let reasons = ["No criteria".to_owned()];

    // Execute
    gitlab
        .mark_not_ready(&IssueId::GitLab(7), SentBackBy::IssueTriage, &reasons, TriageOnFail::Comment)
        .expect("sent back");

    // Assert
    let written = written(&server);
    let [note] = written.as_slice() else { panic!("one write, got {written:?}") };
    assert!(note.starts_with("PUT /api/v4/projects/acme%2Fapp/issues/7/notes/2 "), "{note}");
    assert!(note.contains("No criteria"), "{note}");
}

#[test]
fn gitlab_posts_a_note_when_only_another_account_wrote_a_marked_one() {
    // Setup
    let server = serving(&[
        ("/api/v4/user", r#"{"username":"egregore"}"#),
        (
            "/api/v4/projects/acme%2Fapp/issues/7/notes",
            r#"[{"id":2,"body":"<!-- egregore:triage-feedback -->\nold","system":false,"author":{"username":"dev"},
                 "created_at":"2026-12-12T01:00:00Z"}]"#,
        ),
    ]);
    let gitlab = GitLabAdapter::with_api_base(repo(), format!("{}/api/v4", server.base_url()), "tok");
    let reasons = ["No criteria".to_owned()];

    // Execute
    gitlab
        .mark_not_ready(&IssueId::GitLab(7), SentBackBy::IssueTriage, &reasons, TriageOnFail::Comment)
        .expect("sent back");

    // Assert
    let written = written(&server);
    let [note] = written.as_slice() else { panic!("one write, got {written:?}") };
    assert!(note.starts_with("POST /api/v4/projects/acme%2Fapp/issues/7/notes "), "{note}");
}

#[test]
fn github_ignores_another_accounts_marked_comment_and_paginates_to_find_its_own() {
    // Setup: issue 7 has only a third-party marked comment; issue 8 has 100 plain comments on page 1 and own comment on page 2.
    let page_one: Vec<String> =
        (1..=100).map(|id| format!(r#"{{"id":{id},"body":"plain","user":{{"login":"other"}}}}"#)).collect();
    let page_one = format!("[{}]", page_one.join(","));
    let server = MockHttpServer::with_handler(move |request| {
        if request.method != "GET" {
            return MockResponse::json(200, "{}");
        }
        let body = match request.path.as_str() {
            "/user" => r#"{"login":"egregore-bot","type":"User"}"#,
            "/repos/acme/app/issues/7/comments?per_page=100&page=1" => {
                r#"[{"id":2,"body":"<!-- egregore:triage-feedback -->\nspoofed","user":{"login":"attacker"}}]"#
            }
            "/repos/acme/app/issues/8/comments?per_page=100&page=1" => &page_one,
            "/repos/acme/app/issues/8/comments?per_page=100&page=2" => {
                r#"[{"id":105,"body":"<!-- egregore:triage-feedback -->\nold","user":{"login":"Egregore-Bot"}}]"#
            }
            _ => "[]",
        };
        MockResponse::json(200, body)
    })
    .expect("mock forge");
    let base = server.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok");
    let reasons = ["No criteria".to_owned()];

    // Execute
    github
        .mark_not_ready(&IssueId::GitHub(7), SentBackBy::IssueTriage, &reasons, TriageOnFail::Comment)
        .expect("issue 7");
    github
        .mark_not_ready(&IssueId::GitHub(8), SentBackBy::IssueTriage, &reasons, TriageOnFail::Comment)
        .expect("issue 8");

    // Assert
    let [_, posted, _, patched] = writes(&server).try_into().expect("four writes");
    assert_eq!((posted.0.as_str(), posted.1.as_str()), ("POST", "/repos/acme/app/issues/7/comments"));
    assert_eq!((patched.0.as_str(), patched.1.as_str()), ("PATCH", "/repos/acme/app/issues/comments/105"));
}

#[test]
fn forgejo_posts_a_comment_when_only_another_account_wrote_a_marked_one() {
    // Setup
    let server = serving(&[
        ("/api/v1/user", r#"{"login":"egregore-bot"}"#),
        (
            "/api/v1/repos/acme/app/issues/7/comments",
            r#"[{"id":2,"body":"<!-- egregore:triage-feedback -->\nspoofed","created_at":"2026-12-12T01:00:00Z",
                 "user":{"login":"attacker"}}]"#,
        ),
    ]);
    let forgejo = ForgejoAdapter::new(repo(), format!("{}/api/v1", server.base_url()), "tok");
    let tracker = StagedForgejoTracker::new(forgejo, Arc::new(Stages::default()));
    let reasons = ["No criteria".to_owned()];

    // Execute
    tracker
        .mark_not_ready(&IssueId::Forgejo(7), SentBackBy::IssueTriage, &reasons, TriageOnFail::Comment)
        .expect("sent back");

    // Assert
    let [posted] = writes(&server).try_into().expect("one write");
    assert_eq!((posted.0.as_str(), posted.1.as_str()), ("POST", "/api/v1/repos/acme/app/issues/7/comments"));
}

#[test]
fn each_tracker_names_the_status_that_it_shows_for_an_under_specified_issue() {
    // Setup
    let server = serving(&[]);
    let github = GitHubAdapter::new(repo(), "tok");
    let gitlab = GitLabAdapter::with_api_base(repo(), server.base_url(), "tok");
    let linear = linear(&server);

    // Execute
    let trackers: [&dyn IssueTracker; 3] = [&github, &gitlab, &linear];
    let statuses = trackers.map(IssueTracker::under_specified_status);

    // Assert
    assert_eq!(statuses, ["Backlog", "egregore:under-specified", "Parked"]);
}

#[test]
fn a_pull_request_that_closed_before_a_full_page_of_later_ones_is_still_listed() {
    // Setup
    const SINCE: u64 = 1_767_225_600; // 2026-01-01T00:00:00Z
    let github_pull = |number: u64, closed: &str, updated: &str| {
        format!(
            r#"{{"number":{number},"title":"t","head":{{"ref":"h"}},"base":{{"ref":"main"}},"closed_at":"{closed}","updated_at":"{updated}"}}"#
        )
    };
    let later = github_pull(8, "2026-01-03T00:00:00Z", "2026-01-03T00:00:00Z");
    let missed = github_pull(7, "2026-01-02T00:00:00Z", "2026-01-02T00:00:00Z");
    let before = github_pull(6, "2025-12-30T00:00:00Z", "2025-12-31T00:00:00Z");
    let github_forge = serving_two_pages(list_of(100, &later), format!("[{missed},{}]", vec![before; 99].join(",")));
    let merge_request = |iid: u64, state: &str| {
        format!(
            r#"{{"iid":{iid},"title":"t","state":"{state}","source_branch":"h","target_branch":"main","closed_at":"2026-01-02T00:00:00Z"}}"#
        )
    };
    let gitlab_forge =
        serving_two_pages(list_of(100, &merge_request(8, "opened")), format!("[{}]", merge_request(7, "closed")));
    let github_url = github_forge.base_url();
    let github = GitHubAdapter::with_urls(repo(), &github_url, format!("{github_url}/graphql"), "tok");
    let gitlab = GitLabAdapter::with_api_base(repo(), format!("{}/api/v4", gitlab_forge.base_url()), "tok");

    // Execute
    let on_github = github.list_closed_pull_requests(SINCE).expect("closed on GitHub");
    let on_gitlab = gitlab.list_closed_pull_requests(SINCE).expect("closed on GitLab");

    // Assert
    assert_eq!(on_github.iter().filter(|pr| pr.number == 7).count(), 1);
    assert!(on_github.iter().all(|pr| pr.number != 6));
    assert_eq!(on_gitlab.iter().map(|pr| pr.number).collect::<Vec<_>>(), [7]);
    assert_eq!(github_forge.requests().len(), 2, "GitHub is asked for no page past the first older pull request");
}

#[test]
fn github_lists_every_pull_request_that_closed_in_the_second_of_the_cursor_across_pages() {
    // Setup
    const SINCE: u64 = 1_767_225_600; // 2026-01-01T00:00:00Z
    let closed_at_the_cursor = |number: u64| {
        format!(
            r#"{{"number":{number},"title":"t","head":{{"ref":"h"}},"base":{{"ref":"main"}},"closed_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z"}}"#
        )
    };
    let forge = serving_two_pages(list_of(100, &closed_at_the_cursor(8)), list_of(1, &closed_at_the_cursor(7)));
    let url = forge.base_url();
    let github = GitHubAdapter::with_urls(repo(), &url, format!("{url}/graphql"), "tok");

    // Execute
    let closed = github.list_closed_pull_requests(SINCE).expect("closed");

    // Assert
    assert!(closed.iter().any(|pr| pr.number == 7), "the second page is read");
}

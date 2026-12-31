//! How each forge adapter approves a pull request in the name of the account that it authenticates as.

use egregore_factory_rules::ports::{CodeForge, HeadGuarded, RepoId};
use egregore_test_support::http::{MockHttpServer, MockResponse};
use serde_json::{Value, json};

use crate::forgejo::ForgejoAdapter;
use crate::github::GitHubAdapter;
use crate::gitlab::GitLabAdapter;

const TOKEN: &str = "the-operators-token";

/// Returns every adapter with [`TOKEN`] at `base`.
fn adapters(base: &str) -> [Box<dyn CodeForge>; 3] {
    let repo = || RepoId::parse("acme/app").expect("repo");
    [
        Box::new(GitHubAdapter::with_urls(repo(), base, format!("{base}/graphql"), TOKEN)),
        Box::new(GitLabAdapter::with_api_base(repo(), base, TOKEN)),
        Box::new(ForgejoAdapter::new(repo(), base, TOKEN)),
    ]
}

#[test]
fn an_approval_names_the_head_that_it_is_for() {
    // Setup
    let server = MockHttpServer::with_handler(|_| MockResponse::json(200, "{}")).expect("server");

    // Execute
    let approved = adapters(&server.base_url()).map(|forge| forge.approve_pull_request(7, "abc").expect("approved"));

    // Assert
    assert_eq!(approved, [HeadGuarded::Applied; 3]);
    let sent: Vec<(String, String, Value)> = server
        .requests()
        .into_iter()
        .filter(|sent| sent.method == "POST")
        .map(|sent| (sent.method, sent.path, serde_json::from_str(&sent.body).expect("JSON body")))
        .collect();
    let post = |path: &str, body| ("POST".to_owned(), path.to_owned(), body);
    assert_eq!(
        sent,
        [
            post("/repos/acme/app/pulls/7/reviews", json!({ "commit_id": "abc", "event": "APPROVE" })),
            post("/projects/acme%2Fapp/merge_requests/7/approve", json!({ "sha": "abc" })),
            post("/repos/acme/app/pulls/7/reviews", json!({ "commit_id": "abc", "event": "APPROVED" })),
        ]
    );
}

#[test]
fn a_refused_approval_gives_the_reason_of_the_forge_and_no_token() {
    // Setup
    let why = "Can not approve your own pull request";
    let answer = MockResponse::json(422, json!({ "message": why }).to_string());
    let server = MockHttpServer::with_handler(move |_| answer.clone()).expect("server");

    // Execute
    let refused = adapters(&server.base_url()).map(|forge| forge.approve_pull_request(7, "abc"));

    // Assert
    for refused in refused {
        let refused = refused.expect_err("refused").to_string();
        assert!(refused.contains(why) && !refused.contains(TOKEN), "{refused}");
    }
}

#[test]
fn a_gitlab_approval_of_a_head_that_moved_is_told_apart_from_a_refusal() {
    // Setup
    let answer = MockResponse::json(409, json!({ "message": "SHA does not match HEAD of source branch" }).to_string());
    let server = MockHttpServer::with_handler(move |request| {
        if request.method == "GET" { MockResponse::json(200, "{}") } else { answer.clone() }
    })
    .expect("server");
    let [_, gitlab, _] = adapters(&server.base_url());

    // Execute
    let approved = gitlab.approve_pull_request(7, "abc");

    // Assert
    assert_eq!(approved.expect("answered"), HeadGuarded::HeadMoved);
}

#[test]
fn a_gitlab_approval_first_takes_back_the_one_that_the_same_login_gave_an_earlier_head() {
    for (approved_by, expected) in [("Acme", vec!["unapprove", "approve"]), ("someone-else", vec!["approve"])] {
        // Setup
        let approvals = json!({ "approved_by": [{ "user": { "username": approved_by } }] }).to_string();
        let server = MockHttpServer::with_handler(move |request| match request.path.as_str() {
            "/user" => MockResponse::json(200, json!({ "username": "acme" }).to_string()),
            path if path.ends_with("/approvals") => MockResponse::json(200, approvals.clone()),
            _ => MockResponse::json(201, "{}"),
        })
        .expect("server");
        let [_, gitlab, _] = adapters(&server.base_url());

        // Execute
        let approved = gitlab.approve_pull_request(7, "abc").expect("approved");

        // Assert
        let posted = server.requests().into_iter().filter(|sent| sent.method == "POST");
        let posted: Vec<_> = posted.filter_map(|sent| Some(sent.path.rsplit_once('/')?.1.to_owned())).collect();
        assert_eq!((approved, posted), (HeadGuarded::Applied, expected.into_iter().map(str::to_owned).collect()));
    }
}

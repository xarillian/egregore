mod support;

use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egregore_adapters::github::GitHubAdapter;
use egregore_adapters::gitlab::GitLabAdapter;
use egregore_adapters::herdr::HerdrAdapter;
use egregore_adapters::ledger::SqliteLedger;
use egregore_adapters::linear::{LinearAdapter, LinearAuth};
use egregore_domain::config::LinearStates;
use egregore_domain::labels::EgregoreLabel;
use egregore_domain::ports::{DecisionFilter, DeliveryStatus, IssueId, LedgerStore, RepoId};
use egregore_engine::decisions::{AskRequest, answer_decision, ask_decision};
use support::{MockServer, RecordedRequest, TempRepo, create_executable_script};

fn json_body(req: &RecordedRequest) -> serde_json::Value {
    serde_json::from_str(&req.body).unwrap_or(serde_json::Value::Null)
}

#[test]
fn ask_then_answer_produces_one_hc_send_to_asking_terminal_and_handles_gone_terminal() {
    let dir = TempRepo::new("decisions-hc").expect("temp dir");
    let calls_log = dir.path.join("hc_calls.log");
    let msg_file = dir.path.join("hc_msg.txt");
    create_executable_script(
        &dir.path,
        "fake_hc.sh",
        &format!(
            r#"#!/usr/bin/env sh
set -eu
if [ "$1" = "send" ]; then
  if [ "$2" = "t999" ]; then
    printf '{{"error":{{"kind":"not_found","message":"no terminal t999"}}}}\n' >&2
    exit 3
  fi
  printf '%s\n' "$2" >> "{}"
  printf '%s' "$3" > "{}"
  exit 0
fi
exit 1
"#,
            calls_log.display(),
            msg_file.display()
        ),
    )
    .expect("fake hc");

    let github = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/repos/acme/app/issues/14/labels") => (201, "{}".to_owned()),
        ("DELETE", "/repos/acme/app/issues/14/labels/egregore%3Aawaiting-decision") => (200, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");

    let repo = RepoId::parse("acme/app").expect("repo");
    let tracker =
        GitHubAdapter::with_urls(repo.clone(), &github.base_url, format!("{}/graphql", github.base_url), "tok");
    let launcher = HerdrAdapter::with_bin(
        dir.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(20),
    );
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let opts = vec!["Option A".to_owned(), "Option B".to_owned()];

    let d1 = ask_decision(
        &tracker,
        &ledger,
        &AskRequest {
            repo: &repo,
            issue: &IssueId::GitHub(14),
            terminal: Some("t111"),
            question: "Which option?",
            options: &opts,
            recommendation: "Option A",
            context: "Needed for #14",
            now_epoch_secs: 1_700_000_000,
        },
    )
    .expect("ask live");

    let out = answer_decision(&tracker, &ledger, &launcher, d1, "Choose Option A", 1_700_000_060).expect("answer live");
    assert_eq!(out.delivery, DeliveryStatus::Delivered);
    let calls = fs::read_to_string(&calls_log).expect("read calls log");
    assert_eq!(calls.lines().collect::<Vec<_>>(), ["t111"]);
    let sent = fs::read_to_string(&msg_file).expect("read msg file");
    assert!(sent.contains(&format!("Decision #{d1}")), "{sent}");
    assert!(sent.contains("Which option?"), "{sent}");
    assert!(sent.contains("Choose Option A"), "{sent}");

    let d2 = ask_decision(
        &tracker,
        &ledger,
        &AskRequest {
            repo: &repo,
            issue: &IssueId::GitHub(14),
            terminal: Some("t999"),
            question: "Gone terminal?",
            options: &opts,
            recommendation: "Option B",
            context: "",
            now_epoch_secs: 1_700_000_100,
        },
    )
    .expect("ask gone");

    let gone_out =
        answer_decision(&tracker, &ledger, &launcher, d2, "Choose Option B", 1_700_000_160).expect("answer gone");
    assert_eq!(gone_out.delivery, DeliveryStatus::Undelivered);
    let second = answer_decision(&tracker, &ledger, &launcher, d2, "Choose Option A", 1_700_000_200)
        .expect_err("second answer must fail")
        .to_string();
    assert!(second.contains("2023-11-14T22:16:00Z"), "{second}");
    assert!(ledger.list_decisions(DecisionFilter::PendingOnly).expect("pending").is_empty());
    assert_eq!(ledger.list_decisions(DecisionFilter::All).expect("all").len(), 2);
}

#[test]
fn github_adds_awaiting_decision_on_first_ask_and_removes_on_last_answer() {
    let dir = TempRepo::new("decisions-gh").expect("temp dir");
    create_executable_script(&dir.path, "fake_hc.sh", "#!/usr/bin/env sh\nexit 0\n").expect("fake hc");
    let github = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/repos/acme/app/issues/7/labels") => (201, "{}".to_owned()),
        ("DELETE", "/repos/acme/app/issues/7/labels/egregore%3Aawaiting-decision") => (200, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");

    let repo = RepoId::parse("acme/app").expect("repo");
    let tracker =
        GitHubAdapter::with_urls(repo.clone(), &github.base_url, format!("{}/graphql", github.base_url), "tok");
    let launcher = HerdrAdapter::with_bin(
        dir.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(20),
    );
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let opts = vec!["A".to_owned(), "B".to_owned()];

    let d1 = ask_decision(
        &tracker,
        &ledger,
        &AskRequest {
            repo: &repo,
            issue: &IssueId::GitHub(7),
            terminal: Some("t1"),
            question: "Q1?",
            options: &opts,
            recommendation: "A",
            context: "",
            now_epoch_secs: 100,
        },
    )
    .expect("ask 1");
    assert_eq!(github.requests().len(), 1);
    assert_eq!(json_body(&github.requests()[0])["labels"], serde_json::json!(["egregore:awaiting-decision"]));

    let d2 = ask_decision(
        &tracker,
        &ledger,
        &AskRequest {
            repo: &repo,
            issue: &IssueId::GitHub(7),
            terminal: Some("t1"),
            question: "Q2?",
            options: &opts,
            recommendation: "B",
            context: "",
            now_epoch_secs: 200,
        },
    )
    .expect("ask 2");
    assert_eq!(github.requests().len(), 1);

    answer_decision(&tracker, &ledger, &launcher, d1, "A", 300).expect("answer 1");
    assert_eq!(github.requests().len(), 1);

    answer_decision(&tracker, &ledger, &launcher, d2, "B", 400).expect("answer 2");
    let requests = github.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].method, "DELETE");
    assert_eq!(requests[1].path, "/repos/acme/app/issues/7/labels/egregore%3Aawaiting-decision");
}

#[test]
fn gitlab_adds_awaiting_decision_on_first_ask_and_removes_on_last_answer() {
    let dir = TempRepo::new("decisions-gl").expect("temp dir");
    create_executable_script(&dir.path, "fake_hc.sh", "#!/usr/bin/env sh\nexit 0\n").expect("fake hc");
    let gitlab = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("PUT", "/projects/acme%2Fapp/issues/9") => (200, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("gitlab mock");

    let repo = RepoId::parse("acme/app").expect("repo");
    let tracker = GitLabAdapter::with_api_base(repo.clone(), &gitlab.base_url, "tok");
    let launcher = HerdrAdapter::with_bin(
        dir.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(20),
    );
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let opts = vec!["A".to_owned(), "B".to_owned()];

    let d1 = ask_decision(
        &tracker,
        &ledger,
        &AskRequest {
            repo: &repo,
            issue: &IssueId::GitLab(9),
            terminal: Some("t1"),
            question: "Q1?",
            options: &opts,
            recommendation: "A",
            context: "",
            now_epoch_secs: 100,
        },
    )
    .expect("ask 1");
    let d2 = ask_decision(
        &tracker,
        &ledger,
        &AskRequest {
            repo: &repo,
            issue: &IssueId::GitLab(9),
            terminal: Some("t1"),
            question: "Q2?",
            options: &opts,
            recommendation: "B",
            context: "",
            now_epoch_secs: 200,
        },
    )
    .expect("ask 2");
    assert_eq!(gitlab.requests().len(), 1);
    assert_eq!(json_body(&gitlab.requests()[0])["add_labels"], EgregoreLabel::AwaitingDecision.name());

    answer_decision(&tracker, &ledger, &launcher, d1, "A", 300).expect("answer 1");
    assert_eq!(gitlab.requests().len(), 1);

    answer_decision(&tracker, &ledger, &launcher, d2, "B", 400).expect("answer 2");
    let requests = gitlab.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(json_body(&requests[1])["remove_labels"], EgregoreLabel::AwaitingDecision.name());
}

#[test]
fn linear_creates_label_on_first_use_and_toggles_without_changing_workflow_state() {
    let dir = TempRepo::new("decisions-linear").expect("temp dir");
    create_executable_script(&dir.path, "fake_hc.sh", "#!/usr/bin/env sh\nexit 0\n").expect("fake hc");

    let label_created = Arc::new(Mutex::new(false));
    let label_created_ref = Arc::clone(&label_created);
    let linear = MockServer::start(move |req| {
        if req.method != "POST" || req.path != "/graphql" {
            return (404, "{}".to_owned());
        }
        let body = json_body(req);
        let query = body["query"].as_str().unwrap_or("");
        if query.contains("issue(id:") {
            return (
                200,
                serde_json::json!({
                    "data": {
                        "issue": {
                            "id": "lin-issue-1",
                            "identifier": "ENG-12",
                            "title": "Decide",
                            "description": "",
                            "state": { "name": "In Progress" },
                            "assignee": null,
                            "labels": { "nodes": [] },
                            "comments": { "nodes": [] },
                            "inverseRelations": { "nodes": [] },
                            "team": { "id": "team-1", "key": "ENG", "states": { "nodes": [] } }
                        }
                    }
                })
                .to_string(),
            );
        }
        if query.contains("issueLabels(") {
            let exists = *label_created_ref.lock().expect("lock");
            let nodes = if exists {
                serde_json::json!([{ "id": "lbl-await", "team": { "id": "team-1" } }])
            } else {
                serde_json::json!([])
            };
            return (200, serde_json::json!({ "data": { "issueLabels": { "nodes": nodes } } }).to_string());
        }
        if query.contains("issueLabelCreate(") {
            *label_created_ref.lock().expect("lock") = true;
            return (
                200,
                serde_json::json!({ "data": { "issueLabelCreate": { "success": true, "issueLabel": { "id": "lbl-await" } } } })
                    .to_string(),
            );
        }
        if query.contains("issueUpdate(") {
            return (200, serde_json::json!({ "data": { "issueUpdate": { "success": true } } }).to_string());
        }
        (404, "{}".to_owned())
    })
    .expect("linear mock");

    let repo = RepoId::parse("linear/workspace").expect("repo");
    let tracker = LinearAdapter::with_graphql_url(
        LinearAuth::ApiKey("tok".to_owned()),
        format!("{}/graphql", linear.base_url),
        LinearStates::default(),
    );
    let launcher = HerdrAdapter::with_bin(
        dir.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(20),
    );
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let opts = vec!["A".to_owned(), "B".to_owned()];

    let d1 = ask_decision(
        &tracker,
        &ledger,
        &AskRequest {
            repo: &repo,
            issue: &IssueId::Linear("ENG-12".to_owned()),
            terminal: Some("t1"),
            question: "Q1?",
            options: &opts,
            recommendation: "A",
            context: "",
            now_epoch_secs: 100,
        },
    )
    .expect("ask 1");
    let d2 = ask_decision(
        &tracker,
        &ledger,
        &AskRequest {
            repo: &repo,
            issue: &IssueId::Linear("ENG-12".to_owned()),
            terminal: Some("t1"),
            question: "Q2?",
            options: &opts,
            recommendation: "B",
            context: "",
            now_epoch_secs: 200,
        },
    )
    .expect("ask 2");

    answer_decision(&tracker, &ledger, &launcher, d1, "A", 300).expect("answer 1");
    answer_decision(&tracker, &ledger, &launcher, d2, "B", 400).expect("answer 2");

    let updates: Vec<serde_json::Value> = linear
        .requests()
        .into_iter()
        .map(|r| json_body(&r))
        .filter(|body| body["query"].as_str().is_some_and(|q| q.contains("issueUpdate(")))
        .collect();
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[0]["variables"]["input"]["addedLabelIds"], serde_json::json!(["lbl-await"]));
    assert!(updates[0]["variables"]["input"].get("stateId").is_none());
    assert_eq!(updates[1]["variables"]["input"]["removedLabelIds"], serde_json::json!(["lbl-await"]));
    assert!(updates[1]["variables"]["input"].get("stateId").is_none());
}

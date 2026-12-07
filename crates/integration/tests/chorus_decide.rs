//! Drives the local decision model adapter through a fake `chorus-decide` script.

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::time::Duration;

use egregore_adapters::chorus::ChorusDecideAdapter;
use egregore_adapters::github::GitHubAdapter;
use egregore_domain::decision::LocalDecisionModel;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{
    ClassificationRequest, ClassificationResponse, ClassifierBackend, ClassifierQuestion, IssueId, RepoId,
};
use egregore_engine::triage::issue::{IssueTriageOutcome, run_issue_triage};
use support::{ClassifierSet, MockServer, TempRepo, create_executable_script, write_standard_classifiers};

const BOUNDED_ANSWER: &str = r#"{"answers":{"scope":{"choice":"bounded","probabilities":{"bounded":0.9,"unbounded":0.1}}},"usage":{"input_tokens":42,"output_tokens":0}}"#;

/// Runs the stand-in through `sh` rather than executing it directly.
///
/// Tests write scripts while other test threads spawn processes. A child forked during the write holds the file open
/// until it execs, and executing a file open for writing fails with `Text file busy`. `sh` only reads the script.
fn script_command(dir: &TempRepo) -> Vec<String> {
    vec!["/bin/sh".to_owned(), dir.path.join("chorus-decide").display().to_string()]
}

/// Writes a `chorus-decide` stand-in that records its arguments and stdin, then runs `body`.
fn fake_decide(dir: &TempRepo, body: &str) -> io::Result<LocalDecisionModel> {
    let root = dir.path.display();
    let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{root}/args'\ncat > '{root}/request'\n{body}\n");
    create_executable_script(&dir.path, "chorus-decide", &script)?;
    Ok(LocalDecisionModel { path: dir.path.join("t-decision.gguf"), command: script_command(dir) })
}

/// Writes a `chorus-decide` stand-in that fails before reading any input, as a model that cannot load does.
fn failing_decide(dir: &TempRepo, body: &str) -> io::Result<LocalDecisionModel> {
    create_executable_script(&dir.path, "chorus-decide", &format!("#!/bin/sh\n{body}\n"))?;
    Ok(LocalDecisionModel { path: dir.path.join("t-decision.gguf"), command: script_command(dir) })
}

fn scope_request() -> ClassificationRequest {
    let criteria = BTreeMap::from([
        ("bounded".to_owned(), "Bounded.".to_owned()),
        ("unbounded".to_owned(), "Unbounded.".to_owned()),
    ]);
    let question = ClassifierQuestion { kind: "choice", instructions: "Is scope bounded?".to_owned(), criteria };
    ClassificationRequest {
        state: serde_json::json!({ "issue": { "title": "Add a flag" } }),
        questions: BTreeMap::from([("scope".to_owned(), question)]),
    }
}

fn decide(model: &LocalDecisionModel) -> Result<ClassificationResponse> {
    ChorusDecideAdapter::new("t-decision", model)?.evaluate(&scope_request())
}

/// Returns the classifier error message, or describes what came back instead.
fn classifier_error(result: Result<ClassificationResponse>) -> std::result::Result<String, String> {
    match result {
        Err(Error::Classifier(message)) => Ok(message),
        other => Err(format!("expected a classifier error, got {other:?}")),
    }
}

#[test]
fn answer_line_becomes_a_classification_from_the_named_local_model() {
    let dir = TempRepo::new("decide-answer").expect("temp dir");
    let model = fake_decide(&dir, &format!("echo '{BOUNDED_ANSWER}'")).expect("write fake chorus-decide");

    let response = decide(&model).expect("decision");

    assert_eq!(response.model, "chorus:t-decision");
    assert_eq!(response.usage.input_tokens, 42);
    assert_eq!(response.answers["scope"].choice, "bounded");
    assert_eq!(response.answers["scope"].probabilities["bounded"], 0.9);
}

#[test]
fn request_reaches_chorus_decide_as_one_json_line_after_the_model_path() {
    let dir = TempRepo::new("decide-request").expect("temp dir");
    let model = fake_decide(&dir, &format!("echo '{BOUNDED_ANSWER}'")).expect("write fake chorus-decide");

    decide(&model).expect("decision");

    let args = fs::read_to_string(dir.path.join("args")).expect("recorded args");
    assert_eq!(args.trim_end(), model.path.display().to_string());
    let request = fs::read_to_string(dir.path.join("request")).expect("recorded request");
    assert_eq!(request.lines().count(), 1, "{request}");
    let sent: serde_json::Value = serde_json::from_str(&request).expect("request JSON");
    assert_eq!(sent["state"]["issue"]["title"], "Add a flag");
    assert_eq!(sent["questions"]["scope"]["criteria"]["bounded"], "Bounded.");
}

#[test]
fn error_line_is_a_classifier_error_naming_the_code_and_message() {
    let dir = TempRepo::new("decide-error-line").expect("temp dir");
    let model =
        fake_decide(&dir, r#"echo '{"error":{"code":"CHORUS_ERROR_INVALID_REQUEST","message":"state is missing"}}'"#)
            .expect("write fake chorus-decide");

    let message = classifier_error(decide(&model)).expect("classifier error");

    assert!(message.contains("local decision model `t-decision`"), "{message}");
    assert!(message.contains("rejected the request with CHORUS_ERROR_INVALID_REQUEST: state is missing"), "{message}");
}

#[test]
fn model_that_fails_to_load_reports_its_exit_status_and_stderr() {
    let dir = TempRepo::new("decide-load-failure").expect("temp dir");
    let model = failing_decide(&dir, "echo 'chorus-decide: failed to load model: bad magic' >&2\nexit 1")
        .expect("write fake chorus-decide");

    let message = classifier_error(decide(&model)).expect("classifier error");

    assert!(message.contains("exited with"), "{message}");
    assert!(message.contains("failed to load model: bad magic"), "{message}");
    assert!(message.contains(&model.path.display().to_string()), "{message}");
}

#[test]
fn silent_failure_says_stderr_was_empty() {
    let dir = TempRepo::new("decide-silent-failure").expect("temp dir");
    let model = failing_decide(&dir, "exit 3").expect("write fake chorus-decide");

    let message = classifier_error(decide(&model)).expect("classifier error");

    assert!(message.contains("nothing on stderr"), "{message}");
}

#[test]
fn garbage_output_is_a_classifier_error_quoting_the_line() {
    let dir = TempRepo::new("decide-garbage").expect("temp dir");
    let model = fake_decide(&dir, "echo 'llama_model_load: not json at all'").expect("write fake chorus-decide");

    let message = classifier_error(decide(&model)).expect("classifier error");

    assert!(message.contains("printed a line that is not a decision"), "{message}");
    assert!(message.contains("llama_model_load: not json at all"), "{message}");
}

#[test]
fn line_with_neither_answers_nor_error_is_a_classifier_error() {
    let dir = TempRepo::new("decide-empty-line").expect("temp dir");
    let model = fake_decide(&dir, r#"echo '{"usage":{"input_tokens":3}}'"#).expect("write fake chorus-decide");

    let message = classifier_error(decide(&model)).expect("classifier error");

    assert!(message.contains("printed neither answers nor an error"), "{message}");
}

#[test]
fn clean_exit_without_output_is_a_classifier_error() {
    let dir = TempRepo::new("decide-no-output").expect("temp dir");
    let model = fake_decide(&dir, "exit 0").expect("write fake chorus-decide");

    let message = classifier_error(decide(&model)).expect("classifier error");

    assert!(message.contains("exited without printing an answer"), "{message}");
}

#[test]
fn missing_command_is_a_classifier_error_pointing_at_the_config() {
    let dir = TempRepo::new("decide-missing").expect("temp dir");
    let model = LocalDecisionModel {
        path: dir.path.join("t-decision.gguf"),
        command: vec![dir.path.join("no-such-chorus-decide").display().to_string()],
    };

    let message = classifier_error(decide(&model)).expect("classifier error");

    assert!(message.contains("could not start"), "{message}");
    assert!(message.contains("decision.models.t-decision.command"), "{message}");
}

#[test]
fn hung_process_is_stopped_once_the_timeout_passes() {
    let dir = TempRepo::new("decide-hang").expect("temp dir");
    let model = failing_decide(&dir, "exec sleep 30").expect("write fake chorus-decide");
    let adapter =
        ChorusDecideAdapter::new("t-decision", &model).expect("adapter").with_timeout(Duration::from_millis(200));

    let message = classifier_error(adapter.evaluate(&scope_request())).expect("classifier error");

    assert!(message.contains("gave no answer within 200ms; egregore stopped it"), "{message}");
}

#[test]
fn empty_command_is_rejected_when_building_the_adapter() {
    let model = LocalDecisionModel { path: "/models/t-decision.gguf".into(), command: Vec::new() };

    let result = ChorusDecideAdapter::new("t-decision", &model);

    assert!(matches!(result, Err(Error::Config(message)) if message.contains("decision.models.t-decision.command")));
}

#[test]
fn issue_triage_with_a_local_model_holds_the_issue_in_that_models_name() {
    let repo = TempRepo::new("decide-triage").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");
    let model = fake_decide(
        &repo,
        r#"echo '{"answers":{"scope":{"choice":"unbounded","probabilities":{"bounded":0.4,"unbounded":0.6}}},"usage":{"input_tokens":7,"output_tokens":0}}'"#,
    ).expect("write fake chorus-decide");
    let github_server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/graphql") => (200, issue_graphql()),
        ("DELETE", "/repos/xarillian/work/issues/23/labels/egregore%3Atriage") => (204, String::new()),
        ("POST", "/repos/xarillian/work/issues/23/labels") => (200, "[]".to_owned()),
        ("GET", "/repos/xarillian/work/issues/23/comments?per_page=100") => (200, "[]".to_owned()),
        ("POST", "/repos/xarillian/work/issues/23/comments") => (201, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");
    let tracker = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/work").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let local = ChorusDecideAdapter::new("t-decision", &model).expect("adapter");

    let outcome = run_issue_triage(&tracker, Some(&local), "xarillian/work", &IssueId::GitHub(23), &repo.path, None)
        .expect("triage runs");

    let IssueTriageOutcome::NotReady(reasons) = outcome else { panic!("expected the local model to hold the issue") };
    assert!(reasons[0].contains("t-decision put 0.40"), "{reasons:?}");
    let request = fs::read_to_string(repo.path.join("request")).expect("recorded request");
    assert!(request.contains("Everything, everywhere."), "{request}");
}

#[test]
fn process_that_exits_before_reading_the_request_is_a_classifier_error() {
    let dir = TempRepo::new("decide-unread").expect("temp dir");
    let model = failing_decide(&dir, &format!("echo '{BOUNDED_ANSWER}'")).expect("write fake chorus-decide");
    let mut request = scope_request();
    request.state = serde_json::json!({ "diff": "x".repeat(4 * 1024 * 1024) });

    let result = ChorusDecideAdapter::new("t-decision", &model).expect("adapter").evaluate(&request);

    let message = classifier_error(result).expect("classifier error");
    assert!(message.contains("could not send the request"), "{message}");
}

fn issue_graphql() -> String {
    serde_json::json!({
        "data": {
            "repository": {
                "issue": {
                    "number": 23,
                    "title": "Rewrite the world",
                    "body": "# Description\n\nEverything, everywhere.",
                    "issueType": { "name": "Feature" },
                    "labels": { "nodes": [{ "name": "egregore:triage" }] },
                    "blockedBy": { "nodes": [] },
                    "comments": { "nodes": [] }
                }
            }
        }
    })
    .to_string()
}

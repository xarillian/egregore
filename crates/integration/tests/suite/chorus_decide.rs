//! Drives the local decision model adapter through a fake `chorus-decide` script.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use crate::support::{
    ClassifierSet, MockServer, TempRepo, create_executable_script, github_status_reply, write_standard_classifiers,
};
use egregore_factory_classify::chorus::{ChorusDecideAdapter, DecisionQueue};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::decision::LocalDecisionModel;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    ClassificationRequest, ClassificationResponse, ClassifierBackend, ClassifierQuestion, IssueId, RepoId,
};
use egregore_factory_workflows::triage::issue::{IssueTriageOutcome, TriagedProject, run_issue_triage};

const BOUNDED_ANSWER: &str = r#"{"answers":{"scope":{"choice":"bounded","probabilities":{"bounded":0.9,"unbounded":0.1}}},"usage":{"input_tokens":42,"output_tokens":0}}"#;

/// Writes a `chorus-decide` stand-in that records its arguments and stdin, then runs `body`.
fn fake_decide(dir: &TempRepo, body: &str) -> io::Result<LocalDecisionModel> {
    let root = dir.path.display();
    let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{root}/args'\ncat > '{root}/request'\n{body}\n");
    create_executable_script(&dir.path, "chorus-decide", &script)?;
    Ok(LocalDecisionModel {
        path: dir.path.join("t-decision.gguf"),
        command: vec![dir.path.join("chorus-decide").display().to_string()],
    })
}

/// Writes a `chorus-decide` stand-in that fails before reading any input, as a model that cannot load does.
fn failing_decide(dir: &TempRepo, body: &str) -> io::Result<LocalDecisionModel> {
    create_executable_script(&dir.path, "chorus-decide", &format!("#!/bin/sh\n{body}\n"))?;
    Ok(LocalDecisionModel {
        path: dir.path.join("t-decision.gguf"),
        command: vec![dir.path.join("chorus-decide").display().to_string()],
    })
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

/// Builds an adapter for `model` whose queue sits beside the model file, apart from this machine's queue.
fn adapter(model: &LocalDecisionModel) -> Result<ChorusDecideAdapter> {
    ChorusDecideAdapter::new("t-decision", model, DecisionQueue::at(model.path.with_file_name("queue")))
}

fn decide(model: &LocalDecisionModel) -> Result<ClassificationResponse> {
    adapter(model)?.evaluate(&scope_request())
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
    let impatient = adapter(&model).expect("adapter").with_timeout(Duration::from_millis(200));

    let message = classifier_error(impatient.evaluate(&scope_request())).expect("classifier error");

    assert!(message.contains("gave no answer within 200ms; egregore stopped it"), "{message}");
}

#[test]
fn empty_command_is_rejected_when_building_the_adapter() {
    let model = LocalDecisionModel { path: "/models/t-decision.gguf".into(), command: Vec::new() };

    let result = adapter(&model);

    assert!(matches!(result, Err(Error::Config(message)) if message.contains("decision.models.t-decision.command")));
}

/// Sets `model` to run with a context of `tokens`.
fn with_context_size(mut model: LocalDecisionModel, tokens: usize) -> LocalDecisionModel {
    model.command.extend(["--context-size".to_owned(), tokens.to_string()]);
    model
}

/// Returns the context size, in tokens, that the scope request fills exactly at three bytes a token.
fn scope_request_tokens() -> serde_json::Result<usize> {
    Ok(serde_json::to_string(&scope_request())?.len().div_ceil(3))
}

#[test]
fn request_that_fills_the_context_exactly_runs() {
    let dir = TempRepo::new("decide-fits").expect("temp dir");
    let model = fake_decide(&dir, &format!("echo '{BOUNDED_ANSWER}'")).expect("write fake chorus-decide");

    let response = decide(&with_context_size(model, scope_request_tokens().expect("request size"))).expect("decision");

    assert_eq!(response.answers["scope"].choice, "bounded");
}

#[test]
fn request_one_token_over_the_context_is_refused_without_starting_the_model() {
    let dir = TempRepo::new("decide-too-big").expect("temp dir");
    let model = fake_decide(&dir, &format!("echo '{BOUNDED_ANSWER}'")).expect("write fake chorus-decide");
    let tokens = scope_request_tokens().expect("request size");

    let result = decide(&with_context_size(model, tokens - 1));

    let Err(Error::TooLargeForModel(message)) = result else { panic!("expected a too-large refusal, got {result:?}") };

    let expected = format!("the request is about {tokens} tokens, more than the model's {}-token context", tokens - 1);
    assert!(message.contains(&expected), "{message}");
    assert!(!dir.path.join("args").exists(), "the model started");
}

/// Writes a `chorus-decide` stand-in that appends its first argument to `order`, holds the model a moment, and notes
/// in `overlapped` when another stand-in was running at the same time.
fn slow_decide(dir: &TempRepo) -> io::Result<PathBuf> {
    let root = dir.path.display();
    let script = format!(
        "#!/bin/sh\ncat > /dev/null\nmkdir '{root}/running' 2>/dev/null || touch '{root}/overlapped'\necho \"$1\" >> \
         '{root}/order'\nsleep 0.3\nrmdir '{root}/running'\necho '{BOUNDED_ANSWER}'\n"
    );
    create_executable_script(&dir.path, "chorus-decide", &script)?;
    Ok(dir.path.join("chorus-decide"))
}

/// Builds a caller of the slow stand-in that records itself as `name`, sharing the queue beside the model file.
fn caller(dir: &TempRepo, script: &std::path::Path, name: &str) -> Result<ChorusDecideAdapter> {
    adapter(&LocalDecisionModel {
        path: dir.path.join("t-decision.gguf"),
        command: vec![script.display().to_string(), name.to_owned()],
    })
}

fn recorded_order(dir: &TempRepo) -> io::Result<Vec<String>> {
    match fs::read_to_string(dir.path.join("order")) {
        Ok(order) => Ok(order.lines().map(str::to_owned).collect()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

fn tickets_in_queue(dir: &TempRepo) -> io::Result<usize> {
    let entries = match fs::read_dir(dir.path.join("queue")) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err),
    };
    let mut tickets = 0;
    for entry in entries {
        tickets += usize::from(entry?.path().extension().is_some_and(|ext| ext == "ticket"));
    }
    Ok(tickets)
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn callers_take_turns_at_the_model_in_the_order_they_asked() {
    let dir = TempRepo::new("decide-order").expect("temp dir");
    let script = slow_decide(&dir).expect("write fake chorus-decide");
    let [first, second, third] = ["first", "second", "third"].map(|name| caller(&dir, &script, name).expect("adapter"));

    thread::scope(|scope| {
        let mut runs = vec![scope.spawn(|| first.evaluate(&scope_request()))];
        wait_until("the first caller runs", || recorded_order(&dir).is_ok_and(|order| order == ["first"]));
        runs.push(scope.spawn(|| second.evaluate(&scope_request())));
        wait_until("the second caller queues", || tickets_in_queue(&dir).is_ok_and(|tickets| tickets == 2));
        runs.push(scope.spawn(|| third.evaluate(&scope_request())));
        for run in runs {
            run.join().expect("caller thread").expect("decision");
        }
    });

    assert_eq!(recorded_order(&dir).expect("recorded order"), ["first", "second", "third"]);
    assert!(!dir.path.join("overlapped").exists(), "two model processes ran at once");
    assert_eq!(tickets_in_queue(&dir).expect("queue"), 0);
}

#[test]
fn ticket_left_by_a_caller_that_died_does_not_hold_up_the_line() {
    let dir = TempRepo::new("decide-dead-caller").expect("temp dir");
    let model = fake_decide(&dir, &format!("echo '{BOUNDED_ANSWER}'")).expect("write fake chorus-decide");
    let abandoned = dir.path.join("queue/00000000000000000000.ticket");
    fs::create_dir_all(dir.path.join("queue")).expect("queue dir");
    fs::write(&abandoned, "").expect("abandoned ticket");

    decide(&model).expect("decision");

    assert!(!abandoned.exists(), "the abandoned ticket is still queued");
}

#[test]
fn issue_triage_with_a_local_model_holds_the_issue_in_that_models_name() {
    let repo = TempRepo::new("decide-triage").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");
    let model = fake_decide(
        &repo,
        r#"echo '{"answers":{"scope":{"choice":"unbounded","probabilities":{"bounded":0.4,"unbounded":0.6}}},"usage":{"input_tokens":7,"output_tokens":0}}'"#,
    ).expect("write fake chorus-decide");
    let github_server = MockServer::start(|req| {
        if let Some(reply) = github_status_reply(req) {
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/graphql") => (200, issue_graphql()),
            ("POST", "/repos/xarillian/work/issues/23/labels") => (200, "[]".to_owned()),
            ("GET", "/repos/xarillian/work/issues/23/comments?per_page=100&page=1") => (200, "[]".to_owned()),
            ("POST", "/repos/xarillian/work/issues/23/comments") => (201, "{}".to_owned()),
            _ => (404, "{}".to_owned()),
        }
    })
    .expect("github mock");
    let tracker = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/work").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let local = adapter(&model).expect("adapter");

    let outcome = run_issue_triage(
        &tracker,
        Some(&local),
        &RepoId::parse("xarillian/work").expect("repo"),
        &IssueId::GitHub(23),
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path).expect("manifest"), path: &repo.path },
        None,
    )
    .expect("triage runs");

    let IssueTriageOutcome::NotReady(reasons) = outcome else { panic!("expected the local model to hold the issue") };
    assert!(reasons[0].contains("t-decision put 0.40"), "{reasons:?}");
    let request = fs::read_to_string(repo.path.join("request")).expect("recorded request");
    assert!(request.contains("Everything, everywhere."), "{request}");
}

#[test]
fn process_that_exits_before_reading_the_request_is_a_classifier_error() {
    let dir = TempRepo::new("decide-unread").expect("temp dir");
    let mut model = failing_decide(&dir, &format!("echo '{BOUNDED_ANSWER}'")).expect("write fake chorus-decide");
    model.command.extend(["--context-size".to_owned(), "4194304".to_owned()]);
    let mut request = scope_request();
    request.state = serde_json::json!({ "diff": "x".repeat(4 * 1024 * 1024) });

    let result = adapter(&model).expect("adapter").evaluate(&request);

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
                    "status": { "name": "Todo" },
                    "labels": { "nodes": [] },
                    "blockedBy": { "nodes": [] },
                    "comments": { "nodes": [] }
                }
            }
        }
    })
    .to_string()
}

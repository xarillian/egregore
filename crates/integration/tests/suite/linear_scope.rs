//! Checks which Linear issues egregore sees and assigns once `[queue]` names a project or assignees.

use crate::support::{
    ClassifierSet, FixedModel, MockServer, RecordedRequest, TempRepo, path_snag, write_standard_classifiers,
};
use egregore_factory_forge::linear::{LinearAdapter, LinearAuth};
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::{LinearStates, ProjectConfig};
use egregore_factory_rules::daemon::QueuedIssue;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::labels::Priority;
use egregore_factory_rules::ports::{IssueDraft, IssueId, IssueTracker, RepoId};
use egregore_factory_rules::templates::SNAG;
use egregore_factory_workflows::snags::{SnagDestination, SnagReportOutcome, report_snag};
use egregore_factory_workflows::triage::issue::{IssueTriageOutcome, TriagedProject, run_issue_triage};
use serde_json::{Value, json};

const LINEAR_TEAM: &str = "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n";
const VIEWER_ID: &str = "user-viewer";
const OPEN_ISSUE: &str = "## Description\n\nBounded work.";
const UNSETTLED_ISSUE: &str = "## Description\n\nStuff.\n\n## Open\n\n- Unsettled choice.";

/// Lists a team's workflow states as `(id, name, type)`.
type TeamStates = &'static [(&'static str, &'static str, &'static str)];

const OPS_STATES: TeamStates = &[
    ("st-backlog", "Backlog", "backlog"),
    ("st-todo", "Todo", "unstarted"),
    ("st-queued", "Queued", "unstarted"),
    ("st-agent-queue", "Agent Queue", "unstarted"),
    ("st-in-progress", "In Progress", "started"),
];

/// Answers the Linear GraphQL calls egregore makes, knowing `projects` by ID and one issue assigned to `assignee`.
fn linear_server(
    projects: &'static [&'static str],
    description: &'static str,
    assignee: Option<&'static str>,
) -> std::io::Result<MockServer> {
    linear_server_with_states(projects, description, assignee, OPS_STATES)
}

fn linear_server_with_states(
    projects: &'static [&'static str],
    description: &'static str,
    assignee: Option<&'static str>,
    states: TeamStates,
) -> std::io::Result<MockServer> {
    let states: Vec<Value> =
        states.iter().map(|(id, name, kind)| json!({ "id": id, "name": name, "type": kind })).collect();
    MockServer::start(move |req| {
        let data = if req.body.contains("projects(filter") {
            json!({ "projects": { "nodes": projects.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>() } })
        } else if req.body.contains("issues(first") {
            json!({ "issues": { "nodes": [{
                "identifier": "OPS-7",
                "title": "Factory work",
                "priority": 2,
                "createdAt": "2026-12-02T00:00:00Z",
                "branchName": "ops-7-factory-work",
                "state": { "name": "Agent Queue" },
                "labels": { "nodes": [] },
                "inverseRelations": { "nodes": [] }
            }] } })
        } else if req.body.contains("viewer {") {
            json!({ "viewer": { "id": VIEWER_ID } })
        } else if req.body.contains("issueUpdate") {
            json!({ "issueUpdate": { "success": true } })
        } else if req.body.contains("commentCreate") {
            json!({ "commentCreate": { "success": true } })
        } else if req.body.contains("teams(filter") {
            json!({ "teams": { "nodes": [{ "id": "team-ops", "key": "OPS", "states": { "nodes": states } }] } })
        } else if req.body.contains("issueLabels(filter") {
            json!({ "issueLabels": { "nodes": [{ "id": "label-any", "team": null }] } })
        } else if req.body.contains("issueCreate") {
            json!({ "issueCreate": { "success": true, "issue": { "identifier": "OPS-12" } } })
        } else {
            json!({ "issue": {
                "id": "uuid-ops-7",
                "identifier": "OPS-7",
                "title": "Factory work",
                "description": description,
                "state": { "name": "Queued" },
                "assignee": assignee.map(|id| json!({ "id": id })),
                "labels": { "nodes": [] },
                "comments": { "nodes": [] },
                "inverseRelations": { "nodes": [] },
                "team": { "id": "team-ops", "key": "OPS", "states": { "nodes": states } }
            } })
        };
        (200, json!({ "data": data }).to_string())
    })
}

/// Builds the adapter the way the CLI does, from the `[tracker]` and `[queue]` tables of `manifest`.
fn tracker_for(manifest: &str, server: &MockServer) -> Result<LinearAdapter> {
    let config = ProjectConfig::parse(manifest)?;
    Ok(LinearAdapter::with_graphql_url(
        LinearAuth::ApiKey("lin_key".to_owned()),
        &server.base_url,
        config.tracker.states.clone(),
    )
    .with_tracker(&config.tracker)
    .with_queue(config.queue_filter()))
}

fn list(manifest: &str, server: &MockServer) -> Result<Vec<QueuedIssue>> {
    tracker_for(manifest, server)?.list_open_issues()
}

/// Answers for a team that holds only `states`.
fn linear_team_with(states: TeamStates) -> std::io::Result<MockServer> {
    linear_server_with_states(&[], OPEN_ISSUE, None, states)
}

/// Returns the GraphQL variables a request sent, or its raw body when it is not JSON, so an assertion shows it.
fn variables(request: &RecordedRequest) -> Value {
    serde_json::from_str::<Value>(&request.body)
        .map_or_else(|_| Value::String(request.body.clone()), |body| body["variables"].clone())
}

fn sent(server: &MockServer, operation: &str) -> Vec<Value> {
    server.requests().iter().filter(|r| r.body.contains(operation)).map(variables).collect()
}

fn listing_filter(server: &MockServer) -> Value {
    let listings = sent(server, "issues(first");
    assert_eq!(listings.len(), 1, "one listing call");
    listings[0]["filter"].clone()
}

/// Returns the conditions the listing puts on unclaimed issues, after their states and assignees.
fn unclaimed_conditions(filter: &Value) -> Vec<Value> {
    filter["or"][1]["and"].as_array().map(|parts| parts[2..].to_vec()).unwrap_or_default()
}

fn unclaimed_assignees(filter: &Value) -> Value {
    filter["or"][1]["and"][1]["or"].clone()
}

const VIEWER_OR_NOBODY: &str = "[queue]\nassignee = [\"@daemon\", \"@none\"]\n";
const VIEWER_ONLY: &str = "[queue]\nassignee = [\"@daemon\"]\n";
const IN_FACTORY: &str = "[queue]\nproject = \"Factory\"\n";

#[test]
fn listing_without_queue_asks_for_claimed_issues_and_unclaimed_ones_held_by_the_viewer_or_nobody() {
    let linear = linear_server(&[], OPEN_ISSUE, None).expect("linear mock");

    let issues = list(LINEAR_TEAM, &linear).expect("listing");

    assert_eq!(issues.len(), 1);
    let filter = listing_filter(&linear);
    assert_eq!(filter["team"], json!({ "key": { "eq": "OPS" } }));
    assert_eq!(filter["or"][0], json!({ "state": { "name": { "in": ["In Progress"] } } }));
    assert_eq!(filter["or"][1]["and"][0], json!({ "state": { "name": { "in": ["Queued", "Todo", "Agent Queue"] } } }));
    assert_eq!(
        unclaimed_assignees(&filter),
        json!([{ "assignee": { "isMe": { "eq": true } } }, { "assignee": { "null": true } }]),
        "no maintainer is set, so only the viewer or nobody"
    );
    assert!(unclaimed_conditions(&filter).is_empty(), "{filter}");
}

#[test]
fn listing_with_a_project_asks_linear_for_that_projects_issues_only() {
    let linear = linear_server(&["proj-factory"], OPEN_ISSUE, None).expect("linear mock");

    let issues = list(&format!("{LINEAR_TEAM}{IN_FACTORY}"), &linear).expect("listing");

    assert_eq!(issues.iter().map(|i| i.issue_id.clone()).collect::<Vec<_>>(), [IssueId::Linear("OPS-7".to_owned())]);
    assert_eq!(sent(&linear, "projects(filter"), [json!({ "name": "Factory" })]);
    let filter = listing_filter(&linear);
    assert_eq!(unclaimed_conditions(&filter), [json!({ "project": { "id": { "eq": "proj-factory" } } })]);
    assert_eq!(filter["team"], json!({ "key": { "eq": "OPS" } }));
}

#[test]
fn listing_a_project_linear_does_not_know_fails_naming_it() {
    let linear = linear_server(&[], OPEN_ISSUE, None).expect("linear mock");

    let err = list(&format!("{LINEAR_TEAM}{IN_FACTORY}"), &linear).expect_err("unknown");

    assert!(err.to_string().contains("Linear project `Factory` was not found"), "{err}");
    assert!(sent(&linear, "issues(first").is_empty(), "never lists the team instead");
}

#[test]
fn listing_a_project_name_linear_holds_twice_fails_naming_it() {
    let linear = linear_server(&["proj-a", "proj-b"], OPEN_ISSUE, None).expect("linear mock");

    let err = list(&format!("{LINEAR_TEAM}{IN_FACTORY}"), &linear).expect_err("ambiguous");

    assert!(err.to_string().contains("more than one project named `Factory`"), "{err}");
    assert!(sent(&linear, "issues(first").is_empty(), "never lists the team instead");
}

#[test]
fn listing_for_the_viewer_or_nobody_leaves_out_other_assignees() {
    let linear = linear_server(&[], OPEN_ISSUE, None).expect("linear mock");

    list(&format!("{LINEAR_TEAM}{VIEWER_OR_NOBODY}"), &linear).expect("listing");

    let filter = listing_filter(&linear);
    assert_eq!(
        unclaimed_assignees(&filter),
        json!([{ "assignee": { "isMe": { "eq": true } } }, { "assignee": { "null": true } }])
    );
    assert!(unclaimed_conditions(&filter).is_empty(), "{filter}");
}

#[test]
fn listing_for_the_viewer_asks_linear_for_the_viewers_issues_only() {
    let linear = linear_server(&[], OPEN_ISSUE, None).expect("linear mock");

    list(&format!("{LINEAR_TEAM}{VIEWER_ONLY}"), &linear).expect("listing");

    let filter = listing_filter(&linear);
    assert_eq!(unclaimed_assignees(&filter), json!([{ "assignee": { "isMe": { "eq": true } } }]));
    assert_eq!(filter["team"], json!({ "key": { "eq": "OPS" } }));
}

#[test]
fn listing_with_both_asks_for_the_projects_issues_held_by_the_viewer_or_nobody() {
    let linear = linear_server(&["proj-factory"], OPEN_ISSUE, None).expect("linear mock");
    let manifest = format!("{LINEAR_TEAM}{VIEWER_OR_NOBODY}project = \"Factory\"");

    list(&manifest, &linear).expect("listing");

    let filter = listing_filter(&linear);
    assert_eq!(unclaimed_conditions(&filter), [json!({ "project": { "id": { "eq": "proj-factory" } } })]);
    assert_eq!(
        unclaimed_assignees(&filter),
        json!([{ "assignee": { "isMe": { "eq": true } } }, { "assignee": { "null": true } }])
    );
}

/// Triages OPS-7 in a checkout whose manifest is `manifest`, with a model that finds every issue bounded.
fn triage(manifest: &str, linear: &MockServer) -> std::result::Result<IssueTriageOutcome, Box<dyn std::error::Error>> {
    let repo = TempRepo::new("linear-scope-triage")?;
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly)?;
    repo.write(".agents/egregore.toml", &format!("default_branch = \"main\"\n\n{manifest}"))?;
    let model = FixedModel::answering("scope", "bounded", 0.92, "unbounded");
    let issue = IssueId::Linear("OPS-7".to_owned());
    Ok(run_issue_triage(
        &tracker_for(manifest, linear)?,
        Some(&model),
        &RepoId::parse("acme/billing")?,
        &issue,
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path)?, path: &repo.path },
        None,
    )?)
}

#[test]
fn passing_triage_assigns_an_unassigned_issue_to_the_viewer_in_the_ready_move() {
    let linear = linear_server(&[], OPEN_ISSUE, None).expect("linear mock");

    let outcome = triage(&format!("{LINEAR_TEAM}{VIEWER_OR_NOBODY}"), &linear).expect("triage");

    assert_eq!(outcome, IssueTriageOutcome::Ready);
    let updates = sent(&linear, "issueUpdate");
    assert_eq!(
        updates,
        [json!({ "id": "uuid-ops-7", "input": { "stateId": "st-agent-queue", "assigneeId": VIEWER_ID } })]
    );
}

#[test]
fn passing_triage_leaves_an_assigned_issue_with_its_assignee() {
    let linear = linear_server(&[], OPEN_ISSUE, Some("user-someone")).expect("linear mock");

    let outcome = triage(&format!("{LINEAR_TEAM}{VIEWER_OR_NOBODY}"), &linear).expect("triage");

    assert_eq!(outcome, IssueTriageOutcome::Ready);
    assert_eq!(sent(&linear, "issueUpdate"), [json!({ "id": "uuid-ops-7", "input": { "stateId": "st-agent-queue" } })]);
    assert!(sent(&linear, "viewer {").is_empty());
}

#[test]
fn failing_triage_assigns_nobody() {
    let linear = linear_server(&[], UNSETTLED_ISSUE, None).expect("linear mock");

    let outcome = triage(&format!("{LINEAR_TEAM}{VIEWER_OR_NOBODY}"), &linear).expect("triage");

    assert!(matches!(outcome, IssueTriageOutcome::NotReady(_)), "{outcome:?}");
    assert_eq!(sent(&linear, "issueUpdate"), [json!({ "id": "uuid-ops-7", "input": { "stateId": "st-todo" } })]);
    assert!(sent(&linear, "viewer {").is_empty());
}

#[test]
fn passing_triage_assigns_nobody_when_the_manifest_leaves_the_assignees_to_the_default() {
    let linear = linear_server(&[], OPEN_ISSUE, None).expect("linear mock");

    let outcome = triage(&format!("{LINEAR_TEAM}[queue]\nlabels = [\"agent\"]\n"), &linear).expect("triage");

    assert_eq!(outcome, IssueTriageOutcome::Ready);
    assert_eq!(sent(&linear, "issueUpdate"), [json!({ "id": "uuid-ops-7", "input": { "stateId": "st-agent-queue" } })]);
    assert!(sent(&linear, "viewer {").is_empty());
}

#[test]
fn passing_triage_leaves_an_unassigned_issue_unassigned_when_only_the_viewers_issues_count() {
    let linear = linear_server(&[], OPEN_ISSUE, None).expect("linear mock");

    let outcome = triage(&format!("{LINEAR_TEAM}{VIEWER_ONLY}"), &linear).expect("triage");

    assert_eq!(outcome, IssueTriageOutcome::Ready);
    assert_eq!(sent(&linear, "issueUpdate"), [json!({ "id": "uuid-ops-7", "input": { "stateId": "st-agent-queue" } })]);
    assert!(sent(&linear, "viewer {").is_empty());
}

#[test]
fn claiming_an_unassigned_issue_assigns_it_to_the_viewer_in_the_claimed_move() {
    // Setup
    let linear = linear_server(&[], OPEN_ISSUE, None).expect("linear mock");
    let tracker = tracker_for(LINEAR_TEAM, &linear).expect("tracker");

    // Execute
    tracker.claim_issue(&IssueId::Linear("OPS-7".to_owned())).expect("claim");

    // Assert
    assert_eq!(
        sent(&linear, "issueUpdate"),
        [json!({ "id": "uuid-ops-7", "input": { "stateId": "st-in-progress", "assigneeId": VIEWER_ID } })]
    );
}

#[test]
fn claiming_an_assigned_issue_leaves_its_assignee() {
    // Setup
    let linear = linear_server(&[], OPEN_ISSUE, Some("user-someone")).expect("linear mock");
    let tracker = tracker_for(LINEAR_TEAM, &linear).expect("tracker");

    // Execute
    tracker.claim_issue(&IssueId::Linear("OPS-7".to_owned())).expect("claim");

    // Assert
    assert_eq!(sent(&linear, "issueUpdate"), [json!({ "id": "uuid-ops-7", "input": { "stateId": "st-in-progress" } })]);
    assert!(sent(&linear, "viewer {").is_empty());
}

#[test]
fn listing_a_ready_issue_assigns_nobody() {
    // Setup
    let linear = linear_server(&[], OPEN_ISSUE, None).expect("linear mock");

    // Execute
    list(LINEAR_TEAM, &linear).expect("listing");

    // Assert
    assert!(sent(&linear, "issueUpdate").is_empty());
}

#[test]
fn triage_reads_a_named_issue_outside_the_configured_project() {
    let linear = linear_server(&[], OPEN_ISSUE, Some("user-someone")).expect("linear mock");

    let outcome = triage(&format!("{LINEAR_TEAM}{VIEWER_OR_NOBODY}project = \"Factory\""), &linear).expect("triage");

    assert_eq!(outcome, IssueTriageOutcome::Ready);
    assert!(sent(&linear, "projects(filter").is_empty(), "triage never filters by project");
}

/// Reports a new snag to the tracker `manifest` describes, at the priority the manifest gives it.
fn file_snag(manifest: &str, linear: &MockServer) -> Result<SnagReportOutcome> {
    let priorities = ProjectConfig::parse(manifest)?.snags.priorities;
    report_snag(
        &SqliteLedger::open_in_memory()?,
        Some(SnagDestination { tracker: &tracker_for(manifest, linear)?, priorities, template: &SNAG.as_shipped() }),
        &path_snag(),
    )
}

fn created_state_ids(linear: &MockServer) -> Vec<Value> {
    sent(linear, "issueCreate").iter().map(|variables| variables["stateId"].clone()).collect()
}

#[test]
fn issues_filed_on_the_tracker_join_its_configured_project() {
    // Setup
    let linear = linear_server(&["proj-factory"], OPEN_ISSUE, None).expect("linear mock");

    // Execute
    let outcome = file_snag(&format!("{LINEAR_TEAM}{IN_FACTORY}"), &linear).expect("snag");

    // Assert
    assert_eq!(outcome.created_issue, Some(IssueId::Linear("OPS-12".to_owned())));
    let creates = sent(&linear, "issueCreate");
    assert_eq!(creates.len(), 1);
    assert_eq!(creates[0]["projectId"], "proj-factory");
    assert_eq!(creates[0]["teamId"], "team-ops");
    assert_eq!(creates[0]["labelIds"], json!(["label-any", "label-any"]), "the snag label and the issue type");
}

#[test]
fn a_snag_that_a_github_project_sends_to_linear_carries_linears_number() {
    // Setup
    let from_github = "[labels]\npriority = [\"now\"]\n[snags]\ntarget = \"linear\"\nteam_key = \"OPS\"\n";
    let snags = |repair: &str| format!("{from_github}repair_priority = \"{repair}\"\n");
    let manifests = [from_github.to_owned(), snags("Low"), snags("now")];

    // Execute
    let numbers = manifests.map(|manifest| {
        let linear = linear_server(&[], OPEN_ISSUE, None).expect("linear mock");
        let priorities = ProjectConfig::parse(&manifest).expect("manifest").snags.priorities;
        let tracker = tracker_for(LINEAR_TEAM, &linear).expect("tracker");
        let ledger = SqliteLedger::open_in_memory().expect("ledger");
        report_snag(
            &ledger,
            Some(SnagDestination { tracker: &tracker, priorities, template: &SNAG.as_shipped() }),
            &path_snag(),
        )
        .expect("snag");
        sent(&linear, "issueCreate")[0]["priority"].clone()
    });

    // Assert
    assert_eq!(numbers, [json!(2), json!(4), json!(1)]);
}

#[test]
fn a_snag_is_filed_in_the_not_ready_state() {
    // Setup
    let linear = linear_server(&[], OPEN_ISSUE, None).expect("linear mock");

    // Execute
    file_snag(LINEAR_TEAM, &linear).expect("snag");

    // Assert
    assert_eq!(created_state_ids(&linear), ["st-todo"]);
}

#[test]
fn a_snag_is_filed_in_a_renamed_not_ready_state() {
    // Setup
    let linear = linear_team_with(&[("st-todo", "Todo", "unstarted"), ("st-details", "Needs Details", "unstarted")])
        .expect("linear mock");

    // Execute
    file_snag(&format!("{LINEAR_TEAM}not_ready_state = \"Needs Details\"\n"), &linear).expect("snag");

    // Assert
    assert_eq!(created_state_ids(&linear), ["st-details"]);
}

#[test]
fn a_snag_falls_back_to_a_backlog_state_that_no_stage_uses() {
    // Setup
    let linear = linear_team_with(&[
        ("st-started", "Doing", "started"),
        ("st-inbox", "Inbox", "backlog"),
        ("st-icebox", "Icebox", "backlog"),
    ])
    .expect("linear mock");

    // Execute
    file_snag(&format!("{LINEAR_TEAM}triage_state = \"Inbox\"\n"), &linear).expect("snag");

    // Assert
    assert_eq!(created_state_ids(&linear), ["st-icebox"]);
}

#[test]
fn a_snag_is_not_filed_on_a_team_with_nowhere_to_hold_it() {
    // Setup
    let linear =
        linear_team_with(&[("st-inbox", "Inbox", "backlog"), ("st-started", "Doing", "started")]).expect("linear mock");

    // Execute
    let err = file_snag(&format!("{LINEAR_TEAM}triage_state = \"Inbox\"\n"), &linear).expect_err("no state");

    // Assert
    assert!(err.to_string().contains("Linear team `OPS` has no `Todo` state"), "{err}");
    assert!(err.to_string().contains("tracker.not_ready_state"), "{err}");
    assert!(sent(&linear, "issueCreate").is_empty());
}

#[test]
fn an_issue_offered_for_triage_leaves_its_state_to_linear() {
    // Setup
    let linear = linear_server(&[], OPEN_ISSUE, None).expect("linear mock");
    let tracker = tracker_for(LINEAR_TEAM, &linear).expect("tracker");
    let draft = IssueDraft {
        title: "Factory work".to_owned(),
        body: OPEN_ISSUE.to_owned(),
        priority: Priority::Position(2),
        issue_type: None,
        labels: Vec::new(),
        ready_for_triage: true,
    };

    // Execute
    tracker.create_issue(&draft).expect("create");

    // Assert
    assert_eq!(created_state_ids(&linear), [Value::Null]);
}

#[test]
fn an_oauth_app_authenticates_with_the_token_linear_issues_it() {
    // Setup
    let oauth = MockServer::start(|req| match req.path.as_str() {
        "/oauth/token" => (
            200,
            json!({ "access_token": "lin_oauth_app", "token_type": "Bearer", "expires_in": 2_591_999, "scope": "read write" })
                .to_string(),
        ),
        _ => (404, "{}".to_owned()),
    })
    .expect("oauth mock");
    let auth = LinearAuth::OAuthClientCredentials {
        client_id: "client".to_owned(),
        client_secret: "secret".to_owned(),
        token_url: format!("{}/oauth/token", oauth.base_url),
    };
    let adapter = LinearAdapter::with_graphql_url(auth, format!("{}/graphql", oauth.base_url), LinearStates::default());

    // Execute
    let header = adapter.authorization_header().expect("authorizes");

    // Assert
    assert_eq!(header, "Bearer lin_oauth_app");
}

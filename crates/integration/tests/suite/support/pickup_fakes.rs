//! Tracker fakes that apply a pickup filter the way each service reads it, over one shared set of issues, so a query
//! the adapter builds wrongly lists the wrong issues.

use std::path::Path;
use std::sync::Arc;

use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error;
use egregore_factory_rules::ports::{KeepAwake, RepoId, SleepInhibitor};
use egregore_factory_workflows::daemon::OwnedProject;
use serde_json::{Value, json};

use super::{GITHUB_LOGIN, MockServer, RecordedRequest, github_status_reply};

/// Linear viewer ID: the user the fake Linear credentials belong to.
pub(crate) const LINEAR_VIEWER: &str = "egregore-operator";

/// One issue as every fake tracker holds it. Users are logins; Linear matches them by email, name or display name.
#[derive(Debug, Clone)]
pub(crate) struct FakeIssue {
    pub(crate) number: u64,
    /// Whether an agent holds the issue: In progress on GitHub, `egregore:in-progress` on GitLab, the claimed state on
    /// Linear.
    pub(crate) claimed: bool,
    pub(crate) assignee: Option<&'static str>,
    pub(crate) labels: Vec<&'static str>,
    /// GitHub status or Linear workflow state of an unclaimed issue.
    pub(crate) status: &'static str,
    pub(crate) project: &'static str,
    pub(crate) priority: &'static str,
    pub(crate) creator: &'static str,
    /// What the raw-filter tests select on: `milestone` on GitHub and GitLab.
    pub(crate) milestone: &'static str,
    /// What the raw-filter test selects on Linear.
    pub(crate) estimate: u8,
}

impl FakeIssue {
    /// Returns an unclaimed, unassigned issue that passes every filter the pickup tests set.
    pub(crate) fn passing(number: u64) -> Self {
        Self {
            number,
            claimed: false,
            assignee: None,
            labels: vec!["agent"],
            status: "Todo",
            project: "acme/7",
            priority: "p1",
            creator: "bob",
            milestone: "v2",
            estimate: 3,
        }
    }

    fn all_labels(&self) -> Vec<&str> {
        self.labels.iter().copied().chain(std::iter::once(self.priority)).collect()
    }
}

/// Starts a GitHub fake that answers each issue search with the issues its qualifiers select.
pub(crate) fn github(issues: Vec<FakeIssue>) -> std::io::Result<MockServer> {
    github_serving(issues, |_| (404, "{}".to_owned()))
}

/// Starts a GitHub fake like [`github`] that hands every request other than an issue search to `rest`.
pub(crate) fn github_serving<F>(issues: Vec<FakeIssue>, rest: F) -> std::io::Result<MockServer>
where
    F: Fn(&RecordedRequest) -> (u16, String) + Send + Sync + 'static,
{
    MockServer::github(github_searches(issues, rest))
}

/// Login of the bot a [`github_bot`] fake's credentials belong to.
pub(crate) const GITHUB_BOT: &str = "egregore-app[bot]";

/// Starts a GitHub fake like [`github`] whose credentials belong to the bot [`GITHUB_BOT`].
pub(crate) fn github_bot(issues: Vec<FakeIssue>) -> std::io::Result<MockServer> {
    let searches = github_searches(issues, |_| (404, "{}".to_owned()));
    MockServer::start(move |req| {
        if req.method == "GET" && req.path == "/user" {
            return (200, json!({ "login": GITHUB_BOT, "type": "Bot" }).to_string());
        }
        searches(req)
    })
}

/// Answers the GitHub reads and writes a pass makes besides issue searches: issue 53 and 54 read as clear work.
pub(crate) fn rest_of_github(req: &RecordedRequest) -> (u16, String) {
    if let Some(reply) = github_status_reply(req) {
        return reply;
    }
    let variables = serde_json::from_str::<Value>(&req.body).map(|b| b["variables"].clone());
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=100") => (
            200,
            json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-06T00:00:00Z" }] })
                .to_string(),
        ),
        ("GET", p) if p.contains("/pulls?") || p.contains("/issues?state=closed") || p.ends_with("/comments?per_page=100") => {
            (200, "[]".to_owned())
        }
        ("POST", "/graphql") if req.body.contains("issue(number:") => {
            let number = variables.ok().and_then(|v| v["number"].as_u64()).unwrap_or_default();
            let issue = json!({
                "number": number,
                "title": format!("Issue {number}"),
                "body": "# Description\n\nAdd the flag.\n",
                "createdAt": "2026-12-02T00:00:00Z",
                "status": { "name": "Todo" },
                "labels": { "nodes": [] },
                "blockedBy": { "nodes": [] },
                "comments": { "nodes": [] }
            });
            (200, json!({ "data": { "repository": { "issue": issue } } }).to_string())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            (200, json!({ "data": { "repository": { "pullRequests": { "pageInfo": { "hasNextPage": false }, "nodes": [] } } } }).to_string())
        }
        _ => (404, "{}".to_owned()),
    }
}

fn github_searches<F>(issues: Vec<FakeIssue>, rest: F) -> impl Fn(&RecordedRequest) -> (u16, String) + Send + Sync
where
    F: Fn(&RecordedRequest) -> (u16, String) + Send + Sync + 'static,
{
    let issues = Arc::new(issues);
    move |req| github_search_reply(&issues, req).unwrap_or_else(|| rest(req))
}

/// Issues on one page of a search that follows a cursor, so that a test needs few issues to fill two.
const SEARCH_PAGE: usize = 2;

/// Returns whether `req` asks GitHub which issues pass the filter, whatever their stage.
pub(crate) fn is_filter_query(req: &RecordedRequest) -> bool {
    graphql_variables(req)["search"].is_string() && !req.body.contains("status { name }")
}

/// Returns the page of `nodes` that starts at the cursor `after`, as GitHub and Linear write one.
fn page_after(nodes: &[Value], after: &Value) -> Value {
    let start = after.as_str().and_then(|cursor| cursor.parse().ok()).unwrap_or(0);
    let end = start + SEARCH_PAGE;
    let page: Vec<&Value> = nodes.iter().skip(start).take(SEARCH_PAGE).collect();
    json!({ "pageInfo": { "hasNextPage": end < nodes.len(), "endCursor": end.to_string() }, "nodes": page })
}

/// Answers `req` when it is an issue search, a search that follows a cursor one page at a time, or the listing of every
/// open issue.
pub(crate) fn github_search_reply(issues: &[FakeIssue], req: &RecordedRequest) -> Option<(u16, String)> {
    let variables = graphql_variables(req);
    if req.body.contains("issues(states: OPEN") {
        let nodes: Vec<Value> = issues.iter().map(github_node).collect();
        let page = page_after(&nodes, &variables["after"]);
        return Some((200, json!({ "data": { "repository": { "issues": page } } }).to_string()));
    }
    let nodes = match github_search(issues, variables["search"].as_str()?) {
        Ok(nodes) => nodes,
        Err(unknown) => return Some((400, json!({ "message": unknown }).to_string())),
    };
    if !is_filter_query(req) {
        return Some((
            200,
            json!({ "data": { "search": { "pageInfo": { "hasNextPage": false }, "nodes": nodes } } }).to_string(),
        ));
    }
    Some((200, json!({ "data": { "search": page_after(&nodes, &variables["after"]) } }).to_string()))
}

fn github_search(issues: &[FakeIssue], search: &str) -> Result<Vec<Value>, String> {
    let terms = search_terms(search);
    let mut nodes = Vec::new();
    for issue in issues {
        let mut keep = true;
        for term in &terms {
            keep &= github_qualifier(issue, term)?;
        }
        if keep {
            nodes.push(github_node(issue));
        }
    }
    Ok(nodes)
}

/// Splits a search into qualifiers, keeping a quoted value whole and dropping its quotes.
fn search_terms(search: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in search.chars() {
        match c {
            '"' => quoted = !quoted,
            ' ' if !quoted => {
                if !current.is_empty() {
                    terms.push(std::mem::take(&mut current));
                }
            }
            other => current.push(other),
        }
    }
    if !current.is_empty() {
        terms.push(current);
    }
    terms
}

fn github_status(issue: &FakeIssue) -> &str {
    if issue.claimed { "In progress" } else { issue.status }
}

fn github_qualifier(issue: &FakeIssue, term: &str) -> Result<bool, String> {
    let (negated, term) = term.strip_prefix('-').map_or((false, term), |rest| (true, rest));
    let (key, value) = term.split_once(':').ok_or_else(|| format!("unknown search term `{term}`"))?;
    let labels = issue.all_labels();
    let matched = match key {
        "repo" => value == "acme/app",
        "is" => matches!(value, "issue" | "open"),
        "status" => github_status(issue).eq_ignore_ascii_case(value),
        // No issue can be assigned to an App bot, so the fake refuses the search the way GitHub refuses a user it
        // cannot search for.
        "assignee" if value.ends_with("[bot]") => return Err(format!("cannot search for assignee `{value}`")),
        "assignee" => issue.assignee == Some(value),
        "no" if value == "assignee" => issue.assignee.is_none(),
        "label" => value.split(',').any(|label| labels.contains(&label)),
        "author" => issue.creator == value,
        "project" => issue.project == value,
        "milestone" => issue.milestone == value,
        _ => return Err(format!("unknown search qualifier `{key}:`")),
    };
    Ok(matched != negated)
}

fn github_node(issue: &FakeIssue) -> Value {
    json!({
        "number": issue.number,
        "title": format!("Issue {}", issue.number),
        "createdAt": "2026-12-02T00:00:00Z",
        "issueType": null,
        "author": { "__typename": "User", "login": issue.creator },
        "status": { "name": github_status(issue) },
        "labels": { "nodes": issue.all_labels().iter().map(|name| json!({ "name": name })).collect::<Vec<_>>() },
        "blockedBy": { "nodes": [] }
    })
}

/// Starts a GitLab fake for project `acme/app` whose token belongs to [`GITHUB_LOGIN`], answering each issue listing
/// with the issues its query parameters select.
pub(crate) fn gitlab(issues: Vec<FakeIssue>) -> std::io::Result<MockServer> {
    let issues = Arc::new(issues);
    MockServer::start(move |req| {
        let Some(query) = req.path.strip_prefix("/api/v4/projects/acme%2Fapp/issues?") else {
            let related = req.path.ends_with("/links") || req.path.contains("/resource_label_events");
            return if related { (200, "[]".to_owned()) } else { (404, "{}".to_owned()) };
        };
        gitlab_listing_reply(&issues, query)
    })
}

/// Answers an issue listing with the issues that the parameters in `query` select.
pub(crate) fn gitlab_listing_reply(issues: &[FakeIssue], query: &str) -> (u16, String) {
    match gitlab_listing(issues, query) {
        Ok(found) => (200, Value::Array(found).to_string()),
        Err(unknown) => (400, json!({ "message": unknown }).to_string()),
    }
}

fn gitlab_labels(issue: &FakeIssue) -> Vec<&str> {
    let stage = if issue.claimed { "egregore:in-progress" } else { "egregore:implementation" };
    std::iter::once(stage).chain(issue.all_labels()).collect()
}

fn gitlab_listing(issues: &[FakeIssue], query: &str) -> Result<Vec<Value>, String> {
    let params: Vec<(String, String)> = query
        .split('&')
        .map(|pair| pair.split_once('=').map(|(k, v)| (k.to_owned(), percent_decode(v))).ok_or(pair.to_owned()))
        .collect::<Result<_, _>>()?;
    // GitLab lists the issues with any of the repeated `iids[]`.
    let (iids, params): (Vec<_>, Vec<_>) = params.into_iter().partition(|(key, _)| key == "iids[]");
    let sent = |name: &str| params.iter().find(|(key, _)| key == name).and_then(|(_, value)| value.parse().ok());
    let (page, per_page): (usize, usize) = (sent("page").unwrap_or(1), sent("per_page").unwrap_or(20));
    let mut found = Vec::new();
    for issue in issues {
        let mut keep = iids.is_empty() || iids.iter().any(|(_, iid)| *iid == issue.number.to_string());
        for (key, value) in &params {
            keep &= gitlab_parameter(issue, key, value)?;
        }
        if keep {
            found.push(json!({
                "iid": issue.number,
                "title": format!("Issue {}", issue.number),
                "description": null,
                "labels": gitlab_labels(issue),
                "issue_type": "issue",
                "author": { "username": issue.creator, "bot": false },
                "created_at": "2026-12-02T00:00:00Z"
            }));
        }
    }
    Ok(found.into_iter().skip((page - 1) * per_page).take(per_page).collect())
}

fn gitlab_parameter(issue: &FakeIssue, key: &str, value: &str) -> Result<bool, String> {
    let labels = gitlab_labels(issue);
    Ok(match key {
        "state" => value == "opened",
        "page" | "per_page" => true,
        "labels" => value.split(',').all(|label| labels.contains(&label)),
        "not[labels]" => !value.split(',').any(|label| labels.contains(&label)),
        "scope" if value == "assigned_to_me" => issue.assignee == Some(GITHUB_LOGIN),
        "assignee_id" if value == "None" => issue.assignee.is_none(),
        "assignee_username" => issue.assignee == Some(value),
        "author_username" => issue.creator == value,
        "milestone" => issue.milestone == value,
        _ => return Err(format!("unknown query parameter `{key}={value}`")),
    })
}

fn percent_decode(value: &str) -> String {
    let mut out = Vec::new();
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        match (bytes[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
            }
            (byte, _) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Linear workflow state names the fake team uses, matching the default `[tracker]` states.
const LINEAR_CLAIMED: &str = "In Progress";

/// The workflow state that Linear moves an issue to when it repeats another one.
pub(crate) const LINEAR_DUPLICATE: &str = "Duplicate";

/// Starts a Linear fake for team `OPS` that evaluates the listing's `IssueFilter` over `issues`. Each project is
/// known by the ID `proj-<name>`.
pub(crate) fn linear(issues: Vec<FakeIssue>) -> std::io::Result<MockServer> {
    let issues = Arc::new(issues);
    MockServer::start(move |req| {
        let variables = graphql_variables(req);
        let data = if req.body.contains("projects(filter") {
            let name = variables["name"].as_str().unwrap_or_default();
            json!({ "projects": { "nodes": [{ "id": format!("proj-{name}") }] } })
        } else if req.body.contains("issues(first") {
            let mut nodes = Vec::new();
            for issue in issues.iter() {
                match linear_matches(issue, &variables["filter"]) {
                    Ok(true) => nodes.push(linear_node(issue)),
                    Ok(false) => {}
                    Err(unknown) => return (400, json!({ "errors": [{ "message": unknown }] }).to_string()),
                }
            }
            // Only a query that follows a cursor reads the later pages.
            let page = if req.body.contains("$after") {
                page_after(&nodes, &variables["after"])
            } else {
                json!({ "nodes": nodes })
            };
            json!({ "issues": page })
        } else if req.body.contains("teams(filter") {
            let states = [
                ("Todo", "unstarted"),
                (LINEAR_CLAIMED, "started"),
                ("Done", "completed"),
                (LINEAR_DUPLICATE, "duplicate"),
            ];
            let states = states.map(|(name, kind)| json!({ "id": name, "name": name, "type": kind }));
            json!({ "teams": { "nodes": [{ "id": "team-ops", "key": "OPS", "states": { "nodes": states } }] } })
        } else {
            return (404, "{}".to_owned());
        };
        (200, json!({ "data": data }).to_string())
    })
}

fn linear_state(issue: &FakeIssue) -> &str {
    if issue.claimed { LINEAR_CLAIMED } else { issue.status }
}

/// Maps `p0`..`p3` to Linear's 1 (urgent) through 4 (low).
fn linear_priority(issue: &FakeIssue) -> u64 {
    match issue.priority {
        "p0" => 1,
        "p1" => 2,
        "p2" => 3,
        "p3" => 4,
        _ => 0,
    }
}

fn linear_node(issue: &FakeIssue) -> Value {
    json!({
        "identifier": format!("OPS-{}", issue.number),
        "title": format!("Issue {}", issue.number),
        "priority": linear_priority(issue),
        "createdAt": "2026-12-02T00:00:00Z",
        "branchName": format!("ops-{}", issue.number),
        "state": { "name": linear_state(issue) },
        "labels": { "nodes": issue.labels.iter().map(|name| json!({ "name": name })).collect::<Vec<_>>() },
        "creator": { "displayName": issue.creator },
        "inverseRelations": { "nodes": [] }
    })
}

/// Evaluates an `IssueFilter`: every key of an object must hold.
fn linear_matches(issue: &FakeIssue, filter: &Value) -> Result<bool, String> {
    let fields = filter.as_object().ok_or_else(|| format!("filter is not an object: {filter}"))?;
    for (key, clause) in fields {
        let holds = match key.as_str() {
            "and" => every(clause, |part| linear_matches(issue, part))?,
            "or" => any(clause, |part| linear_matches(issue, part))?,
            "team" => clause == &json!({ "key": { "eq": "OPS" } }),
            "state" if clause["type"]["nin"].is_array() => {
                let kind = if issue.status == LINEAR_DUPLICATE { "duplicate" } else { "started" };
                !name_in(&clause["type"]["nin"], kind)
            }
            "state" => name_in(&clause["name"]["in"], linear_state(issue)),
            "number" => clause["in"].as_array().is_some_and(|numbers| numbers.contains(&json!(issue.number))),
            "assignee" => user_clause(issue.assignee, clause)?,
            "creator" => user_clause(Some(issue.creator), clause)?,
            "labels" => labels_clause(&issue.labels, clause)?,
            "priority" => clause["in"].as_array().is_some_and(|ps| ps.contains(&json!(linear_priority(issue)))),
            "project" => clause["id"]["eq"] == json!(format!("proj-{}", issue.project)),
            "estimate" => clause["eq"] == json!(issue.estimate),
            _ => return Err(format!("unknown IssueFilter key `{key}`")),
        };
        if !holds {
            return Ok(false);
        }
    }
    Ok(true)
}

fn every(parts: &Value, check: impl Fn(&Value) -> Result<bool, String>) -> Result<bool, String> {
    for part in parts.as_array().ok_or("`and` takes a list")? {
        if !check(part)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn any(parts: &Value, check: impl Fn(&Value) -> Result<bool, String>) -> Result<bool, String> {
    for part in parts.as_array().ok_or("`or` takes a list")? {
        if check(part)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn name_in(names: &Value, name: &str) -> bool {
    names.as_array().is_some_and(|names| names.iter().any(|n| n == name))
}

/// Evaluates a user clause: `isMe`, `null`, or a match on email (`<login>@example.com`), name or display name.
fn user_clause(user: Option<&str>, clause: &Value) -> Result<bool, String> {
    if clause["null"] == json!(true) {
        return Ok(user.is_none());
    }
    if clause["isMe"]["eq"] == json!(true) {
        return Ok(user == Some(LINEAR_VIEWER));
    }
    let Some(user) = user else {
        return Ok(false);
    };
    user_match(user, clause)
}

fn user_match(user: &str, clause: &Value) -> Result<bool, String> {
    let fields = clause.as_object().ok_or("user filter is not an object")?;
    for (key, condition) in fields {
        let field = match key.as_str() {
            "or" => {
                if !any(condition, |part| user_match(user, part))? {
                    return Ok(false);
                }
                continue;
            }
            "email" => format!("{user}@example.com"),
            "name" | "displayName" => user.to_owned(),
            _ => return Err(format!("unknown user filter key `{key}`")),
        };
        let wanted = condition["eqIgnoreCase"].as_str().ok_or("user filter expects eqIgnoreCase")?;
        if !field.eq_ignore_ascii_case(wanted) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn labels_clause(labels: &[&str], clause: &Value) -> Result<bool, String> {
    if let Some(wanted) = clause["some"]["name"]["eq"].as_str() {
        return Ok(labels.contains(&wanted));
    }
    if let Some(excluded) = clause["every"]["name"]["nin"].as_array() {
        return Ok(labels.iter().all(|label| !excluded.iter().any(|e| e == label)));
    }
    Err(format!("unknown labels clause {clause}"))
}

fn graphql_variables(req: &RecordedRequest) -> Value {
    serde_json::from_str::<Value>(&req.body).map(|body| body["variables"].clone()).unwrap_or(Value::Null)
}

/// Builds a project's adapters against the fake GitHub, its tracker listing by the `[pickup]` of `config`.
pub(crate) fn connect(
    server: &MockServer,
    repo: &RepoId,
    path: &Path,
    config: ProjectConfig,
) -> error::Result<OwnedProject> {
    let base = &server.base_url;
    let github = || GitHubAdapter::with_urls(repo.clone(), base, format!("{base}/graphql"), "tok");
    let tracker = github().with_pickup(config.pickup_filter(), config.tracker.effective_maintainer(repo));
    Ok(OwnedProject {
        repo: repo.clone(),
        path: path.to_path_buf(),
        config,
        tracker: Box::new(tracker),
        forge: Box::new(github()),
    })
}

/// Sleep inhibitor that does nothing.
pub(crate) struct NoInhibitor;

impl SleepInhibitor for NoInhibitor {
    fn acquire(&mut self, _: KeepAwake, _: &str) -> error::Result<()> {
        Ok(())
    }
    fn release(&mut self) -> error::Result<()> {
        Ok(())
    }
    fn is_active(&self) -> bool {
        false
    }
}

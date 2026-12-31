use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use egregore_contracts::pickup::PickupChoices;
use egregore_contracts::wire::pickup::read_choices;
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_test_support::git::TempRepo;
use egregore_test_support::http::{MockHttpServer, MockResponse, RecordedRequest};
use serde_json::{Value, json};

use super::{PickupSources, PickupViewerServer};
use crate::live_machine::Live;

/// Two open issues: #1 with the label `agent`, and #2 with `later`.
const ISSUES: [(u64, &str); 2] = [(1, "agent"), (2, "later")];

fn github(request: &RecordedRequest) -> MockResponse {
    if request.path == "/user" {
        return MockResponse::json(200, r#"{"login":"servitor","type":"User"}"#);
    }
    let body: Value = serde_json::from_str(&request.body).expect("GraphQL body");
    let page = |nodes: Vec<Value>| json!({ "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": nodes });
    let data = match body["variables"]["search"].as_str() {
        Some(search) => {
            let found = ISSUES.iter().filter(|(_, label)| search.ends_with(&format!("no:assignee label:{label}")));
            json!({ "search": page(found.map(|(number, _)| json!({ "number": number })).collect()) })
        }
        None => {
            let issue = |(_, label): &(u64, &str)| json!({ "labels": { "nodes": [{ "name": label }] }, "author": { "__typename": "User", "login": "bob" } });
            json!({ "repository": { "issues": page(ISSUES.iter().map(issue).collect()) } })
        }
    };
    MockResponse::json(200, json!({ "data": data }).to_string())
}

/// A viewer over the checkout of acme/app, whose tracker is a fake GitHub.
struct Office {
    app: TempRepo,
    viewer: super::fc::pickup_viewer::Client,
    _github: MockHttpServer,
}

impl Office {
    fn with(manifest: &str, answer: fn(&RecordedRequest) -> MockResponse, time_limit: Duration) -> Self {
        let app = TempRepo::new("pickup-viewer").expect("checkout");
        app.write(".agents/egregore.toml", manifest).expect("manifest");
        let github = MockHttpServer::with_handler(answer).expect("server");
        let url = github.base_url();
        let machine = format!("[projects.\"acme/app\"]\npath = {:?}\n", app.path);
        let sources = PickupSources {
            config: Live::new(DaemonConfig::parse(&machine).expect("machine config")),
            connect_tracker: Arc::new(move |repo, config, _| {
                let github = GitHubAdapter::with_urls(repo.clone(), &url, format!("{url}/graphql"), "tok");
                Ok(Box::new(github.with_pickup(config.pickup_filter(), "austin")))
            }),
        };
        let viewer = capnp_rpc::new_client(PickupViewerServer { sources, time_limit });
        Self { app, viewer, _github: github }
    }

    fn open(manifest: &str) -> Self {
        Self::with(manifest, github, Duration::from_secs(30))
    }

    fn manifest(&self) -> PathBuf {
        self.app.path.join(".agents/egregore.toml")
    }

    async fn count(&self, project: &str, pickup: &str) -> Result<u32, String> {
        let mut request = self.viewer.count_passing_request();
        request.get().set_project(project);
        request.get().set_pickup(pickup);
        let answer = request.send().promise.await.map_err(|err| err.to_string())?;
        Ok(answer.get().expect("results").get_issues())
    }

    async fn choices(&self, project: &str) -> Result<PickupChoices, String> {
        let mut request = self.viewer.choices_request();
        request.get().set_project(project);
        let answer = request.send().promise.await.map_err(|err| err.to_string())?;
        let results = answer.get().expect("results");
        Ok(read_choices(results.get_choices().expect("choices")).expect("choices"))
    }
}

#[tokio::test]
async fn the_count_follows_the_drafted_table_and_leaves_the_manifest_as_it_is() {
    // Setup
    let manifest = "# What agents take\n[pickup]\nlabels = [\"agent\"]\n";
    let office = Office::open(manifest);

    // Execute
    let later = office.count("acme/app", r#"{"labels":["later"]}"#).await;
    let nothing = office.count("acme/app", r#"{"labels":["gone"]}"#).await;

    // Assert
    assert_eq!((later, nothing), (Ok(1), Ok(0)));
    assert_eq!(fs::read_to_string(office.manifest()).expect("manifest"), manifest);
}

#[tokio::test]
async fn a_project_without_a_filter_gets_its_choices_and_a_count() {
    // Setup
    let office = Office::open("default_branch = \"main\"\n");

    // Execute
    let choices = office.choices("acme/app").await.expect("choices");
    let count = office.count("acme/app", r#"{"labels":["agent"]}"#).await;

    // Assert
    assert_eq!(
        (choices.open, choices.labels, choices.creators),
        (2, vec!["agent".into(), "later".into()], vec!["bob".into()])
    );
    assert_eq!(count, Ok(1));
}

#[tokio::test]
async fn an_unknown_project_and_an_invalid_table_are_refused_with_the_reason() {
    // Setup
    let office = Office::open("");

    // Execute
    let unknown = office.choices("acme/gone").await.expect_err("unknown project");
    let empty = office.count("acme/app", "{}").await.expect_err("no filter");
    let text = office.count("acme/app", "labels").await.expect_err("no JSON");

    // Assert
    assert!(unknown.contains("unknown project `acme/gone`"), "{unknown}");
    assert!(empty.contains("[pickup] sets no filter"), "{empty}");
    assert!(text.contains("is not JSON"), "{text}");
}

#[tokio::test]
async fn a_tracker_that_is_too_slow_is_given_up_on() {
    // Setup
    let slow = |request: &RecordedRequest| {
        std::thread::sleep(Duration::from_millis(500));
        github(request)
    };
    let office = Office::with("", slow, Duration::from_millis(50));

    // Execute
    let refused = office.choices("acme/app").await.expect_err("too slow");

    // Assert
    assert!(refused.contains("the tracker did not answer within"), "{refused}");
}

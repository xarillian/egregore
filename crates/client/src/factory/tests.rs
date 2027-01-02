use std::cell::RefCell;
use std::rc::Rc as StdRc;

use capnp::capability::Rc;
use egregore_contracts::factory_capnp as fc;
use egregore_contracts::graph::GraphSnapshot;
use egregore_contracts::usage::{AllowanceLimit, HarnessUsage, LimitWindow, RoleTokens};
use egregore_contracts::wire::graph::write_snapshot;
use egregore_contracts::wire::usage::write_usage;
use egregore_contracts::wire::work::{
    write_issue, write_item, write_mention_name, write_merged, write_work_for_operator,
};
use egregore_contracts::wire::{list_len, text_str, write_list, write_texts};
use egregore_contracts::work::{
    MentionKind, MentionName, MergedPullRequest, OperatorAsk, Step, WorkForOperator, WorkIssue, WorkItem, WorkReactions,
};
use tokio::task::LocalSet;

use super::*;

/// Answers `factory.sock` with two projects and one issue, and records which project each snapshot request names.
#[derive(Clone, Default)]
struct FakeFactory {
    asked: StdRc<RefCell<Vec<String>>>,
}

const PROJECTS: [&str; 2] = ["acme/app", "acme/web"];

fn snapshot(project: &str) -> GraphSnapshot {
    GraphSnapshot {
        project: project.to_owned(),
        nodes: Vec::new(),
        edges: Vec::new(),
        finished_note: "finished".to_owned(),
    }
}

impl fc::factory_service::Server for FakeFactory {
    async fn graph_viewer(
        self: Rc<Self>,
        _params: fc::factory_service::GraphViewerParams,
        mut results: fc::factory_service::GraphViewerResults,
    ) -> capnp::Result<()> {
        results.get().set_viewer(capnp_rpc::new_client(self.as_ref().clone()));
        Ok(())
    }

    async fn work_viewer(
        self: Rc<Self>,
        _params: fc::factory_service::WorkViewerParams,
        mut results: fc::factory_service::WorkViewerResults,
    ) -> capnp::Result<()> {
        results.get().set_viewer(capnp_rpc::new_client(self.as_ref().clone()));
        Ok(())
    }

    async fn usage_viewer(
        self: Rc<Self>,
        _params: fc::factory_service::UsageViewerParams,
        mut results: fc::factory_service::UsageViewerResults,
    ) -> capnp::Result<()> {
        results.get().set_viewer(capnp_rpc::new_client(self.as_ref().clone()));
        Ok(())
    }
}

const WORK: &str = "acme/app#4";

fn work_issue() -> WorkIssue {
    WorkIssue {
        id: WORK.to_owned(),
        project: "acme/app".to_owned(),
        issue: "#4".to_owned(),
        unique_key: true,
        title: Some("Load the manifest".to_owned()),
        priority: None,
        step: Step::Queued,
        conditions: Vec::new(),
        url: None,
        labels: Vec::new(),
        actions: Vec::new(),
    }
}

fn work_item() -> WorkItem {
    WorkItem {
        issue: work_issue(),
        pull_request: None,
        agents: Vec::new(),
        spec: None,
        questions: Vec::new(),
        history: Vec::new(),
        steps: Vec::new(),
    }
}

impl fc::work_viewer::Server for FakeFactory {
    async fn work(
        self: Rc<Self>,
        _params: fc::work_viewer::WorkParams,
        mut results: fc::work_viewer::WorkResults,
    ) -> capnp::Result<()> {
        write_list(results.get().init_issues(1), &[work_issue()], write_issue);
        Ok(())
    }

    async fn item(
        self: Rc<Self>,
        params: fc::work_viewer::ItemParams,
        mut results: fc::work_viewer::ItemResults,
    ) -> capnp::Result<()> {
        if text_str(params.get()?.get_id()?)? == WORK {
            let mut found = results.get();
            found.set_found(true);
            write_item(found.init_item(), &work_item());
        }
        Ok(())
    }

    async fn merged(
        self: Rc<Self>,
        params: fc::work_viewer::MergedParams,
        mut results: fc::work_viewer::MergedResults,
    ) -> capnp::Result<()> {
        self.asked.borrow_mut().push(format!("merged {}", params.get()?.get_limit()));
        write_list(results.get().init_pull_requests(1), &[merged_pull_request()], write_merged);
        Ok(())
    }

    async fn mention_names(
        self: Rc<Self>,
        _params: fc::work_viewer::MentionNamesParams,
        mut results: fc::work_viewer::MentionNamesResults,
    ) -> capnp::Result<()> {
        write_list(results.get().init_names(1), &[mention_name()], write_mention_name);
        Ok(())
    }

    async fn for_operator(
        self: Rc<Self>,
        _params: fc::work_viewer::ForOperatorParams,
        mut results: fc::work_viewer::ForOperatorResults,
    ) -> capnp::Result<()> {
        write_list(results.get().init_work(1), &[under_specified_issue()], write_work_for_operator);
        Ok(())
    }
}

fn under_specified_issue() -> WorkForOperator {
    WorkForOperator {
        id: "issue:acme/app#4".to_owned(),
        project: "acme/app".to_owned(),
        key: "#4".to_owned(),
        title: "Load the manifest".to_owned(),
        url: None,
        ask: OperatorAsk::UnderSpecifiedIssue,
        reasons: vec!["No criteria".to_owned()],
        revision: "900".to_owned(),
        reactions: WorkReactions::default(),
        issue: Some(WORK.to_owned()),
    }
}

fn merged_pull_request() -> MergedPullRequest {
    MergedPullRequest {
        project: "acme/app".to_owned(),
        number: 7,
        title: "Load the manifest".to_owned(),
        url: "https://github.com/acme/app/pull/7".to_owned(),
        merged_at: 90,
    }
}

fn mention_name() -> MentionName {
    MentionName {
        name: "issue-4".to_owned(),
        kind: MentionKind::Agent,
        about: "Load the manifest".to_owned(),
        project: Some("acme/app".to_owned()),
    }
}

#[tokio::test]
async fn the_mention_names_call_returns_what_the_daemon_answers() {
    // Setup
    let service: fc::factory_service::Client = capnp_rpc::new_client(FakeFactory::default());

    // Execute
    let names = LocalSet::new().run_until(rpc_mention_names(&service)).await;

    // Assert
    assert_eq!(names.expect("mention names"), [mention_name()]);
}

#[tokio::test]
async fn the_call_for_what_waits_for_the_operator_returns_what_the_daemon_answers() {
    // Setup
    let service: fc::factory_service::Client = capnp_rpc::new_client(FakeFactory::default());

    // Execute
    let work = LocalSet::new().run_until(rpc_work_for_operator(&service)).await;

    // Assert
    assert_eq!(work.expect("work for the operator"), [under_specified_issue()]);
}

#[tokio::test]
async fn the_merged_call_sends_its_limit_and_returns_what_the_daemon_answers() {
    // Setup
    let factory = FakeFactory::default();
    let service: fc::factory_service::Client = capnp_rpc::new_client(factory.clone());

    // Execute
    let merged = LocalSet::new().run_until(rpc_merged_pull_requests(&service, 14)).await.expect("merged");

    // Assert
    assert_eq!(merged, [merged_pull_request()]);
    assert_eq!(*factory.asked.borrow(), ["merged 14"]);
}

#[tokio::test]
async fn the_work_calls_name_their_issue_and_return_what_the_daemon_answers() {
    // Setup
    let service: fc::factory_service::Client = capnp_rpc::new_client(FakeFactory::default());

    // Execute
    let (issues, found, missing) = LocalSet::new()
        .run_until(async {
            (
                rpc_work(&service).await.expect("work"),
                rpc_work_item(&service, WORK).await.expect("found"),
                rpc_work_item(&service, "acme/app#9").await.expect("missing"),
            )
        })
        .await;

    // Assert
    assert_eq!(issues, [work_issue()]);
    assert_eq!(found, Some(work_item()));
    assert_eq!(missing, None);
}

impl fc::usage_viewer::Server for FakeFactory {
    async fn usage(
        self: Rc<Self>,
        _params: fc::usage_viewer::UsageParams,
        mut results: fc::usage_viewer::UsageResults,
    ) -> capnp::Result<()> {
        write_list(results.get().init_harnesses(1), &[claude_usage()], write_usage);
        Ok(())
    }
}

fn claude_usage() -> HarnessUsage {
    HarnessUsage {
        id: "claude".to_owned(),
        limits: vec![AllowanceLimit {
            window: LimitWindow::Week,
            group: None,
            used_percent: 62,
            resets_at: Some(1_798_502_400),
        }],
        cooldowns: Vec::new(),
        tokens: vec![RoleTokens { role: "spec".to_owned(), archon: None, output: 40 }],
    }
}

#[tokio::test]
async fn the_usage_call_returns_what_the_daemon_answers() {
    // Setup
    let service: fc::factory_service::Client = capnp_rpc::new_client(FakeFactory::default());

    // Execute
    let usage = LocalSet::new().run_until(rpc_usage(&service)).await;

    // Assert
    assert_eq!(usage.expect("usage"), [claude_usage()]);
}

impl fc::graph_viewer::Server for FakeFactory {
    async fn list_projects(
        self: Rc<Self>,
        _params: fc::graph_viewer::ListProjectsParams,
        mut results: fc::graph_viewer::ListProjectsResults,
    ) -> capnp::Result<()> {
        let projects = PROJECTS.map(str::to_owned);
        write_texts(results.get().init_projects(list_len(projects.len())), &projects);
        Ok(())
    }

    async fn snapshot(
        self: Rc<Self>,
        params: fc::graph_viewer::SnapshotParams,
        mut results: fc::graph_viewer::SnapshotResults,
    ) -> capnp::Result<()> {
        let project = text_str(params.get()?.get_project()?)?.to_owned();
        if PROJECTS.contains(&project.as_str()) {
            let mut found = results.get();
            found.set_found(true);
            write_snapshot(found.init_snapshot(), &snapshot(&project));
        }
        self.asked.borrow_mut().push(project);
        Ok(())
    }

    async fn all_snapshots(
        self: Rc<Self>,
        _params: fc::graph_viewer::AllSnapshotsParams,
        mut results: fc::graph_viewer::AllSnapshotsResults,
    ) -> capnp::Result<()> {
        let snapshots = results.get().init_snapshots(list_len(PROJECTS.len()));
        write_list(snapshots, &PROJECTS.map(snapshot), write_snapshot);
        Ok(())
    }
}

#[tokio::test]
async fn the_graph_calls_name_their_project_and_return_what_the_daemon_answers() {
    // Setup
    let factory = FakeFactory::default();
    let service: fc::factory_service::Client = capnp_rpc::new_client(factory.clone());

    // Execute
    let (projects, found, missing, all) = LocalSet::new()
        .run_until(async {
            (
                rpc_list_graph_projects(&service).await.expect("projects"),
                rpc_graph_snapshot(&service, "acme/web").await.expect("found"),
                rpc_graph_snapshot(&service, "acme/gone").await.expect("missing"),
                rpc_all_graph_snapshots(&service).await.expect("all"),
            )
        })
        .await;

    // Assert
    assert_eq!(projects, PROJECTS);
    assert_eq!(found, Some(snapshot("acme/web")));
    assert_eq!(missing, None);
    assert_eq!(all, PROJECTS.map(snapshot));
    assert_eq!(*factory.asked.borrow(), ["acme/web", "acme/gone"]);
}

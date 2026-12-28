use std::cell::RefCell;
use std::rc::Rc as StdRc;

use capnp::capability::Rc;
use egregore_contracts::factory_capnp as fc;
use egregore_contracts::graph::GraphSnapshot;
use egregore_contracts::wire::graph::write_snapshot;
use egregore_contracts::wire::{list_len, text_str, write_list, write_texts};
use tokio::task::LocalSet;

use super::{rpc_all_graph_snapshots, rpc_graph_snapshot, rpc_list_graph_projects};

/// Answers `factory.sock` with two projects, and records which project each snapshot request names.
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

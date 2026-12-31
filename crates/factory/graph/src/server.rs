//! In-memory [`GraphRegistry`] and Cap'n Proto `FactoryService` / `GraphViewer` RPC server. `FactoryService` also hands
//! out the `WorkViewer`, the `UsageViewer`, the `MetricsViewer`, the `PickupViewer`, the `IssueControl`, and the `PullRequestControl` its caller
//! builds.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::{Arc, RwLock};

use capnp::capability::Rc;
use egregore_contracts::error::Result;
use egregore_contracts::factory_capnp as fc;
use egregore_contracts::graph::GraphSnapshot;
use egregore_contracts::wire::graph::write_snapshot;
use egregore_contracts::wire::{list_len, write_list};
use egregore_ipc::rpc::{UdsServerHandle, spawn_uds_server};
use egregore_ipc::uds::PrivateUnixListener;

/// Thread-safe registry of the latest [`GraphSnapshot`] for each managed repository.
#[derive(Debug, Clone, Default)]
pub struct GraphRegistry {
    snapshots: Arc<RwLock<BTreeMap<String, GraphSnapshot>>>,
}

impl GraphRegistry {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces the snapshot for `snapshot.project`.
    pub fn update(&self, snapshot: GraphSnapshot) {
        if let Ok(mut guard) = self.snapshots.write() {
            guard.insert(snapshot.project.clone(), snapshot);
        }
    }

    /// Drops the snapshot of every project whose key `keep` turns down.
    pub fn retain(&self, keep: impl Fn(&str) -> bool) {
        if let Ok(mut guard) = self.snapshots.write() {
            guard.retain(|project, _| keep(project));
        }
    }

    /// Returns the project keys currently stored, sorted alphabetically.
    #[must_use]
    pub fn projects(&self) -> Vec<String> {
        self.snapshots.read().map_or_else(|_poisoned| Vec::new(), |guard| guard.keys().cloned().collect())
    }

    /// Returns the snapshot for `project`, if present.
    #[must_use]
    pub fn get(&self, project: &str) -> Option<GraphSnapshot> {
        self.snapshots.read().ok().and_then(|guard| guard.get(project).cloned())
    }

    /// Returns all stored snapshots sorted by project key.
    #[must_use]
    pub fn all(&self) -> Vec<GraphSnapshot> {
        self.snapshots.read().map_or_else(|_poisoned| Vec::new(), |guard| guard.values().cloned().collect())
    }
}

struct FactoryServiceServer {
    registry: GraphRegistry,
    viewers: CallerViewers,
}

/// The capabilities that `FactoryService` hands out and its caller builds.
#[derive(Clone)]
pub struct CallerViewers {
    pub work: fc::work_viewer::Client,
    pub usage: fc::usage_viewer::Client,
    pub metrics: fc::metrics_viewer::Client,
    pub issues: fc::issue_control::Client,
    pub pull_requests: fc::pull_request_control::Client,
    pub pickup: fc::pickup_viewer::Client,
}

impl fmt::Debug for CallerViewers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CallerViewers")
    }
}

impl fc::factory_service::Server for FactoryServiceServer {
    async fn graph_viewer(
        self: Rc<Self>,
        _params: fc::factory_service::GraphViewerParams,
        mut results: fc::factory_service::GraphViewerResults,
    ) -> capnp::Result<()> {
        results.get().set_viewer(graph_viewer_client(self.registry.clone()));
        Ok(())
    }

    async fn work_viewer(
        self: Rc<Self>,
        _params: fc::factory_service::WorkViewerParams,
        mut results: fc::factory_service::WorkViewerResults,
    ) -> capnp::Result<()> {
        results.get().set_viewer(self.viewers.work.clone());
        Ok(())
    }

    async fn usage_viewer(
        self: Rc<Self>,
        _params: fc::factory_service::UsageViewerParams,
        mut results: fc::factory_service::UsageViewerResults,
    ) -> capnp::Result<()> {
        results.get().set_viewer(self.viewers.usage.clone());
        Ok(())
    }

    async fn metrics_viewer(
        self: Rc<Self>,
        _params: fc::factory_service::MetricsViewerParams,
        mut results: fc::factory_service::MetricsViewerResults,
    ) -> capnp::Result<()> {
        results.get().set_viewer(self.viewers.metrics.clone());
        Ok(())
    }

    async fn pickup_viewer(
        self: Rc<Self>,
        _params: fc::factory_service::PickupViewerParams,
        mut results: fc::factory_service::PickupViewerResults,
    ) -> capnp::Result<()> {
        results.get().set_viewer(self.viewers.pickup.clone());
        Ok(())
    }

    async fn issue_control(
        self: Rc<Self>,
        _params: fc::factory_service::IssueControlParams,
        mut results: fc::factory_service::IssueControlResults,
    ) -> capnp::Result<()> {
        results.get().set_control(self.viewers.issues.clone());
        Ok(())
    }

    async fn pull_request_control(
        self: Rc<Self>,
        _params: fc::factory_service::PullRequestControlParams,
        mut results: fc::factory_service::PullRequestControlResults,
    ) -> capnp::Result<()> {
        results.get().set_control(self.viewers.pull_requests.clone());
        Ok(())
    }
}

struct GraphViewerServer {
    registry: GraphRegistry,
}

impl fc::graph_viewer::Server for GraphViewerServer {
    async fn list_projects(
        self: Rc<Self>,
        _params: fc::graph_viewer::ListProjectsParams,
        mut results: fc::graph_viewer::ListProjectsResults,
    ) -> capnp::Result<()> {
        results.get().set_projects(self.registry.projects().as_slice())
    }

    async fn snapshot(
        self: Rc<Self>,
        params: fc::graph_viewer::SnapshotParams,
        mut results: fc::graph_viewer::SnapshotResults,
    ) -> capnp::Result<()> {
        let project = params.get()?.get_project()?.to_str()?;
        match self.registry.get(project) {
            Some(snap) => {
                let mut res = results.get();
                res.set_found(true);
                write_snapshot(res.init_snapshot(), &snap);
            }
            None => results.get().set_found(false),
        }
        Ok(())
    }

    async fn all_snapshots(
        self: Rc<Self>,
        _params: fc::graph_viewer::AllSnapshotsParams,
        mut results: fc::graph_viewer::AllSnapshotsResults,
    ) -> capnp::Result<()> {
        let snaps = self.registry.all();
        write_list(results.get().init_snapshots(list_len(snaps.len())), &snaps, write_snapshot);
        Ok(())
    }
}

/// Returns a [`fc::factory_service::Client`] that serves the graphs of `registry` and hands out `viewers`.
#[must_use]
pub fn service_client(registry: GraphRegistry, viewers: CallerViewers) -> fc::factory_service::Client {
    capnp_rpc::new_client(FactoryServiceServer { registry, viewers })
}

/// Returns a [`fc::graph_viewer::Client`] backed by `registry`.
#[must_use]
pub fn graph_viewer_client(registry: GraphRegistry) -> fc::graph_viewer::Client {
    capnp_rpc::new_client(GraphViewerServer { registry })
}

/// Spawns a UDS Cap'n Proto RPC server serving [`fc::factory_service::Client`] on `socket_path`.
///
/// # Errors
///
/// Returns [`Error::Io`](egregore_contracts::error::Error::Io) or [`Error::Ipc`](egregore_contracts::error::Error::Ipc)
/// if binding fails.
pub fn spawn_factory_uds_server(
    socket_path: &Path,
    registry: GraphRegistry,
    viewers: CallerViewers,
) -> Result<UdsServerHandle> {
    let listener = PrivateUnixListener::bind(socket_path)?;
    Ok(spawn_uds_server(listener, move || service_client(registry.clone(), viewers.clone()).client))
}

#[cfg(test)]
mod tests {
    use egregore_contracts::graph::GraphSnapshot;

    use super::GraphRegistry;

    #[test]
    fn retain_drops_only_the_projects_it_turns_down() {
        // Setup
        let registry = GraphRegistry::new();
        for project in ["acme/app", "acme/gone", "acme/web"] {
            registry.update(GraphSnapshot {
                project: project.to_owned(),
                nodes: Vec::new(),
                edges: Vec::new(),
                finished_note: String::new(),
            });
        }

        // Execute
        registry.retain(|project| project != "acme/gone");

        // Assert
        assert_eq!(registry.projects(), ["acme/app", "acme/web"]);
    }
}

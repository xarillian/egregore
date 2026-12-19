//! In-memory [`GraphRegistry`] and Cap'n Proto `FactoryService` / `GraphViewer` RPC server.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use capnp::capability::Rc;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::factory_capnp as fc;
use egregore_contracts::graph::{
    EdgeCourse, GraphEdge, GraphHold, GraphNode, GraphProgress, GraphSnapshot, NodeMembership, NodePlacement,
};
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
        let projects = self.registry.projects();
        let mut out = results.get().init_projects(u32::try_from(projects.len()).unwrap_or(u32::MAX));
        for (idx, p) in projects.iter().enumerate() {
            if let Ok(i) = u32::try_from(idx) {
                out.set(i, p);
            }
        }
        Ok(())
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
        let mut out = results.get().init_snapshots(u32::try_from(snaps.len()).unwrap_or(u32::MAX));
        for (idx, snap) in snaps.iter().enumerate() {
            if let Ok(i) = u32::try_from(idx) {
                write_snapshot(out.reborrow().get(i), snap);
            }
        }
        Ok(())
    }
}

/// Returns a [`fc::factory_service::Client`] backed by `registry`.
#[must_use]
pub fn service_client(registry: GraphRegistry) -> fc::factory_service::Client {
    capnp_rpc::new_client(FactoryServiceServer { registry })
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
/// Returns [`Error::Io`] or [`Error::Ipc`] if binding fails.
pub fn spawn_factory_uds_server(socket_path: &Path, registry: GraphRegistry) -> Result<UdsServerHandle> {
    let listener = PrivateUnixListener::bind(socket_path)?;
    Ok(spawn_uds_server(listener, move |_peer| service_client(registry.clone()).client))
}

/// Lists project keys available from `GraphViewer`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure.
pub async fn rpc_list_graph_projects(service: &fc::factory_service::Client) -> Result<Vec<String>> {
    let viewer = service.graph_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let resp = viewer.list_projects_request().send().promise.await?;
    let raw = resp.get()?.get_projects()?;
    let mut out = Vec::with_capacity(usize::try_from(raw.len()).unwrap_or(0));
    for item in raw {
        out.push(item?.to_string().map_err(|err| Error::Ipc(err.to_string()))?);
    }
    Ok(out)
}

/// Fetches a single project's [`GraphSnapshot`] from `GraphViewer`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC or decode failure.
pub async fn rpc_graph_snapshot(service: &fc::factory_service::Client, project: &str) -> Result<Option<GraphSnapshot>> {
    let viewer = service.graph_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let mut req = viewer.snapshot_request();
    req.get().set_project(project);
    let resp = req.send().promise.await?;
    let body = resp.get()?;
    if !body.get_found() {
        return Ok(None);
    }
    Ok(Some(read_snapshot(body.get_snapshot()?).map_err(|err| Error::Ipc(err.to_string()))?))
}

/// Fetches all stored [`GraphSnapshot`]s from `GraphViewer`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC or decode failure.
pub async fn rpc_all_graph_snapshots(service: &fc::factory_service::Client) -> Result<Vec<GraphSnapshot>> {
    let viewer = service.graph_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let resp = viewer.all_snapshots_request().send().promise.await?;
    let raw = resp.get()?.get_snapshots()?;
    let mut out = Vec::with_capacity(usize::try_from(raw.len()).unwrap_or(0));
    for snap in raw {
        out.push(read_snapshot(snap).map_err(|err| Error::Ipc(err.to_string()))?);
    }
    Ok(out)
}

fn write_snapshot(mut builder: fc::graph_snapshot::Builder<'_>, snap: &GraphSnapshot) {
    builder.set_project(&snap.project);
    builder.set_finished_note(&snap.finished_note);
    let mut nodes = builder.reborrow().init_nodes(u32::try_from(snap.nodes.len()).unwrap_or(u32::MAX));
    for (idx, node) in snap.nodes.iter().enumerate() {
        if let Ok(i) = u32::try_from(idx) {
            write_node(nodes.reborrow().get(i), node);
        }
    }
    let mut edges = builder.reborrow().init_edges(u32::try_from(snap.edges.len()).unwrap_or(u32::MAX));
    for (idx, edge) in snap.edges.iter().enumerate() {
        if let Ok(i) = u32::try_from(idx) {
            let mut e = edges.reborrow().get(i);
            e.set_from_index(u32::try_from(edge.from_index).unwrap_or(u32::MAX));
            e.set_to_index(u32::try_from(edge.to_index).unwrap_or(u32::MAX));
            e.set_cycle(edge.course == EdgeCourse::Cycle);
        }
    }
}

fn write_node(mut builder: fc::graph_node::Builder<'_>, node: &GraphNode) {
    builder.set_key(&node.key);
    builder.set_label(&node.label);
    builder.set_title(&node.title);
    builder.set_status(&node.status);
    builder.set_progress(match node.progress {
        GraphProgress::NotStarted => fc::GraphProgress::NotStarted,
        GraphProgress::Started => fc::GraphProgress::Started,
        GraphProgress::Finished => fc::GraphProgress::Finished,
    });
    builder.set_outside(node.membership == NodeMembership::Outside);
    builder.set_column(u32::try_from(node.column).unwrap_or(u32::MAX));
    builder.set_row(u32::try_from(node.row).unwrap_or(u32::MAX));
    builder.set_loose(node.placement == NodePlacement::Loose);
    let (kind, keys): (fc::GraphHoldKind, &[String]) = match &node.hold {
        GraphHold::Finished => (fc::GraphHoldKind::Finished, &[]),
        GraphHold::Free => (fc::GraphHoldKind::Free, &[]),
        GraphHold::WaitsOn(k) => (fc::GraphHoldKind::WaitsOn, k.as_slice()),
        GraphHold::HeldOutside(k) => (fc::GraphHoldKind::HeldOutside, k.as_slice()),
        GraphHold::InCycle(k) => (fc::GraphHoldKind::InCycle, k.as_slice()),
    };
    builder.set_hold_kind(kind);
    let mut out_keys = builder.reborrow().init_hold_keys(u32::try_from(keys.len()).unwrap_or(u32::MAX));
    for (idx, k) in keys.iter().enumerate() {
        if let Ok(i) = u32::try_from(idx) {
            out_keys.set(i, k);
        }
    }
    let mut out_up = builder.reborrow().init_holds_up(u32::try_from(node.holds_up.len()).unwrap_or(u32::MAX));
    for (idx, k) in node.holds_up.iter().enumerate() {
        if let Ok(i) = u32::try_from(idx) {
            out_up.set(i, k);
        }
    }
    if let Some(url) = &node.url {
        builder.set_has_url(true);
        builder.set_url(url);
    }
}

fn read_snapshot(reader: fc::graph_snapshot::Reader<'_>) -> capnp::Result<GraphSnapshot> {
    let project = reader.get_project()?.to_string()?;
    let finished_note = reader.get_finished_note()?.to_string()?;
    let raw_nodes = reader.get_nodes()?;
    let mut nodes = Vec::with_capacity(usize::try_from(raw_nodes.len()).unwrap_or(0));
    for n in raw_nodes {
        nodes.push(read_node(n)?);
    }
    let raw_edges = reader.get_edges()?;
    let mut edges = Vec::with_capacity(usize::try_from(raw_edges.len()).unwrap_or(0));
    for e in raw_edges {
        edges.push(GraphEdge {
            from_index: usize::try_from(e.get_from_index()).unwrap_or(usize::MAX),
            to_index: usize::try_from(e.get_to_index()).unwrap_or(usize::MAX),
            course: if e.get_cycle() { EdgeCourse::Cycle } else { EdgeCourse::Forward },
        });
    }
    Ok(GraphSnapshot { project, nodes, edges, finished_note })
}

fn read_node(reader: fc::graph_node::Reader<'_>) -> capnp::Result<GraphNode> {
    let progress = match reader.get_progress()? {
        fc::GraphProgress::NotStarted => GraphProgress::NotStarted,
        fc::GraphProgress::Started => GraphProgress::Started,
        fc::GraphProgress::Finished => GraphProgress::Finished,
    };
    let mut hold_keys = Vec::new();
    for k in reader.get_hold_keys()? {
        hold_keys.push(k?.to_string()?);
    }
    let hold = match reader.get_hold_kind()? {
        fc::GraphHoldKind::Finished => GraphHold::Finished,
        fc::GraphHoldKind::Free => GraphHold::Free,
        fc::GraphHoldKind::WaitsOn => GraphHold::WaitsOn(hold_keys),
        fc::GraphHoldKind::HeldOutside => GraphHold::HeldOutside(hold_keys),
        fc::GraphHoldKind::InCycle => GraphHold::InCycle(hold_keys),
    };
    let mut holds_up = Vec::new();
    for k in reader.get_holds_up()? {
        holds_up.push(k?.to_string()?);
    }
    Ok(GraphNode {
        key: reader.get_key()?.to_string()?,
        label: reader.get_label()?.to_string()?,
        title: reader.get_title()?.to_string()?,
        status: reader.get_status()?.to_string()?,
        progress,
        membership: if reader.get_outside() { NodeMembership::Outside } else { NodeMembership::Inside },
        column: usize::try_from(reader.get_column()).unwrap_or(usize::MAX),
        row: usize::try_from(reader.get_row()).unwrap_or(usize::MAX),
        placement: if reader.get_loose() { NodePlacement::Loose } else { NodePlacement::Graph },
        hold,
        holds_up,
        url: if reader.get_has_url() { Some(reader.get_url()?.to_string()?) } else { None },
    })
}

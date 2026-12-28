//! The calls a client makes on `factory.sock`, through [`fc::factory_service::Client`].

use egregore_contracts::error::Result;
use egregore_contracts::factory_capnp as fc;
use egregore_contracts::graph::GraphSnapshot;
use egregore_contracts::wire::graph::read_snapshot;
use egregore_contracts::wire::read_texts;

/// Lists project keys available from `GraphViewer`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC failure.
pub async fn rpc_list_graph_projects(service: &fc::factory_service::Client) -> Result<Vec<String>> {
    let viewer = service.graph_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let resp = viewer.list_projects_request().send().promise.await?;
    read_texts(resp.get()?.get_projects()?)
}

/// Fetches a single project's [`GraphSnapshot`] from `GraphViewer`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC or decode failure.
pub async fn rpc_graph_snapshot(service: &fc::factory_service::Client, project: &str) -> Result<Option<GraphSnapshot>> {
    let viewer = service.graph_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let mut req = viewer.snapshot_request();
    req.get().set_project(project);
    let resp = req.send().promise.await?;
    let body = resp.get()?;
    if !body.get_found() {
        return Ok(None);
    }
    Ok(Some(read_snapshot(body.get_snapshot()?)?))
}

/// Fetches all stored [`GraphSnapshot`]s from `GraphViewer`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC or decode failure.
pub async fn rpc_all_graph_snapshots(service: &fc::factory_service::Client) -> Result<Vec<GraphSnapshot>> {
    let viewer = service.graph_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let resp = viewer.all_snapshots_request().send().promise.await?;
    resp.get()?.get_snapshots()?.iter().map(read_snapshot).collect()
}

#[cfg(test)]
mod tests;

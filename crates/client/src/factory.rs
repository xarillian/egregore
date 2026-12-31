//! The calls a client makes on `factory.sock`, through [`fc::factory_service::Client`].

use egregore_contracts::error::Result;
use egregore_contracts::factory_capnp as fc;
use egregore_contracts::graph::GraphSnapshot;
use egregore_contracts::metrics::{MetricsAnswer, MetricsQuery};
use egregore_contracts::pickup::PickupChoices;
use egregore_contracts::usage::HarnessUsage;
use egregore_contracts::wire::graph::read_snapshot;
use egregore_contracts::wire::metrics::{read_answer, write_query};
use egregore_contracts::wire::pickup::read_choices;
use egregore_contracts::wire::read_texts;
use egregore_contracts::wire::usage::read_usage;
use egregore_contracts::wire::work::{read_issue, read_item, read_mention_name, read_merged, read_work_for_operator};
use egregore_contracts::work::{MentionName, MergedPullRequest, WorkForOperator, WorkIssue, WorkItem};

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

/// Returns every issue in the queue or in progress, in dispatch order, from `WorkViewer`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC or decode failure, and before the daemon has read its
/// projects.
pub async fn rpc_work(service: &fc::factory_service::Client) -> Result<Vec<WorkIssue>> {
    let viewer = service.work_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let resp = viewer.work_request().send().promise.await?;
    resp.get()?.get_issues()?.iter().map(read_issue).collect()
}

/// Returns the work item of the issue with `id` from `WorkViewer`, or `None` when the daemon knows no such issue.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC or decode failure, and before the daemon has read its
/// projects.
pub async fn rpc_work_item(service: &fc::factory_service::Client, id: &str) -> Result<Option<WorkItem>> {
    let viewer = service.work_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let mut req = viewer.item_request();
    req.get().set_id(id);
    let resp = req.send().promise.await?;
    let body = resp.get()?;
    if !body.get_found() {
        return Ok(None);
    }
    Ok(Some(read_item(body.get_item()?)?))
}

/// Returns at most `limit` pull requests that merged, the newest merge first, from `WorkViewer`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC or decode failure.
pub async fn rpc_merged_pull_requests(
    service: &fc::factory_service::Client,
    limit: u32,
) -> Result<Vec<MergedPullRequest>> {
    let viewer = service.work_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let mut req = viewer.merged_request();
    req.get().set_limit(limit);
    let resp = req.send().promise.await?;
    resp.get()?.get_pull_requests()?.iter().map(read_merged).collect()
}

/// Returns what waits for the operator, from `WorkViewer`: held pull requests, then under-specified issues, with those
/// that the operator dismissed.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC or decode failure, and before the daemon has read its
/// projects.
pub async fn rpc_work_for_operator(service: &fc::factory_service::Client) -> Result<Vec<WorkForOperator>> {
    let viewer = service.work_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let resp = viewer.for_operator_request().send().promise.await?;
    resp.get()?.get_work()?.iter().map(read_work_for_operator).collect()
}

/// Returns the names the operator can mention in a reply, from `WorkViewer`: the aeon, the agents that run, and the
/// archons.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC or decode failure.
pub async fn rpc_mention_names(service: &fc::factory_service::Client) -> Result<Vec<MentionName>> {
    let viewer = service.work_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let resp = viewer.mention_names_request().send().promise.await?;
    resp.get()?.get_names()?.iter().map(read_mention_name).collect()
}

/// Returns how much of each harness's allowance is used, from `UsageViewer`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC or decode failure.
pub async fn rpc_usage(service: &fc::factory_service::Client) -> Result<Vec<HarnessUsage>> {
    let viewer = service.usage_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let resp = viewer.usage_request().send().promise.await?;
    resp.get()?.get_harnesses()?.iter().map(read_usage).collect()
}

/// Runs one read-only query over the published tables, on `MetricsViewer`.
///
/// The daemon stops a query after [`QUERY_TIME_LIMIT`](egregore_contracts::metrics::QUERY_TIME_LIMIT).
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC or decode failure, and when the daemon refuses or stops
/// the query.
pub async fn rpc_query_metrics(service: &fc::factory_service::Client, query: &MetricsQuery) -> Result<MetricsAnswer> {
    let viewer = service.metrics_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let mut req = viewer.query_request();
    write_query(req.get().init_query(), query);
    let resp = req.send().promise.await?;
    read_answer(resp.get()?.get_answer()?)
}

/// Returns what the open issues of `project` offer its pickup filter, from `PickupViewer`.
///
/// The daemon stops waiting for the tracker after [`PICKUP_TIME_LIMIT`](egregore_contracts::pickup::PICKUP_TIME_LIMIT).
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC or decode failure, for a project the daemon does not
/// know, and when the tracker gives no answer.
pub async fn rpc_pickup_choices(service: &fc::factory_service::Client, project: &str) -> Result<PickupChoices> {
    let viewer = service.pickup_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let mut req = viewer.choices_request();
    req.get().set_project(project);
    let resp = req.send().promise.await?;
    read_choices(resp.get()?.get_choices()?)
}

/// Returns how many open issues of `project` pass `pickup`, a `[pickup]` table as JSON, from `PickupViewer`. The
/// project's manifest need not hold the table.
///
/// The daemon stops waiting for the tracker after [`PICKUP_TIME_LIMIT`](egregore_contracts::pickup::PICKUP_TIME_LIMIT).
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC failure, for a project the daemon does not know, for a
/// table that a manifest could not hold, and when the tracker gives no answer.
pub async fn rpc_count_passing_pickup(
    service: &fc::factory_service::Client,
    project: &str,
    pickup: &str,
) -> Result<u32> {
    let viewer = service.pickup_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let mut req = viewer.count_passing_request();
    req.get().set_project(project);
    req.get().set_pickup(pickup);
    let resp = req.send().promise.await?;
    Ok(resp.get()?.get_issues())
}

#[cfg(test)]
mod tests;

//! The calls a client makes on `factory.sock`, through [`fc::factory_service::Client`].

use egregore_contracts::error::{Error, Result};
use egregore_contracts::factory_capnp as fc;
use egregore_contracts::graph::GraphSnapshot;
use egregore_contracts::issue_control::{
    IssueActionKind, IssueOutsideQueue, IssueTriageGate, RecentIssueChange, SlotGate,
};
use egregore_contracts::metrics::{MetricsAnswer, MetricsQuery};
use egregore_contracts::pickup::PickupChoices;
use egregore_contracts::pull_request_control::{PullRequestAction, RecentPullRequestChange};
use egregore_contracts::usage::HarnessUsage;
use egregore_contracts::wire::graph::read_snapshot;
use egregore_contracts::wire::issue_control::{read_issue_change, read_issue_outside_queue};
use egregore_contracts::wire::metrics::{read_answer, write_query};
use egregore_contracts::wire::pickup::read_choices;
use egregore_contracts::wire::pull_request_control::read_pull_request_change;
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

async fn issue_control(service: &fc::factory_service::Client) -> Result<fc::issue_control::Client> {
    Ok(service.issue_control_request().send().promise.await?.get()?.get_control()?)
}

/// Starts the issue with `id` once the undo time ends, through `IssueControl`. Returns the change, which
/// [`rpc_undo_issue_change`] takes.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC failure, and when the daemon does not start the issue.
pub async fn rpc_start_issue(
    service: &fc::factory_service::Client,
    id: &str,
    triage: IssueTriageGate,
    slots: SlotGate,
) -> Result<u64> {
    let mut req = issue_control(service).await?.start_request();
    req.get().set_id(id);
    req.get().set_skip_triage(triage == IssueTriageGate::Skipped);
    req.get().set_skip_slots(slots == SlotGate::Skipped);
    Ok(req.send().promise.await?.get()?.get_change())
}

/// Takes `action` on the issue with `id`, through `IssueControl`. Returns the change, which [`rpc_undo_issue_change`]
/// takes. [`IssueActionKind::Start`] respects issue triage and slots.
///
/// # Errors
///
/// Returns [`Error::Validation`](egregore_contracts::Error::Validation) for [`IssueActionKind::BringBack`], which
/// [`rpc_bring_back_removed`] does for a whole project, and [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC failure
/// and when the daemon does not take the action.
pub async fn rpc_change_issue(service: &fc::factory_service::Client, id: &str, action: IssueActionKind) -> Result<u64> {
    macro_rules! ask {
        ($request:ident) => {{
            let mut req = issue_control(service).await?.$request();
            req.get().set_id(id);
            Ok(req.send().promise.await?.get()?.get_change())
        }};
    }
    match action {
        IssueActionKind::Start => rpc_start_issue(service, id, IssueTriageGate::Respected, SlotGate::Respected).await,
        IssueActionKind::Pause => ask!(pause_request),
        IssueActionKind::Resume => ask!(resume_request),
        IssueActionKind::Hold => ask!(hold_request),
        IssueActionKind::Release => ask!(release_request),
        IssueActionKind::AddToQueue => ask!(add_to_queue_request),
        IssueActionKind::RemoveFromQueue => ask!(remove_from_queue_request),
        IssueActionKind::BringBack => {
            Err(Error::Validation("Removed issues come back for a whole project at once.".to_owned()))
        }
    }
}

/// Takes back the removal of every issue of `project`, through `IssueControl`, and returns the changes.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC failure.
pub async fn rpc_bring_back_removed(service: &fc::factory_service::Client, project: &str) -> Result<Vec<u64>> {
    let mut req = issue_control(service).await?.bring_back_removed_request();
    req.get().set_project(project);
    let resp = req.send().promise.await?;
    Ok(resp.get()?.get_changes()?.iter().collect())
}

/// Undoes `change` of an issue, through `IssueControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC failure, and once the undo time ended.
pub async fn rpc_undo_issue_change(service: &fc::factory_service::Client, change: u64) -> Result<()> {
    let mut req = issue_control(service).await?.undo_request();
    req.get().set_change(change);
    req.send().promise.await?;
    Ok(())
}

/// Makes a `change` of an issue that the daemon did not apply wait for a new undo time, through `IssueControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC failure, and when there is no such change.
pub async fn rpc_send_issue_change_again(service: &fc::factory_service::Client, change: u64) -> Result<()> {
    let mut req = issue_control(service).await?.send_again_request();
    req.get().set_change(change);
    req.send().promise.await?;
    Ok(())
}

/// Returns the changes of issues that can still be undone, and those not applied, from `IssueControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC or decode failure.
pub async fn rpc_issue_changes(service: &fc::factory_service::Client) -> Result<Vec<RecentIssueChange>> {
    let resp = issue_control(service).await?.changes_request().send().promise.await?;
    resp.get()?.get_changes()?.iter().map(read_issue_change).collect()
}

/// Returns at most 40 open issues outside the queue whose key and title contain every word of `query`, those that the
/// operator removed first, from `IssueControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC or decode failure, and before the daemon has read its
/// projects.
pub async fn rpc_issues_outside_queue(
    service: &fc::factory_service::Client,
    query: &str,
) -> Result<Vec<IssueOutsideQueue>> {
    let mut req = issue_control(service).await?.outside_queue_request();
    req.get().set_query(query);
    let resp = req.send().promise.await?;
    resp.get()?.get_issues()?.iter().map(read_issue_outside_queue).collect()
}

async fn pull_request_control(service: &fc::factory_service::Client) -> Result<fc::pull_request_control::Client> {
    Ok(service.pull_request_control_request().send().promise.await?.get()?.get_control()?)
}

/// Takes `action` on the held pull request `work` once the undo time ends, through `PullRequestControl`. `revision` is the
/// head that the operator saw. Returns the change, which [`rpc_undo_pull_request_change`] takes.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC failure, and when the daemon does not take the action,
/// such as when it has no login of the operator.
pub async fn rpc_change_pull_request(
    service: &fc::factory_service::Client,
    work: &str,
    revision: &str,
    action: PullRequestAction,
) -> Result<u64> {
    macro_rules! ask {
        ($request:ident) => {{
            let mut req = pull_request_control(service).await?.$request();
            req.get().set_work(work);
            req.get().set_revision(revision);
            Ok(req.send().promise.await?.get()?.get_change())
        }};
    }
    match action {
        PullRequestAction::Approve => ask!(approve_request),
        PullRequestAction::SendBack => ask!(send_back_request),
    }
}

/// Undoes `change` of a pull request that waits, or forgets one that was not applied, through `PullRequestControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC failure, and once the undo time ended.
pub async fn rpc_undo_pull_request_change(service: &fc::factory_service::Client, change: u64) -> Result<()> {
    let mut req = pull_request_control(service).await?.undo_request();
    req.get().set_change(change);
    req.send().promise.await?;
    Ok(())
}

/// Makes a `change` of a pull request that the daemon did not apply wait for a new undo time, through
/// `PullRequestControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC failure, and when the daemon does not take the action.
pub async fn rpc_send_pull_request_change_again(service: &fc::factory_service::Client, change: u64) -> Result<()> {
    let mut req = pull_request_control(service).await?.send_again_request();
    req.get().set_change(change);
    req.send().promise.await?;
    Ok(())
}

/// Returns the changes of pull requests that wait or that the daemon applies now, and those not applied, from
/// `PullRequestControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC or decode failure.
pub async fn rpc_pull_request_changes(service: &fc::factory_service::Client) -> Result<Vec<RecentPullRequestChange>> {
    let resp = pull_request_control(service).await?.changes_request().send().promise.await?;
    resp.get()?.get_changes()?.iter().map(read_pull_request_change).collect()
}

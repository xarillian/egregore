#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Dependency graph layout, snapshot export, and Cap'n Proto `GraphViewer` RPC server for `factory`.

mod drawing;
mod geometry;
mod layout;
pub mod server;

#[cfg(test)]
mod tests;

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

pub use drawing::render_drawing;
use egregore_contracts::graph::{
    EdgeCourse, GraphEdge, GraphHold, GraphNode, GraphProgress, GraphSnapshot, NodeMembership, NodePlacement,
};
use egregore_factory_rules::ports::{Membership, Progress, RelatedIssue};
pub use server::{CallerViewers, GraphRegistry, graph_viewer_client, service_client, spawn_factory_uds_server};

/// Issues joined by blocking relations, each placed in a column to the right of every issue that blocks it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyGraph {
    project: String,
    boxes: Vec<GraphNode>,
    arrows: Vec<GraphEdge>,
    cycles: Vec<Vec<String>>,
    loose: Vec<GraphNode>,
}

/// Why a finished issue may be missing from the graph, and how to show them all.
pub const FINISHED_NOTE: &str = "Finished issues show only where they block an open one; set [graph] finished = true in .agents/egregore.toml to \
     show them all.";

impl DependencyGraph {
    /// Builds the graph of `project` from every issue that takes part in a blocking relation among `issues`, and
    /// shelves the rest.
    #[must_use]
    pub fn from_relations(project: &str, issues: Vec<RelatedIssue>) -> Self {
        let listed = listed_in_key_order(issues);
        let relations = relations_among(&listed);
        let (issues, relations, loose) = split_loose(listed, &relations);
        let placement = layout::place(issues.len(), &relations);
        let cycles = cycles(&issues, &placement.component);
        let holds = holds(&issues, &relations, &cycles);
        let holds_up = holds_up(&issues, &relations, &placement.column);
        let arrows = relations
            .iter()
            .map(|&(from_index, to_index)| {
                let course = if placement.component[from_index] == placement.component[to_index] {
                    EdgeCourse::Cycle
                } else {
                    EdgeCourse::Forward
                };
                GraphEdge { from_index, to_index, course }
            })
            .collect();
        let boxes = issues
            .into_iter()
            .zip(holds.into_iter().zip(holds_up))
            .enumerate()
            .map(|(index, (issue, (hold, holds_up)))| GraphNode {
                column: placement.column[index],
                row: placement.row[index],
                holds_up,
                ..node(project, issue, NodePlacement::Graph, hold)
            })
            .collect();
        let loose = shelve(project, loose, placement.column.iter().max().map_or(0, |last| last + 1));
        Self { project: project.to_owned(), boxes, arrows, cycles, loose }
    }

    /// Exports this graph as a transport-ready [`GraphSnapshot`]: the drawn issues, then the loose ones.
    #[must_use]
    pub fn to_snapshot(&self) -> GraphSnapshot {
        GraphSnapshot {
            project: self.project.clone(),
            nodes: self.boxes.iter().chain(&self.loose).cloned().collect(),
            edges: self.arrows.clone(),
            finished_note: FINISHED_NOTE.to_owned(),
        }
    }

    /// Returns the project this graph shows.
    #[must_use]
    pub fn project(&self) -> &str {
        &self.project
    }

    /// Returns the drawn issues, in key order.
    #[must_use]
    pub fn boxes(&self) -> &[GraphNode] {
        &self.boxes
    }

    /// Returns one edge per blocking relation between drawn issues, indexing into [`Self::boxes`].
    #[must_use]
    pub fn arrows(&self) -> &[GraphEdge] {
        &self.arrows
    }

    /// Returns the keys of the issues in each cycle of blocking relations.
    #[must_use]
    pub fn cycles(&self) -> &[Vec<String>] {
        &self.cycles
    }

    /// Returns the issues that neither block nor wait on any other, in key order, shelved below the graph.
    #[must_use]
    pub fn loose(&self) -> &[GraphNode] {
        &self.loose
    }
}

fn listed_in_key_order(mut issues: Vec<RelatedIssue>) -> Vec<RelatedIssue> {
    issues.sort_by(|a, b| a.membership.cmp(&b.membership).then_with(|| compare_keys(&a.key, &b.key)));
    let mut seen = BTreeSet::new();
    issues.retain(|issue| seen.insert(issue.key.clone()));
    issues
}

fn compare_keys(a: &str, b: &str) -> Ordering {
    let (a_stem, a_number) = split_key(a);
    let (b_stem, b_number) = split_key(b);
    a_stem.cmp(b_stem).then(a_number.cmp(&b_number)).then_with(|| a.cmp(b))
}

fn split_key(key: &str) -> (&str, Option<u64>) {
    let stem = key.trim_end_matches(|c: char| c.is_ascii_digit());
    let number = key.get(stem.len()..).and_then(|digits| digits.parse().ok());
    (stem, number)
}

fn relations_among(issues: &[RelatedIssue]) -> Vec<(usize, usize)> {
    let index: BTreeMap<&str, usize> = issues.iter().enumerate().map(|(i, issue)| (issue.key.as_str(), i)).collect();
    let mut relations = BTreeSet::new();
    for (blocked, issue) in issues.iter().enumerate() {
        for key in &issue.blocked_by {
            if let Some(&blocker) = index.get(key.as_str())
                && blocker != blocked
            {
                relations.insert((blocker, blocked));
            }
        }
    }
    relations.into_iter().collect()
}

fn split_loose(
    issues: Vec<RelatedIssue>,
    relations: &[(usize, usize)],
) -> (Vec<RelatedIssue>, Vec<(usize, usize)>, Vec<RelatedIssue>) {
    let related: BTreeSet<usize> = relations.iter().flat_map(|&(from, to)| [from, to]).collect();
    let renumbered: BTreeMap<usize, usize> = related.iter().enumerate().map(|(new, &old)| (old, new)).collect();
    let (kept, loose): (Vec<_>, Vec<_>) = issues.into_iter().enumerate().partition(|(old, _)| related.contains(old));
    let relations = relations.iter().map(|(from, to)| (renumbered[from], renumbered[to])).collect();
    let without_index = |issues: Vec<(usize, RelatedIssue)>| issues.into_iter().map(|(_, issue)| issue).collect();
    (without_index(kept), relations, without_index(loose))
}

const SHELF_WIDTH: usize = 4;

fn shelve(project: &str, loose: Vec<RelatedIssue>, columns: usize) -> Vec<GraphNode> {
    let width = columns.max(SHELF_WIDTH);
    loose
        .into_iter()
        .enumerate()
        .map(|(index, issue)| {
            let hold = if issue.progress == Progress::Finished { GraphHold::Finished } else { GraphHold::Free };
            GraphNode { column: index % width, row: index / width, ..node(project, issue, NodePlacement::Loose, hold) }
        })
        .collect()
}

/// Returns `issue` of `project` as a node in the first cell, holding up nothing.
fn node(project: &str, issue: RelatedIssue, placement: NodePlacement, hold: GraphHold) -> GraphNode {
    GraphNode {
        label: drawing::label(&issue.key, project).to_owned(),
        key: issue.key,
        title: issue.title,
        status: issue.status,
        progress: match issue.progress {
            Progress::NotStarted => GraphProgress::NotStarted,
            Progress::Started => GraphProgress::Started,
            Progress::Finished => GraphProgress::Finished,
        },
        membership: match issue.membership {
            Membership::Inside => NodeMembership::Inside,
            Membership::Outside => NodeMembership::Outside,
        },
        column: 0,
        row: 0,
        placement,
        hold,
        holds_up: Vec::new(),
        url: issue.url,
    }
}

fn cycles(issues: &[RelatedIssue], component: &[usize]) -> Vec<Vec<String>> {
    let mut members: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for (issue, &id) in issues.iter().zip(component) {
        members.entry(id).or_default().push(issue.key.clone());
    }
    let mut cycles: Vec<Vec<String>> = members.into_values().filter(|keys| keys.len() > 1).collect();
    cycles.sort_by(|a, b| compare_keys(&a[0], &b[0]));
    cycles
}

fn holds(issues: &[RelatedIssue], relations: &[(usize, usize)], cycles: &[Vec<String>]) -> Vec<GraphHold> {
    let mut blockers: Vec<Vec<usize>> = vec![Vec::new(); issues.len()];
    for &(from, to) in relations {
        blockers[to].push(from);
    }
    let unfinished = |index: &usize| issues[*index].progress != Progress::Finished;
    (0..issues.len())
        .map(|index| {
            if !unfinished(&index) {
                return GraphHold::Finished;
            }
            let key = &issues[index].key;
            if let Some(cycle) = cycles.iter().find(|cycle| cycle.contains(key)) {
                return GraphHold::InCycle(cycle.iter().filter(|other| *other != key).cloned().collect());
            }
            let outside = unfinished_outside_upstream(index, issues, &blockers);
            if !outside.is_empty() {
                return GraphHold::HeldOutside(outside);
            }
            let waits: Vec<String> =
                blockers[index].iter().filter(|b| unfinished(b)).map(|&b| issues[b].key.clone()).collect();
            if waits.is_empty() { GraphHold::Free } else { GraphHold::WaitsOn(waits) }
        })
        .collect()
}

fn holds_up(issues: &[RelatedIssue], relations: &[(usize, usize)], column: &[usize]) -> Vec<Vec<String>> {
    let unfinished = |index: usize| issues[index].progress != Progress::Finished;
    let mut holds_up = vec![Vec::new(); issues.len()];
    for &(from, to) in relations {
        if unfinished(from) && unfinished(to) && column[to] == column[from] + 1 {
            holds_up[from].push(issues[to].key.clone());
        }
    }
    holds_up
}

fn unfinished_outside_upstream(start: usize, issues: &[RelatedIssue], blockers: &[Vec<usize>]) -> Vec<String> {
    let mut seen = BTreeSet::from([start]);
    let mut pending = vec![start];
    let mut outside = Vec::new();
    while let Some(index) = pending.pop() {
        for &blocker in &blockers[index] {
            if issues[blocker].progress == Progress::Finished || !seen.insert(blocker) {
                continue;
            }
            if issues[blocker].membership == Membership::Outside {
                outside.push(issues[blocker].key.clone());
            }
            pending.push(blocker);
        }
    }
    outside.sort_by(|a, b| compare_keys(a, b));
    outside
}

#[cfg(test)]
mod rpc_tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use egregore_client::{
        MetricsQuery, MetricsValue, rpc_all_graph_snapshots, rpc_count_passing_pickup, rpc_graph_snapshot,
        rpc_list_graph_projects, rpc_query_metrics, rpc_work,
    };
    use egregore_contracts::factory_capnp as fc;
    use egregore_factory_rules::ports::{Membership, Progress, RelatedIssue};
    use egregore_ipc::rpc::connect_uds;
    use tokio::task::LocalSet;

    use super::{CallerViewers, DependencyGraph, GraphRegistry, service_client, spawn_factory_uds_server};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Viewers that answer no call, for a server that only its graphs are asked of.
    struct NoViewer;

    impl fc::work_viewer::Server for NoViewer {}

    impl fc::usage_viewer::Server for NoViewer {}

    impl fc::metrics_viewer::Server for NoViewer {}

    impl fc::issue_control::Server for NoViewer {}

    impl fc::pull_request_control::Server for NoViewer {}

    impl fc::pickup_viewer::Server for NoViewer {}

    fn no_viewers() -> CallerViewers {
        CallerViewers {
            work: capnp_rpc::new_client(NoViewer),
            usage: capnp_rpc::new_client(NoViewer),
            metrics: capnp_rpc::new_client(NoViewer),
            issues: capnp_rpc::new_client(NoViewer),
            pull_requests: capnp_rpc::new_client(NoViewer),
            pickup: capnp_rpc::new_client(NoViewer),
        }
    }

    /// A `WorkViewer` of a factory with no issues.
    struct EmptyWork;

    impl fc::work_viewer::Server for EmptyWork {
        async fn work(
            self: capnp::capability::Rc<Self>,
            _params: fc::work_viewer::WorkParams,
            _results: fc::work_viewer::WorkResults,
        ) -> capnp::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn the_factory_service_hands_out_the_work_viewer_it_was_given() {
        // Setup
        let service = service_client(
            GraphRegistry::new(),
            CallerViewers { work: capnp_rpc::new_client(EmptyWork), ..no_viewers() },
        );

        // Execute
        let work = rpc_work(&service).await;

        // Assert
        assert_eq!(work.expect("work"), []);
    }

    /// A `MetricsViewer` whose every answer has no rows.
    struct EmptyMetrics;

    impl fc::metrics_viewer::Server for EmptyMetrics {
        async fn query(
            self: capnp::capability::Rc<Self>,
            _params: fc::metrics_viewer::QueryParams,
            _results: fc::metrics_viewer::QueryResults,
        ) -> capnp::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn the_factory_service_hands_out_the_metrics_viewer_it_was_given() {
        // Setup
        let service = service_client(
            GraphRegistry::new(),
            CallerViewers { metrics: capnp_rpc::new_client(EmptyMetrics), ..no_viewers() },
        );
        let query = MetricsQuery { sql: "SELECT 1".to_owned(), since: None, project: None };

        // Execute
        let answer = rpc_query_metrics(&service, &query).await;

        // Assert
        assert_eq!(answer.expect("answer").rows, Vec::<Vec<MetricsValue>>::new());
    }

    /// A `PickupViewer` that counts seven issues under every filter.
    struct SevenPassing;

    impl fc::pickup_viewer::Server for SevenPassing {
        async fn count_passing(
            self: capnp::capability::Rc<Self>,
            _params: fc::pickup_viewer::CountPassingParams,
            mut results: fc::pickup_viewer::CountPassingResults,
        ) -> capnp::Result<()> {
            results.get().set_issues(7);
            Ok(())
        }
    }

    #[tokio::test]
    async fn the_factory_service_hands_out_the_pickup_viewer_it_was_given() {
        // Setup
        let viewers = CallerViewers { pickup: capnp_rpc::new_client(SevenPassing), ..no_viewers() };
        let service = service_client(GraphRegistry::new(), viewers);

        // Execute
        let passing = rpc_count_passing_pickup(&service, "acme/app", "{}").await;

        // Assert
        assert_eq!(passing.expect("count"), 7);
    }

    #[tokio::test]
    async fn graph_viewer_uds_round_trips_snapshot() {
        // Setup
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("eg-fac-{}-{n}", std::process::id()));
        let sock = dir.join("factory.sock");
        let graph = DependencyGraph::from_relations(
            "acme/app",
            vec![
                RelatedIssue {
                    key: "acme/app#1".to_owned(),
                    title: "First".to_owned(),
                    status: "Todo".to_owned(),
                    progress: Progress::NotStarted,
                    membership: Membership::Inside,
                    blocked_by: vec![],
                    url: Some("https://example.com/1".to_owned()),
                },
                RelatedIssue {
                    key: "acme/app#2".to_owned(),
                    title: "Second".to_owned(),
                    status: "Todo".to_owned(),
                    progress: Progress::NotStarted,
                    membership: Membership::Inside,
                    blocked_by: vec!["acme/app#1".to_owned()],
                    url: None,
                },
            ],
        );
        let snapshot = graph.to_snapshot();
        let registry = GraphRegistry::new();
        registry.update(snapshot.clone());
        let local = LocalSet::new();

        // Execute
        let (projects, fetched, all) = local
            .run_until(async {
                let server = spawn_factory_uds_server(&sock, registry, no_viewers()).expect("server");
                let (service, task) = connect_uds::<fc::factory_service::Client>(&sock).await.expect("connect");
                let projects = rpc_list_graph_projects(&service).await.expect("projects");
                let fetched = rpc_graph_snapshot(&service, "acme/app").await.expect("get");
                let all = rpc_all_graph_snapshots(&service).await.expect("all");
                drop(service);
                task.abort();
                drop(task.await);
                server.shutdown().await;
                (projects, fetched, all)
            })
            .await;

        // Assert
        assert_eq!(projects, ["acme/app"]);
        assert_eq!(fetched, Some(snapshot.clone()));
        assert_eq!(all, [snapshot]);
        drop(fs::remove_dir_all(&dir));
    }
}

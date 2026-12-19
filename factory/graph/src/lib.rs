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
pub use server::{
    GraphRegistry, graph_viewer_client, rpc_all_graph_snapshots, rpc_graph_snapshot, rpc_list_graph_projects,
    service_client, spawn_factory_uds_server,
};

/// Issues joined by blocking relations, each placed in a column to the right of every issue that blocks it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyGraph {
    boxes: Vec<IssueBox>,
    arrows: Vec<Arrow>,
    cycles: Vec<Vec<String>>,
    loose: Vec<IssueBox>,
}

/// One issue and the grid cell it sits in: on the graph, or for a loose issue, on the shelf below it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueBox {
    pub issue: RelatedIssue,
    pub column: usize,
    pub row: usize,
    pub hold: Hold,
    /// The unfinished issues in the next stage that this one blocks directly. Empty once finished.
    pub holds_up: Vec<String>,
}

/// Why a finished issue may be missing from the graph, and how to show them all.
pub const FINISHED_NOTE: &str = "Finished issues show only where they block an open one; set [graph] finished = true in .agents/egregore.toml to \
     show them all.";

/// How many unfinished issues of the next stage an issue must block directly to be a bottleneck.
pub const BOTTLENECK_FAN_OUT: usize = 3;

impl IssueBox {
    /// Returns whether this issue holds up enough of the next stage that the work narrows to it alone.
    #[must_use]
    pub fn is_bottleneck(&self) -> bool {
        self.holds_up.len() >= BOTTLENECK_FAN_OUT
    }
}

/// What keeps an issue from being worked on, read from the blocking relations alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hold {
    Finished,
    Free,
    WaitsOn(Vec<String>),
    HeldOutside(Vec<String>),
    InCycle(Vec<String>),
}

/// Blocking relation from the box at index `from` to the box at index `to`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arrow {
    pub from: usize,
    pub to: usize,
    pub course: Course,
}

/// How an arrow runs across the grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Course {
    Forward,
    Cycle,
}

impl DependencyGraph {
    /// Builds the graph of every issue that takes part in a blocking relation among `issues`, and shelves the rest.
    #[must_use]
    pub fn from_relations(issues: Vec<RelatedIssue>) -> Self {
        let listed = listed_in_key_order(issues);
        let relations = relations_among(&listed);
        let (issues, relations, loose) = split_loose(listed, &relations);
        let placement = layout::place(issues.len(), &relations);
        let cycles = cycles(&issues, &placement.component);
        let holds = holds(&issues, &relations, &cycles);
        let holds_up = holds_up(&issues, &relations, &placement.column);
        let arrows = relations
            .iter()
            .map(|&(from, to)| {
                let course =
                    if placement.component[from] == placement.component[to] { Course::Cycle } else { Course::Forward };
                Arrow { from, to, course }
            })
            .collect();
        let boxes = issues
            .into_iter()
            .zip(holds.into_iter().zip(holds_up))
            .enumerate()
            .map(|(index, (issue, (hold, holds_up)))| IssueBox {
                issue,
                column: placement.column[index],
                row: placement.row[index],
                hold,
                holds_up,
            })
            .collect();
        let loose = shelve(loose, placement.column.iter().max().map_or(0, |last| last + 1));
        Self { boxes, arrows, cycles, loose }
    }

    /// Exports this graph as a transport-ready [`GraphSnapshot`] for `project`.
    #[must_use]
    pub fn to_snapshot(&self, project: &str) -> GraphSnapshot {
        let convert_box = |item: &IssueBox, placement: NodePlacement| GraphNode {
            key: item.issue.key.clone(),
            label: drawing::label(&item.issue.key, project).to_owned(),
            title: item.issue.title.clone(),
            status: item.issue.status.clone(),
            progress: match item.issue.progress {
                Progress::NotStarted => GraphProgress::NotStarted,
                Progress::Started => GraphProgress::Started,
                Progress::Finished => GraphProgress::Finished,
            },
            membership: match item.issue.membership {
                Membership::Inside => NodeMembership::Inside,
                Membership::Outside => NodeMembership::Outside,
            },
            column: item.column,
            row: item.row,
            placement,
            hold: match &item.hold {
                Hold::Finished => GraphHold::Finished,
                Hold::Free => GraphHold::Free,
                Hold::WaitsOn(keys) => GraphHold::WaitsOn(keys.clone()),
                Hold::HeldOutside(keys) => GraphHold::HeldOutside(keys.clone()),
                Hold::InCycle(keys) => GraphHold::InCycle(keys.clone()),
            },
            holds_up: item.holds_up.clone(),
            url: item.issue.url.clone(),
        };
        let mut nodes: Vec<GraphNode> = self.boxes.iter().map(|b| convert_box(b, NodePlacement::Graph)).collect();
        nodes.extend(self.loose.iter().map(|b| convert_box(b, NodePlacement::Loose)));
        let edges = self
            .arrows
            .iter()
            .map(|a| GraphEdge {
                from_index: a.from,
                to_index: a.to,
                course: match a.course {
                    Course::Forward => EdgeCourse::Forward,
                    Course::Cycle => EdgeCourse::Cycle,
                },
            })
            .collect();
        GraphSnapshot { project: project.to_owned(), nodes, edges, finished_note: FINISHED_NOTE.to_owned() }
    }

    /// Returns the drawn issues, in key order.
    #[must_use]
    pub fn boxes(&self) -> &[IssueBox] {
        &self.boxes
    }

    /// Returns one arrow per blocking relation between drawn issues.
    #[must_use]
    pub fn arrows(&self) -> &[Arrow] {
        &self.arrows
    }

    /// Returns the keys of the issues in each cycle of blocking relations.
    #[must_use]
    pub fn cycles(&self) -> &[Vec<String>] {
        &self.cycles
    }

    /// Returns the issues that neither block nor wait on any other, in key order, shelved below the graph.
    #[must_use]
    pub fn loose(&self) -> &[IssueBox] {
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

fn shelve(loose: Vec<RelatedIssue>, columns: usize) -> Vec<IssueBox> {
    let width = columns.max(SHELF_WIDTH);
    loose
        .into_iter()
        .enumerate()
        .map(|(index, issue)| IssueBox {
            hold: if issue.progress == Progress::Finished { Hold::Finished } else { Hold::Free },
            issue,
            column: index % width,
            row: index / width,
            holds_up: Vec::new(),
        })
        .collect()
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

fn holds(issues: &[RelatedIssue], relations: &[(usize, usize)], cycles: &[Vec<String>]) -> Vec<Hold> {
    let mut blockers: Vec<Vec<usize>> = vec![Vec::new(); issues.len()];
    for &(from, to) in relations {
        blockers[to].push(from);
    }
    let unfinished = |index: &usize| issues[*index].progress != Progress::Finished;
    (0..issues.len())
        .map(|index| {
            if !unfinished(&index) {
                return Hold::Finished;
            }
            let key = &issues[index].key;
            if let Some(cycle) = cycles.iter().find(|cycle| cycle.contains(key)) {
                return Hold::InCycle(cycle.iter().filter(|other| *other != key).cloned().collect());
            }
            let outside = unfinished_outside_upstream(index, issues, &blockers);
            if !outside.is_empty() {
                return Hold::HeldOutside(outside);
            }
            let waits: Vec<String> =
                blockers[index].iter().filter(|b| unfinished(b)).map(|&b| issues[b].key.clone()).collect();
            if waits.is_empty() { Hold::Free } else { Hold::WaitsOn(waits) }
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

    use egregore_contracts::factory_capnp as fc;
    use egregore_factory_rules::ports::{Membership, Progress, RelatedIssue};
    use egregore_ipc::rpc::connect_uds;
    use tokio::task::LocalSet;

    use super::{
        DependencyGraph, GraphRegistry, rpc_all_graph_snapshots, rpc_graph_snapshot, rpc_list_graph_projects,
        spawn_factory_uds_server,
    };

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    #[tokio::test]
    async fn graph_viewer_uds_round_trips_snapshot() {
        // Setup
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("eg-fac-{}-{n}", std::process::id()));
        let sock = dir.join("factory.sock");
        let graph = DependencyGraph::from_relations(vec![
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
        ]);
        let snapshot = graph.to_snapshot("acme/app");
        let registry = GraphRegistry::new();
        registry.update(snapshot.clone());
        let local = LocalSet::new();

        // Execute
        let (projects, fetched, all) = local
            .run_until(async {
                let server = spawn_factory_uds_server(&sock, registry).expect("server");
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

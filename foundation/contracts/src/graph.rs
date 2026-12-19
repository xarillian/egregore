//! Dependency graph snapshot types shared between `factory/graph`, `interface`, and Cap'n Proto RPC.

/// Progress state of an issue node in a dependency graph snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphProgress {
    NotStarted,
    Started,
    Finished,
}

/// Whether a node belongs to the project itself or to an external project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeMembership {
    Inside,
    Outside,
}

/// Whether a node sits on the staged graph grid or on the loose shelf below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodePlacement {
    Graph,
    Loose,
}

/// Whether a graph edge runs forward across stages or inside a dependency cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeCourse {
    Forward,
    Cycle,
}

/// What holds an issue node back from being worked on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphHold {
    Finished,
    Free,
    WaitsOn(Vec<String>),
    HeldOutside(Vec<String>),
    InCycle(Vec<String>),
}

/// A single issue node in a [`GraphSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphNode {
    pub key: String,
    pub label: String,
    pub title: String,
    pub status: String,
    pub progress: GraphProgress,
    pub membership: NodeMembership,
    pub column: usize,
    pub row: usize,
    pub placement: NodePlacement,
    pub hold: GraphHold,
    pub holds_up: Vec<String>,
    pub url: Option<String>,
}

/// A directed blocking edge between two indices in [`GraphSnapshot::nodes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphEdge {
    pub from_index: usize,
    pub to_index: usize,
    pub course: EdgeCourse,
}

/// Serializable snapshot of one project's dependency graph served over `GraphViewer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphSnapshot {
    pub project: String,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub finished_note: String,
}

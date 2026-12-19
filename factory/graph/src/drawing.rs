//! The graph as JSON with every box and arrow already placed, for a view that draws it natively, such as the Herdr
//! tab.

use serde::Serialize;

use super::geometry::{BAR_HEIGHT, BOX_HEIGHT, BOX_WIDTH, Grid, Point, STAGE_BAND};
use super::{BOTTLENECK_FAN_OUT, Course, DependencyGraph, FINISHED_NOTE, Hold};
use egregore_factory_rules::ports::{Membership, Progress};

/// Renders `graph` of `project` as the JSON drawing.
///
/// # Errors
///
/// Returns [`egregore_contracts::error::Error::Validation`] if the drawing cannot be serialized.
pub fn render_drawing(graph: &DependencyGraph, project: &str) -> egregore_contracts::error::Result<String> {
    let grid = Grid::of(graph);
    let drawing = Drawing {
        project,
        cycles: !graph.cycles().is_empty(),
        finished_note: FINISHED_NOTE,
        width: grid.width,
        height: grid.height,
        stage_band: STAGE_BAND,
        bar_height: BAR_HEIGHT,
        bottleneck_fan_out: BOTTLENECK_FAN_OUT,
        stages: (0..grid.columns()).map(|column| grid.column_x(column)).collect(),
        shelf_rule: grid.shelf_rule(),
        boxes: graph
            .boxes()
            .iter()
            .map(|issue| (issue, grid.box_origin(issue)))
            .chain(graph.loose().iter().map(|issue| (issue, grid.shelf_origin(issue))))
            .map(|(issue, (x, y))| {
                let related = &issue.issue;
                DrawnBox {
                    key: &related.key,
                    label: label(&related.key, project),
                    title: &related.title,
                    status: &related.status,
                    progress: match related.progress {
                        Progress::NotStarted => "not-started",
                        Progress::Started => "started",
                        Progress::Finished => "finished",
                    },
                    outside: related.membership == Membership::Outside,
                    hold: match issue.hold {
                        Hold::Finished => "finished",
                        Hold::Free => "free",
                        Hold::WaitsOn(_) => "waits",
                        Hold::HeldOutside(_) => "outside",
                        Hold::InCycle(_) => "cycle",
                    },
                    mark: mark(&issue.hold, project),
                    holds_up: &issue.holds_up,
                    url: related.url.as_deref(),
                    x,
                    y,
                    width: BOX_WIDTH,
                    height: BOX_HEIGHT,
                }
            })
            .collect(),
        arrows: graph
            .arrows()
            .iter()
            .zip(grid.routes(graph))
            .map(|(arrow, points)| DrawnArrow {
                from: &graph.boxes()[arrow.from].issue.key,
                to: &graph.boxes()[arrow.to].issue.key,
                cycle: arrow.course == Course::Cycle,
                points,
            })
            .collect(),
    };
    serde_json::to_string_pretty(&drawing).map_err(|err| {
        egregore_contracts::error::Error::Validation(format!("cannot serialize the dependency graph: {err}"))
    })
}

#[derive(Debug, Serialize)]
struct Drawing<'a> {
    project: &'a str,
    /// Whether any issues block each other in a cycle, so the legend shows how a cycle's arrows look.
    cycles: bool,
    /// Why a finished issue may be missing, for the legend's "Finished" entry to say.
    finished_note: &'static str,
    width: usize,
    height: usize,
    /// Height of the band above the first row that holds the stage numerals.
    stage_band: usize,
    bar_height: usize,
    /// How many unfinished issues of the next stage an issue must block directly to be a bottleneck.
    bottleneck_fan_out: usize,
    /// Left edge of each column, numbered from 1 in that order.
    stages: Vec<usize>,
    /// Height of the rule between the graph and the shelf of loose issues below it, when there are any.
    shelf_rule: Option<usize>,
    /// The issues on the graph, then the loose issues on the shelf.
    boxes: Vec<DrawnBox<'a>>,
    arrows: Vec<DrawnArrow<'a>>,
}

#[derive(Debug, Serialize)]
struct DrawnBox<'a> {
    key: &'a str,
    /// Key to show, without the owner it shares with the project.
    label: &'a str,
    title: &'a str,
    status: &'a str,
    progress: &'static str,
    outside: bool,
    hold: &'static str,
    mark: String,
    /// The unfinished issues of the next stage this one blocks directly; three or more make it a bottleneck.
    holds_up: &'a [String],
    url: Option<&'a str>,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

/// Arrow from `from` to `to` as the corners of a line that turns only at right angles, its head at the last one.
#[derive(Debug, Serialize)]
struct DrawnArrow<'a> {
    from: &'a str,
    to: &'a str,
    cycle: bool,
    points: Vec<Point>,
}

/// Returns the key a box shows: `key` without the owner it shares with `project`, so `acme/other#4` reads
/// `other#4` on a graph of `acme/app`.
pub(crate) fn label<'a>(key: &'a str, project: &str) -> &'a str {
    match project.split_once('/') {
        Some((owner, _)) => key.strip_prefix(owner).and_then(|rest| rest.strip_prefix('/')).unwrap_or(key),
        None => key,
    }
}

/// Returns the line under an issue's title that says what holds it.
fn mark(hold: &Hold, project: &str) -> String {
    let labels = |keys: &[String]| keys.iter().map(|key| label(key, project)).collect::<Vec<_>>().join(", ");
    match hold {
        Hold::Finished => String::new(),
        Hold::Free => "unblocked".to_owned(),
        Hold::WaitsOn(keys) => format!("waits on {}", labels(keys)),
        Hold::HeldOutside(keys) => format!("held by {} outside", labels(keys)),
        Hold::InCycle(keys) => format!("in a cycle with {}", labels(keys)),
    }
}

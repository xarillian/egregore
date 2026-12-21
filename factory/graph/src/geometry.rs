//! Where each box and arrow of the graph sits. Arrows run at right angles: out of a blocker's right edge into a lane
//! of its own in the gap beside it, along a lane of the channel above the blocked issue's row when they skip columns,
//! and into a point of their own on the blocked issue's left edge. An arrow inside a cycle turns back into its issue's
//! right edge. Each gap and channel widens to fit its lanes, so neighbouring lines never run closer than a lane apart.

use std::collections::{BTreeMap, BTreeSet};

use egregore_contracts::graph::GraphNode;

use super::{DependencyGraph, EdgeCourse};

pub(super) const BOX_WIDTH: usize = 256;
pub(super) const BOX_HEIGHT: usize = 80;
/// Height of the bar each key sits on. Arrows enter a box below it.
pub(super) const BAR_HEIGHT: usize = 24;
/// Height of the band above the first row where each column's stage numeral stands.
pub(super) const STAGE_BAND: usize = 56;
const MIN_COLUMN_GAP: usize = 96;
const MIN_ROW_GAP: usize = 28;
/// Height of the band between the graph and the shelf of loose issues, with a rule across its middle.
const SHELF_BAND: usize = 64;
/// Space between neighbouring boxes on the shelf, which no arrow runs through.
const SHELF_GAP: usize = 24;
/// Distance between neighbouring parallel lanes, wide enough for each line's casing to show between them.
const LANE_SPACING: usize = 12;
/// How far below its middle an arrow inside a cycle meets its issue, so its head stays clear of the arrows leaving.
const CYCLE_ENTRY: usize = 14;

/// A point on the grid, in pixels from its top left corner.
pub(super) type Point = (usize, usize);

/// The grid the boxes and arrows sit on: where each column and row starts, and who holds each lane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Grid {
    pub(super) width: usize,
    pub(super) height: usize,
    column_x: Vec<usize>,
    gap_width: Vec<usize>,
    row_y: Vec<usize>,
    channel_height: Vec<usize>,
    lanes: Lanes,
    /// Top of the shelf of loose issues, when there are any.
    shelf_top: Option<usize>,
}

impl Grid {
    pub(super) fn of(graph: &DependencyGraph) -> Self {
        let lanes = Lanes::of(graph);
        let gap_width: Vec<usize> = lanes.gaps.iter().map(|gap| room(gap.len(), MIN_COLUMN_GAP)).collect();
        let channel_height: Vec<usize> =
            lanes.channels.iter().map(|channel| room(channel.len(), MIN_ROW_GAP)).collect();
        let mut column_x = Vec::with_capacity(gap_width.len());
        let mut x = 0;
        for gap in &gap_width {
            column_x.push(x);
            x += BOX_WIDTH + gap;
        }
        let mut row_y = Vec::with_capacity(channel_height.len());
        let mut y = STAGE_BAND;
        for channel in &channel_height {
            y += channel;
            row_y.push(y);
            y += BOX_HEIGHT;
        }
        // The gap right of the last column holds lanes only when arrows of a cycle there turn back through it.
        let return_gap = match (lanes.gaps.last(), gap_width.last()) {
            (Some(last), Some(gap)) if !last.is_empty() => *gap,
            _ => 0,
        };
        let mut width = column_x.last().map_or(0, |x| x + BOX_WIDTH + return_gap);
        let mut height = y;
        let shelf_top = (!graph.loose().is_empty()).then(|| y + SHELF_BAND);
        if let Some(top) = shelf_top {
            let columns = graph.loose().iter().map(|b| b.column + 1).max().unwrap_or(0);
            let rows = graph.loose().iter().map(|b| b.row + 1).max().unwrap_or(0);
            width = width.max(columns * (BOX_WIDTH + SHELF_GAP) - SHELF_GAP);
            height = top + rows * (BOX_HEIGHT + SHELF_GAP) - SHELF_GAP;
        }
        Self { width, height, column_x, gap_width, row_y, channel_height, lanes, shelf_top }
    }

    pub(super) fn columns(&self) -> usize {
        self.column_x.len()
    }

    /// Returns the left edge of `column`.
    pub(super) fn column_x(&self, column: usize) -> usize {
        self.column_x[column]
    }

    /// Returns the top left corner of `issue`'s box.
    pub(super) fn box_origin(&self, issue: &GraphNode) -> Point {
        (self.column_x[issue.column], self.row_y[issue.row])
    }

    /// Returns the top left corner of the loose `issue`'s box on the shelf.
    pub(super) fn shelf_origin(&self, issue: &GraphNode) -> Point {
        let top = self.shelf_top.unwrap_or(self.height);
        (issue.column * (BOX_WIDTH + SHELF_GAP), top + issue.row * (BOX_HEIGHT + SHELF_GAP))
    }

    /// Returns the height of the rule between the graph and the shelf, when there is a shelf.
    pub(super) fn shelf_rule(&self) -> Option<usize> {
        self.shelf_top.map(|top| top - SHELF_BAND / 2)
    }

    /// Returns the corners of each arrow of `graph`, in the order of `graph.arrows()`, from where it leaves its
    /// blocker to where its head touches the issue it blocks.
    pub(super) fn routes(&self, graph: &DependencyGraph) -> Vec<Vec<Point>> {
        let ways: Vec<Way> =
            graph.arrows().iter().map(|arrow| self.way(graph, arrow.from_index, arrow.to_index)).collect();
        let ports = Ports::of(graph, &ways);
        graph
            .arrows()
            .iter()
            .zip(ways)
            .enumerate()
            .map(|(index, (arrow, way))| {
                let to = &graph.boxes()[arrow.to_index];
                let (to_x, to_y) = self.box_origin(to);
                let (start, leave) = (way.start, way.leave);
                match (arrow.course, way.channel) {
                    (EdgeCourse::Cycle, _) => {
                        let entry = to_y + BOX_HEIGHT / 2 + CYCLE_ENTRY;
                        vec![start, (leave, start.1), (leave, entry), (to_x + BOX_WIDTH, entry)]
                    }
                    (EdgeCourse::Forward, None) => {
                        let port = to_y + ports.offset(index);
                        vec![start, (leave, start.1), (leave, port), (to_x, port)]
                    }
                    (EdgeCourse::Forward, Some((channel, enter))) => {
                        let port = to_y + ports.offset(index);
                        vec![start, (leave, start.1), (leave, channel), (enter, channel), (enter, port), (to_x, port)]
                    }
                }
            })
            .collect()
    }

    /// Returns where the arrow from box `from` to box `to` leaves, and the channel lane and entering lane it takes
    /// when it skips columns.
    fn way(&self, graph: &DependencyGraph, from: usize, to: usize) -> Way {
        let (source, target) = (&graph.boxes()[from], &graph.boxes()[to]);
        let (x, y) = self.box_origin(source);
        let start = (x + BOX_WIDTH, y + BOX_HEIGHT / 2);
        let leave = self.lane_x(source.column, Owner::Leaving(source.row, from));
        let skips = target.column > source.column + 1;
        let channel = skips.then(|| {
            let gap = target.column - 1;
            (self.channel_y(target.row, (target.column, to)), self.lane_x(gap, Owner::Entering(target.row, to)))
        });
        Way { start, leave, channel }
    }

    /// Returns the x of `owner`'s lane in the gap right of column `gap`.
    fn lane_x(&self, gap: usize, owner: Owner) -> usize {
        let lanes = &self.lanes.gaps[gap];
        let index = lanes.iter().position(|held| *held == owner).unwrap_or(0);
        self.column_x[gap] + BOX_WIDTH + (index + 1) * self.gap_width[gap] / (lanes.len() + 1)
    }

    /// Returns the y of `owner`'s lane in the channel above `row`.
    fn channel_y(&self, row: usize, owner: (usize, usize)) -> usize {
        let lanes = &self.lanes.channels[row];
        let index = lanes.iter().position(|held| *held == owner).unwrap_or(0);
        let height = self.channel_height[row];
        self.row_y[row] - height + (index + 1) * height / (lanes.len() + 1)
    }
}

/// Returns the room a gap or channel needs for `lanes` lanes, never less than `least`.
const fn room(lanes: usize, least: usize) -> usize {
    let needed = (lanes + 1) * LANE_SPACING;
    if needed > least { needed } else { least }
}

/// Where an arrow leaves its blocker, and the channel lane and entering lane it runs along when it skips columns.
#[derive(Debug, Clone, Copy)]
struct Way {
    start: Point,
    leave: usize,
    channel: Option<(usize, usize)>,
}

/// Who holds each lane. The gap right of each column holds one vertical lane per box an arrow leaves or enters
/// through it, and the channel above each row one horizontal lane per box an arrow reaches along it, so arrows of
/// different boxes never run along one line.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Lanes {
    gaps: Vec<BTreeSet<Owner>>,
    channels: Vec<BTreeSet<(usize, usize)>>,
}

/// A box holding a vertical lane, with its row first so lanes keep the boxes' top to bottom order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Owner {
    Leaving(usize, usize),
    Entering(usize, usize),
}

impl Lanes {
    fn of(graph: &DependencyGraph) -> Self {
        let columns = graph.boxes().iter().map(|b| b.column + 1).max().unwrap_or(0);
        let rows = graph.boxes().iter().map(|b| b.row + 1).max().unwrap_or(0);
        let mut lanes = Self { gaps: vec![BTreeSet::new(); columns], channels: vec![BTreeSet::new(); rows] };
        for arrow in graph.arrows() {
            let (from, to) = (&graph.boxes()[arrow.from_index], &graph.boxes()[arrow.to_index]);
            lanes.gaps[from.column].insert(Owner::Leaving(from.row, arrow.from_index));
            if arrow.course == EdgeCourse::Forward && to.column > from.column + 1 {
                lanes.gaps[to.column - 1].insert(Owner::Entering(to.row, arrow.to_index));
                lanes.channels[to.row].insert((to.column, arrow.to_index));
            }
        }
        lanes
    }
}

/// Where each forward arrow meets its issue's left edge: the arrows into one issue share out the edge below its bar,
/// in the order they arrive from top to bottom, so no two heads land on one point.
#[derive(Debug)]
struct Ports {
    offset: Vec<usize>,
}

impl Ports {
    fn of(graph: &DependencyGraph, ways: &[Way]) -> Self {
        let mut arriving: BTreeMap<usize, Vec<(usize, usize)>> = BTreeMap::new();
        for (index, (arrow, way)) in graph.arrows().iter().zip(ways).enumerate() {
            if arrow.course == EdgeCourse::Forward {
                let from_height = way.channel.map_or(way.start.1, |(channel, _)| channel);
                arriving.entry(arrow.to_index).or_default().push((from_height, index));
            }
        }
        let mut offset = vec![BOX_HEIGHT / 2; ways.len()];
        for mut arrows in arriving.into_values() {
            arrows.sort_unstable();
            let count = arrows.len();
            for (position, (_, index)) in arrows.into_iter().enumerate() {
                offset[index] = BAR_HEIGHT + (position + 1) * (BOX_HEIGHT - BAR_HEIGHT) / (count + 1);
            }
        }
        Self { offset }
    }

    /// Returns how far below its issue's top edge arrow `index` arrives.
    fn offset(&self, index: usize) -> usize {
        self.offset[index]
    }
}

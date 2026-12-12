//! Places each issue on a grid: a column to the right of every issue that blocks it, and a row near its blockers.

use std::cmp::Ordering;

/// Grid cell and cycle membership of each issue, by issue index.
#[derive(Debug)]
pub(super) struct Placement {
    pub(super) column: Vec<usize>,
    pub(super) row: Vec<usize>,
    /// Strongly connected component of each issue. Two issues share one only when they sit in a cycle together.
    pub(super) component: Vec<usize>,
}

/// Places `count` issues joined by `relations`, each a (blocker, blocked) pair of indexes.
pub(super) fn place(count: usize, relations: &[(usize, usize)]) -> Placement {
    let mut blocks: Vec<Vec<usize>> = vec![Vec::new(); count];
    for &(from, to) in relations {
        blocks[from].push(to);
    }
    let component = Components::of(&blocks);
    let column = columns(&component, relations);
    let row = rows(&column, relations);
    Placement { column, row, component }
}

/// Returns each issue's column: one past the furthest column of any blocker outside its own cycle. A cycle shares a
/// column, since no order of its issues points every arrow forward.
fn columns(component: &[usize], relations: &[(usize, usize)]) -> Vec<usize> {
    let components = component.iter().max().map_or(0, |&last| last + 1);
    let mut component_column = vec![0; components];
    // Tarjan's algorithm numbers a component only after every component it blocks, so blockers count down from the
    // highest number.
    for current in (0..components).rev() {
        component_column[current] = relations
            .iter()
            .filter(|&&(from, to)| component[to] == current && component[from] != current)
            .map(|&(from, _)| component_column[component[from]] + 1)
            .max()
            .unwrap_or(0);
    }
    pull_sources_right(&mut component_column, component, relations);
    component.iter().map(|&id| component_column[id]).collect()
}

/// Moves each component nothing blocks to the column just left of the nearest issue it blocks, so an issue with no
/// blockers sits beside what it holds rather than at the far left.
fn pull_sources_right(component_column: &mut [usize], component: &[usize], relations: &[(usize, usize)]) {
    let crossing = |&&(from, to): &&(usize, usize)| component[from] != component[to];
    for current in 0..component_column.len() {
        let blocked = relations.iter().filter(crossing).any(|&(_, to)| component[to] == current);
        if blocked {
            continue;
        }
        let nearest = relations
            .iter()
            .filter(crossing)
            .filter(|&&(from, _)| component[from] == current)
            .map(|&(_, to)| component_column[component[to]])
            .min();
        if let Some(nearest) = nearest {
            component_column[current] = nearest - 1;
        }
    }
}

/// Returns each issue's row within its column. Starting from key order, it sweeps the columns left to right, ordering
/// each by the mean row of the issues blocking it, then right to left by the mean row of the issues it blocks, so
/// arrows run as straight as they can on both sides of a box.
fn rows(column: &[usize], relations: &[(usize, usize)]) -> Vec<usize> {
    let columns = column.iter().max().map_or(0, |last| last + 1);
    let mut row = vec![0; column.len()];
    for current in 0..columns {
        for (position, issue) in (0..column.len()).filter(|&issue| column[issue] == current).enumerate() {
            row[issue] = position;
        }
    }
    for _ in 0..SWEEPS {
        for current in 1..columns {
            arrange(current, column, &mut row, |issue| {
                relations
                    .iter()
                    .filter(move |&&(from, to)| to == issue && column[from] < current)
                    .map(|&(from, _)| from)
            });
        }
        for current in (0..columns.saturating_sub(1)).rev() {
            arrange(current, column, &mut row, |issue| {
                relations.iter().filter(move |&&(from, to)| from == issue && column[to] > current).map(|&(_, to)| to)
            });
        }
    }
    row
}

/// Sweeps each way this many times; more rarely straightens anything further.
const SWEEPS: usize = 4;

/// Reorders column `current` by the mean row of each issue's `neighbours`. An issue with none keeps its row, and ties
/// keep the order they had.
fn arrange<I: Iterator<Item = usize>>(
    current: usize,
    column: &[usize],
    row: &mut [usize],
    neighbours: impl Fn(usize) -> I,
) {
    let mut cells: Vec<(usize, Mean)> = (0..column.len())
        .filter(|&issue| column[issue] == current)
        .map(|issue| (issue, Mean::of(neighbours(issue).map(|other| row[other])).or(row[issue])))
        .collect();
    cells.sort_by(|(a, a_mean), (b, b_mean)| a_mean.cmp(b_mean).then(row[*a].cmp(&row[*b])));
    for (position, (issue, _)) in cells.into_iter().enumerate() {
        row[issue] = position;
    }
}

/// Mean of a set of rows, kept as a fraction so comparing two needs no floating point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mean {
    sum: usize,
    count: usize,
}

impl Mean {
    fn of(rows: impl Iterator<Item = usize>) -> Self {
        rows.fold(Self { sum: 0, count: 0 }, |mean, row| Self { sum: mean.sum + row, count: mean.count + 1 })
    }

    /// Returns this mean, or `row` alone when the set was empty.
    const fn or(self, row: usize) -> Self {
        if self.count == 0 { Self { sum: row, count: 1 } } else { self }
    }
}

impl Ord for Mean {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.sum * other.count).cmp(&(other.sum * self.count))
    }
}

impl PartialOrd for Mean {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Tarjan's strongly connected components over the `blocks` adjacency lists.
#[derive(Debug)]
struct Components<'a> {
    blocks: &'a [Vec<usize>],
    visit_order: Vec<Option<usize>>,
    lowest_reach: Vec<usize>,
    stack: Vec<usize>,
    on_stack: Vec<bool>,
    visited: usize,
    component: Vec<usize>,
    found: usize,
}

impl<'a> Components<'a> {
    fn of(blocks: &'a [Vec<usize>]) -> Vec<usize> {
        let count = blocks.len();
        let mut search = Self {
            blocks,
            visit_order: vec![None; count],
            lowest_reach: vec![0; count],
            stack: Vec::new(),
            on_stack: vec![false; count],
            visited: 0,
            component: vec![0; count],
            found: 0,
        };
        for issue in 0..count {
            if search.visit_order[issue].is_none() {
                search.visit(issue);
            }
        }
        search.component
    }

    fn visit(&mut self, issue: usize) {
        self.visit_order[issue] = Some(self.visited);
        self.lowest_reach[issue] = self.visited;
        self.visited += 1;
        self.stack.push(issue);
        self.on_stack[issue] = true;
        let blocks = self.blocks;
        for &next in &blocks[issue] {
            match self.visit_order[next] {
                None => {
                    self.visit(next);
                    self.lowest_reach[issue] = self.lowest_reach[issue].min(self.lowest_reach[next]);
                }
                Some(order) if self.on_stack[next] => self.lowest_reach[issue] = self.lowest_reach[issue].min(order),
                Some(_) => {}
            }
        }
        if self.visit_order[issue] == Some(self.lowest_reach[issue]) {
            while let Some(member) = self.stack.pop() {
                self.on_stack[member] = false;
                self.component[member] = self.found;
                if member == issue {
                    break;
                }
            }
            self.found += 1;
        }
    }
}

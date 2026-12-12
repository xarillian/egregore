//! The dependency graph of a tracker project: which issues block which, where each issue's box sits, and what holds
//! each issue back.

mod drawing;
mod geometry;
mod layout;
mod page;
mod palette;

#[cfg(test)]
mod tests;

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

pub use drawing::render_drawing;
pub use page::render_html;

use crate::ports::{Membership, Progress, RelatedIssue};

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

/// Why a finished issue may be missing from the graph, and how to show them all. The legend's "Finished" entry and
/// `egregore graph` both say it, so a hidden issue never goes unexplained.
pub const FINISHED_NOTE: &str = "Finished issues show only where they block an open one; set [graph] finished = true in .agents/egregore.toml to \
     show them all.";

/// How many unfinished issues of the next stage an issue must block directly to be a bottleneck: they all wait on it
/// alone, so the work narrows to one issue before it can widen again.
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
    /// No unfinished issue blocks it.
    Free,
    /// These unfinished issues block it directly.
    WaitsOn(Vec<String>),
    /// These unfinished issues outside the project block it, directly or through other unfinished issues.
    HeldOutside(Vec<String>),
    /// It shares a cycle with these issues, which block it while it blocks them, so none of them can go first.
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
    /// From a column into a later one.
    Forward,
    /// Between two issues of one cycle, which share a column, so no left-to-right order exists.
    Cycle,
}

impl DependencyGraph {
    /// Builds the graph of every issue that takes part in a blocking relation among `issues`, and shelves the rest. A
    /// key in `blocked_by` that names no listed issue draws nothing.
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

/// Sorts `issues` by key, issues inside the project first, and drops repeated keys.
fn listed_in_key_order(mut issues: Vec<RelatedIssue>) -> Vec<RelatedIssue> {
    issues.sort_by(|a, b| a.membership.cmp(&b.membership).then_with(|| compare_keys(&a.key, &b.key)));
    let mut seen = BTreeSet::new();
    issues.retain(|issue| seen.insert(issue.key.clone()));
    issues
}

/// Orders keys by their text, then by the number they end in, so `#9` comes before `#10`.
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

/// Returns each blocking relation between listed issues once, as (blocker index, blocked index).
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

/// Splits off the issues that take part in no relation, renumbering the relations to match the issues kept.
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

/// The fewest issues a shelf row holds, so a narrow graph does not stack its loose issues into one tall column.
const SHELF_WIDTH: usize = 4;

/// Places the loose issues on the shelf in key order, filling rows as wide as the graph's columns.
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

/// Returns the keys of each cycle's issues, ordered by the first key of each cycle.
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

/// Returns, for each unfinished issue, the unfinished issues of the next stage that it blocks directly.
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

/// Returns the keys of the unfinished outside issues reachable from `start` through unfinished blockers.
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

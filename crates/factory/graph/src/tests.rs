use super::geometry::{BOX_HEIGHT, BOX_WIDTH, Grid, Point};
use serde_json::Value;

use super::{DependencyGraph, EdgeCourse, GraphHold, render_drawing};
use egregore_contracts::graph::NodeMembership;
use egregore_factory_rules::ports::{Membership, Progress, RelatedIssue};

const PROJECT: &str = "acme/app";

fn issue(key: &str, blocked_by: &[&str]) -> RelatedIssue {
    RelatedIssue {
        key: key.to_owned(),
        title: format!("Title of {key}"),
        status: "Todo".to_owned(),
        progress: Progress::NotStarted,
        membership: Membership::Inside,
        url: Some(format!("https://tracker.example/{key}")),
        blocked_by: blocked_by.iter().map(|key| (*key).to_owned()).collect(),
    }
}

fn finished(mut issue: RelatedIssue) -> RelatedIssue {
    issue.progress = Progress::Finished;
    issue.status = "Done".to_owned();
    issue
}

fn outside(mut issue: RelatedIssue) -> RelatedIssue {
    issue.membership = Membership::Outside;
    issue
}

fn keys_of_arrows(graph: &DependencyGraph) -> Vec<(String, String)> {
    let key = |index: usize| graph.boxes()[index].key.clone();
    graph.arrows().iter().map(|arrow| (key(arrow.from_index), key(arrow.to_index))).collect()
}

fn hold_of<'a>(graph: &'a DependencyGraph, key: &str) -> &'a GraphHold {
    &graph.boxes().iter().find(|b| b.key == key).expect("box").hold
}

fn drawn(graph: &DependencyGraph) -> Value {
    serde_json::from_str(&render_drawing(graph).expect("drawing")).expect("JSON")
}

fn drawn_box<'a>(drawing: &'a Value, key: &str) -> &'a Value {
    drawing["boxes"].as_array().expect("boxes").iter().find(|b| b["key"] == key).expect("drawn box")
}

#[test]
fn every_relation_between_listed_issues_becomes_one_arrow_and_nothing_else_does() {
    let issues = vec![issue("#3", &["#1", "#2", "#2"]), issue("#2", &["#1"]), issue("#1", &["#404"]), issue("#4", &[])];

    let graph = DependencyGraph::from_relations(PROJECT, issues);

    let mut arrows = keys_of_arrows(&graph);
    arrows.sort();
    let expected: Vec<(String, String)> =
        [("#1", "#2"), ("#1", "#3"), ("#2", "#3")].iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect();
    assert_eq!(arrows, expected);
    assert_eq!(graph.boxes().iter().map(|b| b.key.as_str()).collect::<Vec<_>>(), ["#1", "#2", "#3"]);
    let loose: Vec<&str> = graph.loose().iter().map(|b| b.key.as_str()).collect();
    assert_eq!(loose, ["#4"], "#4 has no relation, so it sits on the shelf below the graph");
    assert_eq!(drawn_box(&drawn(&graph), "#4")["mark"], "unblocked", "the drawing places the loose issue too");
}

#[test]
fn each_issue_sits_in_a_column_right_of_every_issue_that_blocks_it() {
    let issues = vec![
        issue("#5", &["#4", "#1"]),
        issue("#4", &["#3"]),
        issue("#3", &["#2"]),
        issue("#2", &["#1"]),
        issue("#1", &[]),
        issue("#6", &["#1"]),
    ];

    let graph = DependencyGraph::from_relations(PROJECT, issues);

    for arrow in graph.arrows() {
        let (from, to) = (&graph.boxes()[arrow.from_index], &graph.boxes()[arrow.to_index]);
        assert!(from.column < to.column, "{} sits at or right of {}", from.key, to.key);
    }
    let column = |key: &str| graph.boxes().iter().find(|b| b.key == key).expect("box").column;
    assert_eq!(column("#5"), 4, "the longest chain of blockers sets the column");
}

#[test]
fn every_forward_arrow_runs_left_to_right_at_right_angles_inside_the_grid() {
    let issues = vec![
        issue("#3", &["#1", "#2"]),
        issue("#2", &["#1"]),
        issue("#4", &["#1"]),
        issue("#5", &["#4", "#1"]),
        issue("#1", &[]),
    ];
    let graph = DependencyGraph::from_relations(PROJECT, issues);

    let grid = Grid::of(&graph);
    let routes = grid.routes(&graph);

    for (arrow, points) in graph.arrows().iter().zip(&routes) {
        let (start, end) = (points.first().expect("start"), points.last().expect("end"));
        assert!(start.0 < end.0, "arrow {arrow:?} points backwards");
        for pair in points.windows(2) {
            assert!(pair[0].0 == pair[1].0 || pair[0].1 == pair[1].1, "arrow {arrow:?} turns at a slant");
        }
        for (x, y) in points {
            assert!(*x <= grid.width && *y <= grid.height, "arrow {arrow:?} leaves the grid");
        }
    }
}

#[test]
fn arrows_from_different_blockers_turn_in_lanes_of_their_own() {
    let graph =
        DependencyGraph::from_relations(PROJECT, vec![issue("#1", &[]), issue("#2", &[]), issue("#3", &["#1", "#2"])]);

    let lanes: Vec<usize> = Grid::of(&graph).routes(&graph).iter().map(|points| points[1].0).collect();

    assert_eq!(lanes.len(), 2);
    assert_ne!(lanes[0], lanes[1], "the arrows from #1 and #2 would run down one line");
}

#[test]
fn an_arrow_that_skips_a_column_runs_between_rows_rather_than_through_a_box() {
    let graph = DependencyGraph::from_relations(
        PROJECT,
        vec![issue("#1", &[]), issue("#2", &["#1"]), issue("#3", &["#1", "#2"])],
    );
    let skipping = graph
        .arrows()
        .iter()
        .position(|arrow| graph.boxes()[arrow.from_index].key == "#1" && graph.boxes()[arrow.to_index].key == "#3");

    let grid = Grid::of(&graph);
    let routes = grid.routes(&graph);

    let between = graph.boxes().iter().find(|b| b.key == "#2").expect("box");
    let points = &routes[skipping.expect("#1 blocks #3")];
    for pair in points.windows(2) {
        assert!(!crosses((pair[0], pair[1]), grid.box_origin(between)), "the arrow from #1 to #3 runs through #2");
    }
}

#[test]
fn arrows_into_one_issue_each_meet_it_at_a_point_of_their_own() {
    let graph = DependencyGraph::from_relations(
        PROJECT,
        vec![issue("#1", &[]), issue("#2", &[]), issue("#3", &[]), issue("#4", &["#1", "#2", "#3"])],
    );

    let heads: Vec<Point> =
        Grid::of(&graph).routes(&graph).iter().filter_map(|points| points.last().copied()).collect();

    let mut distinct = heads.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(distinct.len(), heads.len(), "two arrowheads land on one point: {heads:?}");
}

/// Whether the straight line from one point to the other passes through the inside of the box at `(x, y)`.
fn crosses(((x1, y1), (x2, y2)): (Point, Point), (x, y): Point) -> bool {
    x1.min(x2) < x + BOX_WIDTH && x1.max(x2) > x && y1.min(y2) < y + BOX_HEIGHT && y1.max(y2) > y
}

#[test]
fn an_issue_sits_beside_its_blockers_rather_than_in_key_order() {
    let issues = vec![issue("#1", &[]), issue("#2", &[]), issue("#3", &["#2"]), issue("#4", &["#1"])];

    let graph = DependencyGraph::from_relations(PROJECT, issues);

    let row = |key: &str| graph.boxes().iter().find(|b| b.key == key).expect("box").row;
    assert_eq!((row("#4"), row("#3")), (0, 1), "#4 follows #1 in the top row though #3 comes first by key");
}

#[test]
fn a_blocker_outside_the_project_is_drawn_and_holds_everything_downstream_of_it() {
    let issues = vec![
        outside(issue("ops/infra#9", &[])),
        issue("#1", &["ops/infra#9"]),
        issue("#2", &["#1"]),
        issue("#3", &[]),
        issue("#4", &["#3"]),
    ];

    let graph = DependencyGraph::from_relations(PROJECT, issues);

    let outside_box = graph.boxes().iter().find(|b| b.key == "ops/infra#9").expect("outside box");
    assert_eq!(outside_box.membership, NodeMembership::Outside);
    assert_eq!(hold_of(&graph, "#1"), &GraphHold::HeldOutside(vec!["ops/infra#9".to_owned()]));
    assert_eq!(hold_of(&graph, "#2"), &GraphHold::HeldOutside(vec!["ops/infra#9".to_owned()]));
    assert_eq!(hold_of(&graph, "#4"), &GraphHold::WaitsOn(vec!["#3".to_owned()]));
    assert_eq!(hold_of(&graph, "#3"), &GraphHold::Free);
}

#[test]
fn a_finished_blocker_holds_nothing() {
    let issues = vec![finished(outside(issue("ENG-1", &[]))), issue("APP-2", &["ENG-1"])];

    let graph = DependencyGraph::from_relations(PROJECT, issues);

    assert_eq!(hold_of(&graph, "ENG-1"), &GraphHold::Finished);
    assert_eq!(hold_of(&graph, "APP-2"), &GraphHold::Free);
}

#[test]
fn a_cycle_still_builds_and_names_the_issues_in_it() {
    let issues = vec![issue("#1", &["#3"]), issue("#2", &["#1"]), issue("#3", &["#2"]), issue("#4", &["#3"])];

    let graph = DependencyGraph::from_relations(PROJECT, issues);
    let drawing = drawn(&graph);

    assert_eq!(graph.cycles(), [vec!["#1".to_owned(), "#2".to_owned(), "#3".to_owned()]]);
    let in_cycle = graph.arrows().iter().filter(|arrow| arrow.course == EdgeCourse::Cycle).count();
    assert_eq!(in_cycle, 3);
    let column = |key: &str| graph.boxes().iter().find(|b| b.key == key).expect("box").column;
    assert!(column("#4") > column("#3"), "the issue the cycle blocks still sits to its right");
    assert_eq!(graph.boxes()[0].hold, GraphHold::InCycle(vec!["#2".to_owned(), "#3".to_owned()]));
    assert_eq!(
        drawn_box(&drawing, "#1")["mark"],
        "in a cycle with #2, #3",
        "the drawing names the cycle on its issues"
    );
}

#[test]
fn the_drawing_gives_each_issue_its_key_title_status_link_and_hold() {
    let mut blocked = issue("#2", &["#1"]);
    blocked.title = "Fix <script> & \"quotes\"".to_owned();
    blocked.status = "In progress".to_owned();
    blocked.progress = Progress::Started;
    let graph = DependencyGraph::from_relations(PROJECT, vec![issue("#1", &[]), blocked]);

    let drawing = drawn(&graph);

    let drawn = drawn_box(&drawing, "#2");
    assert_eq!(drawing["project"], "acme/app");
    assert_eq!(drawn["title"], "Fix <script> & \"quotes\"", "the drawing keeps the title as written");
    assert_eq!(drawn["status"], "In progress");
    assert_eq!(drawn["progress"], "started");
    assert_eq!(drawn["url"], "https://tracker.example/#2");
    assert_eq!(drawn["mark"], "waits on #1");
}

#[test]
fn an_outside_blocker_is_marked_outside_in_the_drawing() {
    let graph = DependencyGraph::from_relations(
        PROJECT,
        vec![outside(issue("acme/lib#7", &[])), issue("APP-1", &["acme/lib#7"])],
    );

    let drawing = drawn(&graph);

    let blocker = drawn_box(&drawing, "acme/lib#7");
    assert_eq!(blocker["outside"], true);
    assert_eq!(blocker["label"], "lib#7", "the key drops the owner it shares with the project");
    let held = drawn_box(&drawing, "APP-1");
    assert_eq!(held["hold"], "outside");
    assert_eq!(held["mark"], "held by lib#7 outside");
}

#[test]
fn the_same_relations_listed_in_any_order_draw_the_same_drawing() {
    let issues = vec![issue("#10", &["#9"]), issue("#9", &["#2"]), issue("#2", &[]), issue("#11", &["#2"])];
    let mut shuffled = issues.clone();
    shuffled.reverse();

    let first = render_drawing(&DependencyGraph::from_relations(PROJECT, issues)).expect("first");
    let second = render_drawing(&DependencyGraph::from_relations(PROJECT, shuffled)).expect("second");

    assert_eq!(first, second);
}

#[test]
fn an_issue_that_three_unfinished_issues_of_the_next_stage_wait_on_is_a_bottleneck() {
    let graph = DependencyGraph::from_relations(
        PROJECT,
        vec![
            issue("#1", &[]),
            issue("#2", &["#1"]),
            issue("#3", &["#1"]),
            issue("#4", &["#1"]),
            finished(issue("#5", &["#1"])),
        ],
    );

    let first = graph.boxes().iter().find(|b| b.key == "#1").expect("box");

    assert_eq!(first.holds_up, ["#2", "#3", "#4"], "the finished #5 waits on nothing");
    assert!(first.is_bottleneck());
}

#[test]
fn an_issue_whose_dependents_spread_over_later_stages_is_no_bottleneck() {
    let graph = DependencyGraph::from_relations(
        PROJECT,
        vec![issue("#1", &[]), issue("#2", &["#1"]), issue("#3", &["#1", "#2"]), issue("#4", &["#1", "#3"])],
    );

    let first = graph.boxes().iter().find(|b| b.key == "#1").expect("box");

    assert_eq!(first.holds_up, ["#2"], "only #2 sits in the next stage");
    assert!(!first.is_bottleneck());
}

mod properties {
    use std::collections::BTreeSet;

    use proptest::prelude::*;

    use super::{DependencyGraph, EdgeCourse, PROJECT, RelatedIssue, issue};

    /// Issues that may block one another in any pattern, cycles included, in any listing order.
    fn issues() -> impl Strategy<Value = Vec<RelatedIssue>> {
        (1_usize..9)
            .prop_flat_map(|count| {
                let blockers = prop::collection::btree_set(0..count, 0..4);
                prop::collection::vec(blockers, count)
            })
            .prop_map(|blocked_by| {
                let keys: Vec<String> = (0..blocked_by.len()).map(|index| format!("#{index}")).collect();
                let blockers = |blocked_by: &BTreeSet<usize>| -> Vec<&str> {
                    blocked_by.iter().map(|&index| keys[index].as_str()).collect()
                };
                keys.iter().zip(&blocked_by).map(|(key, blocked_by)| issue(key, &blockers(blocked_by))).collect()
            })
    }

    proptest! {
        #[test]
        fn arrows_point_right_unless_they_run_inside_a_cycle(issues in issues()) {
            // Execute
            let graph = DependencyGraph::from_relations(PROJECT, issues);

            // Assert
            for arrow in graph.arrows() {
                let (from, to) = (&graph.boxes()[arrow.from_index], &graph.boxes()[arrow.to_index]);
                let in_one_cycle = graph.cycles().iter().any(|keys| keys.contains(&from.key) && keys.contains(&to.key));
                match arrow.course {
                    EdgeCourse::Forward => prop_assert!(from.column < to.column && !in_one_cycle, "{arrow:?}"),
                    EdgeCourse::Cycle => prop_assert!(from.column == to.column && in_one_cycle, "{arrow:?}"),
                }
            }
        }

        #[test]
        fn every_issue_gets_a_cell_of_its_own(issues in issues()) {
            // Setup
            let count = issues.len();

            // Execute
            let graph = DependencyGraph::from_relations(PROJECT, issues);

            // Assert
            for shelf in [graph.boxes(), graph.loose()] {
                let cells: BTreeSet<(usize, usize)> = shelf.iter().map(|node| (node.column, node.row)).collect();
                prop_assert_eq!(cells.len(), shelf.len());
            }
            let keys: BTreeSet<&str> = graph.boxes().iter().chain(graph.loose()).map(|node| node.key.as_str()).collect();
            prop_assert_eq!(keys.len(), count);
        }

        #[test]
        fn the_order_a_tracker_lists_issues_in_never_changes_the_graph(
            (listed, shuffled) in issues().prop_flat_map(|issues| (Just(issues.clone()), Just(issues).prop_shuffle())),
        ) {
            // Execute
            let graph = DependencyGraph::from_relations(PROJECT, listed);
            let reordered = DependencyGraph::from_relations(PROJECT, shuffled);

            // Assert
            prop_assert_eq!(graph, reordered);
        }
    }
}

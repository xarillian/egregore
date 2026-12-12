use super::geometry::{BOX_HEIGHT, BOX_WIDTH, Grid, Point};
use super::{Course, DependencyGraph, Hold, render_html};
use crate::ports::{Membership, Progress, RelatedIssue};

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
    let key = |index: usize| graph.boxes()[index].issue.key.clone();
    graph.arrows().iter().map(|arrow| (key(arrow.from), key(arrow.to))).collect()
}

fn hold_of<'a>(graph: &'a DependencyGraph, key: &str) -> &'a Hold {
    &graph.boxes().iter().find(|b| b.issue.key == key).expect("box").hold
}

#[test]
fn every_relation_between_listed_issues_becomes_one_arrow_and_nothing_else_does() {
    let issues = vec![issue("#3", &["#1", "#2", "#2"]), issue("#2", &["#1"]), issue("#1", &["#404"]), issue("#4", &[])];

    let graph = DependencyGraph::from_relations(issues);

    let mut arrows = keys_of_arrows(&graph);
    arrows.sort();
    let expected: Vec<(String, String)> =
        [("#1", "#2"), ("#1", "#3"), ("#2", "#3")].iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect();
    assert_eq!(arrows, expected);
    assert_eq!(graph.boxes().iter().map(|b| b.issue.key.as_str()).collect::<Vec<_>>(), ["#1", "#2", "#3"]);
    let loose: Vec<&str> = graph.loose().iter().map(|b| b.issue.key.as_str()).collect();
    assert_eq!(loose, ["#4"], "#4 has no relation, so it sits on the shelf below the graph");
    assert!(render_html(&graph, "acme/loom").contains("data-key=\"#4\""), "the page draws the loose issue too");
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

    let graph = DependencyGraph::from_relations(issues);

    for arrow in graph.arrows() {
        let (from, to) = (&graph.boxes()[arrow.from], &graph.boxes()[arrow.to]);
        assert!(from.column < to.column, "{} sits at or right of {}", from.issue.key, to.issue.key);
    }
    let column = |key: &str| graph.boxes().iter().find(|b| b.issue.key == key).expect("box").column;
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
    let graph = DependencyGraph::from_relations(issues);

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
    let graph = DependencyGraph::from_relations(vec![issue("#1", &[]), issue("#2", &[]), issue("#3", &["#1", "#2"])]);

    let lanes: Vec<usize> = Grid::of(&graph).routes(&graph).iter().map(|points| points[1].0).collect();

    assert_eq!(lanes.len(), 2);
    assert_ne!(lanes[0], lanes[1], "the arrows from #1 and #2 would run down one line");
}

#[test]
fn an_arrow_that_skips_a_column_runs_between_rows_rather_than_through_a_box() {
    let graph =
        DependencyGraph::from_relations(vec![issue("#1", &[]), issue("#2", &["#1"]), issue("#3", &["#1", "#2"])]);
    let skipping = graph
        .arrows()
        .iter()
        .position(|arrow| graph.boxes()[arrow.from].issue.key == "#1" && graph.boxes()[arrow.to].issue.key == "#3");

    let grid = Grid::of(&graph);
    let routes = grid.routes(&graph);

    let between = graph.boxes().iter().find(|b| b.issue.key == "#2").expect("box");
    let points = &routes[skipping.expect("#1 blocks #3")];
    for pair in points.windows(2) {
        assert!(!crosses((pair[0], pair[1]), grid.box_origin(between)), "the arrow from #1 to #3 runs through #2");
    }
}

#[test]
fn arrows_into_one_issue_each_meet_it_at_a_point_of_their_own() {
    let graph = DependencyGraph::from_relations(vec![
        issue("#1", &[]),
        issue("#2", &[]),
        issue("#3", &[]),
        issue("#4", &["#1", "#2", "#3"]),
    ]);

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

    let graph = DependencyGraph::from_relations(issues);

    let row = |key: &str| graph.boxes().iter().find(|b| b.issue.key == key).expect("box").row;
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

    let graph = DependencyGraph::from_relations(issues);

    let outside_box = graph.boxes().iter().find(|b| b.issue.key == "ops/infra#9").expect("outside box");
    assert_eq!(outside_box.issue.membership, Membership::Outside);
    assert_eq!(hold_of(&graph, "#1"), &Hold::HeldOutside(vec!["ops/infra#9".to_owned()]));
    assert_eq!(hold_of(&graph, "#2"), &Hold::HeldOutside(vec!["ops/infra#9".to_owned()]));
    assert_eq!(hold_of(&graph, "#4"), &Hold::WaitsOn(vec!["#3".to_owned()]));
    assert_eq!(hold_of(&graph, "#3"), &Hold::Free);
}

#[test]
fn a_finished_blocker_holds_nothing() {
    let issues = vec![finished(outside(issue("ENG-1", &[]))), issue("APP-2", &["ENG-1"])];

    let graph = DependencyGraph::from_relations(issues);

    assert_eq!(hold_of(&graph, "ENG-1"), &Hold::Finished);
    assert_eq!(hold_of(&graph, "APP-2"), &Hold::Free);
}

#[test]
fn a_cycle_still_builds_and_names_the_issues_in_it() {
    let issues = vec![issue("#1", &["#3"]), issue("#2", &["#1"]), issue("#3", &["#2"]), issue("#4", &["#3"])];

    let graph = DependencyGraph::from_relations(issues);
    let page = render_html(&graph, "acme/app");

    assert_eq!(graph.cycles(), [vec!["#1".to_owned(), "#2".to_owned(), "#3".to_owned()]]);
    let in_cycle = graph.arrows().iter().filter(|arrow| arrow.course == Course::Cycle).count();
    assert_eq!(in_cycle, 3);
    let column = |key: &str| graph.boxes().iter().find(|b| b.issue.key == key).expect("box").column;
    assert!(column("#4") > column("#3"), "the issue the cycle blocks still sits to its right");
    assert_eq!(graph.boxes()[0].hold, Hold::InCycle(vec!["#2".to_owned(), "#3".to_owned()]));
    assert!(page.contains(">in a cycle with #2, #3</text>"), "the page names the cycle on each of its issues");
}

#[test]
fn the_page_shows_each_issue_key_title_and_status_and_links_it() {
    let mut blocked = issue("#2", &["#1"]);
    blocked.title = "Fix <script> & \"quotes\"".to_owned();
    blocked.status = "In progress".to_owned();
    blocked.progress = Progress::Started;
    let graph = DependencyGraph::from_relations(vec![issue("#1", &[]), blocked]);

    let page = render_html(&graph, "acme/app");

    assert!(page.starts_with("<!doctype html>"));
    assert!(page.contains("<title>acme/app dependency graph</title>"));
    assert!(page.contains(">#2</text>"));
    assert!(page.contains(">In progress</text>"));
    assert!(page.contains(">fix &lt;script&gt; &amp; &quot;quotes&quot;</text>"), "titles are set in lowercase");
    assert!(
        page.contains("<title>#2 Fix &lt;script&gt; &amp; &quot;quotes&quot;"),
        "the tooltip keeps the title as written"
    );
    assert!(page.contains("<a href=\"https://tracker.example/#1\""));
    assert!(page.contains(">waits on #1</text>"));
}

#[test]
fn an_outside_blocker_is_marked_outside_on_the_page() {
    let graph = DependencyGraph::from_relations(vec![outside(issue("ENG-7", &[])), issue("APP-1", &["ENG-7"])]);

    let page = render_html(&graph, "acme/app");

    assert!(page.contains("<g class=\"issue not-started outside\" data-key=\"ENG-7\""));
    assert!(page.contains(">outside · Todo</text>"));
    assert!(page.contains("<text class=\"mark trouble\""), "the hold is set in red");
    assert!(page.contains(">held by ENG-7 outside</text>"));
}

#[test]
fn the_same_relations_listed_in_any_order_draw_the_same_page() {
    let issues = vec![issue("#10", &["#9"]), issue("#9", &["#2"]), issue("#2", &[]), issue("#11", &["#2"])];
    let mut shuffled = issues.clone();
    shuffled.reverse();

    let first = render_html(&DependencyGraph::from_relations(issues), "acme/app");
    let second = render_html(&DependencyGraph::from_relations(shuffled), "acme/app");

    assert_eq!(first, second);
}

#[test]
fn a_long_title_is_shortened_on_the_box_and_kept_whole_in_its_tooltip() {
    let mut long = issue("#2", &["#1"]);
    long.title = "Build the dependency graph mechanically and have the daemon keep it current".to_owned();
    let graph = DependencyGraph::from_relations(vec![issue("#1", &[]), long]);

    let page = render_html(&graph, "acme/app");

    assert!(page.contains(">build the dependency graph mech…</text>"));
    assert!(page.contains("<title>#2 Build the dependency graph mechanically and have the daemon keep it current"));
}

#[test]
fn an_issue_that_three_unfinished_issues_of_the_next_stage_wait_on_is_a_bottleneck() {
    let graph = DependencyGraph::from_relations(vec![
        issue("#1", &[]),
        issue("#2", &["#1"]),
        issue("#3", &["#1"]),
        issue("#4", &["#1"]),
        finished(issue("#5", &["#1"])),
    ]);

    let first = graph.boxes().iter().find(|b| b.issue.key == "#1").expect("box");

    assert_eq!(first.holds_up, ["#2", "#3", "#4"], "the finished #5 waits on nothing");
    assert!(first.is_bottleneck());
}

#[test]
fn an_issue_whose_dependents_spread_over_later_stages_is_no_bottleneck() {
    let graph = DependencyGraph::from_relations(vec![
        issue("#1", &[]),
        issue("#2", &["#1"]),
        issue("#3", &["#1", "#2"]),
        issue("#4", &["#1", "#3"]),
    ]);

    let first = graph.boxes().iter().find(|b| b.issue.key == "#1").expect("box");

    assert_eq!(first.holds_up, ["#2"], "only #2 sits in the next stage");
    assert!(!first.is_bottleneck());
}

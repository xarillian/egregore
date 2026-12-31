use egregore_client::{
    EdgeCourse, GraphEdge, GraphHold, GraphNode, GraphProgress, IssueActionKind, IssueOutsideQueue, NodeMembership,
    NodePlacement,
};

/// Returns an issue of `acme/egregore` at `step` with a title of its own.
fn queued(number: u64, step: Step) -> WorkItem {
    let mut item = work_item(number, step);
    item.issue.title = Some(format!("Issue {number}"));
    item
}

/// Returns `item` as an issue of `acme/web`.
fn of_web(mut item: WorkItem) -> WorkItem {
    item.issue.project = "acme/web".into();
    item.issue.id = format!("acme/web{}", item.issue.issue);
    item.issue.url = item.issue.url.map(|url| url.replace("acme/egregore", "acme/web"));
    item
}

/// Returns `item` with a question of its agent that waits for the operator.
fn asking(mut item: WorkItem) -> WorkItem {
    item.issue.conditions = vec![WorkCondition {
        name: "question".into(),
        reason: "question q-1".into(),
        waits_on: WaitsOn::Operator,
        until: None,
    }];
    item
}

fn serve_queue(daemon: &FakeDaemon, items: Vec<WorkItem>) {
    let mut answers = daemon.answers();
    answers.issues = Some(items.iter().map(|item| item.issue.clone()).collect());
    answers.items = items;
}

/// Opens Home over a daemon that serves `items` and `threads`.
fn open_home(
    cx: &mut gpui::TestAppContext,
    items: Vec<WorkItem>,
    threads: Vec<FakeThread>,
) -> (gpui::Entity<super::AppWindow>, FakeDaemon, &mut gpui::VisualTestContext) {
    let daemon = inbox_daemon(threads);
    serve_queue(&daemon, items);
    let (view, cx) = open_inbox_page(cx, "Home");
    once_drawn(cx, "queue-tabs");
    (view, daemon, cx)
}

const ROW_528: &str = "queue-row-acme/egregore#528";
const ROW_530: &str = "queue-row-acme/egregore#530";

/// Two queued issues, #528 and #530.
fn two_queued() -> Vec<WorkItem> {
    vec![queued(528, Step::Queued), queued(530, Step::Queued)]
}

/// Waits until the queue draws the row `upper` above the row `lower`.
fn once_above(cx: &mut gpui::VisualTestContext, upper: &str, lower: &str) {
    once(cx, &format!("{upper} above {lower}"), |cx| {
        (drawn(cx, upper)?.top() < drawn(cx, lower)?.top()).then_some(())
    });
}

fn once_tab_named(view: &gpui::Entity<super::AppWindow>, cx: &mut gpui::VisualTestContext, name: &str) {
    once(cx, &format!("the tab {name}"), |cx| {
        view.update(cx, |this, _| (this.model.active_tab()?.name == name).then_some(()))
    });
}

/// Lists a running aeon on the terminal `t9`.
fn list_the_aeon(view: &gpui::Entity<super::AppWindow>, cx: &mut gpui::VisualTestContext) {
    let aeon = serde_json::json!({ "address": "t9", "state": "live", "labels": { "egregore.role": "aeon" } });
    view.update_in(cx, |this, window, cx| {
        this.terminals_listed(serde_json::json!({ "terminals": [aeon] }), window, cx);
    });
}

/// Clicks an answer button of the first item, once the pause after it appeared is over.
fn click_answer(cx: &mut gpui::VisualTestContext, id: &str) {
    once_drawn(cx, id);
    wait_out_the_pause(cx);
    click(cx, id);
}

#[test]
fn the_number_and_open_lead_to_the_page_of_an_issue() {
    with_a_runtime_dir("home_opens_issue");
}

#[gpui::test]
fn home_opens_issue(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_opens_issue") {
        return;
    }
    // Setup
    let (view, _daemon, cx) = open_home(cx, two_queued(), Vec::new());

    // Execute and assert
    click(cx, "queue-number-acme/egregore#528");
    once_on_item(&view, cx, "#528");
    script(&view, cx, "page.open", serde_json::json!({ "name": "Home" }));
    click(cx, "queue-title-acme/egregore#530");
    click(cx, "queue-open-acme/egregore#530");
    once_on_item(&view, cx, "#530");
}

#[test]
fn an_issue_opens_its_forge_page_when_no_mod_shows_issues() {
    with_a_runtime_dir("home_opens_forge");
}

#[gpui::test]
fn home_opens_forge(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_opens_forge") {
        return;
    }
    // Setup
    let (view, _daemon, cx) = open_home(cx, two_queued(), Vec::new());
    std::fs::remove_dir_all(crate::mods::app_dir().join("mods/item")).ok();
    let hidden = crate::mods::app_dir().join("mods/item");
    std::fs::create_dir_all(&hidden).unwrap();
    std::fs::write(hidden.join("mod.json"), r#"{ "place": "none" }"#).unwrap();
    std::fs::write(hidden.join("main.js"), "import { View, div } from \"gpui-kit\"; export default class Gone extends View { render() { return div(); } }").unwrap();
    view.update_in(cx, |this, window, cx| this.sync_folders(window, cx));
    tick(cx);

    // Execute
    click(cx, "queue-title-acme/egregore#528");
    click(cx, "queue-open-acme/egregore#528");

    // Assert
    assert_eq!(cx.opened_url(), Some("https://github.com/acme/egregore/issues/528".to_owned()));
}

#[test]
fn the_queue_is_filtered_and_sorted_and_a_new_page_keeps_the_sort() {
    with_a_runtime_dir("home_filters");
}

#[gpui::test]
fn home_filters(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_filters") {
        return;
    }
    // Setup
    let mut labelled = asking(queued(528, Step::Implementation));
    labelled.issue.labels = vec!["area: ui".into()];
    let (view, _daemon, cx) = open_home(cx, vec![labelled, queued(530, Step::Queued)], Vec::new());
    once_above(cx, ROW_528, ROW_530);

    // Execute and assert: a tab, Find, the View panel, and a sort by keyboard and by pointer.
    click(cx, "queue-tab-operator");
    once_gone(cx, ROW_530);
    click(cx, "queue-tab-all");
    once_drawn(cx, ROW_530);
    click(cx, "queue-find");
    tick(cx);
    cx.simulate_input("530");
    once_gone(cx, ROW_528);
    cx.simulate_keystrokes("backspace backspace backspace");
    once_drawn(cx, ROW_528);
    assert!(drawn(cx, "queue-labels-acme/egregore#528").is_none());
    click(cx, "queue-view");
    click(cx, "queue-view-labels");
    once_drawn(cx, "queue-labels-acme/egregore#528");
    click(cx, "queue-sort");
    let [menu, button] = ["queue-sort-menu", "queue-sort"].map(|id| once_drawn(cx, id));
    assert!(menu.top() >= button.bottom(), "{menu:?} over {button:?}");
    tick(cx);
    cx.simulate_keystrokes("down down enter");
    once_above(cx, ROW_530, ROW_528);
    click(cx, "queue-sort");
    click(cx, "queue-sort-oldest");
    once_above(cx, ROW_528, ROW_530);

    // Execute and assert: another copy of the page.
    let tab = active_tab(&view, cx);
    script(&view, cx, "page.open", serde_json::json!({ "name": "Inbox" }));
    script(&view, cx, "tab.close", serde_json::json!({ "id": tab }));
    once_gone(cx, "queue-tabs");
    script(&view, cx, "page.open", serde_json::json!({ "name": "Home" }));
    once_above(cx, ROW_528, ROW_530);
    assert!(drawn(cx, "queue-labels-acme/egregore#528").is_some());
}

#[test]
fn the_first_question_is_answered_once_for_a_double_click_and_the_next_one_takes_its_place() {
    with_a_runtime_dir("home_answers");
}

#[gpui::test]
fn home_answers(cx: &mut gpui::TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};
    if !running_alone("home_answers") {
        return;
    }
    // Setup: the thread that comes first has nothing to answer.
    let read_only = FakeThread::attaching("read", "read", Vec::new());
    let threads = vec![read_only, note_thread("thr-1"), note_thread("thr-2")];
    let (_view, daemon, cx) = open_home(cx, two_queued(), threads);
    let position = once_drawn(cx, "first-att-thr-1-0").center();
    assert!(drawn(cx, "first-title-read").is_none());
    wait_out_the_pause(cx);

    // Execute: the second click comes when the next item has the place of the first.
    for click_count in [1, 2] {
        let (button, modifiers) = (MouseButton::Left, Modifiers::default());
        cx.simulate_event(MouseDownEvent { button, position, modifiers, click_count, first_mouse: false });
        cx.simulate_event(MouseUpEvent { button, position, modifiers, click_count });
        once_drawn(cx, "first-att-thr-2-0");
        wait_out_the_pause(cx);
    }

    // Assert
    assert_eq!(board_changes(&daemon), [verdict_on("att-thr-1", "ack", None, "")]);
    daemon.answers().held.clear();
    once_drawn(cx, "first-att-thr-1-0");
}

#[test]
fn the_queue_takes_the_whole_side_when_nothing_waits_for_the_operator() {
    with_a_runtime_dir("home_empty_inbox");
}

#[gpui::test]
fn home_empty_inbox(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_empty_inbox") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_home(cx, two_queued(), vec![note_thread("thr-1")]);
    let first = once_drawn(cx, "home-first");
    let above = once_drawn(cx, "queue-space");
    assert_eq!(above.bottom(), first.top());

    // Execute
    daemon.answers().threads.clear();
    once_gone(cx, "home-first");

    // Assert
    let [space, desk] = ["queue-space", "home-desk"].map(|id| once_drawn(cx, id));
    assert_eq!(space.bottom(), desk.bottom());
}

#[test]
fn a_held_pull_request_is_the_first_item_once_no_thread_asks_and_its_buttons_wait_before_they_answer_it() {
    with_a_runtime_dir("home_held_pull_request");
}

#[gpui::test]
fn home_held_pull_request(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_held_pull_request") {
        return;
    }
    // Setup
    let read_only = FakeThread::attaching("read", "Read", Vec::new());
    let (view, daemon, cx) = open_home(cx, two_queued(), vec![note_thread("thr-1"), read_only]);
    once_drawn(cx, "first-title-thr-1");
    daemon.answers().for_operator = Some(vec![held_pull_request()]);
    tick(cx);
    assert!(drawn(cx, "first-title-pr-12").is_none());

    // Execute and assert: a press right after the button appears, one after the pause, and the title.
    daemon.answers().threads.retain(|thread| thread.id == "read");
    once_drawn(cx, "first-approve-pr-12");
    click(cx, "first-send-back-pr-12");
    after_reads(cx, &daemon, 1);
    assert_eq!(board_changes(&daemon), Vec::<serde_json::Value>::new());
    click_answer(cx, "first-send-back-pr-12");
    once_gone(cx, "first-title-pr-12");
    assert_eq!(board_changes(&daemon), ["send_back_pull_request pr-12 1"]);
    daemon.undo_newest_pull_request_change();
    once_drawn(cx, "first-title-pr-12");
    click(cx, "first-title-pr-12");
    once_current(cx, "pr-12");
    once_tab_named(&view, cx, "Inbox");
}

#[test]
fn the_title_and_the_text_of_an_issue_open_the_inbox_at_the_thread() {
    with_a_runtime_dir("home_opens_thread");
}

#[gpui::test]
fn home_opens_thread(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_opens_thread") {
        return;
    }
    // Setup
    let threads = vec![note_thread("thr-1"), question_thread("thr-2")];
    let (view, _daemon, cx) = open_home(cx, vec![asking(queued(528, Step::Implementation))], threads);
    let home = |cx: &mut gpui::VisualTestContext| {
        script(&view, cx, "page.open", serde_json::json!({ "name": "Home" }));
    };

    // Execute and assert: a closed Inbox, the same thread again after another one, and the first item.
    click(cx, "queue-thread-acme/egregore#528");
    once_current(cx, "thr-2");
    click(cx, "row-title-thr-1");
    once_current(cx, "thr-1");
    home(cx);
    click(cx, "queue-thread-acme/egregore#528");
    once_current(cx, "thr-2");
    home(cx);
    click(cx, "first-title-thr-1");
    once_current(cx, "thr-1");
    once_tab_named(&view, cx, "Inbox");
}

#[test]
fn the_text_of_an_issue_whose_pull_request_is_held_opens_the_inbox_at_it() {
    with_a_runtime_dir("home_opens_held");
}

#[gpui::test]
fn home_opens_held(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_opens_held") {
        return;
    }
    // Setup
    let waiting = waiting_with(queued(528, Step::PullRequest), "held_by_review_triage");
    let (view, daemon, cx) = open_home(cx, vec![waiting], vec![note_thread("thr-1")]);
    let issue = Some("acme/egregore#528".to_owned());
    daemon.answers().for_operator = Some(vec![WorkForOperator { issue, ..held_pull_request() }]);

    // Execute
    click(cx, "queue-thread-acme/egregore#528");

    // Assert
    once_current(cx, "pr-12");
    once_tab_named(&view, cx, "Inbox");
}

#[test]
fn a_thread_is_answered_while_the_queue_cannot_be_read() {
    with_a_runtime_dir("home_answers_without_queue");
}

#[gpui::test]
fn home_answers_without_queue(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_answers_without_queue") {
        return;
    }
    // Setup: the factory has not read its projects.
    let daemon = inbox_daemon(vec![note_thread("thr-1")]);
    let (_view, cx) = open_inbox_page(cx, "Home");
    once_drawn(cx, "home-error");

    // Execute
    click_answer(cx, "first-att-thr-1-0");

    // Assert
    assert_eq!(once_changed(cx, &daemon, 1), [verdict_on("att-thr-1", "ack", None, "")]);
    assert!(drawn(cx, "queue-empty").is_none());
}

#[test]
fn the_first_item_says_why_its_thread_cannot_be_read() {
    with_a_runtime_dir("home_unread_thread");
}

#[gpui::test]
fn home_unread_thread(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_unread_thread") {
        return;
    }
    // Setup
    let daemon = inbox_daemon(vec![note_thread("thr-1")]);
    serve_queue(&daemon, two_queued());
    daemon.answers().unread = Some("it has an unknown attachment".into());

    // Execute
    let (view, cx) = open_inbox_page(cx, "Home");

    // Assert
    once_drawn(cx, "first-error");
    once_shown(&view, cx, "it has an unknown attachment");
}

#[test]
fn refusing_a_spec_on_home_asks_for_the_reason_in_the_inbox() {
    with_a_runtime_dir("home_refuses_spec");
}

#[gpui::test]
fn home_refuses_spec(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_refuses_spec") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_home(cx, two_queued(), vec![spec_thread(), note_thread("thr-1")]);

    // Execute
    click_answer(cx, "first-att-1-1");
    once_current(cx, "spec");
    tick(cx);
    tick(cx);
    let before = board_changes(&daemon);
    cx.simulate_input("No tests");
    cx.simulate_keystrokes("enter");

    // Assert
    assert_eq!(before, Vec::<serde_json::Value>::new());
    assert_eq!(once_changed(cx, &daemon, 1), [verdict_on("att-1", "refuse", None, "No tests")]);
}

#[test]
fn the_undo_bar_of_home_covers_neither_the_queue_nor_the_prompt_of_the_aeon() {
    with_a_runtime_dir("home_undo_bar");
}

#[gpui::test]
fn home_undo_bar(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_undo_bar") {
        return;
    }
    // Setup
    let (view, _daemon, cx) = open_home(cx, two_queued(), three_notes());

    // Execute
    click_answer(cx, "first-att-thr-1-0");
    let bounds = view.update(cx, |this, _| this.bounds.clone());
    let bar = once(cx, "the undo bar", |_| {
        bounds.borrow().get("float:undo").copied().filter(|bar| bar.size.height == gpui::px(62.))
    });
    tick(cx);
    let [aeon, desk] = ["home-aeon", "home-desk"].map(|id| once_drawn(cx, id));

    // Assert: 10 px of the float are under the bar itself.
    assert!(bar.right() <= desk.left(), "{bar:?} over {desk:?}");
    assert!((bar.center().x - aeon.center().x).abs() < gpui::px(1.5), "{bar:?} off {aeon:?}");
    assert!(aeon.bottom() - (bar.bottom() - gpui::px(10.)) >= gpui::px(75.), "{bar:?} over the end of {aeon:?}");
}

/// Returns the graph of `acme/egregore` in which #520, which is not in the queue, blocks #528, and #528 blocks #530.
fn blocking_graph() -> egregore_client::GraphSnapshot {
    let node = |number: u64| GraphNode {
        key: format!("#{number}"),
        label: format!("#{number}"),
        title: format!("Issue {number}"),
        status: "open".into(),
        progress: GraphProgress::NotStarted,
        membership: NodeMembership::Inside,
        column: 0,
        row: 0,
        placement: NodePlacement::Graph,
        hold: GraphHold::Free,
        holds_up: Vec::new(),
        url: Some(format!("https://github.com/acme/egregore/issues/{number}")),
    };
    let edge = |from_index, to_index| GraphEdge { from_index, to_index, course: EdgeCourse::Forward };
    egregore_client::GraphSnapshot {
        nodes: vec![node(520), node(528), node(530)],
        edges: vec![edge(0, 1), edge(1, 2)],
        ..graph_of("acme/egregore")
    }
}

#[test]
fn the_graph_shows_what_blocks_the_queue_and_leads_back_to_a_row_that_the_queue_hid() {
    with_a_runtime_dir("home_graph");
}

#[gpui::test]
fn home_graph(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_graph") {
        return;
    }
    // Setup
    let items = vec![queued(528, Step::Queued), queued(530, Step::Queued), of_web(queued(7, Step::Queued))];
    let (view, daemon, cx) = open_home(cx, items, Vec::new());
    daemon.answers().unread = Some("the tracker is down".into());
    click(cx, "queue-tab-review");
    once_drawn(cx, "queue-empty");

    // Execute and assert: why there is no graph.
    click(cx, "queue-graph");
    once_shown(&view, cx, "cannot be read: ");
    once_shown(&view, cx, "the tracker is down");

    // Execute and assert: the boxes, with a blocker on the left of what it blocks, and a short key for another project.
    let mut graph = blocking_graph();
    let far = "acme/far#9".to_owned();
    let membership = NodeMembership::Outside;
    graph.nodes.push(GraphNode { label: far.clone(), key: far, membership, url: None, ..graph.nodes[0].clone() });
    graph.edges.push(GraphEdge { from_index: 3, to_index: 2, course: EdgeCourse::Forward });
    daemon.answers().graphs = vec![graph, graph_of("acme/web")];
    daemon.answers().unread = None;
    let [outside, blocker, blocked] = ["520", "528", "530"].map(|n| once_drawn(cx, &format!("graph-box-acme/egregore#{n}")));
    assert!(outside.left() < blocker.left() && blocker.left() < blocked.left());
    once_drawn(cx, "graph-loose-acme/web#7");
    assert!(drawn(cx, "home-aeon").is_none());
    let text = text_of_the_mods(&view, cx);
    assert!(text.contains("far#9, not in the queue") && !text.contains("acme/far#9, not in the queue"));

    // Execute and assert: a blocker outside the queue opens its web page.
    click(cx, "graph-acme/egregore#520");
    assert_eq!(cx.opened_url(), Some("https://github.com/acme/egregore/issues/520".to_owned()));

    // Execute and assert: Back, and a box that leads to its row.
    click(cx, "graph-back");
    once_drawn(cx, "queue-empty");
    click(cx, "queue-graph");
    click(cx, "graph-acme/egregore#530");
    once_drawn(cx, "queue-more-acme/egregore#530");
}

#[test]
fn the_graph_fades_what_is_not_on_the_path_of_the_issue_under_the_pointer() {
    with_a_runtime_dir("home_traces_path");
}

#[gpui::test]
fn home_traces_path(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_traces_path") {
        return;
    }
    // Setup: #520 blocks #528, which blocks #530, and #540 blocks #550.
    let items = [528, 530, 550].map(|number| queued(number, Step::Queued)).to_vec();
    let (view, daemon, cx) = open_home(cx, items, Vec::new());
    let mut graph = blocking_graph();
    for number in [540, 550] {
        let key = format!("#{number}");
        graph.nodes.push(GraphNode { label: key.clone(), key, url: None, ..graph.nodes[0].clone() });
    }
    graph.edges.push(GraphEdge { from_index: 3, to_index: 4, course: EdgeCourse::Forward });
    daemon.answers().graphs = vec![graph];
    click(cx, "queue-graph");
    let blocked = once_drawn(cx, "graph-box-acme/egregore#530");
    let faded = |cx: &mut gpui::VisualTestContext| text_of_the_mods(&view, cx).matches(".opacity[Number(0.22)]").count();
    assert_eq!(faded(cx), 0);

    // Execute
    cx.simulate_mouse_move(blocked.center(), None, gpui::Modifiers::default());
    tick(cx);

    // Assert: the boxes of #540 and #550, and the arrow between them.
    assert_eq!(faded(cx), 3);
}

#[test]
fn keys_typed_on_home_reach_the_aeon_that_started_after_it() {
    with_a_runtime_dir("home_aeon_keys");
}

#[gpui::test]
fn home_aeon_keys(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_aeon_keys") {
        return;
    }
    // Setup
    let (view, daemon, cx) = open_home(cx, two_queued(), three_notes());
    once_drawn(cx, "home-no-aeon");
    list_the_aeon(&view, cx);
    let term = once(cx, "the terminal of the aeon", |cx| {
        page_terminals(&view, cx, "aeon").into_iter().find_map(|(address, term)| (address == "t9").then_some(term))
    });
    let frames = term.update(cx, |term, _| term.connect_test_program());

    // Execute
    click(cx, "home-aeon");
    tick(cx);
    cx.simulate_input("a");
    serve_queue(&daemon, vec![queued(531, Step::Queued)]);
    once_drawn(cx, "queue-row-acme/egregore#531");
    cx.simulate_input("b");

    // Assert
    assert_eq!(super::TerminalView::typed_input(frames), "ab");
    assert!(drawn(cx, "home-no-aeon").is_none());
}

#[test]
fn without_a_daemon_home_keeps_what_it_read_and_its_answers_do_nothing() {
    with_a_runtime_dir("home_no_daemon");
}

#[gpui::test]
fn home_no_daemon(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_no_daemon") {
        return;
    }
    // Setup
    let (view, mut daemon, cx) = open_home(cx, two_queued(), three_notes());
    list_the_aeon(&view, cx);
    once_drawn(cx, "first-att-thr-1-0");

    // Execute
    daemon.stop();
    once_drawn(cx, "home-error");
    click_answer(cx, "first-att-thr-1-0");
    tick(cx);

    // Assert
    assert!(drawn(cx, ROW_528).is_some());
    assert!(!page_terminals(&view, cx, "aeon").is_empty());
    assert_eq!(board_changes(&daemon), Vec::<serde_json::Value>::new());
}

#[test]
fn a_narrow_home_is_one_column_with_the_inbox_above_the_queue_and_no_banner() {
    with_a_runtime_dir("home_narrow");
}

#[gpui::test]
fn home_narrow(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_narrow") {
        return;
    }
    // Setup
    let (_view, _daemon, cx) = open_home(cx, two_queued(), three_notes());
    let banner = once_drawn(cx, "home-banner");
    assert_eq!(banner.size.height, gpui::px(118.));

    // Execute
    cx.simulate_resize(gpui::size(gpui::px(852.), gpui::px(1600.)));
    once_gone(cx, "home-banner");

    // Assert
    let [aeon, first, row] = ["home-aeon", "home-first", ROW_528].map(|id| once_drawn(cx, id));
    assert!(aeon.bottom() <= first.top() && first.bottom() < row.top());
    assert_eq!((aeon.left(), aeon.size.width), (row.left(), row.size.width));
}

#[test]
fn a_mod_of_the_operator_can_be_the_home_page() {
    with_a_runtime_dir("home_replaced");
}

#[gpui::test]
fn home_replaced(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("home_replaced") {
        return;
    }
    // Setup
    let daemon = inbox_daemon(three_notes());
    serve_queue(&daemon, two_queued());
    let (view, cx) = open_inbox_window(cx);
    script(&view, cx, "mod.clone", json!({ "name": "home", "as": "my-home" }));
    let manifest = crate::mods::app_dir().join("mods/my-home/mod.json");
    let page = json!({ "name": "Mine", "icon": "mods/my-home/home.svg", "order": 11 });
    std::fs::write(manifest, json!({ "place": "none", "focusable": true, "page": page }).to_string()).unwrap();
    view.update_in(cx, |this, window, cx| this.sync_folders(window, cx));

    // Execute
    script(&view, cx, "page.open", json!({ "name": "Mine" }));
    once_drawn(cx, ROW_528);
    click_answer(cx, "first-att-thr-1-0");

    // Assert
    assert_eq!(once_changed(cx, &daemon, 1), [verdict_on("att-thr-1", "ack", None, "")]);
    once_tab_named(&view, cx, "Mine");
}

#[test]
fn a_press_meant_for_the_first_question_does_not_answer_the_one_that_took_its_place() {
    with_a_runtime_dir("home_swap_pauses");
}

#[gpui::test]
fn home_swap_pauses(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_swap_pauses") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_home(cx, two_queued(), vec![note_thread("thr-1")]);
    once_drawn(cx, "first-att-thr-1-0");

    // Execute
    daemon.answers().threads.insert(0, note_thread("thr-2"));
    once_drawn(cx, "first-att-thr-2-0");
    click(cx, "first-att-thr-2-0");
    wait_out_the_pause(cx);
    click(cx, "first-att-thr-2-0");

    // Assert
    assert_eq!(once_changed(cx, &daemon, 1), [verdict_on("att-thr-2", "ack", None, "")]);
}

#[test]
fn a_click_from_another_pane_on_the_aeon_or_in_find_gives_it_the_keyboard() {
    with_a_runtime_dir("home_click_from_pane");
}

#[gpui::test]
fn home_click_from_pane(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("home_click_from_pane") {
        return;
    }
    // Setup
    let (view, _daemon, cx) = open_home(cx, two_queued(), Vec::new());
    cx.update(|window, _| window.activate_window());
    list_the_aeon(&view, cx);
    let term = once(cx, "the terminal of the aeon", |cx| page_terminals(&view, cx, "aeon").pop().map(|(_, term)| term));
    let frames = term.update(cx, |term, _| term.connect_test_program());
    let split = script(&view, cx, "pane.split", json!({ "direction": "right", "mod": "pages-probe", "props": {} }));
    let beside = json!({ "pane": split["pane"] });
    tick(cx);

    // Execute
    script(&view, cx, "pane.focus", beside.clone());
    tick(cx);
    click(cx, "home-aeon");
    tick(cx);
    cx.simulate_input("a");
    script(&view, cx, "pane.focus", beside);
    tick(cx);
    click(cx, "queue-find");
    tick(cx);
    cx.simulate_input("530");

    // Assert
    once_gone(cx, ROW_528);
    assert_eq!(super::TerminalView::typed_input(frames), "a");
}

#[test]
fn a_resize_does_not_give_the_aeon_on_home_the_size_of_its_hidden_pane() {
    with_a_runtime_dir("home_aeon_size");
}

#[gpui::test]
fn home_aeon_size(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_aeon_size") {
        return;
    }
    // Setup: the aeon and another terminal each have a pane in a hidden tab.
    let (view, _daemon, cx) = open_home(cx, two_queued(), Vec::new());
    list_the_aeon(&view, cx);
    view.update_in(cx, |this, window, cx| {
        let space = this.model.active_space().unwrap().id.clone();
        let home = this.model.active_tab().unwrap().id.clone();
        this.model.add_tab(&space, super::Tab::new("aeon-tab", "", "aeon-pane", "t9"));
        this.model.add_tab(&space, super::Tab::new("other-tab", "", "other-pane", "t8"));
        this.model.select_tab(&home);
        this.sync(window, cx);
    });
    once(cx, "the terminal of the aeon", |cx| page_terminals(&view, cx, "aeon").pop());
    let hidden = |cx: &mut gpui::VisualTestContext| {
        view.update(cx, |this, cx| ["aeon-pane", "other-pane"].map(|pane| this.terms[pane].view.read(cx).dimensions()))
    };
    let before = hidden(cx);

    // Execute
    cx.simulate_resize(gpui::size(gpui::px(1700.), gpui::px(900.)));
    tick(cx);
    for _ in 0..2 {
        view.update_in(cx, |this, window, cx| this.fit_hidden_tabs(window, cx));
    }

    // Assert
    let after = hidden(cx);
    assert_eq!(after[0], before[0]);
    assert_ne!(after[1], before[1]);
}

#[test]
fn a_press_on_an_answer_that_has_just_taken_the_place_of_a_queue_row_answers_nothing() {
    with_a_runtime_dir("home_answer_appears");
}

#[gpui::test]
fn home_answer_appears(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_answer_appears") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_home(cx, two_queued(), vec![]);
    once_drawn(cx, ROW_528);

    // Execute
    daemon.answers().threads = three_notes();
    click(cx, "first-att-thr-1-0");
    wait_out_the_pause(cx);
    let after_the_press = drawn(cx, "first-att-thr-1-0").is_some();
    click(cx, "first-att-thr-1-0");

    // Assert
    assert!(after_the_press, "the first press answers nothing");
    once_drawn(cx, "first-att-thr-2-0");
}

/// Returns a queued issue that waits for nothing, with the actions that the daemon takes on it.
fn startable(number: u64) -> WorkItem {
    let mut item = queued(number, Step::Queued);
    item.issue.actions = vec![IssueActionKind::Start, IssueActionKind::Hold, IssueActionKind::RemoveFromQueue];
    item
}

/// Returns an issue that its agent works on.
fn at_work(number: u64) -> WorkItem {
    let mut item = queued(number, Step::Implementation);
    item.issue.actions = vec![IssueActionKind::Pause, IssueActionKind::Hold];
    item
}

/// Returns `item` with one condition named `name` that waits on the operator.
fn waiting_with(mut item: WorkItem, name: &str) -> WorkItem {
    item.issue.conditions =
        vec![WorkCondition { name: name.into(), reason: name.into(), waits_on: WaitsOn::Operator, until: None }];
    item
}

#[test]
fn a_row_holds_and_releases_its_issue_and_pauses_and_resumes_it() {
    with_a_runtime_dir("home_holds_and_pauses");
}

#[gpui::test]
fn home_holds_and_pauses(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_holds_and_pauses") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_home(cx, vec![at_work(528), startable(530)], Vec::new());

    // Execute: each second press takes back what the row shows as done.
    for (count, button) in [(1, "hold"), (2, "hold"), (3, "act"), (4, "act")] {
        click(cx, &format!("queue-{button}-acme/egregore#528"));
        once_changed(cx, &daemon, count);
        after_reads(cx, &daemon, 2);
        tick(cx);
    }

    // Assert
    let expected = ["Hold", "Release", "Pause", "Resume"].map(|action| format!("change_issue {action} acme/egregore#528"));
    assert_eq!(board_changes(&daemon), expected);
    assert!(drawn(cx, "queue-menu-acme/egregore#528").is_none(), "nothing starts or removes an issue at work");
}

#[test]
fn a_paused_issue_is_not_under_needs_you() {
    with_a_runtime_dir("home_paused_is_quiet");
}

#[gpui::test]
fn home_paused_is_quiet(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_paused_is_quiet") {
        return;
    }
    // Setup
    let (_view, _daemon, cx) = open_home(cx, vec![waiting_with(at_work(528), "paused_by_operator"), asking(at_work(530))], Vec::new());

    // Execute
    click(cx, "queue-tab-operator");

    // Assert
    once_gone(cx, ROW_528);
    assert!(drawn(cx, ROW_530).is_some());
}

#[test]
fn the_more_menu_starts_an_issue_past_the_slots_and_then_offers_only_its_removal() {
    with_a_runtime_dir("home_skips_slots");
}

#[gpui::test]
fn home_skips_slots(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_skips_slots") {
        return;
    }
    // Setup
    const MENU: &str = "queue-menu-acme/egregore#528";
    let (_view, daemon, cx) = open_home(cx, vec![startable(528)], Vec::new());

    // Execute
    click(cx, MENU);
    let options = ["start", "start-skip-triage", "start-skip-slots", "start-skip-both", "remove"]
        .map(|option| once_drawn(cx, &format!("{MENU}-{option}")).top());
    click(cx, &format!("{MENU}-start-skip-slots"));
    once_gone(cx, &format!("{MENU}-menu"));
    once_gone(cx, "queue-act-acme/egregore#528");
    click(cx, MENU);

    // Assert
    assert!(options.is_sorted(), "{options:?}");
    once_drawn(cx, &format!("{MENU}-remove"));
    assert!(drawn(cx, &format!("{MENU}-start")).is_none());
    assert_eq!(board_changes(&daemon), ["start_issue acme/egregore#528 slots"]);
}

#[test]
fn the_dialog_finds_and_adds_an_issue_and_its_row_removes_it_again() {
    with_a_runtime_dir("home_adds_and_removes");
}

#[gpui::test]
fn home_adds_and_removes(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_adds_and_removes") {
        return;
    }
    // Setup
    let (view, daemon, cx) = open_home(cx, vec![startable(528)], Vec::new());
    let outside = |number: u64, title: &str| IssueOutsideQueue {
        id: format!("acme/egregore#{number}"),
        project: "acme/egregore".into(),
        issue: format!("#{number}"),
        title: title.into(),
        is_removed: false,
    };
    daemon.answers().issue_control.outside = vec![outside(391, "Read the vault"), outside(433, "Load an Obsidian vault"), outside(434, "Link an Obsidian vault")];

    // Execute: the second of the two that match.
    click(cx, "queue-add");
    once_drawn(cx, "add-acme/egregore#391");
    cx.simulate_input("obsidian");
    once_gone(cx, "add-acme/egregore#391");
    once_drawn(cx, "add-acme/egregore#434");
    cx.simulate_keystrokes("down enter");

    // Assert: the dialog stays open, and no longer lists the issue.
    once_drawn(cx, "queue-row-acme/egregore#434");
    once_gone(cx, "add-acme/egregore#434");
    assert!(drawn(cx, "add-acme/egregore#433").is_some());
    cx.simulate_input(" none");
    once_drawn(cx, "add-empty");
    cx.simulate_keystrokes("escape");
    once_gone(cx, "add-issue");
    assert_eq!(open_overlays(&view, cx), Vec::<String>::new());

    // Execute and assert: the removal.
    click(cx, "queue-title-acme/egregore#434");
    click(cx, "queue-remove-acme/egregore#434");
    once_gone(cx, "queue-row-acme/egregore#434");
    assert!(drawn(cx, ROW_528).is_some());
    assert_eq!(board_changes(&daemon), ["change_issue AddToQueue acme/egregore#434", "change_issue RemoveFromQueue acme/egregore#434"]);
}

#[test]
fn the_command_palette_opens_the_dialog_that_adds_an_issue() {
    with_a_runtime_dir("palette_adds_issue");
}

#[gpui::test]
fn palette_adds_issue(cx: &mut gpui::TestAppContext) {
    if !running_alone("palette_adds_issue") {
        return;
    }
    // Setup
    let (view, _daemon, cx) = open_home(cx, Vec::new(), Vec::new());
    script(&view, cx, "app.palette", serde_json::json!({}));
    once_drawn(cx, "palette-rows");

    // Execute
    cx.simulate_input("add an issue");
    tick(cx);
    cx.simulate_keystrokes("enter");

    // Assert
    once_drawn(cx, "add-issue");
}

#[test]
fn an_open_row_approves_an_own_hold_and_starts_an_under_specified_issue_anyway() {
    with_a_runtime_dir("home_row_answers");
}

#[gpui::test]
fn home_row_answers(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_row_answers") {
        return;
    }
    // Setup
    let mut held = waiting_with(queued(528, Step::PullRequest), "held_by_operator");
    held.issue.actions = vec![IssueActionKind::Release];
    let (_view, daemon, cx) = open_home(cx, vec![held, waiting_with(startable(530), "under_specified")], Vec::new());
    daemon.answers().for_operator = Some(vec![WorkForOperator { issue: Some("acme/egregore#528".into()), ..held_pull_request() }]);

    // Execute
    click(cx, "queue-title-acme/egregore#528");
    once_drawn(cx, "queue-approve-acme/egregore#528");
    assert!(drawn(cx, "queue-send-back-acme/egregore#528").is_none());
    assert!(drawn(cx, "queue-size-acme/egregore#528").is_some());
    wait_out_the_pause(cx);
    let hold = ["528", "530"].map(|number| drawn(cx, &format!("queue-hold-acme/egregore#{number}")));
    click(cx, "queue-approve-acme/egregore#528");
    once_changed(cx, &daemon, 1);
    click(cx, "queue-title-acme/egregore#530");
    click(cx, "queue-start-acme/egregore#530");

    // Assert
    let expected = ["approve_pull_request pr-12 1", "start_issue acme/egregore#530 triage"];
    assert_eq!(once_changed(cx, &daemon, 2), expected);
    assert_eq!(hold, [None, None]);
}

#[test]
fn without_a_daemon_the_buttons_of_an_issue_do_nothing() {
    with_a_runtime_dir("home_acts_no_daemon");
}

#[gpui::test]
fn home_acts_no_daemon(cx: &mut gpui::TestAppContext) {
    if !running_alone("home_acts_no_daemon") {
        return;
    }
    // Setup
    let (_view, mut daemon, cx) = open_home(cx, vec![startable(528)], Vec::new());
    daemon.stop();
    once_drawn(cx, "home-error");

    // Execute
    click(cx, "queue-act-acme/egregore#528");
    daemon.start();
    once_gone(cx, "home-error");

    // Assert
    after_reads(cx, &daemon, 1);
    assert_eq!(board_changes(&daemon), Vec::<serde_json::Value>::new());
    assert_eq!(crate::mods::shared("notice"), None);
}

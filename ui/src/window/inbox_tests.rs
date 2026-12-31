use crate::daemon::fake::{FakeDaemon, FakeHeld, FakeThread};
use egregore_client::divining_capnp as dc;
use egregore_client::{AttachmentPayload, Dismissal, FileChange, HeldAction, HeldState, LinesChanged, MergedPullRequest, OperatorAsk, PullRequestHold, RequestedFile, WorkForOperator, WorkReactions, MentionKind, MentionName};

/// Opens the shipped Inbox page over a daemon that serves `threads`.
fn open_inbox(
    cx: &mut gpui::TestAppContext,
    threads: Vec<FakeThread>,
) -> (gpui::Entity<super::AppWindow>, FakeDaemon, &mut gpui::VisualTestContext) {
    let daemon = inbox_daemon(threads);
    let (view, cx) = open_inbox_page(cx, "Inbox");
    (view, daemon, cx)
}

fn inbox_daemon(threads: Vec<FakeThread>) -> FakeDaemon {
    let mut daemon = FakeDaemon::default();
    daemon.answers().threads = threads;
    daemon.start();
    daemon
}

fn open_inbox_page<'a>(
    cx: &'a mut gpui::TestAppContext,
    name: &str,
) -> (gpui::Entity<super::AppWindow>, &'a mut gpui::VisualTestContext) {
    let (view, cx) = open_inbox_window(cx);
    script(&view, cx, "page.open", serde_json::json!({ "name": name }));
    (view, cx)
}

/// Opens a window for the page at 1400 x 1000 px, with a mod that shares what `pages()` lists.
fn open_inbox_window(
    cx: &mut gpui::TestAppContext,
) -> (gpui::Entity<super::AppWindow>, &mut gpui::VisualTestContext) {
    let pages = r#"
        import { View, div } from "gpui-kit";
        import { pages } from "egregore";
        import { props, setShared } from "herdr";
        export default class Pages extends View {
          init() { if (props()?.title) setShared("notice", props()); }
          render() {
            if (!props()?.title) setShared("pages", pages());
            return div();
          }
        }"#;
    let layout = serde_json::json!({ "id": "root", "type": "row", "titlebar": "none", "toast": "pages-probe",
        "children": [
            { "id": "side", "type": "block", "size": { "px": 252 }, "content": { "mod": "pages-probe" } },
            { "id": "main", "type": "block", "content": { "tab": "active" } },
        ],
        "floating": [ { "id": "undo", "content": { "mod": "undo" }, "edge": "bottom", "frame": "none" } ] });
    let (view, cx) = open_window(cx, "pages-probe", pages, layout);
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(1000.)));
    view.update_in(cx, |this, window, cx| {
        this.documents.entry(String::new()).or_default().available = true;
        this.sync(window, cx);
    });
    (view, cx)
}

/// Lets the page's timer run and draws the window, and fails if the page showed a notice.
fn tick(cx: &mut gpui::VisualTestContext) {
    assert_eq!(crate::mods::shared("notice"), None);
    frame_after(cx, 260);
}

fn once<T>(
    cx: &mut gpui::VisualTestContext,
    wanted: &str,
    mut done: impl FnMut(&mut gpui::VisualTestContext) -> Option<T>,
) -> T {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        tick(cx);
        if let Some(found) = done(cx) {
            return found;
        }
        assert!(std::time::Instant::now() < deadline, "still waiting for {wanted}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Returns where the element with this id is drawn.
fn drawn(cx: &mut gpui::VisualTestContext, id: &str) -> Option<gpui::Bounds<gpui::Pixels>> {
    cx.debug_bounds(Box::leak(id.to_owned().into_boxed_str()))
}

/// Returns whether an element is drawn at `now`, where the draw before had it, and keeps `now` for the next call.
///
/// A click at the place of an element that still moves misses it.
fn is_still(last: &mut Option<gpui::Bounds<gpui::Pixels>>, now: Option<gpui::Bounds<gpui::Pixels>>) -> bool {
    let is_still = now.is_some() && now == *last;
    *last = now;
    is_still
}

fn once_drawn(cx: &mut gpui::VisualTestContext, id: &str) -> gpui::Bounds<gpui::Pixels> {
    once(cx, &format!("{id} to be drawn"), |cx| drawn(cx, id))
}

/// Waits until the undo bar is drawn with one row, and returns where.
fn once_undo_bar(
    view: &gpui::Entity<super::AppWindow>,
    cx: &mut gpui::VisualTestContext,
) -> gpui::Bounds<gpui::Pixels> {
    let bounds = view.update(cx, |this, _| this.bounds.clone());
    once(cx, "the undo bar", |_| {
        bounds.borrow().get("float:undo").copied().filter(|bar| bar.size.height == gpui::px(62.))
    })
}

fn once_gone(cx: &mut gpui::VisualTestContext, id: &str) {
    once(cx, &format!("{id} to go"), |cx| drawn(cx, id).is_none().then_some(()));
}

/// Clicks the element with this id once it is drawn.
fn click(cx: &mut gpui::VisualTestContext, id: &str) {
    let at = once_drawn(cx, id).center();
    cx.simulate_click(at, gpui::Modifiers::default());
}

/// Waits until the pause that follows a change of the list is over.
fn wait_out_the_pause(cx: &mut gpui::VisualTestContext) {
    std::thread::sleep(std::time::Duration::from_millis(550));
    tick(cx);
}

/// Waits until the daemon got `count` changes other than engagements, and returns them.
fn once_changed(cx: &mut gpui::VisualTestContext, daemon: &FakeDaemon, count: usize) -> Vec<serde_json::Value> {
    once(cx, &format!("{count} changes"), |_| Some(board_changes(daemon)).filter(|changes| changes.len() >= count))
}

fn board_changes(daemon: &FakeDaemon) -> Vec<serde_json::Value> {
    let is_engagement = |change: &serde_json::Value| change.as_str().is_some_and(|asked| asked.starts_with("engage"));
    changes(daemon).into_iter().filter(|change| !is_engagement(change)).collect()
}

/// Returns the engagements the daemon got, such as `thr-1 ThreadOpened`.
fn engagements(daemon: &FakeDaemon) -> Vec<String> {
    let asked = daemon.answers().asked.clone();
    asked.iter().filter_map(|asked| asked.strip_prefix("engage ")).map(str::to_owned).collect()
}

fn verdict_on(attachment: &str, verdict: &str, choice: Option<&str>, note: &str) -> serde_json::Value {
    serde_json::json!({ "kind": "verdict", "attachment_id": attachment, "verdict": verdict, "choice": choice, "note": note })
}

fn reply_to(thread: &str, body: &str) -> serde_json::Value {
    serde_json::json!({ "kind": "reply", "thread_id": thread, "parent_message_id": null, "body": body })
}

fn note() -> AttachmentPayload {
    AttachmentPayload::Note { text: "Fuzzing found nothing.".into(), context: String::new() }
}

fn file_request() -> AttachmentPayload {
    let change = FileChange { before: Some("a\nb\n".into()), after: "a\nc\n".into() };
    AttachmentPayload::FileRequest {
        fingerprint: None,
        files: vec![RequestedFile { path: "AGENTS.md".into(), reason: "a rule".into(), change: Some(change) }],
    }
}

fn poll() -> AttachmentPayload {
    AttachmentPayload::Poll {
        question: "Forks or clones?".into(),
        why_now: String::new(),
        options: vec!["Forks".into(), "Clones".into()],
        recommendation: "Clones".into(),
    }
}

fn note_thread(id: &str) -> FakeThread {
    FakeThread::attaching(id, id, vec![(&format!("att-{id}"), note())])
}

/// Three threads, `thr-1` to `thr-3`, each with a note to acknowledge.
fn three_notes() -> Vec<FakeThread> {
    ["thr-1", "thr-2", "thr-3"].map(note_thread).into()
}

/// Waits until `id` is the item in the feed.
fn once_current(cx: &mut gpui::VisualTestContext, id: &str) {
    once_drawn(cx, &format!("pin-{id}"));
}

#[test]
fn each_kind_of_attachment_is_answered_from_the_page_and_from_the_list() {
    with_a_runtime_dir("inbox_answers_kinds");
}

#[gpui::test]
fn inbox_answers_kinds(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_answers_kinds") {
        return;
    }
    // Setup
    let thread = |id: &str, attachment: &str, payload| FakeThread::attaching(id, id, vec![(attachment, payload)]);
    let mut spec = FakeThread::new("spec", "A spec");
    spec.attachments[0].id = "att-spec".into();
    let (_view, daemon, cx) = open_inbox(
        cx,
        vec![
            thread("file", "att-file", file_request()),
            spec,
            thread("poll", "att-poll", poll()),
            thread("note", "att-note", note()),
            thread("file-2", "att-file-2", file_request()),
            thread("poll-2", "att-poll-2", poll()),
        ],
    );

    // Execute: four from the page, then two from the list.
    for (count, button) in (1..).zip([
        "bar-att-file-1", "bar-att-spec-0", "card-att-poll-0", "bar-att-note-0", "row-att-file-2-0", "row-att-poll-2-1",
    ]) {
        click(cx, button);
        once_changed(cx, &daemon, count);
        once_gone(cx, button);
        wait_out_the_pause(cx);
    }

    // Assert
    assert_eq!(
        board_changes(&daemon),
        [
            verdict_on("att-file", "refuse", None, ""),
            verdict_on("att-spec", "approve", None, ""),
            verdict_on("att-poll", "choice", Some("Forks"), ""),
            verdict_on("att-note", "ack", None, ""),
            verdict_on("att-file-2", "approve", None, ""),
            verdict_on("att-poll-2", "choice", Some("Clones"), ""),
        ]
    );
}

#[test]
fn refusing_a_spec_asks_for_the_reason_first() {
    with_a_runtime_dir("inbox_refuses_spec");
}

#[gpui::test]
fn inbox_refuses_spec(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_refuses_spec") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, vec![note_thread("thr-1"), FakeThread::new("spec", "A spec")]);

    // Execute: Refuse in the row of another item, Escape, a reply, and Refuse again in the bar.
    click(cx, "row-att-1-1");
    once_current(cx, "spec");
    cx.simulate_keystrokes("enter escape");
    tick(cx);
    let after_escape = board_changes(&daemon);
    click(cx, "bar-att-1-1");
    tick(cx);
    cx.simulate_input("No tests");
    cx.simulate_keystrokes("enter");

    // Assert
    assert_eq!(after_escape, Vec::<serde_json::Value>::new());
    assert_eq!(once_changed(cx, &daemon, 1), [verdict_on("att-1", "refuse", None, "No tests")]);
}

#[test]
fn a_reply_shows_in_the_thread_while_it_waits() {
    with_a_runtime_dir("inbox_reply_waits");
}

#[gpui::test]
fn inbox_reply_waits(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_reply_waits") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, three_notes());
    once_current(cx, "thr-1");

    // Execute
    cx.simulate_keystrokes("t");
    cx.simulate_input("Yes");
    cx.simulate_keystrokes("enter");

    // Assert: the item stays, because its note is still open.
    once_drawn(cx, "undo-1");
    assert_eq!(board_changes(&daemon), [reply_to("thr-1", "Yes")]);
    assert!(drawn(cx, "pin-thr-1").is_some());
}

#[test]
fn the_list_of_agents_opens_on_screen_and_enter_writes_the_picked_name_without_sending() {
    with_a_runtime_dir("inbox_picks_name");
}

#[gpui::test]
fn inbox_picks_name(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_picks_name") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_reply(cx);

    // Execute
    cx.simulate_input("ask @");
    let list = once_drawn(cx, "inbox-names");
    let rows = ["aeon", "issue-528", "issue-547", "pr-9", "fuzzing"].map(|name| once_drawn(cx, &name_row(name)));
    let bar = once_drawn(cx, "send-thr-1");
    cx.simulate_input("oneir");
    once_gone(cx, &name_row("aeon"));
    let found = drawn(cx, &name_row("issue-547"));
    cx.simulate_keystrokes("enter");
    once_gone(cx, "inbox-names");
    let sent_by_enter = board_changes(&daemon);
    daemon.answers().thread("thr-1").replies.push("Go on.".into());
    after_reads(cx, &daemon, 1);
    cx.simulate_input("go");
    cx.simulate_keystrokes("enter");

    // Assert
    let window = gpui::Bounds::new(gpui::Point::default(), gpui::size(gpui::px(1400.), gpui::px(1000.)));
    assert!(window.contains(&list.origin) && window.contains(&list.bottom_right()), "{list:?}");
    assert_eq!(list.size.width, gpui::px(420.));
    assert_eq!(list.bottom() + gpui::px(4.), bar.top(), "the list stands 4 px over the field");
    assert!(rows.windows(2).all(|pair| pair[0].bottom() <= pair[1].top()), "{rows:?}");
    assert!(found.is_some());
    assert_eq!(sent_by_enter, Vec::<serde_json::Value>::new());
    assert_eq!(once_changed(cx, &daemon, 1), [reply_to("thr-1", "ask @issue-547 go")]);
}

#[test]
fn arrows_tab_and_a_press_pick_a_name_and_escape_closes_only_the_list() {
    with_a_runtime_dir("inbox_name_keys");
}

#[gpui::test]
fn inbox_name_keys(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_name_keys") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_reply(cx);
    let opened = |cx: &mut gpui::VisualTestContext, typed: &str| {
        cx.simulate_input(typed);
        once_drawn(cx, "inbox-names");
    };

    // Execute: down past the last name to the first, up to the last, a press, and Escape before the send.
    opened(cx, "@");
    cx.simulate_keystrokes("down down down down down tab");
    once_gone(cx, "inbox-names");
    opened(cx, "@");
    cx.simulate_keystrokes("up tab");
    once_gone(cx, "inbox-names");
    opened(cx, "@");
    click(cx, &name_row("issue-528"));
    once_gone(cx, "inbox-names");
    opened(cx, "@pr");
    cx.simulate_keystrokes("escape");
    once_gone(cx, "inbox-names");
    cx.simulate_keystrokes("enter");

    // Assert
    assert_eq!(once_changed(cx, &daemon, 1), [reply_to("thr-1", "@aeon @fuzzing @issue-528 @pr")]);
}

#[test]
fn the_list_of_agents_closes_when_the_page_is_scrolled_or_shows_another_item() {
    with_a_runtime_dir("inbox_list_closes");
}

#[gpui::test]
fn inbox_list_closes(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_list_closes") {
        return;
    }
    // Setup
    let (_view, _daemon, cx) = open_reply(cx);
    let at = once_drawn(cx, "inbox-content").center();

    // Execute
    cx.simulate_input("@");
    once_drawn(cx, "inbox-names");
    let delta = gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(20.)));
    cx.simulate_event(gpui::ScrollEvent { position: at, delta, ..Default::default() });
    once_gone(cx, "inbox-names");
    cx.simulate_input("a");
    once_drawn(cx, "inbox-names");
    click(cx, "row-title-thr-2");
    once_current(cx, "thr-2");

    // Assert
    once_gone(cx, "inbox-names");
}

#[test]
fn the_field_that_asks_why_a_spec_is_refused_opens_no_list_of_agents() {
    with_a_runtime_dir("inbox_refusal_names_no_one");
}

#[gpui::test]
fn inbox_refusal_names_no_one(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_refusal_names_no_one") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, vec![FakeThread::new("spec", "A spec")]);
    daemon.answers().mention_names = mention_names();

    // Execute
    click(cx, "bar-att-1-1");
    tick(cx);
    cx.simulate_input("ask @");
    after_reads(cx, &daemon, 2);
    let list = drawn(cx, "inbox-names");
    cx.simulate_keystrokes("enter");

    // Assert
    assert_eq!(list, None);
    assert_eq!(once_changed(cx, &daemon, 1), [verdict_on("att-1", "refuse", None, "ask @")]);
}

#[test]
fn a_mention_is_marked_in_a_reply_of_the_operator_and_in_no_other() {
    with_a_runtime_dir("inbox_marks_mentions");
}

#[gpui::test]
fn inbox_marks_mentions(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_marks_mentions") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_reply(cx);
    let selection = gpui::Rgba::try_from(&*crate::settings::theme()["selection"]).unwrap();
    let selection = gpui::Background::from(gpui::Hsla::from(selection));
    let marks = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| window.painted_quads().iter().filter(|quad| quad.background == selection).count())
    };
    let before = marks(cx);

    // Execute
    cx.simulate_input("@issue-528 and @nobody go");
    cx.simulate_keystrokes("enter");
    once_changed(cx, &daemon, 1);
    let marked = once(cx, "the mark", |cx| Some(marks(cx)).filter(|count| *count > before));

    // Assert
    assert_eq!(marked, before + 1);
}

/// Opens the Inbox with the keyboard in the reply field of the first of three threads, while the daemon runs agents.
fn open_reply(
    cx: &mut gpui::TestAppContext,
) -> (gpui::Entity<super::AppWindow>, FakeDaemon, &mut gpui::VisualTestContext) {
    let (view, daemon, cx) = open_inbox(cx, three_notes());
    daemon.answers().mention_names = mention_names();
    once_current(cx, "thr-1");
    tick(cx);
    cx.simulate_keystrokes("t");
    after_reads(cx, &daemon, 1);
    (view, daemon, cx)
}

fn mention_names() -> Vec<MentionName> {
    let agent = |name: &str, about: &str| (name.to_owned(), MentionKind::Agent, about.to_owned());
    let names = [
        ("aeon".to_owned(), MentionKind::Aeon, "Watches every agent".to_owned()),
        agent("issue-528", "Recreate a guarded file"),
        agent("issue-547", "Update oneironautics together with egregore"),
        agent("pr-9", "Bump the lockfile"),
        ("fuzzing".to_owned(), MentionKind::Archon, "Looks for crashes".to_owned()),
    ];
    let project = |kind| (kind == MentionKind::Agent).then(|| "acme/egregore".to_owned());
    names.map(|(name, kind, about)| MentionName { name, kind, about, project: project(kind) }).into()
}

fn name_row(name: &str) -> String {
    format!("inbox-name-{name}")
}

#[test]
fn an_undone_reply_is_gone_from_the_thread() {
    with_a_runtime_dir("inbox_reply_undone");
}

#[gpui::test]
fn inbox_reply_undone(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_reply_undone") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, three_notes());
    once_current(cx, "thr-1");
    cx.simulate_keystrokes("t");
    cx.simulate_input("oops");
    cx.simulate_keystrokes("enter");

    // Execute
    click(cx, "undo-1");

    // Assert
    once_gone(cx, "undo-1");
    assert_eq!(board_changes(&daemon), [reply_to("thr-1", "oops"), serde_json::json!("undo 1")]);
    assert!(daemon.answers().thread("thr-1").replies.is_empty());
}

#[test]
fn a_double_click_answers_one_item() {
    with_a_runtime_dir("inbox_double_click");
}

#[gpui::test]
fn inbox_double_click(cx: &mut gpui::TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};
    if !running_alone("inbox_double_click") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, three_notes());
    let position = once_drawn(cx, "row-att-thr-1-0").center();
    let click = |cx: &mut gpui::VisualTestContext, click_count| {
        let (button, modifiers) = (MouseButton::Left, Modifiers::default());
        cx.simulate_event(MouseDownEvent { button, position, modifiers, click_count, first_mouse: false });
        cx.simulate_event(MouseUpEvent { button, position, modifiers, click_count });
    };

    // Execute: the second click comes after the pause, on the row that took the first one's place.
    click(cx, 1);
    once_gone(cx, "row-att-thr-1-0");
    wait_out_the_pause(cx);
    let next = once_drawn(cx, "row-att-thr-2-0");
    click(cx, 2);
    tick(cx);

    // Assert
    assert!(next.contains(&position), "the next row is not under the pointer: {next:?}");
    assert_eq!(board_changes(&daemon), [verdict_on("att-thr-1", "ack", None, "")]);
}

#[test]
fn a_second_click_or_a_held_key_does_not_answer_the_next_item() {
    with_a_runtime_dir("inbox_second_click");
}

#[gpui::test]
fn inbox_second_click(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_second_click") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, three_notes());
    click(cx, "bar-att-thr-1-0");
    let next = once_drawn(cx, "bar-att-thr-2-0").center();

    // Execute: presses that go on for longer than the pause, each within it.
    for _ in 0..4 {
        cx.simulate_click(next, gpui::Modifiers::default());
        cx.simulate_keystrokes("y");
        std::thread::sleep(std::time::Duration::from_millis(200));
        tick(cx);
    }

    // Assert
    assert_eq!(board_changes(&daemon), [verdict_on("att-thr-1", "ack", None, "")]);
}

#[test]
fn after_the_pause_the_next_item_can_be_answered() {
    with_a_runtime_dir("inbox_after_pause");
}

#[gpui::test]
fn inbox_after_pause(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_after_pause") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, three_notes());
    click(cx, "bar-att-thr-1-0");
    once_drawn(cx, "bar-att-thr-2-0");

    // Execute
    wait_out_the_pause(cx);
    click(cx, "bar-att-thr-2-0");

    // Assert
    let wanted = ["att-thr-1", "att-thr-2"].map(|id| verdict_on(id, "ack", None, ""));
    assert_eq!(once_changed(cx, &daemon, 2), wanted);
}

#[test]
fn an_answered_item_leaves_and_undo_brings_it_back() {
    with_a_runtime_dir("inbox_undo_returns");
}

#[gpui::test]
fn inbox_undo_returns(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_undo_returns") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, three_notes());

    // Execute
    click(cx, "bar-att-thr-1-0");
    once_gone(cx, "row-thr-1");
    cx.simulate_keystrokes("z");

    // Assert: the page stays on the item that took its place.
    once_drawn(cx, "row-thr-1");
    assert_eq!(board_changes(&daemon)[1..], [serde_json::json!("undo 1")]);
    assert!(drawn(cx, "pin-thr-2").is_some());
}

#[test]
fn an_applied_answer_does_not_bring_its_item_back() {
    with_a_runtime_dir("inbox_answer_applied");
}

#[gpui::test]
fn inbox_answer_applied(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_answer_applied") {
        return;
    }
    // Setup: an answer past its undo time.
    let (_view, daemon, cx) = open_inbox(cx, three_notes());
    click(cx, "bar-att-thr-1-0");
    once_gone(cx, "row-thr-1");
    daemon.answers().held[0].undo_until_ms = 1;
    after_reads(cx, &daemon, 2);
    tick(cx);

    // Execute: the answer ends one read before the board shows its verdict.
    let applied = daemon.answers().held.remove(0);
    let mut shown = Vec::new();
    for _ in 0..2 {
        after_reads(cx, &daemon, 1);
        tick(cx);
        shown.push(drawn(cx, "row-thr-1").is_some());
    }
    daemon.answers().held.push(applied);
    daemon.answers().apply(1);
    after_reads(cx, &daemon, 2);
    tick(cx);

    // Assert
    assert_eq!((shown, drawn(cx, "row-thr-1")), (vec![false, false], None));
}

#[test]
fn a_thread_with_a_second_question_stays_and_offers_undo_in_place() {
    with_a_runtime_dir("inbox_two_questions");
}

#[gpui::test]
fn inbox_two_questions(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_two_questions") {
        return;
    }
    // Setup
    let both = FakeThread::attaching("both", "Two questions", vec![("att-a", file_request()), ("att-b", note())]);
    let (_view, daemon, cx) = open_inbox(cx, vec![both, note_thread("thr-2")]);

    // Execute
    click(cx, "here-att-a-0");
    once_drawn(cx, "undo-1");
    let stays = drawn(cx, "pin-both").is_some();
    wait_out_the_pause(cx);
    click(cx, "bar-att-b-0");
    once_current(cx, "thr-2");

    // Assert
    assert!(stays);
    assert_eq!(
        board_changes(&daemon),
        [verdict_on("att-a", "approve", None, ""), verdict_on("att-b", "ack", None, "")]
    );
}

#[test]
fn a_second_key_press_does_not_answer_the_next_question_of_the_thread() {
    with_a_runtime_dir("inbox_next_question");
}

#[gpui::test]
fn inbox_next_question(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_next_question") {
        return;
    }
    // Setup
    let files = vec![("att-a", file_request()), ("att-b", file_request())];
    let (_view, daemon, cx) = open_inbox(cx, vec![FakeThread::attaching("both", "Two files", files)]);
    // The page answers no key before it draws the question, which it reads after the list.
    once_drawn(cx, "here-att-a-0");

    // Execute
    cx.simulate_keystrokes("y");
    once_drawn(cx, "undo-1");
    cx.simulate_keystrokes("y");
    tick(cx);
    let after_two = board_changes(&daemon);
    wait_out_the_pause(cx);
    cx.simulate_keystrokes("y");
    once_gone(cx, "row-both");

    // Assert
    let approved = |attachment| verdict_on(attachment, "approve", None, "");
    assert_eq!(after_two, [approved("att-a")]);
    assert_eq!(board_changes(&daemon), [approved("att-a"), approved("att-b")]);
}

#[test]
fn an_answer_that_was_not_applied_brings_its_item_back() {
    with_a_runtime_dir("inbox_not_applied");
}

#[gpui::test]
fn inbox_not_applied(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_not_applied") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, three_notes());
    click(cx, "bar-att-thr-1-0");
    once_gone(cx, "row-thr-1");

    // Execute
    daemon.answers().held[0].state = HeldState::NotApplied;

    // Assert
    once_drawn(cx, "row-thr-1");
}

/// Waits until `pages()` gives the Inbox this count.
fn once_counted(cx: &mut gpui::VisualTestContext, mod_name: &str, count: serde_json::Value) {
    once(cx, &format!("a count of {count}"), |_| {
        let pages = crate::mods::shared("pages")?;
        let page = pages.as_array()?.iter().find(|page| page["mod"] == mod_name)?;
        (page["count"] == count).then_some(())
    });
}

#[test]
fn the_count_leaves_out_answered_and_read_only_threads_and_is_none_at_zero() {
    with_a_runtime_dir("inbox_counts");
}

#[gpui::test]
fn inbox_counts(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("inbox_counts") {
        return;
    }
    // Setup: the page itself stays closed.
    let daemon = inbox_daemon(vec![note_thread("thr-1"), note_thread("thr-2"), FakeThread::attaching("read", "Read", vec![])]);
    let (_view, cx) = open_inbox_window(cx);
    let acknowledge = |attachment: &str| HeldAction::from_json(&verdict_on(attachment, "ack", None, "").to_string()).unwrap();

    // Execute and Assert
    once_counted(cx, "inbox", json!(2));
    daemon.answers().held.push(FakeHeld::waiting(1, acknowledge("att-thr-1")));
    once_counted(cx, "inbox", json!(1));
    daemon.answers().held.push(FakeHeld::waiting(2, acknowledge("att-thr-2")));
    once_counted(cx, "inbox", json!(null));
    daemon.answers().held.clear();
    once_counted(cx, "inbox", json!(2));
    let asked = daemon.answers().asked.clone();
    assert!(!asked.iter().any(|asked| asked.starts_with("engage") || asked.starts_with("get_thread")), "{asked:?}");
}

#[test]
fn without_a_daemon_the_page_says_so_keeps_its_items_and_disables_its_buttons() {
    with_a_runtime_dir("inbox_no_daemon");
}

#[gpui::test]
fn inbox_no_daemon(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_no_daemon") {
        return;
    }
    // Setup
    let (_view, mut daemon, cx) = open_inbox(cx, three_notes());
    // The buttons come with the thread's own read, after the list.
    once_drawn(cx, "bar-att-thr-1-0");
    assert!(drawn(cx, "inbox-error").is_none());

    // Execute
    daemon.stop();
    once_drawn(cx, "inbox-error");
    click(cx, "bar-att-thr-1-0");
    click(cx, "dismiss-thr-1");
    cx.simulate_keystrokes("y d p");
    tick(cx);

    // Assert
    assert!(drawn(cx, "row-thr-3").is_some());
    assert_eq!(board_changes(&daemon), Vec::<serde_json::Value>::new());
    daemon.start();
    once_gone(cx, "inbox-error");
}

#[test]
fn every_action_works_from_the_keyboard() {
    with_a_runtime_dir("inbox_keyboard");
}

#[gpui::test]
fn inbox_keyboard(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("inbox_keyboard") {
        return;
    }
    // Setup
    let threads = vec![
        FakeThread::attaching("file", "A file", vec![("att-file", file_request())]),
        FakeThread::attaching("poll", "A poll", vec![("att-poll", poll())]),
        FakeThread::new("spec", "A spec"),
        note_thread("thr-1"),
    ];
    let (_view, daemon, cx) = open_inbox(cx, threads);
    let then = |cx: &mut gpui::VisualTestContext, current: &str| {
        once_current(cx, current);
        wait_out_the_pause(cx);
    };
    once_current(cx, "file");

    // Execute
    cx.simulate_keystrokes("j k down up pagedown pageup");
    once_current(cx, "file");
    cx.simulate_keystrokes("t");
    cx.simulate_input("Hm");
    cx.simulate_keystrokes("enter escape p");
    once_changed(cx, &daemon, 2);
    once(cx, "the pin", |_| daemon.answers().thread("file").pinned.is_present().then_some(()));
    after_reads(cx, &daemon, 1);
    tick(cx);
    cx.simulate_keystrokes("p n");
    then(cx, "poll");
    cx.simulate_keystrokes("2");
    then(cx, "spec");
    cx.simulate_keystrokes("n");
    tick(cx);
    cx.simulate_input("Too big");
    cx.simulate_keystrokes("enter");
    then(cx, "thr-1");
    cx.simulate_keystrokes("d");
    once_gone(cx, "row-thr-1");
    cx.simulate_keystrokes("z");
    once_drawn(cx, "row-thr-1");

    // Assert
    let reaction = |kind: &str, id: &str| json!({ "kind": "reaction", "target": { "thread": id }, "reaction": kind });
    assert_eq!(
        board_changes(&daemon),
        [
            reply_to("file", "Hm"),
            reaction("pin", "file"),
            json!("remove_reaction file Pin"),
            verdict_on("att-file", "refuse", None, ""),
            verdict_on("att-poll", "choice", Some("Clones"), ""),
            verdict_on("att-1", "refuse", None, "Too big"),
            reaction("dismiss", "thr-1"),
            json!("undo 5"),
        ]
    );
}

#[test]
fn a_letter_typed_in_a_reply_does_not_answer() {
    with_a_runtime_dir("inbox_typed_letters");
}

#[gpui::test]
fn inbox_typed_letters(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_typed_letters") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, three_notes());
    once_current(cx, "thr-1");

    // Execute
    cx.simulate_keystrokes("t");
    cx.simulate_keystrokes("y n d p j z 1");
    tick(cx);
    cx.simulate_keystrokes("enter");

    // Assert
    assert_eq!(once_changed(cx, &daemon, 1), [reply_to("thr-1", "yndpjz1")]);
    assert!(drawn(cx, "pin-thr-1").is_some());
}

#[test]
fn the_page_records_what_is_opened_and_what_is_skipped() {
    with_a_runtime_dir("inbox_engagement");
}

#[gpui::test]
fn inbox_engagement(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_engagement") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, three_notes());
    once_current(cx, "thr-1");

    // Execute: pass the first, open the last from the list, and stay on it.
    cx.simulate_keystrokes("j");
    once_current(cx, "thr-2");
    click(cx, "row-title-thr-3");
    let sent = once(cx, "the skips", |_| {
        Some(engagements(&daemon)).filter(|sent| sent.contains(&"thr-2 ScrollSkip".to_owned()))
    });

    // Assert
    for (event, count) in [
        ("thr-1 FeedImpression", 1), ("thr-2 FeedImpression", 1), ("thr-3 FeedImpression", 1),
        ("thr-1 ScrollSkip", 1), ("thr-2 ScrollSkip", 1), ("thr-3 ThreadOpened", 1),
        ("thr-1 ThreadOpened", 0), ("thr-2 ThreadOpened", 0),
    ] {
        assert_eq!(sent.iter().filter(|sent| *sent == event).count(), count, "{event} in {sent:?}");
    }
}

#[test]
fn an_item_the_page_moves_past_itself_is_not_a_skip() {
    with_a_runtime_dir("inbox_no_skip");
}

#[gpui::test]
fn inbox_no_skip(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_no_skip") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, three_notes());
    once_current(cx, "thr-1");

    // Execute: the first item is answered elsewhere, and the second stays current for 2 seconds.
    daemon.answers().thread("thr-1").answer("done");
    once_current(cx, "thr-2");
    let sent = once(cx, "the second item to open", |_| {
        Some(engagements(&daemon)).filter(|sent| sent.contains(&"thr-2 ThreadOpened".to_owned()))
    });
    std::thread::sleep(std::time::Duration::from_secs(3));
    tick(cx);

    // Assert
    assert!(!sent.iter().chain(&engagements(&daemon)).any(|sent| sent.ends_with("ScrollSkip")), "{sent:?}");
}

#[test]
fn a_mod_of_the_operator_can_be_the_inbox_page() {
    with_a_runtime_dir("inbox_replaced");
}

#[gpui::test]
fn inbox_replaced(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("inbox_replaced") {
        return;
    }
    // Setup: a clone with a page name of its own.
    let daemon = inbox_daemon(three_notes());
    let (view, cx) = open_inbox_window(cx);
    script(&view, cx, "mod.clone", json!({ "name": "inbox", "as": "my-inbox" }));
    let manifest = crate::mods::app_dir().join("mods/my-inbox/mod.json");
    let page = json!({ "name": "Mine", "icon": "mods/my-inbox/inbox.svg", "order": 21, "count": true });
    std::fs::write(manifest, json!({ "place": "none", "focusable": true, "page": page }).to_string()).unwrap();
    view.update_in(cx, |this, window, cx| this.sync_folders(window, cx));

    // Execute
    script(&view, cx, "page.open", json!({ "name": "Mine" }));
    once_counted(cx, "my-inbox", json!(3));
    click(cx, "bar-att-thr-1-0");

    // Assert
    once_counted(cx, "my-inbox", json!(2));
    assert_eq!(board_changes(&daemon), [verdict_on("att-thr-1", "ack", None, "")]);
    once(cx, "an impression", |_| engagements(&daemon).contains(&"thr-2 FeedImpression".to_owned()).then_some(()));
}

#[test]
fn the_page_shows_the_first_item_and_marks_it_in_the_list() {
    with_a_runtime_dir("inbox_first_item");
}

#[gpui::test]
fn inbox_first_item(cx: &mut gpui::TestAppContext) {
    use gpui::{px, size};
    if !running_alone("inbox_first_item") {
        return;
    }
    // Setup
    let (view, _daemon, cx) = open_inbox(cx, three_notes());
    once_current(cx, "thr-1");
    let pane = view.update(cx, |this, _| this.bounds.borrow()["main"]);

    // Execute
    let wide = ["inbox-item", "inbox-answer", "inbox-list", "current-thr-1"].map(|id| once_drawn(cx, id));
    cx.simulate_resize(size(px(860.), px(700.)));
    let [item, answer, list, _] = once(cx, "the list below the feed", |cx| {
        let found = ["inbox-item", "inbox-answer", "inbox-list", "current-thr-1"].map(|id| drawn(cx, id));
        let [Some(item), Some(answer), Some(list), Some(current)] = found else { return None };
        (list.top() >= answer.bottom()).then_some([item, answer, list, current])
    });

    // Assert: 1.7 to 1 beside each other, and 230 px of list under a narrow feed.
    let [feed, bar, beside, mark] = wide;
    assert_eq!((beside.right(), beside.size.height), (pane.right(), pane.size.height));
    assert!((f32::from(feed.size.width) / f32::from(beside.size.width) - 1.7).abs() < 0.02, "{feed:?} {beside:?}");
    assert_eq!((bar.bottom(), mark.size.width), (pane.bottom(), px(5.)));
    assert_eq!((list.size.height, list.bottom()), (px(230.), px(700.)));
    assert_eq!((item.size.width, answer.size.width), (list.size.width, list.size.width));
    assert_eq!([2, 3].map(|other| drawn(cx, &format!("current-thr-{other}"))), [None, None]);
}

#[test]
fn stepping_marks_the_item_and_keeps_its_row_in_view() {
    with_a_runtime_dir("inbox_steps");
}

#[gpui::test]
fn inbox_steps(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_steps") {
        return;
    }
    // Setup
    let threads = (1..=30).map(|number| note_thread(&format!("thr-{number}"))).collect();
    let (_view, _daemon, cx) = open_inbox(cx, threads);
    once_current(cx, "thr-1");

    // Execute
    for _ in 1..25 {
        cx.simulate_keystrokes("j");
        tick(cx);
    }

    // Assert
    once_drawn(cx, "current-thr-25");
    let list = once_drawn(cx, "inbox-list");
    once(cx, "the row in view", |cx| {
        let row = drawn(cx, "row-thr-25")?;
        (row.top() >= list.top() && row.bottom() <= list.bottom()).then_some(())
    });
}

#[test]
fn the_wheel_steps_once_and_only_when_the_item_stood_at_its_end() {
    with_a_runtime_dir("inbox_wheel");
}

#[gpui::test]
fn inbox_wheel(cx: &mut gpui::TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, point, px};
    if !running_alone("inbox_wheel") {
        return;
    }
    // Setup: a first item longer than the page.
    let (_view, _daemon, cx) = open_inbox(cx, long_note_first());
    once_current(cx, "thr-1");
    let position = once_drawn(cx, "inbox-item").center();
    let gesture = |cx: &mut gpui::VisualTestContext, delta: f32| {
        for _ in 0..3 {
            let delta = ScrollDelta::Pixels(point(px(0.), px(delta)));
            cx.simulate_event(ScrollEvent { position, delta, ..Default::default() });
        }
        // The page times a gesture with the clock of the machine, and the feed with the one of the test.
        std::thread::sleep(std::time::Duration::from_millis(200));
        slide_to_rest(cx);
    };

    // Execute and Assert: a gesture that reaches an end stays there.
    gesture(cx, -5000.);
    assert!(drawn(cx, "pin-thr-2").is_none());
    gesture(cx, -200.);
    assert!(drawn(cx, "pin-thr-2").is_some() && drawn(cx, "pin-thr-3").is_none(), "one gesture steps once");
    gesture(cx, 200.);
    assert!(drawn(cx, "pin-thr-2").is_none());
    gesture(cx, 5000.);
    gesture(cx, 200.);
    let pin = once_drawn(cx, "pin-thr-1");
    assert!(pin.top() > px(0.) && drawn(cx, "pin-thr-2").is_none(), "there is no item before the first");
}

#[test]
fn a_second_swipe_leaves_a_long_item_while_the_momentum_of_the_first_still_arrives() {
    with_a_runtime_dir("inbox_second_swipe");
}

#[gpui::test]
fn inbox_second_swipe(cx: &mut gpui::TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, TouchPhase, point, px};
    if !running_alone("inbox_second_swipe") {
        return;
    }
    // Setup
    let (_view, _daemon, cx) = open_inbox(cx, long_note_first());
    once_current(cx, "thr-1");
    slide_to_rest(cx);
    let position = once_drawn(cx, "inbox-item").center();
    let touch = |cx: &mut gpui::VisualTestContext, touch_phase: TouchPhase, delta: f32| {
        let delta = ScrollDelta::Pixels(point(px(0.), px(delta)));
        cx.simulate_event(ScrollEvent { position, delta, touch_phase, ..Default::default() });
        frame_after(cx, 0);
    };

    // Execute
    for (touch_phase, delta) in [(TouchPhase::Started, -5000.), (TouchPhase::Ended, 0.), (TouchPhase::Moved, -200.)] {
        touch(cx, touch_phase, delta);
    }
    let after_one = drawn(cx, "pin-thr-2");
    for (touch_phase, delta) in [(TouchPhase::Started, -200.), (TouchPhase::Ended, 0.)] {
        touch(cx, touch_phase, delta);
    }
    slide_to_rest(cx);

    // Assert
    assert_eq!(after_one, None);
    assert!(drawn(cx, "pin-thr-2").is_some());
}

/// Three notes, of which the first is longer than the page.
fn long_note_first() -> Vec<FakeThread> {
    let mut threads = three_notes();
    threads[0].body = "A line.\n\n".repeat(100);
    threads
}

fn notch(cx: &mut gpui::VisualTestContext, lines: f32) {
    let position = drawn(cx, "inbox-list").unwrap().origin - gpui::point(gpui::px(300.), gpui::px(-400.));
    let delta = gpui::ScrollDelta::Lines(gpui::point(0., lines));
    cx.simulate_event(gpui::ScrollEvent { position, delta, ..Default::default() });
}

/// Draws the first frames of a slide, up to 50 ms.
fn begin_slide(cx: &mut gpui::VisualTestContext) {
    frame_after(cx, 0);
    frame_after(cx, 50);
}

#[test]
fn a_key_a_notch_and_a_touchpad_slide_the_item_out_with_its_answer_bar_while_the_next_one_slides_in() {
    with_a_runtime_dir("inbox_slides");
}

#[gpui::test]
fn inbox_slides(cx: &mut gpui::TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, point, px};
    if !running_alone("inbox_slides") {
        return;
    }
    // Setup
    let (_view, _daemon, cx) = open_inbox(cx, three_notes());
    once_current(cx, "thr-1");
    slide_to_rest(cx);
    let [item, answer] = ["inbox-item", "inbox-answer"].map(|id| once_drawn(cx, id));
    let height = item.size.height + answer.size.height;
    let pull = |cx: &mut gpui::VisualTestContext, share: f32| {
        let delta = ScrollDelta::Pixels(point(px(0.), height * share));
        cx.simulate_event(ScrollEvent { position: item.center(), delta, ..Default::default() });
    };
    let inputs: [&dyn Fn(&mut gpui::VisualTestContext); 6] = [
        &|cx| cx.simulate_keystrokes("j"),
        &|cx| cx.simulate_keystrokes("up"),
        &|cx| notch(cx, -3.),
        &|cx| notch(cx, 3.),
        &|cx| pull(cx, -0.25),
        &|cx| pull(cx, 0.25),
    ];

    for (index, input) in inputs.into_iter().enumerate() {
        let (from, to, side) = if index % 2 == 0 { ("thr-1", "thr-2", 1.) } else { ("thr-2", "thr-1", -1.) };
        let parts = |cx: &mut gpui::VisualTestContext, id: &str| {
            ["pin", "send"].map(|part| drawn(cx, &format!("{part}-{id}")).map(|bounds| bounds.top()))
        };

        // Execute
        let rest = parts(cx, from);
        input(cx);
        begin_slide(cx);
        let (leaving, arriving) = (parts(cx, from), parts(cx, to));
        slide_to_rest(cx);

        // Assert: each part of an item moves by the same share of the page.
        for part in 0..2 {
            let [rest, leaving, arriving] = [rest, leaving, arriving].map(|parts| parts[part].unwrap());
            let near = |a: gpui::Pixels, b: gpui::Pixels| (a - b).abs() <= px(1.);
            let moved = (rest - leaving) * side;
            assert!(moved > height * 0.1 && moved < height * 0.5, "input {index}: {rest:?} to {leaving:?}");
            assert!(near(arriving, leaving + height * side), "input {index}: {leaving:?} and {arriving:?}");
        }
        assert_eq!((parts(cx, from), parts(cx, to)), ([None, None], rest), "input {index}");
        assert!(drawn(cx, &format!("current-{to}")).is_some());
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

#[test]
fn a_burst_of_notches_goes_one_item_on_and_leaves_a_long_item_at_its_top() {
    with_a_runtime_dir("inbox_burst");
}

#[gpui::test]
fn inbox_burst(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_burst") {
        return;
    }
    // Setup
    let mut threads = three_notes();
    threads[1].body = "A line.\n\n".repeat(100);
    let (_view, _daemon, cx) = open_inbox(cx, threads);
    once_current(cx, "thr-1");
    slide_to_rest(cx);
    let rest = drawn(cx, "pin-thr-1");

    // Execute
    for _ in 0..3 {
        notch(cx, -3.);
        frame_after(cx, 60);
    }
    slide_to_rest(cx);

    // Assert
    assert_eq!((drawn(cx, "pin-thr-2"), drawn(cx, "pin-thr-3")), (rest, None));
}

#[test]
fn a_notch_stays_at_the_end_of_a_long_item_and_a_step_back_shows_that_end() {
    with_a_runtime_dir("inbox_long_item");
}

#[gpui::test]
fn inbox_long_item(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_long_item") {
        return;
    }
    // Setup
    let (_view, _daemon, cx) = open_inbox(cx, long_note_first());
    once_current(cx, "thr-1");
    slide_to_rest(cx);
    let is_at_end = |cx: &mut gpui::VisualTestContext| {
        let [item, content] = ["inbox-item", "inbox-content"].map(|id| drawn(cx, id).unwrap());
        (content.bottom() - item.bottom()).abs() <= gpui::px(1.)
    };
    let at_first = is_at_end(cx);

    // Execute and Assert
    notch(cx, -500.);
    slide_to_rest(cx);
    assert!(!at_first && is_at_end(cx) && drawn(cx, "pin-thr-2").is_none());
    notch(cx, -3.);
    slide_to_rest(cx);
    assert!(drawn(cx, "pin-thr-2").is_some());
    cx.simulate_keystrokes("k");
    slide_to_rest(cx);
    assert!(drawn(cx, "pin-thr-2").is_none() && is_at_end(cx), "a step back enters at the end");
    click(cx, "row-title-thr-3");
    slide_to_rest(cx);
    click(cx, "row-title-thr-1");
    slide_to_rest(cx);
    assert!(!is_at_end(cx), "an item that is chosen starts at its top");
    notch(cx, -500.);
    slide_to_rest(cx);
    assert!(is_at_end(cx));
    click(cx, "row-title-thr-1");
    slide_to_rest(cx);
    assert!(!is_at_end(cx), "a press on the title of the current item takes it back to its top");
}

#[test]
fn a_held_space_does_not_pass_a_long_item() {
    with_a_runtime_dir("inbox_held_space");
}

#[gpui::test]
fn inbox_held_space(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_held_space") {
        return;
    }
    // Setup
    let mut threads = three_notes();
    threads[1].body = "A line.\n\n".repeat(100);
    let (_view, _daemon, cx) = open_inbox(cx, threads);
    once_current(cx, "thr-1");
    slide_to_rest(cx);

    // Execute
    for _ in 0..4 {
        cx.simulate_keystrokes("space");
        frame_after(cx, 30);
    }
    slide_to_rest(cx);

    // Assert
    assert!(drawn(cx, "pin-thr-2").is_some() && drawn(cx, "pin-thr-3").is_none());
}

#[test]
fn nothing_answers_an_item_while_it_slides_and_the_typed_text_stays() {
    with_a_runtime_dir("inbox_moving_answers_nothing");
}

#[gpui::test]
fn inbox_moving_answers_nothing(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_moving_answers_nothing") {
        return;
    }
    // Setup
    let poll = FakeThread::attaching("poll", "A poll", vec![("att-poll", poll())]);
    let threads = vec![note_thread("thr-1"), poll, note_thread("thr-3")];
    let (_view, daemon, cx) = open_inbox(cx, threads);
    once_drawn(cx, "bar-att-thr-1-0");
    slide_to_rest(cx);

    // Execute: Enter in a reply field, keys, and presses, each during a slide.
    cx.simulate_keystrokes("t");
    cx.simulate_input("Half");
    notch(cx, -3.);
    cx.simulate_keystrokes("enter");
    begin_slide(cx);
    cx.simulate_keystrokes("y d p t 1 2");
    for id in ["bar-att-thr-1-0", "row-att-thr-1-0", "row-att-poll-0", "dismiss-poll"] {
        if let Some(button) = drawn(cx, id) {
            cx.simulate_click(button.center(), gpui::Modifiers::default());
        }
    }
    let pressed = ["bar-att-thr-1-0", "row-att-thr-1-0", "row-att-poll-0"].map(|id| drawn(cx, id).is_some());
    slide_to_rest(cx);
    cx.simulate_keystrokes("2");
    let answered = once_changed(cx, &daemon, 1);
    wait_out_the_pause(cx);
    click(cx, "row-title-thr-1");
    slide_to_rest(cx);
    cx.simulate_keystrokes("t enter");

    // Assert
    assert_eq!(pressed, [true; 3], "a button was not on screen");
    assert_eq!(answered, [verdict_on("att-poll", "choice", Some("Clones"), "")]);
    assert_eq!(once_changed(cx, &daemon, 2)[1..], [reply_to("thr-1", "Half")]);
}

#[test]
fn a_reply_field_gives_up_the_keyboard_when_its_item_leaves() {
    with_a_runtime_dir("inbox_field_leaves");
}

#[gpui::test]
fn inbox_field_leaves(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_field_leaves") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_reply(cx);

    // Execute: a letter that answers, and that the field of the item before would take.
    notch(cx, -3.);
    slide_to_rest(cx);
    cx.simulate_keystrokes("y");

    // Assert
    assert_eq!(once_changed(cx, &daemon, 1), [verdict_on("att-thr-2", "ack", None, "")]);
}

#[test]
fn with_reduced_motion_the_next_item_can_be_answered_after_one_frame() {
    with_a_runtime_dir("inbox_reduced_motion");
}

#[gpui::test]
fn inbox_reduced_motion(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_reduced_motion") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, three_notes());
    once_drawn(cx, "bar-att-thr-1-0");
    slide_to_rest(cx);
    let rest = drawn(cx, "pin-thr-1");
    cx.update(|_, cx| cx.set_reduce_motion(true));

    // Execute
    cx.simulate_keystrokes("j");
    frame_after(cx, 0);
    let next = drawn(cx, "pin-thr-2");
    cx.simulate_keystrokes("y");

    // Assert
    assert_eq!((next, drawn(cx, "pin-thr-1")), (rest, None));
    assert_eq!(once_changed(cx, &daemon, 1), [verdict_on("att-thr-2", "ack", None, "")]);
}

#[test]
fn an_item_that_leaves_is_replaced_without_a_slide() {
    with_a_runtime_dir("inbox_replaced_at_once");
}

#[gpui::test]
fn inbox_replaced_at_once(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_replaced_at_once") {
        return;
    }
    // Setup: the last item, whose place the one ahead of it takes.
    let (_view, daemon, cx) = open_inbox(cx, three_notes());
    once_current(cx, "thr-1");
    slide_to_rest(cx);
    let rest = drawn(cx, "pin-thr-1");
    click(cx, "row-title-thr-3");
    slide_to_rest(cx);

    // Execute
    daemon.answers().thread("thr-3").answer("done");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut first = None;
    while first.is_none() && std::time::Instant::now() < deadline {
        frame_after(cx, 16);
        first = drawn(cx, "pin-thr-2");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    // Assert
    assert_eq!((first, drawn(cx, "pin-thr-3")), (rest, None));
}

#[test]
fn an_answer_from_the_list_and_a_new_ranking_keep_the_item_and_the_typed_text() {
    with_a_runtime_dir("inbox_keeps_item");
}

#[gpui::test]
fn inbox_keeps_item(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_keeps_item") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, three_notes());
    once_current(cx, "thr-1");
    cx.simulate_keystrokes("j");
    once_current(cx, "thr-2");
    tick(cx);
    cx.simulate_keystrokes("t");
    cx.simulate_input("Half");

    // Execute
    click(cx, "row-att-thr-1-0");
    once_gone(cx, "row-thr-1");
    daemon.answers().threads.reverse();
    once(cx, "the new order", |cx| {
        (drawn(cx, "row-thr-3")?.top() < drawn(cx, "row-thr-2")?.top()).then_some(())
    });
    let current = drawn(cx, "pin-thr-2").is_some();
    click(cx, "send-thr-2");

    // Assert
    assert!(current);
    let wanted = [verdict_on("att-thr-1", "ack", None, ""), reply_to("thr-2", "Half")];
    assert_eq!(once_changed(cx, &daemon, 2), wanted);
}

#[test]
fn the_undo_bar_does_not_cover_the_answer_bar() {
    with_a_runtime_dir("inbox_undo_bar");
}

#[gpui::test]
fn inbox_undo_bar(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_undo_bar") {
        return;
    }
    // Setup
    let (view, _daemon, cx) = open_inbox(cx, three_notes());

    // Execute
    click(cx, "bar-att-thr-1-0");
    let bar = once_undo_bar(&view, cx);
    tick(cx);
    let [feed, answer] = ["inbox-item", "inbox-answer"].map(|id| once_drawn(cx, id));

    // Assert: 10 px of the float are under the bar itself.
    assert!(bar.bottom() - gpui::px(10.) <= answer.top(), "{bar:?} over {answer:?}");
    assert!((bar.center().x - feed.center().x).abs() < gpui::px(1.), "{bar:?} off {feed:?}");
}

#[test]
fn a_pin_reaches_the_board_and_a_second_press_removes_it() {
    with_a_runtime_dir("inbox_pins");
}

#[gpui::test]
fn inbox_pins(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("inbox_pins") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, three_notes());

    // Execute
    click(cx, "pin-thr-1");
    once_drawn(cx, "pinned-thr-1");
    click(cx, "pin-thr-1");
    once_gone(cx, "pinned-thr-1");

    // Assert
    let pin = json!({ "kind": "reaction", "target": { "thread": "thr-1" }, "reaction": "pin" });
    assert_eq!(board_changes(&daemon), [pin, json!("remove_reaction thr-1 Pin")]);
}

fn merged(count: u64) -> Vec<MergedPullRequest> {
    let merge = |number| MergedPullRequest {
        project: "acme/app".into(),
        number,
        title: format!("Change {number}"),
        url: format!("https://github.com/acme/app/pull/{number}"),
        merged_at: number,
    };
    (1..=count).rev().map(merge).collect()
}

#[test]
fn the_history_grows_as_it_is_scrolled() {
    with_a_runtime_dir("inbox_history");
}

#[gpui::test]
fn inbox_history(cx: &mut gpui::TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, point, px};
    if !running_alone("inbox_history") {
        return;
    }
    // Setup
    let daemon = inbox_daemon(vec![note_thread("thr-1")]);
    daemon.answers().merged = merged(100);
    let (_view, cx) = open_inbox_page(cx, "Inbox");
    cx.simulate_resize(gpui::size(px(1400.), px(400.)));
    once_current(cx, "thr-1");

    // Execute: step past the last item, then scroll.
    cx.simulate_keystrokes("j");
    once_drawn(cx, "merged-acme/app-100");
    let hidden = drawn(cx, "merged-acme/app-70").is_none();
    let position = once_drawn(cx, "inbox-item").center();
    once(cx, "older rows", |cx| {
        cx.simulate_event(ScrollEvent {
            position, delta: ScrollDelta::Pixels(point(px(0.), px(-2000.))), ..Default::default()
        });
        // The rows read so far stay while more are read.
        assert!(drawn(cx, "merged-acme/app-100").is_some());
        drawn(cx, "merged-acme/app-70")
    });

    // Assert
    assert!(hidden);
    let asked = daemon.answers().asked.clone();
    assert!(["merged 14", "merged 28", "merged 42"].iter().all(|read| asked.iter().any(|asked| asked == read)), "{asked:?}");
}

#[test]
fn an_empty_inbox_says_so_above_the_history_and_has_no_count() {
    with_a_runtime_dir("inbox_empty");
}

#[gpui::test]
fn inbox_empty(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("inbox_empty") {
        return;
    }
    // Setup
    let daemon = inbox_daemon(vec![note_thread("thr-1")]);
    daemon.answers().merged = merged(3);
    let (_view, cx) = open_inbox_page(cx, "Inbox");
    once_counted(cx, "inbox", json!(1));

    // Execute
    click(cx, "bar-att-thr-1-0");

    // Assert
    let row = once_drawn(cx, "merged-acme/app-3");
    let empty = once_drawn(cx, "inbox-empty");
    assert!(empty.bottom() <= row.top());
    once_counted(cx, "inbox", json!(null));
}

const PULL_REQUEST: &str = "pr-12";
const ISSUE: &str = "issue-7";

fn held_pull_request() -> WorkForOperator {
    let size = Some(LinesChanged { added: 1204, removed: 86 });
    work_for_operator(PULL_REQUEST, "#12", OperatorAsk::HeldPullRequest { hold: PullRequestHold::ReviewTriage, size })
}

fn under_specified_issue() -> WorkForOperator {
    work_for_operator(ISSUE, "#7", OperatorAsk::UnderSpecifiedIssue)
}

fn work_for_operator(id: &str, key: &str, ask: OperatorAsk) -> WorkForOperator {
    WorkForOperator {
        id: id.into(),
        project: "acme/app".into(),
        key: key.into(),
        title: format!("The title of {key}"),
        url: Some(format!("https://forge.example/acme/app/{}", key.trim_start_matches('#'))),
        ask,
        reasons: vec!["It changes `the store`.".into(), "It has no test.".into()],
        revision: "1".into(),
        reactions: WorkReactions::default(),
        issue: Some(format!("acme/app{key}")),
    }
}

/// Opens the shipped Inbox page over a daemon that serves `threads`, a held pull request, and an under-specified issue.
fn open_inbox_with_work(
    cx: &mut gpui::TestAppContext,
    threads: Vec<FakeThread>,
) -> (gpui::Entity<super::AppWindow>, FakeDaemon, &mut gpui::VisualTestContext) {
    let first = threads.first().map(|thread| format!("row-{}", thread.id));
    let daemon = inbox_daemon(threads);
    let (view, cx) = open_inbox_page(cx, "Inbox");
    // The page stays on the item that it lists first, so list the threads before the work.
    if let Some(row) = first {
        once_drawn(cx, &row);
    }
    daemon.answers().mention_names = mention_names();
    daemon.answers().for_operator = Some(vec![held_pull_request(), under_specified_issue()]);
    once_drawn(cx, &format!("row-{ISSUE}"));
    (view, daemon, cx)
}

#[test]
fn a_held_pull_request_and_an_under_specified_issue_are_in_the_feed_and_the_list() {
    with_a_runtime_dir("inbox_lists_work");
}

#[gpui::test]
fn inbox_lists_work(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("inbox_lists_work") {
        return;
    }
    // Setup
    let read_only = FakeThread::attaching("read", "Read", vec![]);
    let (_view, _daemon, cx) = open_inbox_with_work(cx, vec![note_thread("thr-1"), read_only]);

    // Execute: step from the thread that asks to each of the two.
    let rows = ["thr-1", PULL_REQUEST, ISSUE, "read"].map(|id| once_drawn(cx, &format!("row-{id}")).top());
    once_current(cx, "thr-1");
    cx.simulate_keystrokes("j");
    once_current(cx, PULL_REQUEST);
    let held = ["work", "reasons", "size", "from", "bar-approve", "bar-send-back", "row-approve", "row-send-back", "row-issue", "dismiss", "current"]
        .map(|part| once_drawn(cx, &format!("{part}-{PULL_REQUEST}")));
    cx.simulate_keystrokes("j");
    once_current(cx, ISSUE);
    for part in ["work", "reasons", "from", "bar-start", "bar-remove", "row-start", "row-issue", "dismiss", "current"] {
        once_drawn(cx, &format!("{part}-{ISSUE}"));
    }

    // Assert
    assert!(rows.is_sorted(), "{rows:?}");
    let [text, reasons, size, ..] = held;
    assert!(text.top() < reasons.top() && reasons.bottom() <= size.top(), "{held:?}");
    assert!(drawn(cx, &format!("size-{ISSUE}")).is_none());
    once_counted(cx, "inbox", json!(3));
}

#[test]
fn each_link_of_work_opens_its_page_on_the_forge() {
    with_a_runtime_dir("inbox_opens_work");
}

#[gpui::test]
fn inbox_opens_work(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_opens_work") {
        return;
    }
    // Setup
    let (_view, mut daemon, cx) = open_inbox_with_work(cx, vec![]);
    once_current(cx, PULL_REQUEST);
    let [pull_request, issue] = ["12", "7"].map(|number| Some(format!("https://forge.example/acme/app/{number}")));

    // Execute and Assert: the links work without the daemon too.
    for (opener, page) in [
        (format!("from-{PULL_REQUEST}"), &pull_request),
        (format!("row-issue-{ISSUE}"), &issue),
        (format!("row-issue-{PULL_REQUEST}"), &pull_request),
    ] {
        click(cx, &opener);
        assert_eq!(cx.opened_url(), *page, "{opener}");
    }
    daemon.stop();
    once_drawn(cx, "inbox-error");
    click(cx, &format!("row-issue-{ISSUE}"));
    assert_eq!(cx.opened_url(), issue);
    click(cx, &format!("row-issue-{PULL_REQUEST}"));
    assert_eq!(cx.opened_url(), pull_request);
}

#[test]
fn an_under_specified_issue_is_started_or_removed_and_a_held_pull_request_is_approved_from_the_inbox() {
    with_a_runtime_dir("inbox_answers_work");
}

#[gpui::test]
fn inbox_answers_work(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_answers_work") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox_with_work(cx, vec![]);
    let vague = || work_for_operator("issue-8", "#8", OperatorAsk::UnderSpecifiedIssue);
    daemon.answers().for_operator = Some(vec![held_pull_request(), under_specified_issue(), vague()]);
    serve_queue(&daemon, vec![listed_issue("acme/app#7"), listed_issue("acme/app#8")]);
    once_drawn(cx, "row-remove-issue-8");
    wait_out_the_pause(cx);

    // Execute: the bar of the first item with its key, and the buttons of the two issues in the list.
    cx.simulate_keystrokes("y");
    once_gone(cx, "row-pr-12");
    wait_out_the_pause(cx);
    click(cx, "row-start-issue-7");
    once_changed(cx, &daemon, 2);
    click(cx, "row-remove-issue-8");

    // Assert
    let expected = ["approve_pull_request pr-12 1", "start_issue acme/app#7 triage", "change_issue RemoveFromQueue acme/app#8"];
    assert_eq!(once_changed(cx, &daemon, 3), expected);
}

#[test]
fn a_second_press_that_answered_a_thread_does_not_approve_the_next_item() {
    with_a_runtime_dir("inbox_second_press_opens_nothing");
}

#[gpui::test]
fn inbox_second_press_opens_nothing(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_second_press_opens_nothing") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox_with_work(cx, vec![note_thread("thr-1")]);
    once_current(cx, "thr-1");

    // Execute
    cx.simulate_keystrokes("y");
    once_current(cx, PULL_REQUEST);
    cx.simulate_keystrokes("y");
    after_reads(cx, &daemon, 1);
    let at_once = board_changes(&daemon).len();
    wait_out_the_pause(cx);
    cx.simulate_keystrokes("y");

    // Assert
    assert_eq!((at_once, &once_changed(cx, &daemon, 2)[1]), (1, &serde_json::json!("approve_pull_request pr-12 1")));
}

#[test]
fn a_held_pull_request_that_is_sent_back_leaves_and_comes_back_with_an_undo() {
    with_a_runtime_dir("inbox_sends_back");
}

#[gpui::test]
fn inbox_sends_back(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_sends_back") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox_with_work(cx, vec![]);
    once_current(cx, PULL_REQUEST);
    wait_out_the_pause(cx);

    // Execute
    click(cx, &format!("bar-send-back-{PULL_REQUEST}"));
    once_gone(cx, &format!("row-{PULL_REQUEST}"));
    daemon.undo_newest_pull_request_change();

    // Assert
    once_drawn(cx, &format!("row-{PULL_REQUEST}"));
    assert_eq!(board_changes(&daemon), ["send_back_pull_request pr-12 1"]);
}

#[test]
fn the_undo_key_takes_back_an_approval_that_came_after_an_answer() {
    with_a_runtime_dir("inbox_undo_key_approval");
}

#[gpui::test]
fn inbox_undo_key_approval(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_undo_key_approval") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox_with_work(cx, vec![note_thread("thr-1")]);
    click(cx, "bar-att-thr-1-0");
    once_current(cx, PULL_REQUEST);
    wait_out_the_pause(cx);
    cx.simulate_keystrokes("y");
    once_gone(cx, &format!("row-{PULL_REQUEST}"));

    // Execute
    cx.simulate_keystrokes("z");

    // Assert
    once_drawn(cx, &format!("row-{PULL_REQUEST}"));
    let changes = board_changes(&daemon);
    assert_eq!(changes[1..], ["approve_pull_request pr-12 1", "undo_pull_request_change 1"]);
}

#[test]
fn a_held_pull_request_links_to_the_page_of_its_issue_in_the_window() {
    with_a_runtime_dir("inbox_links_issue");
}

#[gpui::test]
fn inbox_links_issue(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_links_issue") {
        return;
    }
    // Setup: the pull request #12 is for the issue #4.
    let (view, daemon, cx) = open_inbox_with_work(cx, vec![]);
    let held = WorkForOperator { issue: Some("acme/app#4".into()), ..held_pull_request() };
    let mut listed = listed_issue("acme/app#4");
    listed.issue.url = Some("https://forge.example/acme/app/4".into());
    serve_queue(&daemon, vec![listed]);
    daemon.answers().for_operator = Some(vec![held]);

    // Execute
    once_drawn(cx, &format!("from-closes-{PULL_REQUEST}"));
    click(cx, &format!("row-issue-closes-{PULL_REQUEST}"));

    // Assert
    once_tab_named(&view, cx, "#4");
    assert_eq!(cx.opened_url(), None);
}

#[test]
fn an_approval_that_the_daemon_does_not_take_says_why_and_leaves_the_pull_request() {
    with_a_runtime_dir("inbox_approval_refused");
}

#[gpui::test]
fn inbox_approval_refused(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_approval_refused") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox_with_work(cx, vec![]);
    once_current(cx, PULL_REQUEST);
    wait_out_the_pause(cx);
    daemon.answers().refusal = Some("egregore has no login of yours.".into());

    // Execute
    click(cx, &format!("bar-approve-{PULL_REQUEST}"));

    // Assert
    let notice = until(cx, "notice", "/title", serde_json::json!("Could not approve"));
    assert_eq!(notice["body"], "`egregore.approvePullRequest`: egregore has no login of yours.");
    frame_after(cx, 260);
    assert!(drawn(cx, &format!("row-{PULL_REQUEST}")).is_some());
}

#[test]
fn work_that_no_longer_waits_leaves_and_the_page_moves_on() {
    with_a_runtime_dir("inbox_work_leaves");
}

#[gpui::test]
fn inbox_work_leaves(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("inbox_work_leaves") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox_with_work(cx, vec![]);
    once_current(cx, PULL_REQUEST);

    // Execute
    daemon.answers().for_operator = Some(vec![under_specified_issue()]);
    once_current(cx, ISSUE);
    // A press before the pause ends dismisses nothing.
    cx.simulate_keystrokes("d");
    once_counted(cx, "inbox", json!(1));
    daemon.answers().for_operator = Some(vec![]);

    // Assert
    once_drawn(cx, "inbox-empty");
    once_counted(cx, "inbox", json!(null));
    assert_eq!(board_changes(&daemon), Vec::<serde_json::Value>::new());
}

#[test]
fn the_sidebar_counts_work_that_is_not_dismissed_while_the_page_is_closed() {
    with_a_runtime_dir("inbox_counts_work");
}

#[gpui::test]
fn inbox_counts_work(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("inbox_counts_work") {
        return;
    }
    // Setup
    let daemon = inbox_daemon(vec![note_thread("thr-1")]);
    daemon.answers().for_operator = Some(vec![held_pull_request(), under_specified_issue()]);
    let (_view, cx) = open_inbox_window(cx);

    // Execute and Assert
    once_counted(cx, "inbox", json!(3));
    let mut dismissed = held_pull_request();
    dismissed.reactions.dismissal = Dismissal::Standing;
    daemon.answers().for_operator = Some(vec![dismissed, under_specified_issue()]);
    once_counted(cx, "inbox", json!(2));
}

#[test]
fn work_is_pinned_and_unpinned_from_the_page_and_the_keyboard() {
    with_a_runtime_dir("inbox_pins_work");
}

#[gpui::test]
fn inbox_pins_work(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_pins_work") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox_with_work(cx, vec![note_thread("thr-1")]);
    click(cx, &format!("row-title-{ISSUE}"));
    once_current(cx, ISSUE);
    slide_to_rest(cx);

    // Execute
    click(cx, &format!("pin-{ISSUE}"));
    once_drawn(cx, &format!("pinned-{ISSUE}"));
    let moved_up = once(cx, "the pinned issue above the thread", |cx| {
        Some(drawn(cx, &format!("row-{ISSUE}"))?.top() < drawn(cx, "row-thr-1")?.top()).filter(|above| *above)
    });
    wait_out_the_pause(cx);
    cx.simulate_keystrokes("p");
    once_gone(cx, &format!("pinned-{ISSUE}"));

    // Assert
    assert!(moved_up);
    assert_eq!(board_changes(&daemon), ["react_to_work issue-7 1 Pin", "remove_work_reaction issue-7 Pin"]);
}

#[test]
fn work_is_dismissed_from_the_page_and_the_keyboard_and_comes_back_with_undo() {
    with_a_runtime_dir("inbox_dismisses_work");
}

#[gpui::test]
fn inbox_dismisses_work(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_dismisses_work") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox_with_work(cx, vec![]);
    once_current(cx, PULL_REQUEST);

    // Execute
    click(cx, &format!("dismiss-{PULL_REQUEST}"));
    once_gone(cx, &format!("row-{PULL_REQUEST}"));
    let undo = daemon.answers().for_operator.as_ref().and_then(|work| work[0].reactions.undo).unwrap();
    click(cx, &format!("undo-work-{}-{}-undo", undo.id, undo.undo_until_ms));
    once_drawn(cx, &format!("row-{PULL_REQUEST}"));
    click(cx, &format!("row-title-{ISSUE}"));
    once_current(cx, ISSUE);
    wait_out_the_pause(cx);
    cx.simulate_keystrokes("d");
    once_gone(cx, &format!("row-{ISSUE}"));
    cx.simulate_keystrokes("z");
    once_drawn(cx, &format!("row-{ISSUE}"));

    // Assert
    let wanted = [
        "react_to_work pr-12 1 Dismiss", "undo_work_reaction 1", "react_to_work issue-7 1 Dismiss", "undo_work_reaction 2",
    ];
    assert_eq!(board_changes(&daemon), wanted);
}

#[test]
fn no_engagement_is_recorded_for_work() {
    with_a_runtime_dir("inbox_work_engagement");
}

#[gpui::test]
fn inbox_work_engagement(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_work_engagement") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox_with_work(cx, vec![note_thread("thr-1")]);
    once_current(cx, "thr-1");

    // Execute: stay on the pull request for longer than the 2 seconds that open a thread.
    click(cx, &format!("row-title-{PULL_REQUEST}"));
    once_current(cx, PULL_REQUEST);
    once(cx, "the thread's impression", |_| (!engagements(&daemon).is_empty()).then_some(()));
    std::thread::sleep(std::time::Duration::from_secs(3));
    tick(cx);
    std::thread::sleep(std::time::Duration::from_secs(3));
    tick(cx);

    // Assert
    let sent = engagements(&daemon);
    assert!(sent.iter().all(|sent| sent.starts_with("thr-1 ")), "{sent:?}");
}

#[test]
fn a_factory_that_fails_leaves_the_threads_and_the_last_work_in_place() {
    with_a_runtime_dir("inbox_factory_fails");
}

#[gpui::test]
fn inbox_factory_fails(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_factory_fails") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox_with_work(cx, vec![note_thread("thr-1")]);
    once_current(cx, "thr-1");

    // Execute
    daemon.answers().for_operator = None;
    let failed_reads = |daemon: &FakeDaemon| daemon.answers().asked.iter().filter(|asked| *asked == "for_operator").count();
    let before = failed_reads(&daemon);
    once(cx, "two failed reads", |_| (failed_reads(&daemon) >= before + 2).then_some(()));
    click(cx, "bar-att-thr-1-0");
    once_current(cx, PULL_REQUEST);

    // Assert
    assert!(drawn(cx, "inbox-error").is_none());
    assert_eq!(once_changed(cx, &daemon, 1), [verdict_on("att-thr-1", "ack", None, "")]);
}

fn reminder_of(thread: &str, when: &str) -> serde_json::Value {
    serde_json::json!({ "kind": "reminder", "thread_id": thread, "when": when })
}

/// Presses and releases `key`, since a button acts on the release.
fn press_key(cx: &mut gpui::VisualTestContext, key: &'static str) {
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.simulate_keystrokes(key);
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
}

/// Opens the menu of the current item `id`, and returns where its three entries are.
fn open_remind_menu(cx: &mut gpui::VisualTestContext, id: &str) -> [gpui::Bounds<gpui::Pixels>; 3] {
    let button = once_drawn(cx, &format!("remind-{id}")).center();
    cx.simulate_mouse_move(button, None, gpui::Modifiers::default());
    cx.simulate_click(button, gpui::Modifiers::default());
    ["in_an_hour", "tomorrow_morning", "when_something_changes"].map(|when| once_drawn(cx, &format!("remind-{when}")))
}

#[test]
fn the_reminder_menu_opens_under_its_button_and_the_keyboard_chooses_an_entry() {
    with_a_runtime_dir("inbox_remind_keyboard");
}

#[gpui::test]
fn inbox_remind_keyboard(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_remind_keyboard") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, three_notes());

    // Execute: down to the last entry and past it to the first, then up again to the last.
    let entries = open_remind_menu(cx, "thr-1");
    let [button, menu] = ["remind-thr-1", "remind-menu"].map(|id| once_drawn(cx, id));
    cx.simulate_keystrokes("down down down up d y");
    tick(cx);
    let while_open = board_changes(&daemon);
    press_key(cx, "enter");
    once_changed(cx, &daemon, 1);

    // Assert
    assert_eq!((menu.left(), menu.top()), (button.left(), button.bottom() + gpui::px(4.)));
    assert!(entries[0].bottom() <= entries[1].top() && entries[1].bottom() <= entries[2].top(), "{entries:?}");
    assert_eq!(while_open, Vec::<serde_json::Value>::new());
    assert_eq!(board_changes(&daemon), [reminder_of("thr-1", "when_something_changes")]);
    once(cx, "the engagement", |_| engagements(&daemon).contains(&"thr-1 ReminderSet".to_owned()).then_some(()));
}

#[test]
fn the_reminder_menu_closes_the_list_of_agents_and_takes_the_keys_from_it() {
    with_a_runtime_dir("inbox_remind_over_names");
}

#[gpui::test]
fn inbox_remind_over_names(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_remind_over_names") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_reply(cx);
    cx.simulate_input("@");
    once_drawn(cx, "inbox-names");

    // Execute
    open_remind_menu(cx, "thr-1");
    once_gone(cx, "inbox-names");
    cx.simulate_keystrokes("down");
    press_key(cx, "enter");

    // Assert
    assert_eq!(once_changed(cx, &daemon, 1), [reminder_of("thr-1", "tomorrow_morning")]);
}

#[test]
fn escape_a_second_press_and_a_press_elsewhere_close_the_reminder_menu_without_a_change() {
    with_a_runtime_dir("inbox_remind_closes");
}

#[gpui::test]
fn inbox_remind_closes(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_remind_closes") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, three_notes());
    let page = once_drawn(cx, "inbox-item").center();

    // Execute: Escape gives the keyboard back to the button, so Enter opens the menu again.
    open_remind_menu(cx, "thr-1");
    cx.simulate_keystrokes("escape");
    once_gone(cx, "remind-menu");
    press_key(cx, "enter");
    once_drawn(cx, "remind-menu");
    click(cx, "remind-thr-1");
    once_gone(cx, "remind-menu");
    open_remind_menu(cx, "thr-1");
    cx.simulate_mouse_move(page, None, gpui::Modifiers::default());
    cx.simulate_click(page, gpui::Modifiers::default());
    once_gone(cx, "remind-menu");
    let unchanged = board_changes(&daemon);
    cx.simulate_keystrokes("p");

    // Assert: the page has its keys back.
    assert_eq!(unchanged, Vec::<serde_json::Value>::new());
    once_drawn(cx, "pinned-thr-1");
}

#[test]
fn a_reminder_takes_its_item_out_of_the_list_and_the_count_and_undo_makes_it_the_current_item() {
    with_a_runtime_dir("inbox_remind_undo");
}

#[gpui::test]
fn inbox_remind_undo(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("inbox_remind_undo") {
        return;
    }
    // Setup
    let (view, daemon, cx) = open_inbox(cx, three_notes());
    once_counted(cx, "inbox", json!(3));

    // Execute and Assert: undone with the key, then with the button of the undo bar.
    open_remind_menu(cx, "thr-1");
    click(cx, "remind-tomorrow_morning");
    once_gone(cx, "row-thr-1");
    once_current(cx, "thr-2");
    once_drawn(cx, "reminder-thr-1");
    once_counted(cx, "inbox", json!(2));
    cx.simulate_keystrokes("z");
    once_current(cx, "thr-1");
    once_gone(cx, "reminders");
    once_counted(cx, "inbox", json!(3));

    wait_out_the_pause(cx);
    open_remind_menu(cx, "thr-1");
    click(cx, "remind-in_an_hour");
    once_current(cx, "thr-2");
    let due_at = daemon.answers().thread("thr-1").reminder.unwrap().due_at.unwrap();
    assert!(due_at.abs_diff(crate::model::now_ms() / 1000 + 3600) < 60, "{due_at}");
    let bar = once_undo_bar(&view, cx);
    let undo = gpui::point(bar.right() - gpui::px(34.), bar.top() + gpui::px(24.));
    cx.simulate_click(undo, gpui::Modifiers::default());
    once_current(cx, "thr-1");
    assert_eq!(
        board_changes(&daemon),
        [reminder_of("thr-1", "tomorrow_morning"), json!("undo 1"), reminder_of("thr-1", "in_an_hour"), json!("undo 1")]
    );
}

#[test]
fn show_now_ends_a_reminder_and_makes_its_item_current_and_an_ended_one_returns_by_itself() {
    with_a_runtime_dir("inbox_show_now");
}

#[gpui::test]
fn inbox_show_now(cx: &mut gpui::TestAppContext) {
    use egregore_client::Reminder;
    use serde_json::json;
    if !running_alone("inbox_show_now") {
        return;
    }
    // Setup: every item has a reminder that was set before the window opened.
    let mut threads = three_notes();
    for thread in &mut threads {
        thread.reminder = Some(Reminder { due_at: None });
    }
    let (_view, daemon, cx) = open_inbox(cx, threads);
    let empty = once_drawn(cx, "inbox-empty").size.height;
    once_counted(cx, "inbox", json!(null));

    // Execute
    daemon.answers().thread("thr-1").reminder = None;
    once_current(cx, "thr-1");
    wait_out_the_pause(cx);
    click(cx, "show-now-thr-3");
    once_current(cx, "thr-3");

    // Assert: the row that waits stands under the listed ones.
    let [last, section] = ["row-thr-3", "reminders"].map(|id| once_drawn(cx, id));
    assert!(empty > gpui::px(0.) && last.bottom() <= section.top(), "{last:?} {section:?}");
    assert!(drawn(cx, "reminder-thr-2").is_some());
    assert_eq!(board_changes(&daemon), [json!("remove_reminder thr-3")]);
}

#[test]
fn a_thread_about_a_pull_request_has_no_link_to_the_issue_with_its_number() {
    with_a_runtime_dir("inbox_shared_number");
}

#[gpui::test]
fn inbox_shared_number(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_shared_number") {
        return;
    }
    // Setup
    let about_7 = |id: &str, parent_kind| FakeThread { parent_ref: "acme/app#7".into(), parent_kind, ..note_thread(id) };
    let threads = vec![
        about_7("thr-issue", egregore_client::divining_capnp::ParentKind::Issue),
        about_7("thr-pull", egregore_client::divining_capnp::ParentKind::PullRequest),
    ];
    let daemon = inbox_daemon(threads);
    daemon.answers().issues = Some(vec![egregore_client::WorkIssue {
        id: "acme/app#7".into(),
        issue: "#7".into(),
        unique_key: false,
        url: Some("https://gitlab.example/acme/app/-/issues/7".into()),
        ..issue("Name the store")
    }]);

    // Execute: once the first thread has its link, the page knows the issue.
    let (_view, cx) = open_inbox_page(cx, "Inbox");
    once_drawn(cx, "from-thr-issue");
    click(cx, "row-title-thr-pull");
    once_current(cx, "thr-pull");

    // Assert
    assert!(drawn(cx, "from-thr-pull").is_none());
}

#[test]
fn a_reminder_that_a_change_ends_does_not_move_the_operator_to_its_item() {
    with_a_runtime_dir("inbox_reminder_changed");
}

#[gpui::test]
fn inbox_reminder_changed(cx: &mut gpui::TestAppContext) {
    if !running_alone("inbox_reminder_changed") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_inbox(cx, three_notes());
    open_remind_menu(cx, "thr-1");
    click(cx, "remind-when_something_changes");
    once_current(cx, "thr-2");
    once_drawn(cx, "reminder-thr-1");

    // Execute: the daemon ends the reminder during its undo time.
    {
        let mut answers = daemon.answers();
        answers.held.clear();
        answers.thread("thr-1").reminder = None;
    }
    once_drawn(cx, "row-thr-1");
    after_reads(cx, &daemon, 2);
    tick(cx);

    // Assert
    assert!(drawn(cx, "pin-thr-2").is_some());
}

/// Serves the items of the prototype of Home, the Inbox, and the issue page, and the activity of the archons in it, until
/// it is stopped, for a window started with the same `XDG_RUNTIME_DIR`, so that a screenshot can be compared with the
/// prototype's. The sessions show the terminal in `EGREGORE_SAMPLE_TERMINAL`.
/// The Metrics page gets the answers in the file that `EGREGORE_SAMPLE_METRICS` names, as `sample_metrics` reads it.
#[test]
#[ignore = "runs until it is stopped"]
fn serve_the_items_of_the_prototype() {
    let now = crate::model::now_ms() / 1000;
    let thread = |id: &str, issue: &str, minutes: u64, title: &str, body: &str, attachments: Vec<(&str, AttachmentPayload)>| {
        let mut thread = FakeThread::attaching(id, title, attachments);
        thread.body = body.into();
        thread.last_activity_at = now - minutes * 60;
        thread.parent_ref = if issue.is_empty() { String::new() } else { format!("acme/egregore{issue}") };
        thread
    };
    let workflow = |head: &str, matrix: &str| {
        let before = "jobs:\n  diff:\n";
        format!("{before}    name: Diff ({head})\n    runs-on: ubuntu-latest\n    strategy:\n      matrix:\n{matrix}")
    };
    let shards: String =
        (0..4).map(|shard| format!("          - {{ workspace: ui, shard: {shard}, shards: 4 }}\n")).collect();
    let change = FileChange {
        before: Some(workflow("${{ matrix.workspace }}", "        workspace: [egregore, ui]\n")),
        after: workflow(
            "${{ matrix.workspace }} ${{ matrix.shard }}",
            &format!("        include:\n          - {{ workspace: egregore, shard: 0, shards: 1 }}\n{shards}"),
        ),
    };
    let files = vec![RequestedFile {
        path: ".github/workflows/mutants-pr.yml".into(),
        reason: "Run the `ui/` mutation tests of a pull request on 4 runners and reuse compiled dependencies through \
                 sccache, then score all shards in one job. The floors and the 150-mutant budget stay the same."
            .into(),
        change: Some(change),
    }];
    let poll = |options: [&str; 2], recommendation: &str| AttachmentPayload::Poll {
        question: "Which one?".into(),
        why_now: String::new(),
        options: options.map(str::to_owned).into(),
        recommendation: recommendation.into(),
    };
    let mut spec = FakeThread::new("spec", "Spec: update oneironautics together with egregore");
    spec.last_activity_at = now - 70 * 60;
    if let AttachmentPayload::SpecDraft { repo, issue, .. } = &mut spec.attachments[0].payload {
        (*repo, *issue) = ("acme/egregore".into(), "#547".into());
    }
    let mut guarded = thread(
        "poll",
        "#528",
        180,
        "May an agent recreate a guarded file that main deleted?",
        "This only happens when main deletes a guarded file that `.agents/guardrails` lists by name.\n\nThe sandbox locks \
         a file by mounting over it. Once the file is gone, there is nothing left to mount over.",
        vec![("att-poll", poll(["Accept the gap", "Close the gap"], "Accept the gap"))],
    );
    guarded.author_role = dc::AuthorRole::Aeon;
    guarded.replies = vec!["considerations?".into()];
    let mut keep = thread(
        "keep",
        "",
        120,
        "Should the inbox keep resolved threads?",
        "Resolved threads stay in the database either way.",
        vec![("att-keep", poll(["Keep them", "Hide them"], ""))],
    );
    keep.author_role = dc::AuthorRole::Aeon;
    let mut fuzz =
        thread("fuzz", "", 185, "Fuzzing ran an hour on 15 targets and found nothing", "No crashes.", vec![]);
    fuzz.author_role = dc::AuthorRole::Archon;
    let mut reminded = thread("cache", "#531", 90, "Which cache should the window keep?", "", vec![("att-cache", note())]);
    reminded.reminder = Some(egregore_client::Reminder { due_at: Some(now + 3600) });
    let threads = vec![
        thread(
            "file",
            "#585",
            12,
            "Change mutants-pr.yml to run the window's mutation tests on 4 runners",
            "",
            vec![("att-file", AttachmentPayload::FileRequest { files, fingerprint: None })],
        ),
        guarded,
        spec,
        thread(
            "push",
            "#528",
            300,
            "The GitHub App cannot push workflow files",
            "The work is committed and the checks pass. Only the push is blocked.",
            vec![("att-push", note())],
        ),
        keep,
        fuzz,
        reminded,
    ];
    let daemon = inbox_daemon(threads);
    let spec_text = "# Update both programs\n\n`egregore update` works on a list of packages, for #547.\n\n## Build\n\n\
                     1. Run `cargo install` for each outdated package.\n2. If a build fails, stop there.\n\n\
                     | Part | Time |\n|---|---|\n| Build | 65 s |\n| Install | 0.3 s |\n\n```sh\negregore update\n```\n";
    {
        let mut answers = daemon.answers();
        answers.specs.insert("spec-1".into(), spec_text.into());
        answers.merged = merged(40);
        for merged in &mut answers.merged {
            merged.merged_at = now - (41 - merged.number) * 5400;
        }
        let mut held = held_pull_request();
        (held.key, held.title) = ("#595".into(), "Fix the low-severity bugs the audit confirmed".into());
        let size = Some(LinesChanged { added: 1791, removed: 616 });
        held.ask = OperatorAsk::HeldPullRequest { hold: PullRequestHold::ReviewTriage, size };
        held.issue = Some("acme/egregore#594".into());
        held.reasons = vec!["The diff has 2,407 changed lines, over `max_diff_lines` of 1,000.".into()];
        let mut vague = under_specified_issue();
        (vague.key, vague.title) = ("#544".into(), "Have agents run the mutation tests once before opening a pull request".into());
        vague.reasons = vec![
            "It does not say which mutation tests an agent runs.".into(),
            "**Open questions** lists two decisions with no answer.".into(),
        ];
        vague.issue = Some("acme/egregore#544".into());
        answers.for_operator = Some(vec![held, vague]);
        answers.issue_control.outside = [
            (433, "Load an Obsidian vault as the memory of a project"),
            (434, "Link the wiki pages of an Obsidian vault"),
            (612, "Show the reason of a cooldown in the queue"),
        ]
        .map(|(number, title)| egregore_client::IssueOutsideQueue {
            id: format!("acme/egregore#{number}"),
            project: "acme/egregore".into(),
            issue: format!("#{number}"),
            title: title.into(),
            is_removed: false,
        })
        .into();
        answers.items = items_of_the_prototype(now);
        answers.mention_names = mention_names();
        answers.answer_metrics = std::env::var_os("EGREGORE_SAMPLE_METRICS").map(|file| sample_metrics(file.as_ref()));
        answers.issues = Some(answers.items.iter().map(|item| item.issue.clone()).collect());
        answers.graphs = vec![blocking_graph()];
        answers.archons = archons_of_the_prototype(now);
    }
    loop {
        std::thread::park();
    }
}

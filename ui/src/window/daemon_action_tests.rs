/// Makes the calls its `calls` prop names, one after another, and shares what each one gave as `acted`. Shares what the
/// daemon holds as `waiting`.
const ACTION_PROBE: &str = r#"
    import { View, div } from "gpui-kit";
    import * as egregore from "egregore";
    import { props, setShared } from "herdr";
    export default class Probe extends View {
      render() {
        if (!this.asked) {
          this.asked = true;
          this.ask();
        }
        setShared("waiting", egregore.waitingAnswers());
        return div();
      }
      async ask() {
        const acted = [];
        for (const [name, ...args] of props().calls) {
          const call = egregore[name](...args);
          acted.push(await call.then((value) => ({ value }), (error) => ({ error: error.message })));
          setShared("acted", [...acted]);
        }
      }
    }"#;

fn open_action_probe(
    cx: &mut gpui::TestAppContext,
    calls: serde_json::Value,
) -> (gpui::Entity<super::AppWindow>, &mut gpui::VisualTestContext) {
    let content = serde_json::json!({ "mod": "action-probe", "props": { "calls": calls } });
    open_window(cx, "action-probe", ACTION_PROBE, serde_json::json!({ "id": "main", "type": "block", "content": content }))
}

/// Waits until the probe made `count` calls, and returns what each one gave.
fn acted(cx: &mut gpui::VisualTestContext, count: usize) -> Vec<serde_json::Value> {
    wait_for(cx, "each call to end", || {
        let acted = crate::mods::shared("acted")?;
        acted.as_array().filter(|acted| acted.len() == count).cloned()
    })
}

/// Returns the calls that changed the board, each `hold` with its action read back from JSON.
fn changes(daemon: &crate::daemon::fake::FakeDaemon) -> Vec<serde_json::Value> {
    let asked = daemon.answers().asked.clone();
    asked
        .iter()
        .filter_map(|asked| match asked.split_once(' ')? {
            ("hold", action) => Some(serde_json::from_str(action).unwrap()),
            ("undo" | "send_again", _) => Some(serde_json::json!(asked)),
            _ => None,
        })
        .collect()
}

#[test]
fn each_change_to_the_board_reaches_the_daemon_once_and_what_it_holds_is_read_back() {
    with_a_runtime_dir("mod_changes_board");
}

#[gpui::test]
fn mod_changes_board(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_changes_board") {
        return;
    }
    let daemon = daemon_with(&[("thr-1", "Add a dependency?")]);
    let (_view, cx) = open_action_probe(
        cx,
        json!([
            ["reply", "thr-1", "Yes", { "parent": "msg-1" }],
            ["answer", "att-1", { "verdict": "approve", "note": "go" }],
            ["answer", "att-2", { "verdict": "refuse" }],
            ["answer", "att-3", { "verdict": "choice", "choice": "Forks" }],
            ["answer", "att-4", { "verdict": "revise", "text": "# New" }],
            ["react", { "thread": "thr-1" }, "dismiss"],
            ["undo", "1"],
            ["sendAgain", "2"],
        ]),
    );

    let acted = acted(cx, 8);
    let waiting = until(cx, "waiting", "/answers/4/id", json!("6"));

    let ids: Vec<_> = ["1", "2", "3", "4", "5", "6"].iter().map(|id| json!({ "value": { "id": id } })).collect();
    assert_eq!(acted[..6], ids[..]);
    assert_eq!(acted[6..], [json!({ "value": null }), json!({ "value": { "id": "2" } })]);
    assert_eq!(
        changes(&daemon),
        [
            json!({ "kind": "reply", "thread_id": "thr-1", "parent_message_id": "msg-1", "body": "Yes" }),
            json!({ "kind": "verdict", "attachment_id": "att-1", "verdict": "approve", "choice": null, "note": "go" }),
            json!({ "kind": "verdict", "attachment_id": "att-2", "verdict": "refuse", "choice": null, "note": "" }),
            json!({ "kind": "verdict", "attachment_id": "att-3", "verdict": "choice", "choice": "Forks", "note": "" }),
            json!({ "kind": "revision", "attachment_id": "att-4", "body": "# New", "note": "" }),
            json!({ "kind": "reaction", "target": { "thread": "thr-1" }, "reaction": "dismiss" }),
            json!("undo 1"),
            json!("send_again 2"),
        ]
    );
    let answers = waiting["answers"].as_array().unwrap();
    let held: Vec<_> = answers.iter().map(|answer| (answer["action"].clone(), answer["state"].clone())).collect();
    assert_eq!(
        held,
        [("approve", "waiting"), ("refuse", "waiting"), ("choice", "waiting"), ("revise", "waiting"), ("dismiss", "applied")]
            .map(|(action, state)| (json!(action), json!(state)))
    );
    let undo_until = answers[0]["undo_until"].as_u64().unwrap();
    assert_eq!(
        answers[0],
        json!({
            "id": "2", "thread": "thr-1", "title": "Add a dependency?", "attachment": "att-1", "action": "approve",
            "choice": null, "text": "go", "state": "waiting", "reason": null, "undo_until": undo_until,
            "undo_ms": 8000,
        })
    );
}

#[test]
fn a_change_the_daemon_does_not_take_rejects_with_the_reason() {
    with_a_runtime_dir("mod_change_refused");
}

#[gpui::test]
fn mod_change_refused(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_change_refused") {
        return;
    }
    let daemon = daemon_with(&[("thr-1", "Add a dependency?")]);
    daemon.answers().refusal = Some("no thread thr-9".into());
    let (_view, cx) = open_action_probe(
        cx,
        json!([
            ["reply", "thr-9", "Yes"],
            ["undo", "9"],
            ["react", { "thread": "thr-1", "message": "msg-1" }, "dismiss"],
            ["answer", "att-1", { "verdict": "maybe" }],
        ]),
    );

    let errors: Vec<String> =
        acted(cx, 4).iter().map(|acted| acted["error"].as_str().unwrap().to_owned()).collect();

    assert!(errors[0].ends_with("no thread thr-9") && !errors[0].contains("Validation"), "{errors:?}");
    assert!(errors[1].ends_with("This can no longer be undone."), "{errors:?}");
    assert!(errors[2].contains("target: give one of `thread` and `message`"), "{errors:?}");
    assert!(errors[3].contains("answer: unknown variant `maybe`"), "{errors:?}");
    // Only what was well formed reached the daemon.
    assert_eq!(changes(&daemon).len(), 2);
}

#[test]
fn each_change_rejects_and_says_why_when_no_daemon_runs() {
    with_a_runtime_dir("mod_changes_no_daemon");
}

#[gpui::test]
fn mod_changes_no_daemon(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_changes_no_daemon") {
        return;
    }
    let (_view, cx) = open_action_probe(
        cx,
        json!([
            ["reply", "thr-1", "Yes"],
            ["answer", "att-1", { "verdict": "approve" }],
            ["react", { "message": "msg-1" }, "upvote"],
            ["undo", "1"],
            ["sendAgain", "1"],
        ]),
    );

    let acted = acted(cx, 5);
    let waiting = until(cx, "waiting", "/error", json!(NOT_RUNNING));

    for acted in &acted {
        assert!(acted["error"].as_str().unwrap().ends_with(NOT_RUNNING), "{acted}");
    }
    assert_eq!(waiting, json!({ "running": false, "error": NOT_RUNNING, "answers": [] }));
}

#[test]
fn a_change_from_a_space_on_another_machine_rejects_and_does_not_reach_the_daemon() {
    with_a_runtime_dir("remote_change_rejected");
}

#[gpui::test]
fn remote_change_rejected(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("remote_change_rejected") {
        return;
    }
    let daemon = daemon_with(&[("thr-1", "Add a dependency?")]);
    let layout = json!({ "id": "main", "type": "block", "content": { "tab": "active" } });
    let (view, cx) = open_window(cx, "action-probe", ACTION_PROBE, layout);

    show_a_pane_on_another_machine(&view, cx, "action-probe", json!({ "calls": [["reply", "thr-1", "Yes"]] }));
    let acted = acted(cx, 1);

    let away = "This space is on far, and the daemon can only be reached there.";
    assert!(acted[0]["error"].as_str().unwrap().ends_with(away), "{acted:?}");
    assert_eq!(changes(&daemon), Vec::<serde_json::Value>::new());
}

#[test]
fn the_undo_bar_stays_inside_the_window_and_its_button_takes_the_answer_back() {
    with_a_runtime_dir("undo_bar_takes_back");
}

#[gpui::test]
fn undo_bar_takes_back(cx: &mut gpui::TestAppContext) {
    use egregore_client::{HeldAction, HeldState};
    use gpui::{point, px};
    use serde_json::json;
    if !running_alone("undo_bar_takes_back") {
        return;
    }
    // Setup: a title longer than the window is wide.
    let daemon = daemon_with(&[("thr-1", &"Add a dependency? ".repeat(20))]);
    let approve = r#"{"kind":"verdict","attachment_id":"att-1","verdict":"approve","choice":null,"note":""}"#;
    let action = HeldAction::from_json(approve).unwrap();
    daemon.answers().held.push(crate::daemon::fake::FakeHeld { id: 1, action, state: HeldState::Waiting, reason: String::new() });
    let layout = json!({ "id": "root", "type": "row", "titlebar": "none",
        "children": [ { "id": "main", "type": "block", "content": { "mod": "blank" } } ],
        "floating": [ { "id": "undo", "content": { "mod": "undo" }, "edge": "bottom", "frame": "none" } ] });
    let (view, cx) = open_window(cx, "blank", &fixed_size_mod(10, 10), layout);
    cx.simulate_resize(gpui::size(px(800.), px(500.)));
    let drawn = view.update(cx, |this, _| this.bounds.clone());
    let block = || {
        let drawn = drawn.borrow();
        let block = drawn.get("float:undo")?;
        Some([block.origin.x, block.origin.y, block.size.width, block.size.height].map(f32::from))
    };
    // 52 px of bar with 10 px under it, which the float holds 12 px above the edge.
    let [x, y, width, height] = wait_for(cx, "the bar", || block().filter(|found| found[3] == 62.));

    // Execute
    let button = point(px(x + width - 4. - 10. - 20.), px(y + 9. + 15.));
    cx.simulate_click(button, gpui::Modifiers::default());

    // Assert
    wait_for(cx, "the bar to go", || block().filter(|found| found[3] == 0.));
    assert_eq!(changes(&daemon), [json!("undo 1")]);
    // 12 px in from the bottom, and no wider than the window less 12 px on each side.
    assert_eq!((x, width, y + height), (12., 800. - 24., 500. - 12.));
}

#[test]
fn an_answer_goes_out_although_the_copy_that_sent_it_closes_at_once() {
    with_a_runtime_dir("closing_copy_answers");
}

#[gpui::test]
fn closing_copy_answers(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("closing_copy_answers") {
        return;
    }
    // Setup: a link handler's copy lives only as long as its one call.
    let daemon = daemon_with(&[("thr-1", "Add a dependency?")]);
    let (view, cx) = open_window(cx, "blank", &fixed_size_mod(10, 10), json!({ "id": "main", "type": "block" }));
    let link = "import { reply } from 'egregore';\n\
                export function handleLink() { reply('thr-1', 'Yes'); return true; }";

    // Execute
    view.update_in(cx, |this, window, cx| {
        std::fs::write(this.folders["blank"].dir.join("link.js"), link).unwrap();
        let click = crate::links::Click { handlers: vec![("blank".into(), json!("thr-1"))], native: None };
        this.handle_link("main", "t1", &click, window, cx);
    });

    // Assert
    wait_for(cx, "the reply", || (!changes(&daemon).is_empty()).then_some(()));
    assert_eq!(
        changes(&daemon),
        [json!({ "kind": "reply", "thread_id": "thr-1", "parent_message_id": null, "body": "Yes" })]
    );
}

#[test]
fn each_change_to_the_board_rejects_in_a_check_and_does_not_reach_the_daemon() {
    with_a_runtime_dir("check_change_rejected");
}

#[gpui::test]
fn check_change_rejected(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("check_change_rejected") {
        return;
    }
    // Setup: as `egregore-ui check` starts, before any mod loads.
    let daemon = daemon_with(&[("thr-1", "Add a dependency?")]);
    crate::mods::install_check_policy();

    // Execute
    let (_view, cx) = open_action_probe(
        cx,
        json!([
            ["reply", "thr-1", "Yes"],
            ["answer", "att-1", { "verdict": "approve" }],
            ["react", { "thread": "thr-1" }, "dismiss"],
            ["undo", "1"],
            ["sendAgain", "1"],
        ]),
    );
    let acted = acted(cx, 5);

    // Assert
    for acted in &acted {
        assert!(acted["error"].as_str().unwrap().ends_with("A check does not answer the board."), "{acted}");
    }
    assert_eq!(changes(&daemon), Vec::<serde_json::Value>::new());
}

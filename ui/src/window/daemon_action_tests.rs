/// Makes the calls its `calls` prop names, one after another, and shares what each one gave as `acted`. Shares what the
/// daemon holds as `waiting`, its state as `daemon`, its archons as `archons`, its changes of issues as `issues`, and
/// those of held pull requests as `pull_requests`. As the `toast` of a layout, it shares the notice as `notice`.
const ACTION_PROBE: &str = r#"
    import { View, div } from "gpui-kit";
    import * as egregore from "egregore";
    import { props, setShared } from "herdr";
    export default class Probe extends View {
      render() {
        // The copy that a layout shows a notice with.
        if (props().title) {
          setShared("notice", props());
          return div();
        }
        if (!this.asked) {
          this.asked = true;
          this.ask();
        }
        setShared("waiting", egregore.waitingAnswers());
        setShared("daemon", egregore.daemon());
        setShared("archons", egregore.archons());
        setShared("issues", egregore.issueChanges());
        setShared("pull_requests", egregore.pullRequestChanges());
        return div();
      }
      async ask() {
        const acted = [];
        for (const [name, ...args] of props().calls) {
          // A bad argument throws at once, and this makes a rejection of it.
          const call = (async () => egregore[name](...args))();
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

/// Returns the calls that changed the board or the daemon, each `hold` with its action read back from JSON.
fn changes(daemon: &crate::daemon::fake::FakeDaemon) -> Vec<serde_json::Value> {
    let asked = daemon.answers().asked.clone();
    asked
        .iter()
        .filter_map(|asked| match asked.split_once(' ')? {
            ("hold", action) => Some(serde_json::from_str(action).unwrap()),
            (
                "undo" | "send_again" | "change_polling" | "undo_polling" | "remove_reaction" | "remove_reminder" | "engage"
                | "wake_archon" | "open_terminal" | "message_archon"
                | "start_issue" | "change_issue" | "bring_back_removed" | "undo_issue_change" | "send_issue_change_again"
                | "approve_pull_request" | "send_back_pull_request" | "undo_pull_request_change" | "send_pull_request_change_again"
                | "dismiss_mail" | "undo_archon_change" | "react_to_work" | "undo_work_reaction" | "remove_work_reaction",
                _,
            ) => Some(serde_json::json!(asked)),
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
            "undo_ms": 3_600_000,
        })
    );
}

/// Returns the archon `triage` of a daemon, asleep with one message of the aeon and one wake.
fn sleeping_archon() -> egregore_client::ArchonActivity {
    use egregore_client::{ArchonActivity, ArchonMail, ArchonState, ArchonWake, BatchOutcome, PeerRole, TriggerKind};
    let mail = ArchonMail {
        id: "item-1".into(),
        title: "Read #7".into(),
        body: "It is about you.".into(),
        from_role: Some(PeerRole::Aeon),
        from_id: Some("aeon".into()),
        source: "peer".into(),
        arrived_at: 100,
    };
    let wake = ArchonWake { fired_at: 90, trigger: TriggerKind::Schedule, outcome: BatchOutcome::RateLimited, tokens: 12 };
    ArchonActivity {
        name: "triage".into(),
        state: ArchonState::Sleeping,
        next_wake_at: Some(200),
        mail: vec![mail],
        wakes: vec![wake],
    }
}

#[test]
fn an_archon_is_woken_messaged_and_undone_and_what_it_does_is_read_back() {
    with_a_runtime_dir("mod_changes_archon");
}

#[gpui::test]
fn mod_changes_archon(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_changes_archon") {
        return;
    }
    // Setup
    let daemon = daemon_with(&[]);
    daemon.answers().archons = vec![sleeping_archon()];
    daemon.answers().terminals.insert("triage".into(), "t9".into());

    // Execute
    let (_view, cx) = open_action_probe(
        cx,
        json!([
            ["openArchonTerminal", "triage"],
            ["openArchonTerminal", "scribe"],
            ["wakeArchon", "triage"],
            ["wakeArchon", "triage"],
            ["messageArchon", "triage", "Look at #7"],
            ["dismissMail", "triage", "item-1"],
            ["undo", "archon-2"],
        ]),
    );
    let acted = acted(cx, 7);
    let read = until(cx, "archons", "/changes/1/id", json!("archon-3"));

    // Assert
    assert_eq!(acted[..2], [json!({ "value": "t9" }), json!({ "error": "`egregore.openArchonTerminal`: The config has no such archon." })]);
    assert_eq!(acted[2..], ["archon-1", "", "archon-2", "archon-3", ""].map(|id| json!({ "value": if id.is_empty() { json!(null) } else { json!(id) } })));
    assert_eq!(
        changes(&daemon),
        ["open_terminal triage", "open_terminal scribe", "wake_archon triage", "wake_archon triage", "message_archon triage Look at #7", "dismiss_mail triage item-1", "undo_archon_change 2"]
    );
    let kinds: Vec<_> = read["changes"].as_array().unwrap().iter().map(|change| [&change["kind"], &change["archon"], &change["undo_ms"]]).collect();
    assert_eq!(kinds, [[&json!("wake"), &json!("triage"), &json!(3_600_000)], [&json!("dismiss"), &json!("triage"), &json!(3_600_000)]]);
    assert_eq!(
        read["archons"],
        json!([{
            "name": "triage", "state": "sleeping", "next_wake_at": 200_000,
            "mail": [{
                "id": "item-1", "title": "Read #7", "body": "It is about you.", "from_role": "aeon", "from": "aeon",
                "source": "peer", "arrived_at": 100_000,
            }],
            "wakes": [{ "fired_at": 90_000, "trigger": "schedule", "outcome": "rate_limited", "tokens": 12 }],
        }])
    );
}

#[test]
fn a_pin_is_added_and_removed_and_each_engagement_names_its_thread_and_the_current_time() {
    with_a_runtime_dir("mod_pins_and_engages");
}

#[gpui::test]
fn mod_pins_and_engages(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_pins_and_engages") {
        return;
    }
    // Setup: a resolved thread is not in the feed.
    let daemon = daemon_with(&[("thr-1", "Add a dependency?"), ("thr-2", "Done")]);
    daemon.answers().thread("thr-2").answer("go");
    let started = crate::model::now_ms() / 1000;

    // Execute
    let (_view, cx) = open_action_probe(
        cx,
        json!([
            ["react", { "thread": "thr-1" }, "pin"],
            ["removeReaction", "thr-1", "pin"],
            ["recordEngagement", [
                { "thread": "thr-1", "kind": "thread_opened" }, { "thread": "thr-2", "kind": "reply_sent" },
            ]],
            ["recordEngagement", [{ "thread": "thr-1", "kind": "stared_at" }]],
        ]),
    );
    let acted = acted(cx, 4);

    // Assert
    assert_eq!(acted[1..3], [json!({ "value": null }), json!({ "value": null })]);
    assert!(acted[3]["error"].as_str().unwrap().contains("stared_at"), "{acted:?}");
    assert_eq!(
        changes(&daemon)[1..],
        ["remove_reaction thr-1 Pin", "engage thr-1 ThreadOpened", "engage thr-2 ReplySent"]
    );
    let (engaged_at, ended) = (daemon.answers().engaged_at.clone(), crate::model::now_ms() / 1000);
    assert!(engaged_at.iter().all(|at| (started..=ended).contains(at)), "{started} {engaged_at:?} {ended}");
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
            ["setDaemon", "running"],
            ["undo", "daemon-9"],
            ["undo", "work-9"],
            ["reactToWork", { "id": "issue:acme/app#4", "revision": "1" }, "upvote"],
            ["pause", "acme/app#4"],
            ["start", "acme/app#4", { "skip": ["review"] }],
        ]),
    );

    let errors: Vec<String> =
        acted(cx, 10).iter().map(|acted| acted["error"].as_str().unwrap().to_owned()).collect();

    assert!(errors[0].ends_with("no thread thr-9") && !errors[0].contains("Validation"), "{errors:?}");
    assert!(errors[1].ends_with("This can no longer be undone."), "{errors:?}");
    assert!(errors[2].contains("target: give one of `thread` and `message`"), "{errors:?}");
    assert!(errors[3].contains("answer: unknown variant `maybe`"), "{errors:?}");
    assert!(errors[4].contains("give `polling`, `paused`, or `stopped`, not `running`"), "{errors:?}");
    assert!(errors[5].ends_with("This can no longer be undone."), "{errors:?}");
    assert!(errors[6].ends_with("This can no longer be undone."), "{errors:?}");
    assert!(errors[7].contains("give `pin` or `dismiss`, not `upvote`"), "{errors:?}");
    assert!(errors[8].ends_with("no thread thr-9"), "{errors:?}");
    assert!(errors[9].contains("options: unknown variant `review`"), "{errors:?}");
    // Only what was well formed reached the daemon.
    assert_eq!(changes(&daemon).len(), 5);
}

/// Returns a queued issue of `acme/app` that the daemon takes every first action on.
fn listed_issue(id: &str) -> egregore_client::WorkItem {
    use egregore_client::IssueActionKind::{Hold, Pause, RemoveFromQueue, Start};
    let (_, issue_key) = id.split_at(id.find('#').unwrap());
    let actions = vec![Start, Pause, Hold, RemoveFromQueue];
    crate::daemon::fake::bare_item(egregore_client::WorkIssue {
        id: id.into(),
        issue: issue_key.into(),
        step: egregore_client::Step::Queued,
        conditions: Vec::new(),
        actions,
        ..issue(&format!("Issue {issue_key}"))
    })
}

#[test]
fn a_mod_starts_pauses_holds_and_queues_issues_and_reads_what_it_can_undo() {
    with_a_runtime_dir("mod_changes_issues");
}

#[gpui::test]
fn mod_changes_issues(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_changes_issues") {
        return;
    }
    // Setup
    let daemon = daemon_with(&[]);
    serve_queue(&daemon, vec![listed_issue("acme/app#4"), listed_issue("acme/app#5")]);
    let outside = |id: &str, is_removed| egregore_client::IssueOutsideQueue {
        id: format!("acme/app#{id}"),
        project: "acme/app".into(),
        issue: format!("#{id}"),
        title: format!("Issue {id}"),
        is_removed,
    };
    daemon.answers().issue_control.outside = vec![outside("7", false), outside("8", true)];

    // Execute
    let (_view, cx) = open_action_probe(
        cx,
        json!([
            ["issuesOutsideQueue", "issue 7"],
            ["start", "acme/app#4", { "skip": ["slots", "triage"] }],
            ["pause", "acme/app#4"],
            ["resume", "acme/app#4"],
            ["hold", "acme/app#4"],
            ["release", "acme/app#4"],
            ["addToQueue", "acme/app#7"],
            ["bringBackRemoved", "acme/app"],
            ["removeFromQueue", "acme/app#5"],
            ["undo", "issue-8"],
            ["start", "acme/app#4"],
        ]),
    );
    let acted = acted(cx, 11);
    let read = until(cx, "issues", "/changes/2/id", json!("issue-9"));

    // Assert
    let found = json!([{ "id": "acme/app#7", "project": "acme/app", "issue": "#7", "title": "Issue 7", "is_removed": false }]);
    let id = |id: u32| json!({ "value": format!("issue-{id}") });
    let expected = [json!({ "value": found }), id(1), id(2), id(3), id(4), id(5), id(6), json!({ "value": ["issue-7"] }), id(8), json!({ "value": null }), id(9)];
    assert_eq!(acted, expected);
    assert_eq!(
        changes(&daemon),
        [
            "start_issue acme/app#4 triage slots",
            "change_issue Pause acme/app#4",
            "change_issue Resume acme/app#4",
            "change_issue Hold acme/app#4",
            "change_issue Release acme/app#4",
            "change_issue AddToQueue acme/app#7",
            "bring_back_removed acme/app",
            "change_issue RemoveFromQueue acme/app#5",
            "undo_issue_change 8",
            "start_issue acme/app#4",
        ]
    );
    let changes = read["changes"].as_array().unwrap();
    let shown: Vec<_> = changes.iter().map(|change| (change["work"].clone(), change["action"].clone(), change["state"].clone())).collect();
    let expected = [("#7", "addToQueue", "applied"), ("#8", "bringBackRemoved", "applied"), ("#4", "start", "waiting")]
        .map(|(issue, action, state)| (json!(format!("acme/app{issue}")), json!(action), json!(state)));
    assert_eq!(shown, expected);
}

#[test]
fn a_reminder_is_set_read_back_and_removed_and_an_unknown_time_is_refused() {
    with_a_runtime_dir("mod_reminds");
}

#[gpui::test]
fn mod_reminds(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_reminds") {
        return;
    }
    // Setup
    let daemon = daemon_with(&[("thr-1", "Add a dependency?"), ("thr-2", "Forks?")]);

    // Execute
    let (_view, cx) = open_action_probe(
        cx,
        json!([
            ["remind", "thr-1", "tomorrow_morning"],
            ["remind", "thr-2", "when_something_changes"],
            ["removeReminder", "thr-1"],
            ["remind", "thr-1", "next_week"],
        ]),
    );
    let acted = acted(cx, 4);
    let waiting = until(cx, "waiting", "/answers/0/id", json!("2"));

    // Assert
    assert_eq!(acted[..3], [json!({ "value": { "id": "1" } }), json!({ "value": { "id": "2" } }), json!({ "value": null })]);
    assert!(acted[3]["error"].as_str().unwrap().contains("next_week"), "{acted:?}");
    let reminder = |thread: &str, when: &str| json!({ "kind": "reminder", "thread_id": thread, "when": when });
    assert_eq!(
        changes(&daemon),
        [
            reminder("thr-1", "tomorrow_morning"),
            reminder("thr-2", "when_something_changes"),
            json!("remove_reminder thr-1"),
        ]
    );
    let held = &waiting["answers"][0];
    assert_eq!(
        [&held["thread"], &held["action"], &held["choice"], &held["state"]],
        [&json!("thr-2"), &json!("reminder"), &json!("when_something_changes"), &json!("applied")]
    );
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
            ["removeReaction", "thr-1", "pin"],
            ["remind", "thr-1", "in_an_hour"],
            ["removeReminder", "thr-1"],
            ["recordEngagement", [{ "thread": "thr-1", "kind": "thread_opened" }]],
            ["setDaemon", "paused"],
            ["undo", "daemon-1"],
            ["wakeArchon", "triage"],
            ["messageArchon", "triage", "Hello"],
            ["dismissMail", "triage", "item-1"],
            ["undo", "archon-1"],
            ["reactToWork", { "id": "issue:acme/app#4", "revision": "1" }, "pin"],
            ["removeWorkReaction", "issue:acme/app#4", "pin"],
            ["undo", "work-1"],
            ["start", "acme/app#4"],
            ["pause", "acme/app#4"],
            ["resume", "acme/app#4"],
            ["hold", "acme/app#4"],
            ["release", "acme/app#4"],
            ["addToQueue", "acme/app#4"],
            ["removeFromQueue", "acme/app#4"],
            ["bringBackRemoved", "acme/app"],
            ["undo", "issue-1"],
            ["sendAgain", "issue-1"],
            ["approvePullRequest", { "id": "pr-12", "revision": "1" }],
            ["sendBackPullRequest", { "id": "pr-12", "revision": "1" }],
            ["undo", "pull-request-1"],
            ["sendAgain", "pull-request-1"],
            ["issuesOutsideQueue", ""],
        ]),
    );

    let acted = acted(cx, 33);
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

    show_a_pane_on_another_machine(&view, cx, "action-probe", json!({ "calls": [
        ["reply", "thr-1", "Yes"],
        ["removeReaction", "thr-1", "pin"],
        ["remind", "thr-1", "in_an_hour"],
        ["removeReminder", "thr-1"],
        ["recordEngagement", [{ "thread": "thr-1", "kind": "thread_opened" }]],
        ["setDaemon", "stopped"],
        ["wakeArchon", "triage"],
        ["messageArchon", "triage", "Hello"],
        ["dismissMail", "triage", "item-1"],
        ["reactToWork", { "id": "issue:acme/app#4", "revision": "1" }, "pin"],
        ["removeWorkReaction", "issue:acme/app#4", "pin"],
        ["queryMetrics", "SELECT 1"],
        ["start", "acme/app#4"],
        ["pause", "acme/app#4"],
        ["resume", "acme/app#4"],
        ["hold", "acme/app#4"],
        ["release", "acme/app#4"],
        ["addToQueue", "acme/app#4"],
        ["removeFromQueue", "acme/app#4"],
        ["bringBackRemoved", "acme/app"],
        ["approvePullRequest", { "id": "pr-12", "revision": "1" }],
        ["sendBackPullRequest", { "id": "pr-12", "revision": "1" }],
        ["issuesOutsideQueue", ""],
        ["pickupChoices", "acme/app"],
        ["countPassingPickup", "acme/app", { "labels": ["agent"] }],
    ] }));
    let acted = acted(cx, 25);

    let away = "This space is on far, and the daemon can only be reached there.";
    assert!(acted.iter().all(|acted| acted["error"].as_str().unwrap().ends_with(away)), "{acted:?}");
    assert_eq!(changes(&daemon), Vec::<serde_json::Value>::new());
    assert_eq!(metrics_queries(&daemon), Vec::<String>::new());
    assert_eq!(pickup_questions(&daemon), Vec::<String>::new());
}

#[test]
fn the_undo_bar_stays_inside_the_window_and_its_button_takes_the_answer_back() {
    with_a_runtime_dir("undo_bar_takes_back");
}

#[gpui::test]
fn undo_bar_takes_back(cx: &mut gpui::TestAppContext) {
    use egregore_client::HeldAction;
    use gpui::{point, px};
    use serde_json::json;
    if !running_alone("undo_bar_takes_back") {
        return;
    }
    // Setup: a title longer than the window is wide.
    let daemon = daemon_with(&[("thr-1", &"Add a dependency? ".repeat(20))]);
    let approve = r#"{"kind":"verdict","attachment_id":"att-1","verdict":"approve","choice":null,"note":""}"#;
    let action = HeldAction::from_json(approve).unwrap();
    daemon.answers().held.push(crate::daemon::fake::FakeHeld::waiting(1, action));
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
fn a_click_on_the_undo_bar_counts_when_the_window_reads_the_daemon_before_the_button_is_released() {
    with_a_runtime_dir("undo_bar_click_over_a_read");
}

#[gpui::test]
fn undo_bar_click_over_a_read(cx: &mut gpui::TestAppContext) {
    use egregore_client::HeldAction;
    use gpui::{Modifiers, MouseButton, point, px};
    use serde_json::json;
    if !running_alone("undo_bar_click_over_a_read") {
        return;
    }
    // Setup
    let daemon = daemon_with(&[("thr-1", "Forks?")]);
    let approve = r#"{"kind":"verdict","attachment_id":"att-1","verdict":"approve","choice":null,"note":""}"#;
    daemon.answers().held.push(crate::daemon::fake::FakeHeld::waiting(1, HeldAction::from_json(approve).unwrap()));
    let layout = json!({ "id": "root", "type": "row", "titlebar": "none",
        "children": [probe_block(json!({ "quiet": "inbox" }))],
        "floating": [ { "id": "undo", "content": { "mod": "undo" }, "edge": "bottom", "frame": "none" } ] });
    let (view, cx) = open_probe(cx, layout);
    cx.simulate_resize(gpui::size(px(800.), px(500.)));
    let drawn = view.update(cx, |this, _| this.bounds.clone());
    let bar = || drawn.borrow().get("float:undo").copied();
    let shown = wait_for(cx, "the bar", || bar().filter(|bar| bar.size.height == px(62.)));
    let button = point(shown.right() - px(34.), shown.top() + px(24.));

    // Execute
    cx.simulate_mouse_down(button, MouseButton::Left, Modifiers::default());
    after_reads(cx, &daemon, 1);
    cx.run_until_parked();
    cx.simulate_mouse_up(button, MouseButton::Left, Modifiers::default());

    // Assert
    wait_for(cx, "the bar to go", || bar().filter(|bar| bar.size.height == px(0.)));
    assert_eq!(changes(&daemon), [json!("undo 1")]);
}

#[test]
fn the_undo_bar_stands_clear_of_what_a_shown_pane_keeps_free() {
    with_a_runtime_dir("undo_bar_clearance");
}

#[gpui::test]
fn undo_bar_clearance(cx: &mut gpui::TestAppContext) {
    use egregore_client::HeldAction;
    use gpui::{Bounds, Pixels, point, px, size};
    use serde_json::json;
    if !running_alone("undo_bar_clearance") {
        return;
    }
    // Setup: a sidebar beside the tab, so that the pane is not the whole window. A copy outside a pane keeps nothing free.
    let daemon = daemon_with(&[("thr-1", "Forks?")]);
    let approve = r#"{"kind":"verdict","attachment_id":"att-1","verdict":"approve","choice":null,"note":""}"#;
    daemon.answers().held.push(crate::daemon::fake::FakeHeld::waiting(1, HeldAction::from_json(approve).unwrap()));
    let clearing = r#"
        import { View, div } from "gpui-kit";
        import { setFloatClearance } from "egregore";
        export default class Clearing extends View {
          init() { setFloatClearance({ right: 200, bottom: 60 }); }
          render() { return div(); }
        }"#;
    let layout = json!({ "id": "root", "type": "row", "titlebar": "none",
        "children": [
            { "id": "side", "type": "block", "size": { "px": 100 }, "content": { "mod": "clearing" } },
            { "id": "main", "type": "block", "content": { "tab": "active" } },
        ],
        "floating": [ { "id": "undo", "content": { "mod": "undo" }, "edge": "bottom", "frame": "none" } ] });
    let (view, cx) = open_window(cx, "clearing", clearing, layout);
    cx.simulate_resize(size(px(1000.), px(600.)));
    view.update_in(cx, |this, window, cx| {
        this.model.add_space("s1", "one", "", super::Tab::new("a", "a", "pa", "t1"));
        this.sync(window, cx);
    });
    let drawn = view.update(cx, |this, _| this.bounds.clone());
    let bar = || drawn.borrow().get("float:undo").copied().filter(|bar| bar.size.height == px(62.));
    let place = |bar: Bounds<Pixels>| point(f32::from(bar.center().x), f32::from(bar.bottom()));
    let bar_at = |cx: &mut gpui::VisualTestContext, x: f32, bottom: f32| {
        wait_for(cx, &format!("the bar at {x}, {bottom}"), || bar().filter(|bar| place(*bar) == point(x, bottom)))
    };

    // Execute and Assert: over the whole window without the pane.
    bar_at(cx, 500., 588.);
    view.update_in(cx, |this, window, cx| {
        let content = super::Content::Mod { name: "clearing".into(), props: json!({}) };
        this.model.add_space("s2", "two", "", super::Tab::with_pane("b", "", super::Node::block("pb", content)));
        this.sync(window, cx);
    });
    bar_at(cx, 450., 528.);
    cx.simulate_resize(size(px(900.), px(500.)));
    bar_at(cx, 400., 428.);
    script(&view, cx, "space.select", json!({ "id": "s1" }));
    bar_at(cx, 450., 488.);
}

/// With the prop `box`, draws a small box to float. Without it, gives `setFloatClearance` each command it gets, as JSON.
const CLEARANCE_PROBE: &str = r#"
    import { View, div } from "gpui-kit";
    import { setFloatClearance } from "egregore";
    import { nextCommand, props, setShared } from "herdr";
    export default class Probe extends View {
      init(_props, cx) {
        if (!props()?.box) cx.spawn(async () => {
          for (;;) {
            const clearance = JSON.parse(await nextCommand());
            try { setFloatClearance(clearance); } catch (error) { setShared("refused", error.message); }
          }
        });
      }
      render() { return props()?.box ? div().w(40).h(20) : div(); }
    }"#;

/// Opens a window of 1000 x 600 px with a sidebar of 100 px. Beside it stand a pane that takes clearances, and over the
/// pane the floats `low` and `framed` at the bottom and `high` at the top.
fn open_clearance_probe(
    cx: &mut gpui::TestAppContext,
) -> (gpui::Entity<super::AppWindow>, &mut gpui::VisualTestContext) {
    use serde_json::json;
    let drawn_box = json!({ "mod": "clearance-probe", "props": { "box": true } });
    let float = |id: &str, edge: &str, frame: &str| {
        json!({ "id": id, "content": drawn_box, "edge": edge, "frame": frame })
    };
    let floats = [float("low", "bottom", "none"), float("framed", "bottom", "drawn"), float("high", "top", "none")];
    let layout = json!({ "id": "root", "type": "row", "titlebar": "none", "children": [
        { "id": "side", "type": "block", "size": { "px": 100 }, "content": drawn_box },
        { "id": "work", "type": "row", "floating": floats, "children": [
            { "id": "main", "type": "block", "content": { "tab": "active" } },
        ] },
    ] });
    let (view, cx) = open_window(cx, "clearance-probe", CLEARANCE_PROBE, layout);
    cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(600.)));
    view.update_in(cx, |this, window, cx| {
        let content = super::Content::Mod { name: "clearance-probe".into(), props: json!({}) };
        this.model.add_space("s1", "one", "", super::Tab::with_pane("a", "", super::Node::block("pa", content)));
        this.sync(window, cx);
    });
    let drawn = view.update(cx, |this, _| this.bounds.clone());
    wait_for(cx, "the floats", || {
        ["low", "framed", "high"].iter().all(|id| drawn.borrow().contains_key(&format!("float:{id}"))).then_some(())
    });
    draw_until_still(cx);
    (view, cx)
}

/// Draws the frames that the window asks for, and fails if it keeps asking while nothing moves.
fn draw_until_still(cx: &mut gpui::VisualTestContext) {
    for _ in 0..20 {
        cx.run_until_parked();
        if cx.update(|window, cx| window.simulate_next_frame(cx)) == 0 {
            return;
        }
    }
    panic!("the window keeps asking for frames");
}

/// Has the pane give `setFloatClearance` this value, and returns why it was refused, if it was.
fn set_clearance(cx: &mut gpui::VisualTestContext, clearance: serde_json::Value) -> Option<serde_json::Value> {
    crate::mods::set_shared("refused".into(), serde_json::Value::Null);
    assert!(crate::mods::send_command("clearance-probe", &clearance.to_string()));
    draw_until_still(cx);
    crate::mods::shared("refused").filter(|refused| !refused.is_null())
}

/// Returns the center, top, and bottom of a float, in px.
fn float_place(view: &gpui::Entity<super::AppWindow>, cx: &mut gpui::VisualTestContext, id: &str) -> [f32; 3] {
    let bounds = view.update(cx, |this, _| this.bounds.borrow()[&format!("float:{id}")]);
    [bounds.center().x, bounds.top(), bounds.bottom()].map(f32::from)
}

#[test]
fn a_clearance_moves_only_the_frameless_floats_at_the_bottom_and_a_negative_one_is_refused() {
    in_own_process("clearance_moves_floats");
}

#[gpui::test]
fn clearance_moves_floats(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("clearance_moves_floats") {
        return;
    }
    // Setup
    let (view, cx) = open_clearance_probe(cx);
    let others = ["framed", "high"].map(|id| float_place(&view, cx, id));
    let whole = float_place(&view, cx, "low");

    // Execute
    let taken = set_clearance(cx, json!({ "right": 200, "bottom": 60 }));
    let cleared = float_place(&view, cx, "low");
    let others_after = ["framed", "high"].map(|id| float_place(&view, cx, id));
    let refused = [(-1, 0), (0, -1)].map(|(right, bottom)| {
        set_clearance(cx, json!({ "right": right, "bottom": bottom })).is_some()
    });
    let after_refusals = float_place(&view, cx, "low");
    let none_kept_free = set_clearance(cx, json!({ "right": 0, "bottom": 0 }));

    // Assert
    assert_eq!((taken, none_kept_free, refused), (None, None, [true, true]));
    assert_eq!((whole, cleared), ([550., 568., 588.], [450., 508., 528.]));
    assert_eq!((others_after, after_refusals), (others, cleared));
    assert_eq!(float_place(&view, cx, "low"), whole);
}

#[test]
fn a_float_follows_its_pane_after_a_resize_and_then_the_window_stops_drawing() {
    in_own_process("float_follows_resized_pane");
}

#[gpui::test]
fn float_follows_resized_pane(cx: &mut gpui::TestAppContext) {
    if !running_alone("float_follows_resized_pane") {
        return;
    }
    // Setup
    let (view, cx) = open_clearance_probe(cx);
    set_clearance(cx, serde_json::json!({ "right": 200, "bottom": 60 }));

    // Execute
    cx.simulate_resize(gpui::size(gpui::px(900.), gpui::px(500.)));
    draw_until_still(cx);

    // Assert
    assert_eq!(float_place(&view, cx, "low"), [400., 408., 428.]);
}

#[test]
fn a_pane_keeps_its_clearance_when_another_mod_is_saved() {
    in_own_process("clearance_outlasts_a_save");
}

#[gpui::test]
fn clearance_outlasts_a_save(cx: &mut gpui::TestAppContext) {
    if !running_alone("clearance_outlasts_a_save") {
        return;
    }
    // Setup
    let (view, cx) = open_clearance_probe(cx);
    set_clearance(cx, serde_json::json!({ "right": 200, "bottom": 60 }));
    let before = float_place(&view, cx, "low");
    let other = crate::mods::app_dir().join("mods/other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("mod.json"), r#"{ "place": "none" }"#).unwrap();
    std::fs::write(other.join("main.js"), fixed_size_mod(10, 10)).unwrap();

    // Execute
    view.update_in(cx, |this, window, cx| {
        this.files_changed(vec!["mods/other/main.js".into()], window, cx);
        cx.notify();
    });
    draw_until_still(cx);

    // Assert
    assert_eq!((before[0], float_place(&view, cx, "low")), (450., before));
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
            ["removeReaction", "thr-1", "pin"],
            ["remind", "thr-1", "in_an_hour"],
            ["removeReminder", "thr-1"],
            ["recordEngagement", [{ "thread": "thr-1", "kind": "thread_opened" }]],
            ["setDaemon", "paused"],
            ["undo", "daemon-1"],
            ["reactToWork", { "id": "issue:acme/app#4", "revision": "1" }, "pin"],
            ["removeWorkReaction", "issue:acme/app#4", "pin"],
            ["undo", "work-1"],
            ["start", "acme/app#4"],
            ["pause", "acme/app#4"],
            ["resume", "acme/app#4"],
            ["hold", "acme/app#4"],
            ["release", "acme/app#4"],
            ["addToQueue", "acme/app#4"],
            ["removeFromQueue", "acme/app#4"],
            ["bringBackRemoved", "acme/app"],
            ["approvePullRequest", { "id": "pr-12", "revision": "1" }],
            ["sendBackPullRequest", { "id": "pr-12", "revision": "1" }],
        ]),
    );
    let acted = acted(cx, 24);

    // Assert
    for acted in &acted {
        assert!(acted["error"].as_str().unwrap().ends_with("A check changes nothing in the daemon or on the board."), "{acted}");
    }
    assert_eq!(changes(&daemon), Vec::<serde_json::Value>::new());
}

#[test]
fn a_mod_outside_the_source_tree_plays_pauses_stops_and_undoes() {
    with_a_runtime_dir("mod_sets_daemon");
}

#[gpui::test]
fn mod_sets_daemon(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_sets_daemon") {
        return;
    }
    let daemon = daemon_with(&[]);
    let calls = json!([
        ["setDaemon", "paused"],
        ["setDaemon", "paused"],
        ["setDaemon", "stopped"],
        ["undo", "daemon-3"],
        ["setDaemon", "polling"],
    ]);
    let (_view, cx) = open_action_probe(cx, calls);

    let acted = acted(cx, 5);
    let state = until(cx, "daemon", "/change/id", json!("daemon-4"));

    let ids = [json!({ "id": "daemon-1" }), json!({ "id": null }), json!({ "id": "daemon-3" }), json!(null), json!({ "id": "daemon-4" })];
    assert_eq!(acted, ids.map(|value| json!({ "value": value })));
    assert_eq!(
        changes(&daemon),
        ["change_polling Paused", "change_polling Paused", "change_polling Stopped", "undo_polling 3", "change_polling Polling"]
    );
    let undo_until = state["change"]["undo_until"].as_u64().unwrap();
    let change = json!({ "id": "daemon-4", "from": "paused", "to": "polling", "undo_until": undo_until, "undo_ms": 3_600_000 });
    assert_eq!(
        state,
        json!({ "running": true, "error": null, "polling": "paused", "stopping": 0, "stopped": 0, "change": change })
    );
}

#[test]
fn play_shows_as_the_state_as_soon_as_its_undo_time_ends() {
    with_a_runtime_dir("mod_sees_play");
}

#[gpui::test]
fn mod_sees_play(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_sees_play") {
        return;
    }
    // Setup
    let daemon = daemon_with(&[]);
    daemon.answers().polling = egregore_client::DaemonPollingState::Paused;
    daemon.answers().polling_undo_ms = Some(1_000);

    // Execute
    let (_view, cx) = open_action_probe(cx, json!([["setDaemon", "polling"]]));
    let waiting = until(cx, "daemon", "/change/to", json!("polling"));
    let started = std::time::Instant::now();
    let played = until(cx, "daemon", "/polling", json!("polling"));

    // Assert: sooner than the 2 seconds between reads.
    assert!(started.elapsed() < std::time::Duration::from_millis(1_900), "{:?}", started.elapsed());
    assert_eq!((&waiting["polling"], &played["change"]), (&json!("paused"), &json!(null)));
}

/// Shows the shipped buttons beside a probe whose reply is on its way, and returns the center of Stop, Play,
/// and Pause.
fn open_daemon_buttons(
    cx: &mut gpui::TestAppContext,
) -> ([gpui::Point<gpui::Pixels>; 3], &mut gpui::VisualTestContext) {
    use gpui::{point, px};
    use serde_json::json;
    let layout = json!({ "id": "root", "type": "row", "titlebar": "none", "toast": "action-probe", "children": [
        { "id": "main", "type": "block", "content": { "mod": "action-probe", "props": { "calls": [["reply", "thr-1", "Yes"]] } } },
        { "id": "buttons", "type": "block", "size": { "px": 144 }, "content": { "mod": "daemon-buttons" } },
    ] });
    let (view, cx) = open_window(cx, "action-probe", ACTION_PROBE, layout);
    cx.simulate_resize(gpui::size(px(800.), px(500.)));
    let drawn = view.update(cx, |this, _| this.bounds.clone());
    let block = wait_for(cx, "the buttons", || drawn.borrow().get("buttons").copied().filter(|block| block.size.width == px(144.)));
    let center = |from_right: f32| point(block.right() - px(14. + 36. * from_right - 18.), block.center().y);
    ([center(3.), center(2.), center(1.)], cx)
}

#[test]
fn a_click_on_a_daemon_button_reaches_the_daemon_at_once_while_the_board_hangs_whatever_the_window_last_read() {
    with_a_runtime_dir("daemon_buttons_click");
}

#[gpui::test]
fn daemon_buttons_click(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("daemon_buttons_click") {
        return;
    }
    // Setup
    let daemon = daemon_with(&[("thr-1", "Add a dependency?")]);
    daemon.answers().holds = crate::daemon::fake::Answering::Hung;
    let ([stop, play, pause], cx) = open_daemon_buttons(cx);
    until(cx, "daemon", "/polling", json!("polling"));
    wait_for(cx, "the board to hang", || (!changes(&daemon).is_empty()).then_some(()));
    let started = std::time::Instant::now();

    // Execute
    cx.simulate_click(play, gpui::Modifiers::default());
    cx.simulate_click(pause, gpui::Modifiers::default());
    until(cx, "daemon", "/polling", json!("paused"));
    cx.simulate_click(pause, gpui::Modifiers::default());
    cx.simulate_click(stop, gpui::Modifiers::default());
    until(cx, "daemon", "/polling", json!("stopped"));
    let took = started.elapsed();
    cx.simulate_click(play, gpui::Modifiers::default());
    until(cx, "daemon", "/change/to", json!("polling"));
    cx.simulate_click(play, gpui::Modifiers::default());
    cx.simulate_click(stop, gpui::Modifiers::default());
    until(cx, "daemon", "/change", json!(null));

    // Assert
    assert!(took < std::time::Duration::from_secs(4), "Pause and Stop waited for the board: {took:?}");
    assert_eq!(
        changes(&daemon)[1..],
        ["Polling", "Paused", "Paused", "Stopped", "Polling", "Polling", "Stopped"].map(|state| format!("change_polling {state}"))
    );
}

#[test]
fn a_daemon_button_says_why_it_changed_nothing_when_no_daemon_runs() {
    with_a_runtime_dir("daemon_buttons_no_daemon");
}

#[gpui::test]
fn daemon_buttons_no_daemon(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("daemon_buttons_no_daemon") {
        return;
    }
    // Setup
    let ([_, _, pause], cx) = open_daemon_buttons(cx);
    until(cx, "daemon", "/error", json!(NOT_RUNNING));

    // Execute
    cx.simulate_click(pause, gpui::Modifiers::default());

    // Assert
    let notice = until(cx, "notice", "/title", json!("Could not change the daemon"));
    assert!(notice["body"].as_str().unwrap().ends_with(NOT_RUNNING), "{notice}");
}

#[test]
fn the_undo_bar_takes_a_message_to_an_archon_back() {
    with_a_runtime_dir("undo_bar_undoes_message");
}

#[gpui::test]
fn undo_bar_undoes_message(cx: &mut gpui::TestAppContext) {
    use gpui::{point, px};
    use serde_json::json;
    if !running_alone("undo_bar_undoes_message") {
        return;
    }
    // Setup
    let daemon = daemon_with(&[]);
    daemon.answers().archons = vec![sleeping_archon()];
    let layout = json!({ "id": "root", "type": "row", "titlebar": "none",
        "children": [ { "id": "main", "type": "block",
            "content": { "mod": "action-probe", "props": { "calls": [["messageArchon", "triage", "Look at #7"]] } } } ],
        "floating": [ { "id": "undo", "content": { "mod": "undo" }, "edge": "bottom", "frame": "none" } ] });
    let (view, cx) = open_window(cx, "action-probe", ACTION_PROBE, layout);
    cx.simulate_resize(gpui::size(px(800.), px(500.)));
    let drawn = view.update(cx, |this, _| this.bounds.clone());
    let block = || drawn.borrow().get("float:undo").copied();
    let bar = wait_for(cx, "the bar", || block().filter(|found| found.size.height == px(62.)));

    // Execute
    cx.simulate_click(point(bar.right() - px(34.), bar.top() + px(24.)), gpui::Modifiers::default());

    // Assert
    wait_for(cx, "the bar to go", || block().filter(|found| found.size.height == px(0.)));
    assert_eq!(changes(&daemon), ["message_archon triage Look at #7", "undo_archon_change 1"]);
}

#[test]
fn the_undo_bar_takes_a_stop_of_the_daemon_back() {
    with_a_runtime_dir("undo_bar_undoes_stop");
}

#[gpui::test]
fn undo_bar_undoes_stop(cx: &mut gpui::TestAppContext) {
    use gpui::{point, px};
    use serde_json::json;
    if !running_alone("undo_bar_undoes_stop") {
        return;
    }
    // Setup
    let daemon = daemon_with(&[]);
    let layout = json!({ "id": "root", "type": "row", "titlebar": "none",
        "children": [ { "id": "main", "type": "block",
            "content": { "mod": "action-probe", "props": { "calls": [["setDaemon", "stopped"]] } } } ],
        "floating": [ { "id": "undo", "content": { "mod": "undo" }, "edge": "bottom", "frame": "none" } ] });
    let (view, cx) = open_window(cx, "action-probe", ACTION_PROBE, layout);
    cx.simulate_resize(gpui::size(px(800.), px(500.)));
    let drawn = view.update(cx, |this, _| this.bounds.clone());
    let block = || drawn.borrow().get("float:undo").copied();
    let bar = wait_for(cx, "the bar", || block().filter(|found| found.size.height == px(62.)));

    // Execute
    cx.simulate_click(point(bar.right() - px(34.), bar.top() + px(24.)), gpui::Modifiers::default());

    // Assert
    wait_for(cx, "the bar to go", || block().filter(|found| found.size.height == px(0.)));
    assert_eq!(changes(&daemon), ["change_polling Stopped", "undo_polling 1"]);
    until(cx, "daemon", "/polling", json!("polling"));
}

/// Returns the metrics queries that reached the daemon.
/// Opens the undo bar beside the action probe, which makes `calls`, and waits until the bar is `height` px high.
fn open_undo_bar<'a>(
    cx: &'a mut gpui::TestAppContext,
    calls: serde_json::Value,
    height: f32,
) -> (gpui::Entity<super::AppWindow>, gpui::Bounds<gpui::Pixels>, &'a mut gpui::VisualTestContext) {
    let probe = serde_json::json!({ "mod": "action-probe", "props": { "calls": calls } });
    let layout = serde_json::json!({ "id": "root", "type": "row", "titlebar": "none",
        "children": [ { "id": "main", "type": "block", "content": probe } ],
        "floating": [ { "id": "undo", "content": { "mod": "undo" }, "edge": "bottom", "frame": "none" } ] });
    let (view, cx) = open_window(cx, "action-probe", ACTION_PROBE, layout);
    cx.simulate_resize(gpui::size(gpui::px(800.), gpui::px(500.)));
    let bar = once_undo_height(&view, cx, height);
    (view, bar, cx)
}

fn once_undo_height(
    view: &gpui::Entity<super::AppWindow>,
    cx: &mut gpui::VisualTestContext,
    height: f32,
) -> gpui::Bounds<gpui::Pixels> {
    let drawn = view.update(cx, |this, _| this.bounds.clone());
    wait_for(cx, &format!("an undo bar of {height} px"), || {
        drawn.borrow().get("float:undo").copied().filter(|bar| bar.size.height == gpui::px(height))
    })
}

#[test]
fn each_issue_that_changed_has_an_undo_bar_of_its_own() {
    with_a_runtime_dir("undo_bars_of_issues");
}

#[gpui::test]
fn undo_bars_of_issues(cx: &mut gpui::TestAppContext) {
    use gpui::{point, px};
    use serde_json::json;
    if !running_alone("undo_bars_of_issues") {
        return;
    }
    // Setup: two bars of 52 px, 6 px apart.
    let daemon = daemon_with(&[]);
    serve_queue(&daemon, vec![listed_issue("acme/app#4"), listed_issue("acme/app#5")]);
    let calls = json!([["hold", "acme/app#4"], ["pause", "acme/app#5"]]);
    let (view, bars, cx) = open_undo_bar(cx, calls, 120.);

    // Execute
    cx.simulate_click(point(bars.right() - px(34.), bars.top() + px(24.)), gpui::Modifiers::default());
    once_undo_height(&view, cx, 62.);

    // Assert
    assert_eq!(changes(&daemon)[2..], ["undo_issue_change 1"]);
}

#[test]
fn a_start_that_the_daemon_did_not_apply_is_sent_again_from_the_undo_bar() {
    with_a_runtime_dir("undo_bar_sends_start");
}

#[gpui::test]
fn undo_bar_sends_start(cx: &mut gpui::TestAppContext) {
    use gpui::{point, px};
    use serde_json::json;
    if !running_alone("undo_bar_sends_start") {
        return;
    }
    // Setup
    let daemon = daemon_with(&[]);
    let started = listed_issue("acme/app#4");
    serve_queue(&daemon, vec![started.clone()]);
    daemon.leave_unapplied(&started.issue, egregore_client::IssueActionKind::Start);
    let (_view, bar, cx) = open_undo_bar(cx, json!([]), 62.);

    // Execute: Discard is at the right end, and Send again beside it.
    cx.simulate_click(point(bar.right() - px(130.), bar.top() + px(24.)), gpui::Modifiers::default());

    // Assert
    until(cx, "issues", "/changes/0/state", json!("waiting"));
    assert_eq!(changes(&daemon), ["send_issue_change_again 1"]);
}

#[test]
fn a_held_pull_request_is_approved_and_sent_back_at_the_revision_that_the_mod_gives_and_both_can_be_undone() {
    with_a_runtime_dir("mod_changes_pull_requests");
}

#[gpui::test]
fn mod_changes_pull_requests(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_changes_pull_requests") {
        return;
    }
    // Setup
    let daemon = daemon_with(&[]);
    let sent_back = WorkForOperator { id: "pr-13".into(), key: "#13".into(), issue: None, ..held_pull_request() };
    daemon.answers().for_operator = Some(vec![held_pull_request(), sent_back]);

    // Execute
    let calls = json!([
        ["approvePullRequest", { "id": "pr-12", "revision": "1", "title": "More than it takes" }],
        ["sendBackPullRequest", { "id": "pr-13", "revision": "2" }],
        ["undo", "pull-request-1"],
        ["sendBackPullRequest", { "id": "pr-13", "revision": "2" }],
        ["approvePullRequest", { "id": "pr-12" }],
    ]);
    let (_view, cx) = open_action_probe(cx, calls);
    let acted = acted(cx, 5);
    let read = until(cx, "pull_requests", "/changes/0/id", json!("pull-request-2"));

    // Assert
    let expected = [json!({ "value": "pull-request-1" }), json!({ "value": "pull-request-2" }), json!({ "value": null })];
    assert_eq!(acted[..3], expected);
    let errors = [&acted[3]["error"], &acted[4]["error"]].map(|error| error.as_str().unwrap());
    assert!(errors[0].ends_with("It no longer waits for you.") && errors[1].contains("work: missing field `revision`"), "{errors:?}");
    let asked = ["approve_pull_request pr-12 1", "send_back_pull_request pr-13 2", "undo_pull_request_change 1", "send_back_pull_request pr-13 2"];
    assert_eq!(changes(&daemon), asked);
    let change = &read["changes"][0];
    assert_eq!((&change["pull_request"], &change["issue"], &change["state"]), (&json!("#13"), &json!(null), &json!("waiting")));
}

#[test]
fn an_approval_that_the_forge_refused_shows_why_in_the_undo_bar_and_is_sent_again() {
    with_a_runtime_dir("undo_bar_sends_approval");
}

#[gpui::test]
fn undo_bar_sends_approval(cx: &mut gpui::TestAppContext) {
    use gpui::{point, px};
    use serde_json::json;
    if !running_alone("undo_bar_sends_approval") {
        return;
    }
    // Setup: the reason is longer than the bar is wide.
    let daemon = daemon_with(&[]);
    daemon.refuse_approval(&held_pull_request(), &"The forge refused the review. ".repeat(20));
    let (_view, bar, cx) = open_undo_bar(cx, json!([]), 283.);

    // Execute
    cx.simulate_click(point(bar.right() - px(130.), bar.center().y - px(6.)), gpui::Modifiers::default());

    // Assert
    until(cx, "pull_requests", "/changes/0/state", json!("waiting"));
    assert_eq!(changes(&daemon), ["send_pull_request_change_again 1"]);
}

fn metrics_queries(daemon: &crate::daemon::fake::FakeDaemon) -> Vec<String> {
    daemon.answers().asked.iter().filter(|asked| asked.starts_with("metrics ")).cloned().collect()
}

#[test]
fn a_metrics_query_resolves_with_its_rows_or_rejects_with_the_reason_of_the_daemon() {
    with_a_runtime_dir("mod_queries_metrics");
}

#[gpui::test]
fn mod_queries_metrics(cx: &mut gpui::TestAppContext) {
    use egregore_client::{MetricsAnswer, MetricsValue};
    use serde_json::json;
    if !running_alone("mod_queries_metrics") {
        return;
    }
    // Setup
    let daemon = daemon_with(&[]);
    let answer = MetricsAnswer {
        columns: vec!["day".into(), "issue".into(), "output".into(), "mean".into()],
        rows: vec![vec![
            MetricsValue::Text("2026-12-22".into()),
            MetricsValue::Null,
            MetricsValue::Integer(42),
            MetricsValue::Real(1.5),
        ]],
        cut_short: true,
    };
    daemon.answers().metrics = [Ok(answer), Err("no such table: token".to_owned())].into();

    // Execute
    let calls = json!([["queryMetrics", "SELECT 1", { "since": "2026-12-22", "project": "acme/app" }], ["queryMetrics", "SELECT 2"], ["queryMetrics", "SELECT 3", { "since": 20_261_222 }]]);
    let (_view, cx) = open_action_probe(cx, calls);
    let acted = acted(cx, 3);

    // Assert
    let answer = json!({ "columns": ["day", "issue", "output", "mean"], "rows": [["2026-12-22", null, 42, 1.5]], "cut_short": true });
    assert_eq!(acted[0], json!({ "value": answer }));
    assert!(acted[1]["error"].as_str().unwrap().ends_with("no such table: token"), "{acted:?}");
    assert!(acted[2]["error"].as_str().unwrap().contains("`since` must be a string"), "{acted:?}");
    assert_eq!(
        metrics_queries(&daemon),
        [
            r#"metrics SELECT 1 since Some("2026-12-22") project Some("acme/app")"#,
            "metrics SELECT 2 since None project None",
        ]
    );
}

#[test]
fn a_metrics_query_rejects_in_a_check_and_does_not_reach_the_daemon() {
    with_a_runtime_dir("check_query_rejected");
}

#[gpui::test]
fn check_query_rejected(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("check_query_rejected") {
        return;
    }
    // Setup: as `egregore-ui check` starts, before any mod loads.
    let daemon = daemon_with(&[]);
    crate::mods::install_check_policy();

    // Execute
    let (_view, cx) = open_action_probe(cx, json!([["queryMetrics", "SELECT 1"], ["issuesOutsideQueue", ""]]));
    let acted = acted(cx, 2);

    // Assert
    for acted in &acted {
        assert!(acted["error"].as_str().unwrap().ends_with("A check reads nothing from the daemon."), "{acted}");
    }
    assert_eq!(metrics_queries(&daemon), Vec::<String>::new());
}

#[test]
fn pause_reaches_the_daemon_at_once_while_a_metrics_query_runs() {
    with_a_runtime_dir("pause_beside_query");
}

#[gpui::test]
fn pause_beside_query(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("pause_beside_query") {
        return;
    }
    // Setup: the fake never answers a query.
    let daemon = daemon_with(&[]);
    let (view, cx) = open_action_probe(cx, json!([["queryMetrics", "SELECT 1"]]));
    wait_for(cx, "the query", || (!metrics_queries(&daemon).is_empty()).then_some(()));
    let started = std::time::Instant::now();

    // Execute
    view.update_in(cx, |this, window, cx| {
        let pause = json!({ "mod": "action-probe", "props": { "calls": [["setDaemon", "paused"]] } });
        this.open_overlay("popup".into(), pause, window, cx);
    });
    until(cx, "daemon", "/polling", json!("paused"));

    // Assert
    assert!(started.elapsed() < std::time::Duration::from_secs(4), "Pause waited for the query: {:?}", started.elapsed());
    assert_eq!(changes(&daemon), ["change_polling Paused"]);
}

/// Returns the questions about a pickup filter that reached the daemon.
fn pickup_questions(daemon: &crate::daemon::fake::FakeDaemon) -> Vec<String> {
    let is_question = |asked: &&String| asked.starts_with("pickup_choices ") || asked.starts_with("count_passing ");
    daemon.answers().asked.iter().filter(is_question).cloned().collect()
}

/// Asks what a filter of `acme/app` can hold, and how many issues pass `labels = ["agent"]`.
fn ask_about_a_filter() -> serde_json::Value {
    serde_json::json!([["pickupChoices", "acme/app"], ["countPassingPickup", "acme/app", { "labels": ["agent"] }]])
}

#[test]
fn a_question_about_a_filter_resolves_with_its_answer_or_rejects_with_the_reason_of_the_daemon() {
    with_a_runtime_dir("mod_asks_about_a_filter");
}

#[gpui::test]
fn mod_asks_about_a_filter(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_asks_about_a_filter") {
        return;
    }
    // Setup
    let daemon = daemon_with(&[]);
    let choices = egregore_client::PickupChoices {
        open: 2,
        labels: vec!["agent".into()],
        creators: vec!["bob".into()],
        statuses: vec!["Todo".into()],
    };
    daemon.answers().pickup_choices = Some(choices);
    daemon.answers().passing_pickup = [Ok(1), Err("[pickup] sets no filter".to_owned())].into();
    let mut calls = ask_about_a_filter();
    calls.as_array_mut().unwrap().push(json!(["countPassingPickup", "acme/app", {}]));

    // Execute
    let (_view, cx) = open_action_probe(cx, calls);
    let acted = acted(cx, 3);

    // Assert
    let choices = json!({ "open": 2, "labels": ["agent"], "creators": ["bob"], "statuses": ["Todo"] });
    assert_eq!(acted[..2], [json!({ "value": choices }), json!({ "value": 1 })]);
    assert!(acted[2]["error"].as_str().unwrap().ends_with("[pickup] sets no filter"), "{acted:?}");
    let asked = [
        "pickup_choices acme/app",
        r#"count_passing acme/app {"labels":["agent"]}"#,
        "count_passing acme/app {}",
    ];
    assert_eq!(pickup_questions(&daemon), asked);
}

#[test]
fn a_question_about_a_filter_rejects_in_a_check_and_does_not_reach_the_daemon() {
    with_a_runtime_dir("check_asks_about_a_filter");
}

#[gpui::test]
fn check_asks_about_a_filter(cx: &mut gpui::TestAppContext) {
    if !running_alone("check_asks_about_a_filter") {
        return;
    }
    // Setup: as `egregore-ui check` starts, before any mod loads.
    let daemon = daemon_with(&[]);
    crate::mods::install_check_policy();

    // Execute
    let (_view, cx) = open_action_probe(cx, ask_about_a_filter());
    let acted = acted(cx, 2);

    // Assert
    let refused = "A check reads nothing from the daemon.";
    assert!(acted.iter().all(|acted| acted["error"].as_str().unwrap().ends_with(refused)), "{acted:?}");
    assert_eq!(pickup_questions(&daemon), Vec::<String>::new());
}

#[test]
fn a_question_about_a_filter_rejects_without_a_daemon() {
    with_a_runtime_dir("no_daemon_for_a_filter");
}

#[gpui::test]
fn no_daemon_for_a_filter(cx: &mut gpui::TestAppContext) {
    if !running_alone("no_daemon_for_a_filter") {
        return;
    }

    // Execute
    let (_view, cx) = open_action_probe(cx, ask_about_a_filter());
    let acted = acted(cx, 2);

    // Assert
    assert!(acted.iter().all(|acted| acted["error"].is_string()), "{acted:?}");
}

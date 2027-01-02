/// Reads each daemon function, and writes what each one gave under its own `at` prop. It reads the factory only for the
/// `work`, `for_operator`, `mentions`, `usage`, `items`, `projects`, and `merged` counts its props name.
const DAEMON_PROBE: &str = r#"
    import { View, div } from "gpui-kit";
    import { daemon, graph, inbox, mentionNames, mergedPullRequests, thread, usage, work, workForOperator, workItem } from "egregore";
    import { props, setShared } from "herdr";
    export default class Probe extends View {
      render() {
        const at = props()?.at ?? "probe";
        if (props()?.quiet) {
          // Shares nothing: a new shared value redraws every mod.
          props().quiet === "work" ? work() : inbox();
          return div();
        }
        setShared(`${at}.daemon`, daemon());
        setShared(`${at}.inbox`, inbox());
        for (const id of props()?.threads ?? ["thr-1", "thr-2"]) setShared(`${at}.${id}`, thread(id));
        if (props()?.work) setShared(`${at}.work`, work());
        if (props()?.for_operator) setShared(`${at}.for_operator`, workForOperator());
        if (props()?.mentions) setShared(`${at}.mentions`, mentionNames());
        if (props()?.usage) setShared(`${at}.usage`, usage());
        for (const id of props()?.items ?? []) setShared(`${at}.item.${id}`, workItem(id));
        for (const project of props()?.projects ?? []) setShared(`${at}.graph.${project}`, graph(project));
        for (const count of props()?.merged ?? []) setShared(`${at}.merged.${count}`, mergedPullRequests(count));
        return div();
      }
    }"#;

const NOT_RUNNING: &str = "The daemon is not running.";

/// Runs `name` alone, with a runtime directory of its own for the daemon's sockets.
fn with_a_runtime_dir(name: &str) {
    let dir = egregore_test_support::temp_socket_dir("ui-daemon");
    std::fs::create_dir_all(&dir).unwrap();
    in_own_process_with(name, &[("XDG_RUNTIME_DIR", dir.to_str().unwrap())]);
    let _ = std::fs::remove_dir_all(&dir);
}

fn daemon_with(threads: &[(&str, &str)]) -> crate::daemon::fake::FakeDaemon {
    inbox_daemon(threads.iter().map(|&(id, title)| FakeThread::new(id, title)).collect())
}

fn open_probe(
    cx: &mut gpui::TestAppContext,
    layout: serde_json::Value,
) -> (gpui::Entity<super::AppWindow>, &mut gpui::VisualTestContext) {
    open_window(cx, "daemon-probe", DAEMON_PROBE, layout)
}

fn probe_block(props: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "id": "main", "type": "block", "content": { "mod": "daemon-probe", "props": props } })
}

/// Waits until the probe wrote `wanted` at `pointer` of the shared value `key`, and returns that whole value.
fn until(cx: &mut gpui::VisualTestContext, key: &str, pointer: &str, wanted: serde_json::Value) -> serde_json::Value {
    let described = format!("{key} at {pointer:?} to be {wanted}");
    wait_for(cx, &described, || crate::mods::shared(key).filter(|read| read.pointer(pointer) == Some(&wanted)))
}

/// Has the window read the daemon `reads` more times, and waits until it has what each reader found.
fn after_reads(cx: &mut gpui::VisualTestContext, daemon: &crate::daemon::fake::FakeDaemon, reads: usize) {
    use crate::daemon::rounds;
    let count = || daemon.answers().asked.iter().filter(|asked| *asked == "ranked_feed").count();
    let wanted = count() + reads;
    for _ in 0..reads {
        let round = rounds::begin();
        wait_for(cx, "every reader to end a round", || rounds::ended(round).then_some(()));
    }
    wait_for(cx, "more reads of the feed", || (count() >= wanted).then_some(()));
    cx.run_until_parked();
}

#[test]
fn a_mod_outside_the_source_tree_reads_the_daemon_the_inbox_and_a_thread() {
    with_a_runtime_dir("mod_reads_daemon");
}

#[gpui::test]
fn mod_reads_daemon(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_reads_daemon") {
        return;
    }
    let _daemon = daemon_with(&[("thr-1", "Forks or clones?")]);
    let (_view, cx) = open_probe(cx, probe_block(json!(null)));

    let state = until(cx, "probe.daemon", "/polling", json!("polling"));
    let inbox = until(cx, "probe.inbox", "/threads/0/title", json!("Forks or clones?"));
    let thread = until(cx, "probe.thr-1", "/thread/attachments/0/text", json!("# Spec"));
    let unknown = until(cx, "probe.thr-2", "/running", json!(true));

    assert_eq!(state, json!({ "running": true, "error": null, "polling": "polling", "stopping": 0, "stopped": 0,
                                 "change": null }));
    assert_eq!((&inbox["threads"][0]["id"], &inbox["threads"][0]["replies"]), (&json!("thr-1"), &json!(0)));
    assert_eq!(thread["thread"]["attachments"][0]["kind"], "spec_draft");
    assert!(unknown["error"].as_str().unwrap().contains("no thread thr-2"), "{unknown}");
    assert_eq!(unknown["thread"], json!(null));
}

#[test]
fn a_mod_reads_as_many_merged_pull_requests_as_it_asks_for_each_time() {
    with_a_runtime_dir("mod_reads_merged");
}

#[gpui::test]
fn mod_reads_merged(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_reads_merged") {
        return;
    }
    // Setup
    let daemon = daemon_with(&[]);
    daemon.answers().merged = merged(3);

    // Execute
    let (_view, cx) = open_probe(cx, probe_block(json!({ "threads": [], "merged": [1, 14] })));
    let one = until(cx, "probe.merged.1", "/pull_requests/0/number", json!(3));
    let all = until(cx, "probe.merged.14", "/pull_requests/2/number", json!(1));

    // Assert
    assert_eq!(all["pull_requests"].as_array().map(Vec::len), Some(3));
    assert_eq!(
        one,
        json!({ "running": true, "error": null, "pull_requests": [{ "project": "acme/app", "number": 3,
            "title": "Change 3", "url": "https://github.com/acme/app/pull/3", "merged_at": 3000 }] })
    );
}

#[test]
fn a_new_thread_a_reply_and_an_answer_reach_a_mod_while_the_daemon_polls_and_while_it_is_paused() {
    with_a_runtime_dir("thread_changes_reach_mod");
}

#[gpui::test]
fn thread_changes_reach_mod(cx: &mut gpui::TestAppContext) {
    use egregore_client::DaemonPollingState;
    use serde_json::json;
    if !running_alone("thread_changes_reach_mod") {
        return;
    }
    let daemon = daemon_with(&[]);
    let (_view, cx) = open_probe(cx, probe_block(json!(null)));
    until(cx, "probe.inbox", "/running", json!(true));

    for (polling, shown, id) in
        [(DaemonPollingState::Polling, "polling", "thr-1"), (DaemonPollingState::Paused, "paused", "thr-2")]
    {
        daemon.answers().polling = polling;
        until(cx, "probe.daemon", "/polling", json!(shown));
        let key = format!("probe.{id}");

        daemon.answers().threads.push(crate::daemon::fake::FakeThread::new(id, shown));
        until(cx, "probe.inbox", "/threads/0/id", json!(id));
        until(cx, &key, "/thread/title", json!(shown));

        daemon.answers().threads.last_mut().unwrap().replies.push("Forks.".into());
        until(cx, "probe.inbox", "/threads/0/replies", json!(1));
        until(cx, &key, "/thread/messages/0/body", json!("Forks."));

        daemon.answers().threads.last_mut().unwrap().answer("go");
        until(cx, "probe.inbox", "/threads", json!([]));
        until(cx, &key, "/thread/attachments/0/verdict/note", json!("go"));
    }
}

#[test]
fn the_daemon_function_changes_when_another_client_pauses_stops_and_resumes_the_daemon() {
    with_a_runtime_dir("mod_sees_pause");
}

#[gpui::test]
fn mod_sees_pause(cx: &mut gpui::TestAppContext) {
    use egregore_client::DaemonPollingState;
    use serde_json::json;
    if !running_alone("mod_sees_pause") {
        return;
    }
    let _daemon = daemon_with(&[]);
    let (_view, cx) = open_probe(cx, probe_block(json!(null)));
    until(cx, "probe.daemon", "/polling", json!("polling"));

    crate::daemon::fake::set_polling_state(DaemonPollingState::Paused);
    until(cx, "probe.daemon", "/polling", json!("paused"));
    crate::daemon::fake::set_polling_state(DaemonPollingState::Stopped);
    until(cx, "probe.daemon", "/polling", json!("stopped"));
    crate::daemon::fake::set_polling_state(DaemonPollingState::Polling);
    until(cx, "probe.daemon", "/polling", json!("polling"));
}

#[test]
fn the_daemon_function_counts_the_agents_that_are_stopping_until_all_rest_and_only_while_stopped() {
    with_a_runtime_dir("mod_counts_stopping");
}

#[gpui::test]
fn mod_counts_stopping(cx: &mut gpui::TestAppContext) {
    use egregore_client::DaemonPollingState;
    use serde_json::json;
    if !running_alone("mod_counts_stopping") {
        return;
    }
    let daemon = daemon_with(&[]);
    (daemon.answers().stopping, daemon.answers().stopped) = (2, 1);
    let (_view, cx) = open_probe(cx, probe_block(json!(null)));
    let playing = until(cx, "probe.daemon", "/polling", json!("polling"));
    let counted_while_playing = daemon.answers().asked.contains(&"swarm_snapshot".to_owned());

    crate::daemon::fake::set_polling_state(DaemonPollingState::Stopped);
    let stopping = until(cx, "probe.daemon", "/stopping", json!(2));
    (daemon.answers().stopping, daemon.answers().stopped) = (0, 3);
    let rested = until(cx, "probe.daemon", "/stopping", json!(0));
    crate::daemon::fake::set_polling_state(DaemonPollingState::Paused);
    let paused = until(cx, "probe.daemon", "/polling", json!("paused"));

    assert_eq!((&playing["stopping"], counted_while_playing), (&json!(0), false));
    assert_eq!((&stopping["polling"], &stopping["stopped"]), (&json!("stopped"), &json!(1)));
    assert_eq!(rested["stopped"], json!(3));
    assert_eq!(paused["stopped"], json!(0));
}

#[test]
fn each_function_keeps_its_last_value_and_says_so_when_the_daemon_stops() {
    with_a_runtime_dir("mod_keeps_last_values");
}

#[gpui::test]
fn mod_keeps_last_values(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_keeps_last_values") {
        return;
    }
    let mut daemon = daemon_with(&[("thr-1", "Kept")]);
    daemon.answers().issues = Some(vec![issue("Kept")]);
    let (_view, cx) = open_probe(cx, probe_block(factory_probe("probe")));
    until(cx, "probe.work", "/issues/0/title", json!("Kept"));
    until(cx, "probe.daemon", "/polling", json!("polling"));
    until(cx, "probe.inbox", "/threads/0/title", json!("Kept"));
    until(cx, "probe.thr-1", "/thread/title", json!("Kept"));

    daemon.stop();
    let state = until(cx, "probe.daemon", "/error", json!(NOT_RUNNING));
    let inbox = until(cx, "probe.inbox", "/error", json!(NOT_RUNNING));
    let thread = until(cx, "probe.thr-1", "/error", json!(NOT_RUNNING));
    let work = until(cx, "probe.work", "/error", json!(NOT_RUNNING));
    assert_eq!((&work["running"], &work["issues"][0]["title"]), (&json!(false), &json!("Kept")));
    daemon.answers().threads[0].title = "Changed".into();
    daemon.start();
    let again = until(cx, "probe.thr-1", "/thread/title", json!("Changed"));

    assert_eq!(state, json!({ "running": false, "error": NOT_RUNNING, "polling": "polling", "stopping": 0, "stopped": 0,
                                 "change": null }));
    assert_eq!((&inbox["running"], &inbox["threads"][0]["title"]), (&json!(false), &json!("Kept")));
    assert_eq!((&thread["running"], &thread["thread"]["title"]), (&json!(false), &json!("Kept")));
    assert_eq!((&again["running"], &again["error"]), (&json!(true), &json!(null)));
    until(cx, "probe.daemon", "/error", json!(null));
    until(cx, "probe.inbox", "/threads/0/title", json!("Changed"));
}

#[test]
fn each_function_says_that_no_daemon_runs_when_none_ever_did() {
    with_a_runtime_dir("mod_reads_no_daemon");
}

#[gpui::test]
fn mod_reads_no_daemon(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_reads_no_daemon") {
        return;
    }
    let (_view, cx) = open_probe(cx, probe_block(factory_probe("probe")));

    let state = until(cx, "probe.daemon", "/error", json!(NOT_RUNNING));
    let inbox = until(cx, "probe.inbox", "/error", json!(NOT_RUNNING));
    let thread = until(cx, "probe.thr-1", "/error", json!(NOT_RUNNING));
    let work = until(cx, "probe.work", "/error", json!(NOT_RUNNING));
    let for_operator = until(cx, "probe.for_operator", "/error", json!(NOT_RUNNING));
    let usage = until(cx, "probe.usage", "/error", json!(NOT_RUNNING));
    let item = until(cx, "probe.item.acme/app#4", "/error", json!(NOT_RUNNING));
    let graph = until(cx, "probe.graph.acme/app", "/error", json!(NOT_RUNNING));

    assert_eq!(for_operator, json!({ "running": false, "error": NOT_RUNNING, "work": [] }));
    assert_eq!(state, json!({ "running": false, "error": NOT_RUNNING, "polling": null, "stopping": 0, "stopped": 0,
                                 "change": null }));
    assert_eq!(inbox, json!({ "running": false, "error": NOT_RUNNING, "threads": [] }));
    assert_eq!(thread, json!({ "running": false, "error": NOT_RUNNING, "thread": null }));
    assert_eq!(work, json!({ "running": false, "error": NOT_RUNNING, "issues": [] }));
    assert_eq!(usage, json!({ "running": false, "error": NOT_RUNNING, "harnesses": [] }));
    assert_eq!(item, json!({ "running": false, "error": NOT_RUNNING, "item": null }));
    assert_eq!(graph, json!({ "running": false, "error": NOT_RUNNING, "graph": null }));
}

/// Shows a space on the machine `far`, whose one pane holds the mod `name` with `props`.
fn show_a_pane_on_another_machine(
    view: &gpui::Entity<super::AppWindow>,
    cx: &mut gpui::VisualTestContext,
    name: &str,
    props: serde_json::Value,
) {
    view.update_in(cx, |this, window, cx| {
        let content = super::Content::Mod { name: name.into(), props };
        let tab = super::Tab::with_pane("tab", "", super::Node::block("pane", content));
        this.model.add_space("space", "test", "/", tab);
        this.model.space_mut("space").unwrap().machine = Some("far".into());
        this.sync(window, cx);
    });
}

/// Returns how often the window's mods have rendered.
fn renders(view: &gpui::Entity<super::AppWindow>, cx: &mut gpui::VisualTestContext) -> u64 {
    view.update(cx, |this, _| this.runtime.as_ref().unwrap().read_metrics().script_renders())
}

#[test]
fn a_change_in_the_daemon_does_not_redraw_a_copy_in_a_space_on_another_machine() {
    with_a_runtime_dir("remote_copy_is_not_redrawn");
}

#[gpui::test]
fn remote_copy_is_not_redrawn(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("remote_copy_is_not_redrawn") {
        return;
    }
    let daemon = daemon_with(&[("thr-1", "Before")]);
    let layout = json!({ "id": "main", "type": "row", "children": [
        { "id": "side", "type": "block", "size": { "px": 200 },
          "content": { "mod": "daemon-probe", "props": { "quiet": true } } },
        { "id": "context", "type": "block", "content": { "tab": "active" } },
    ] });
    let (view, cx) = open_probe(cx, layout);
    show_a_pane_on_another_machine(&view, cx, "daemon-probe", json!({ "at": "pane" }));
    until(cx, "pane.inbox", "/running", json!(false));
    after_reads(cx, &daemon, 2);
    let settled = renders(&view, cx);

    daemon.answers().threads[0].title = "After".into();
    after_reads(cx, &daemon, 2);

    // The copy in the sidebar, and the one that counts for the Inbox page.
    assert_eq!(renders(&view, cx), settled + 2);
}

#[test]
fn a_change_on_the_board_does_not_redraw_a_mod_that_reads_only_the_factory() {
    with_a_runtime_dir("factory_reader_is_not_redrawn");
}

#[gpui::test]
fn factory_reader_is_not_redrawn(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("factory_reader_is_not_redrawn") {
        return;
    }
    // Setup
    let daemon = daemon_with(&[("thr-1", "Before")]);
    let (view, cx) = open_probe(cx, probe_block(json!({ "quiet": "work" })));
    after_reads(cx, &daemon, 2);
    let settled = renders(&view, cx);

    // Execute
    daemon.answers().threads[0].title = "After".into();
    after_reads(cx, &daemon, 2);

    // Assert: only the copy that counts for the Inbox page.
    assert_eq!(renders(&view, cx), settled + 1);
}

#[test]
fn a_mod_in_a_space_on_another_machine_gets_an_error_and_one_in_the_sidebar_does_not() {
    with_a_runtime_dir("mod_on_another_machine");
}

#[gpui::test]
fn mod_on_another_machine(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_on_another_machine") {
        return;
    }
    let _daemon = daemon_with(&[("thr-1", "Here")]);
    let probe = |at: &str| json!({ "mod": "daemon-probe", "props": factory_probe(at) });
    let layout = json!({ "id": "main", "type": "row", "children": [
        { "id": "side", "type": "block", "size": { "px": 200 }, "content": probe("side") },
        { "id": "context", "type": "block",
          "content": { "tab": "active", "pane": { "lone": true, "header": { "content": probe("header") } } } },
    ] });
    let (view, cx) = open_probe(cx, layout);

    show_a_pane_on_another_machine(&view, cx, "daemon-probe", factory_probe("pane"));

    let away = "This space is on far, and the daemon can only be read there.";
    for at in ["pane", "header"] {
        let state = until(cx, &format!("{at}.daemon"), "/error", json!(away));
        let inbox = until(cx, &format!("{at}.inbox"), "/error", json!(away));
        assert_eq!(state, json!({ "running": false, "error": away, "polling": null, "stopping": 0, "stopped": 0,
                                 "change": null }));
        assert_eq!(inbox, json!({ "running": false, "error": away, "threads": [] }));
        let work = until(cx, &format!("{at}.work"), "/error", json!(away));
        assert_eq!(work, json!({ "running": false, "error": away, "issues": [] }));
    }
    until(cx, "pane.item.acme/app#4", "/error", json!(away));
    until(cx, "pane.graph.acme/app", "/error", json!(away));
    until(cx, "pane.thr-1", "/error", json!(away));
    until(cx, "side.daemon", "/polling", json!("polling"));
    until(cx, "side.inbox", "/threads/0/title", json!("Here"));
    until(cx, "side.thr-1", "/thread/title", json!("Here"));
    view.update_in(cx, |this, window, cx| {
        let link = "import { daemon } from 'egregore';\n\
                    import { setShared } from 'herdr';\n\
                    export function handleLink() { setShared('link.daemon', daemon()); return true; }";
        std::fs::write(this.folders["daemon-probe"].dir.join("link.js"), link).unwrap();
        let click = crate::links::Click { handlers: vec![("daemon-probe".into(), json!("thr-1"))], native: None };
        this.handle_link("pane", "far/t1", &click, window, cx);
    });
    until(cx, "link.daemon", "/error", json!(away));
}

#[test]
fn a_feed_whose_scores_alone_changed_does_not_redraw_its_readers() {
    with_a_runtime_dir("scores_do_not_redraw");
}

#[gpui::test]
fn scores_do_not_redraw(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("scores_do_not_redraw") {
        return;
    }
    let daemon = daemon_with(&[("thr-1", "Before")]);
    let (view, cx) = open_probe(cx, probe_block(json!({ "threads": [] })));
    until(cx, "probe.daemon", "/polling", json!("polling"));
    until(cx, "probe.inbox", "/threads/0/title", json!("Before"));
    after_reads(cx, &daemon, 1);
    let settled = renders(&view, cx);

    daemon.answers().score = 9.0;
    after_reads(cx, &daemon, 2);
    let rescored = renders(&view, cx);
    daemon.answers().threads[0].title = "After".into();
    until(cx, "probe.inbox", "/threads/0/title", json!("After"));

    assert_eq!(rescored, settled);
    assert!(renders(&view, cx) > settled);
}

#[test]
fn a_thread_is_no_longer_read_after_the_last_copy_that_read_it_unloads() {
    with_a_runtime_dir("closed_copy_stops_reading");
}

#[gpui::test]
fn closed_copy_stops_reading(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("closed_copy_stops_reading") {
        return;
    }
    let daemon = daemon_with(&[("thr-1", "Both read"), ("thr-2", "Popup reads")]);
    let (view, cx) = open_probe(cx, probe_block(json!({ "threads": ["thr-1"] })));
    until(cx, "probe.thr-1", "/thread/title", json!("Both read"));
    view.update_in(cx, |this, window, cx| {
        let spec = json!({ "mod": "daemon-probe", "props": { "at": "popup" } });
        this.open_overlay("popup".into(), spec, window, cx);
    });
    until(cx, "popup.thr-2", "/thread/title", json!("Popup reads"));

    view.update_in(cx, |this, window, cx| this.close_overlay("popup", window, cx));
    // A read that began before the popup closed may still ask for its thread.
    after_reads(cx, &daemon, 2);
    daemon.answers().asked.clear();
    after_reads(cx, &daemon, 2);

    let asked = daemon.answers().asked.clone();
    assert!(asked.contains(&"get_thread thr-1".to_owned()), "{asked:?}");
    assert!(!asked.contains(&"get_thread thr-2".to_owned()), "{asked:?}");
}

#[test]
fn a_connection_to_a_daemon_that_does_not_answer_in_time_is_closed() {
    with_a_runtime_dir("silent_daemon");
}

#[gpui::test]
fn silent_daemon(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("silent_daemon") {
        return;
    }
    let closed = silent_listener("swarm");
    let (_view, cx) = open_probe(cx, probe_block(json!(null)));

    let late = "The daemon did not answer within 5 seconds.";
    let state = until(cx, "probe.daemon", "/error", json!(late));
    wait_for(cx, "the window to close its connection", || closed.try_recv().ok());

    assert_eq!(state, json!({ "running": false, "error": late, "polling": null, "stopping": 0, "stopped": 0,
                                 "change": null }));
}

#[test]
fn a_thread_read_that_gets_no_answer_fails_the_other_threads_without_asking_for_them() {
    with_a_runtime_dir("hung_thread_read");
}

#[gpui::test]
fn hung_thread_read(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("hung_thread_read") {
        return;
    }
    let daemon = daemon_with(&[("thr-1", "First"), ("thr-2", "Second")]);
    daemon.answers().thread_reads = crate::daemon::fake::Answering::Hung;
    let (_view, cx) = open_probe(cx, probe_block(json!({ "threads": ["thr-1", "thr-2"] })));

    until(cx, "probe.thr-2", "/error", json!("The daemon did not answer within 5 seconds."));

    let asked = daemon.answers().asked.clone();
    assert!(!asked.contains(&"get_thread thr-2".to_owned()), "{asked:?}");
}

#[test]
fn a_thread_a_link_handler_read_is_no_longer_read_after_the_handler_ends() {
    with_a_runtime_dir("link_handler_stops_reading");
}

#[gpui::test]
fn link_handler_stops_reading(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("link_handler_stops_reading") {
        return;
    }
    let daemon = daemon_with(&[("thr-1", "The copy reads"), ("thr-2", "The handler reads")]);
    let (view, cx) = open_probe(cx, probe_block(json!({ "threads": ["thr-1"] })));
    until(cx, "probe.thr-1", "/thread/title", json!("The copy reads"));
    view.update_in(cx, |this, window, cx| {
        let link = "import { thread } from 'egregore';\n\
                    import { setShared } from 'herdr';\n\
                    export function handleLink() { thread('thr-2'); setShared('link', { done: true }); return true; }";
        std::fs::write(this.folders["daemon-probe"].dir.join("link.js"), link).unwrap();
        let click = crate::links::Click { handlers: vec![("daemon-probe".into(), json!("thr-2"))], native: None };
        this.handle_link("main", "t1", &click, window, cx);
    });
    until(cx, "link", "/done", json!(true));

    // A read that began before the handler ended may still ask for its thread.
    after_reads(cx, &daemon, 2);
    daemon.answers().asked.clear();
    after_reads(cx, &daemon, 2);

    let asked = daemon.answers().asked.clone();
    assert!(asked.contains(&"get_thread thr-1".to_owned()), "{asked:?}");
    assert!(!asked.contains(&"get_thread thr-2".to_owned()), "{asked:?}");
}

#[test]
fn the_text_of_a_spec_is_fetched_once_however_often_its_thread_is_read() {
    with_a_runtime_dir("spec_fetched_once");
}

#[gpui::test]
fn spec_fetched_once(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("spec_fetched_once") {
        return;
    }
    let daemon = daemon_with(&[("thr-1", "A spec")]);
    let (_view, cx) = open_probe(cx, probe_block(json!({ "threads": ["thr-1"] })));
    until(cx, "probe.thr-1", "/thread/attachments/0/text", json!("# Spec"));

    after_reads(cx, &daemon, 2);

    let asked = daemon.answers().asked.clone();
    assert_eq!(asked.iter().filter(|asked| *asked == "get_spec spec-1").count(), 1, "{asked:?}");
}

/// Returns the props that have the probe at `at` read every factory function, beside one thread.
fn factory_probe(at: &str) -> serde_json::Value {
    serde_json::json!({
        "at": at, "threads": ["thr-1"], "work": true, "for_operator": true, "usage": true, "items": ["acme/app#4"], "projects": ["acme/app"],
    })
}

fn issue(title: &str) -> egregore_client::WorkIssue {
    egregore_client::WorkIssue {
        id: "acme/app#4".into(),
        project: "acme/app".into(),
        issue: "#4".into(),
        unique_key: true,
        title: Some(title.into()),
        priority: Some("p1".into()),
        step: egregore_client::Step::PullRequest,
        conditions: vec![egregore_client::WorkCondition {
            name: "polling_paused".into(),
            reason: "the daemon is not polling".into(),
            waits_on: egregore_client::WaitsOn::Operator,
            until: None,
        }],
        url: None,
        labels: Vec::new(),
        actions: Vec::new(),
    }
}

fn graph_of(project: &str) -> egregore_client::GraphSnapshot {
    egregore_client::GraphSnapshot {
        project: project.into(),
        nodes: Vec::new(),
        edges: Vec::new(),
        finished_note: String::new(),
    }
}

#[test]
fn a_mod_reads_the_work_a_work_item_and_a_graph() {
    with_a_runtime_dir("mod_reads_factory");
}

#[gpui::test]
fn mod_reads_factory(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("mod_reads_factory") {
        return;
    }
    let daemon = daemon_with(&[]);
    daemon.answers().issues = Some(vec![issue("Load the manifest")]);
    daemon.answers().graphs = vec![graph_of("acme/app")];
    let props = json!({
        "threads": [], "work": true,
        "items": ["acme/app#4", "acme/app#9"], "projects": ["acme/app", "acme/gone"],
    });
    let (_view, cx) = open_probe(cx, probe_block(props));

    let work = until(cx, "probe.work", "/issues/0/step", json!("pull_request"));
    let item = until(cx, "probe.item.acme/app#4", "/item/title", json!("Load the manifest"));
    let unknown = until(cx, "probe.item.acme/app#9", "/running", json!(true));
    let graph = until(cx, "probe.graph.acme/app", "/graph/project", json!("acme/app"));
    let unpolled = until(cx, "probe.graph.acme/gone", "/running", json!(true));

    assert_eq!(work["issues"][0]["conditions"][0]["waits_on"], "operator");
    assert_eq!((&item["item"]["history"], &item["item"]["spec"]), (&json!([]), &json!(null)));
    assert_eq!(unknown, json!({ "running": true, "error": null, "item": null }));
    assert_eq!(graph["graph"]["issues"], json!([]));
    assert_eq!(unpolled, json!({ "running": true, "error": null, "graph": null }));
}

#[test]
fn a_mod_reads_the_usage_of_each_harness_with_its_times_in_milliseconds() {
    with_a_runtime_dir("mod_reads_usage");
}

#[gpui::test]
fn mod_reads_usage(cx: &mut gpui::TestAppContext) {
    use egregore_client::{AllowanceLimit, Cooldown, HarnessUsage, LimitWindow, RoleTokens};
    use serde_json::json;
    if !running_alone("mod_reads_usage") {
        return;
    }
    let daemon = daemon_with(&[]);
    daemon.answers().usage = vec![HarnessUsage {
        id: "claude".into(),
        limits: vec![
            AllowanceLimit { window: LimitWindow::Week, group: None, used_percent: 62, resets_at: Some(90) },
            AllowanceLimit {
                window: LimitWindow::FiveHour,
                group: Some("Gemini Models".into()),
                used_percent: 0,
                resets_at: None,
            },
        ],
        cooldowns: vec![Cooldown { harness: "claude".into(), model: Some("fable".into()), until: 70 }],
        tokens: vec![RoleTokens { role: "archon".into(), archon: Some("herald".into()), output: 41_000 }],
    }];
    let (_view, cx) = open_probe(cx, probe_block(json!({ "threads": [], "usage": true })));

    let usage = until(cx, "probe.usage", "/running", json!(true));

    let claude = json!({
        "id": "claude",
        "limits": [
            { "window": "week", "group": null, "used": 62, "resets_at": 90_000 },
            { "window": "five_hour", "group": "Gemini Models", "used": 0, "resets_at": null },
        ],
        "cooldowns": [{ "model": "fable", "until": 70_000 }],
        "tokens": [{ "role": "archon", "archon": "herald", "output": 41_000 }],
    });
    assert_eq!(usage, json!({ "running": true, "error": null, "harnesses": [claude] }));
}

#[test]
fn a_mod_reads_who_a_reply_can_mention() {
    with_a_runtime_dir("mod_reads_mention_names");
}

#[gpui::test]
fn mod_reads_mention_names(cx: &mut gpui::TestAppContext) {
    use egregore_client::{MentionKind, MentionName};
    use serde_json::json;
    if !running_alone("mod_reads_mention_names") {
        return;
    }
    // Setup
    let daemon = daemon_with(&[]);
    let name = |name: &str, kind, about: &str, project: Option<&str>| MentionName {
        name: name.into(),
        kind,
        about: about.into(),
        project: project.map(str::to_owned),
    };
    daemon.answers().mention_names = vec![
        name("aeon", MentionKind::Aeon, "Watches every agent", None),
        name("issue-4", MentionKind::Agent, "Store the tags", Some("acme/app")),
    ];

    // Execute
    let (_view, cx) = open_probe(cx, probe_block(json!({ "threads": [], "mentions": true })));
    let read = until(cx, "probe.mentions", "/running", json!(true));

    // Assert
    let names = json!([
        { "name": "aeon", "kind": "aeon", "about": "Watches every agent", "project": null },
        { "name": "issue-4", "kind": "agent", "about": "Store the tags", "project": "acme/app" },
    ]);
    assert_eq!(read, json!({ "running": true, "error": null, "names": names }));
}

#[test]
fn a_new_state_reaches_a_mod_without_a_refresh_while_the_daemon_polls_and_while_it_is_paused() {
    with_a_runtime_dir("work_changes_reach_mod");
}

#[gpui::test]
fn work_changes_reach_mod(cx: &mut gpui::TestAppContext) {
    use egregore_client::DaemonPollingState;
    use serde_json::json;
    if !running_alone("work_changes_reach_mod") {
        return;
    }
    let daemon = daemon_with(&[]);
    daemon.answers().issues = Some(Vec::new());
    let (_view, cx) = open_probe(cx, probe_block(json!({ "threads": [], "work": true })));
    until(cx, "probe.work", "/running", json!(true));

    for (polling, title) in [(DaemonPollingState::Polling, "First"), (DaemonPollingState::Paused, "Second")] {
        daemon.answers().polling = polling;
        daemon.answers().issues = Some(vec![issue(title)]);
        until(cx, "probe.work", "/issues/0/title", json!(title));
    }
}

#[test]
fn a_daemon_that_has_not_read_its_projects_is_running_and_says_so() {
    with_a_runtime_dir("factory_not_read_yet");
}

#[gpui::test]
fn factory_not_read_yet(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("factory_not_read_yet") {
        return;
    }
    let _daemon = daemon_with(&[]);
    let (_view, cx) = open_probe(cx, probe_block(json!({ "threads": [], "work": true })));

    let work = until(cx, "probe.work", "/running", json!(true));

    assert!(work["error"].as_str().unwrap().contains("has not read its projects yet"), "{work}");
    assert_eq!(work["issues"], json!([]));
}

#[test]
fn a_work_item_and_a_graph_are_read_only_while_a_loaded_copy_asks_for_them() {
    with_a_runtime_dir("closed_copy_stops_reading_factory");
}

#[gpui::test]
fn closed_copy_stops_reading_factory(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("closed_copy_stops_reading_factory") {
        return;
    }
    let daemon = daemon_with(&[]);
    daemon.answers().issues = Some(vec![issue("Read")]);
    let (view, cx) = open_probe(cx, probe_block(json!({ "threads": [] })));
    until(cx, "probe.inbox", "/running", json!(true));
    after_reads(cx, &daemon, 1);
    let factory_reads = |daemon: &crate::daemon::fake::FakeDaemon| {
        let asked = daemon.answers().asked.clone();
        asked.into_iter().filter(|read| read.starts_with("item ") || read.starts_with("graph ")).collect::<Vec<_>>()
    };
    let before_any_asked = factory_reads(&daemon);
    view.update_in(cx, |this, window, cx| {
        let props = json!({ "at": "popup", "threads": [], "items": ["acme/app#4"], "projects": ["acme/app"] });
        this.open_overlay("popup".into(), json!({ "mod": "daemon-probe", "props": props }), window, cx);
    });
    until(cx, "popup.item.acme/app#4", "/item/title", json!("Read"));

    view.update_in(cx, |this, window, cx| this.close_overlay("popup", window, cx));
    // A read that began before the popup closed may still ask for its keys.
    after_reads(cx, &daemon, 2);
    daemon.answers().asked.clear();
    after_reads(cx, &daemon, 2);

    assert!(before_any_asked.is_empty(), "{before_any_asked:?}");
    let after_it_closed = factory_reads(&daemon);
    assert!(after_it_closed.is_empty(), "{after_it_closed:?}");
}

/// Listens on a socket of the daemon and answers nothing. The receiver hears when the first client closes.
fn silent_listener(service: &str) -> std::sync::mpsc::Receiver<()> {
    let path = egregore_contracts::xdg::runtime_socket_path(service).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
    let (closed, closes) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut connection, _) = listener.accept().unwrap();
        // Ends when the client closes, after what it sent.
        std::io::copy(&mut connection, &mut std::io::sink()).unwrap();
        closed.send(()).unwrap();
    });
    closes
}

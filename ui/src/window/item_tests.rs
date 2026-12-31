use crate::daemon::fake::bare_item;
use egregore_client::{
    Step, WaitsOn, WorkAgent, WorkChange, WorkCondition, WorkItem, WorkPullRequest, WorkSpec, WorkStepChange,
};

/// Returns the item of `acme/egregore#<number>` at `step`, which waits on nothing.
fn work_item(number: u64, step: Step) -> WorkItem {
    let issue = egregore_client::WorkIssue {
        id: format!("acme/egregore#{number}"),
        project: "acme/egregore".into(),
        issue: format!("#{number}"),
        url: Some(format!("https://github.com/acme/egregore/issues/{number}")),
        step,
        conditions: Vec::new(),
        ..issue("Merge guarded files")
    };
    bare_item(issue)
}

fn agent(stage: &str, terminal: &str) -> WorkAgent {
    WorkAgent {
        name: format!("{stage}-528"),
        terminal: terminal.into(),
        stage: Some(stage.into()),
        harness: "claude".into(),
        model: Some("opus".into()),
    }
}

/// Returns a thread about `#528` that asks a question of its own.
fn question_thread(id: &str) -> FakeThread {
    FakeThread { parent_ref: "acme/egregore#528".into(), ..note_thread(id) }
}

fn spec_thread() -> FakeThread {
    let mut thread = FakeThread::new("spec", "A spec");
    if let AttachmentPayload::SpecDraft { repo, issue, .. } = &mut thread.attachments[0].payload {
        (*repo, *issue) = ("acme/egregore".into(), "#528".into());
    }
    thread
}

/// Makes the daemon list `item` as its only issue.
fn serve_item(daemon: &FakeDaemon, item: WorkItem) {
    serve_queue(daemon, vec![item]);
}

/// Opens the page of `item` over a daemon that serves it and `threads`.
fn open_item(
    cx: &mut gpui::TestAppContext,
    item: WorkItem,
    threads: Vec<FakeThread>,
) -> (gpui::Entity<super::AppWindow>, FakeDaemon, &mut gpui::VisualTestContext) {
    let daemon = inbox_daemon(threads);
    let props = serde_json::json!({ "item": item.issue.id });
    serve_item(&daemon, item);
    let (view, cx) = open_inbox_window(cx);
    script(&view, cx, "page.open", serde_json::json!({ "name": "Issue", "title": "#528", "props": props }));
    once_drawn(cx, "item-title");
    (view, daemon, cx)
}

/// Waits until the page `item` of the active tab shows `issue`.
fn once_on_item(view: &gpui::Entity<super::AppWindow>, cx: &mut gpui::VisualTestContext, name: &str) {
    once(cx, &format!("the page of {name}"), |cx| {
        let tab = view.update(cx, |this, _| this.model.active_tab().map(|tab| tab.name.clone()));
        (tab.as_deref() == Some(name) && drawn(cx, "item-title").is_some()).then_some(())
    });
}

/// Returns the views of the terminals that a page draws as `element`, with their addresses.
fn page_terminals(
    view: &gpui::Entity<super::AppWindow>,
    cx: &mut gpui::VisualTestContext,
    element: &str,
) -> Vec<(String, gpui::Entity<crate::terminal::TerminalView>)> {
    view.update(cx, |this, _| {
        let terms = this.terms.iter().filter(|(slot, _)| slot.ends_with(&format!("#terminal:{element}")));
        terms.map(|(_, term)| (term.address.clone(), term.view.clone())).collect()
    })
}

#[test]
fn an_issue_number_in_the_inbox_opens_the_page_of_a_known_issue() {
    with_a_runtime_dir("item_from_inbox");
}

#[gpui::test]
fn item_from_inbox(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_from_inbox") {
        return;
    }
    // Setup
    let daemon = inbox_daemon(vec![question_thread("thr-1")]);
    serve_item(&daemon, work_item(528, Step::Implementation));
    let (view, cx) = open_inbox_page(cx, "Inbox");

    // Execute
    click(cx, "from-thr-1");

    // Assert
    once_on_item(&view, cx, "#528");
}

#[test]
fn a_number_typed_in_the_search_opens_the_page_and_closes_the_search() {
    with_a_runtime_dir("item_from_search");
}

#[gpui::test]
fn item_from_search(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_from_search") {
        return;
    }
    // Setup
    let daemon = inbox_daemon(Vec::new());
    serve_item(&daemon, work_item(547, Step::Queued));
    let (view, cx) = open_inbox_window(cx);
    after_reads(cx, &daemon, 1);
    script(&view, cx, "app.palette", serde_json::json!({}));
    once_drawn(cx, "palette-rows");

    // Execute
    cx.simulate_input("547");
    tick(cx);
    cx.simulate_keystrokes("enter");

    // Assert
    once_on_item(&view, cx, "#547");
    assert_eq!(open_overlays(&view, cx), Vec::<String>::new());
}

#[test]
fn answers_lead_through_the_questions_to_the_session_and_undo_leads_back() {
    with_a_runtime_dir("item_questions");
}

#[gpui::test]
fn item_questions(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_questions") {
        return;
    }
    // Setup
    let threads = vec![question_thread("thr-1"), question_thread("thr-2")];
    let (_view, daemon, cx) = open_item(cx, work_item(528, Step::Implementation), threads);

    // Execute and assert: each answer shows the next question, and the last one the session.
    click(cx, "bar-att-thr-1-0");
    once_drawn(cx, "bar-att-thr-2-0");
    wait_out_the_pause(cx);
    click(cx, "bar-att-thr-2-0");
    once_gone(cx, "item-tab-question");
    assert!(drawn(cx, "item-answer").is_none());
    let answered = ["att-thr-1", "att-thr-2"].map(|id| verdict_on(id, "ack", None, ""));
    assert_eq!(once_changed(cx, &daemon, 2), answered);

    // Execute and assert: each undo brings a question back.
    for (undone, shown) in [(2, "bar-att-thr-2-0"), (1, "bar-att-thr-1-0")] {
        daemon.answers().held.retain(|held| held.id != undone);
        once_drawn(cx, shown);
    }
}

#[test]
fn a_picked_tab_stays_over_the_next_read() {
    with_a_runtime_dir("item_picked_tab");
}

#[gpui::test]
fn item_picked_tab(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_picked_tab") {
        return;
    }
    // Setup
    let spec = WorkSpec { revision: 2, author: "scribe".into(), text: "# Spec".into(), created_at: 1, ruling: None };
    let item = WorkItem { spec: Some(spec), ..work_item(528, Step::Implementation) };
    let (_view, daemon, cx) = open_item(cx, item, vec![question_thread("thr-1")]);
    once_drawn(cx, "bar-att-thr-1-0");

    // Execute
    click(cx, "item-tab-spec");
    once_drawn(cx, "item-revision");
    daemon.answers().thread("thr-1").replies.push("Hm.".into());
    after_reads(cx, &daemon, 2);
    tick(cx);

    // Assert
    assert!(drawn(cx, "item-spec").is_some());
}

#[test]
fn keys_typed_in_the_session_reach_the_terminal_of_the_agent() {
    with_a_runtime_dir("item_session_keys");
}

#[gpui::test]
fn item_session_keys(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_session_keys") {
        return;
    }
    // Setup
    let agents = vec![agent("spec", "t1"), agent("implement", "t2")];
    let item = WorkItem { agents, ..work_item(528, Step::Implementation) };
    let (view, daemon, cx) = open_item(cx, item, Vec::new());
    let term = once(cx, "the terminal of the implementer", |cx| {
        page_terminals(&view, cx, "session").into_iter().find_map(|(address, term)| (address == "t2").then_some(term))
    });
    let frames = term.update(cx, |term, _| term.connect_test_program());

    // Execute
    let session = once_drawn(cx, "item-session");
    cx.simulate_click(session.center(), gpui::Modifiers::default());
    tick(cx);
    cx.simulate_input("a");
    after_reads(cx, &daemon, 2);
    tick(cx);
    cx.simulate_input("b");

    // Assert
    assert_eq!(super::TerminalView::typed_input(frames), "ab");
    assert_eq!(page_terminals(&view, cx, "session").len(), 1);
}

#[test]
fn a_thread_that_comes_first_does_not_take_the_place_of_the_one_typed_in() {
    with_a_runtime_dir("item_typing_holds");
}

#[gpui::test]
fn item_typing_holds(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_typing_holds") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_item(cx, work_item(528, Step::Implementation), vec![question_thread("thr-1")]);
    // An input tells of its focus only in an active window.
    cx.update(|window, _| window.activate_window());
    let send = once_drawn(cx, "send-thr-1");
    tick(cx);

    // Execute
    cx.simulate_click(gpui::point(send.left() - gpui::px(60.), send.center().y), gpui::Modifiers::default());
    tick(cx);
    cx.simulate_input("Use ");
    daemon.answers().threads.insert(0, question_thread("thr-2"));
    after_reads(cx, &daemon, 2);
    tick(cx);
    cx.simulate_input("forks");
    cx.simulate_keystrokes("enter");

    // Assert
    assert_eq!(once_changed(cx, &daemon, 1), [reply_to("thr-1", "Use forks")]);
}

#[test]
fn a_press_meant_for_a_question_does_not_answer_the_one_that_took_its_place() {
    with_a_runtime_dir("item_swap_pauses");
}

#[gpui::test]
fn item_swap_pauses(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_swap_pauses") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_item(cx, work_item(528, Step::Implementation), vec![question_thread("thr-1")]);
    once_drawn(cx, "bar-att-thr-1-0");

    // Execute
    daemon.answers().threads.insert(0, question_thread("thr-2"));
    once_drawn(cx, "bar-att-thr-2-0");
    click(cx, "bar-att-thr-2-0");
    wait_out_the_pause(cx);
    click(cx, "bar-att-thr-2-0");

    // Assert
    assert_eq!(once_changed(cx, &daemon, 1), [verdict_on("att-thr-2", "ack", None, "")]);
}

#[test]
fn an_issue_that_is_no_longer_listed_waits_for_nobody_and_has_no_live_session() {
    with_a_runtime_dir("item_unlisted_ends");
}

#[gpui::test]
fn item_unlisted_ends(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_unlisted_ends") {
        return;
    }
    // Setup
    let mut item = WorkItem { agents: vec![agent("repair", "t2")], ..work_item(528, Step::PullRequest) };
    item.issue.conditions = vec![WorkCondition {
        name: "held_by_review_triage".into(),
        reason: "too large".into(),
        waits_on: WaitsOn::Operator,
        until: None,
    }];
    let (view, daemon, cx) = open_item(cx, item, Vec::new());
    once_drawn(cx, "item-tab-review");

    // Execute
    {
        let mut answers = daemon.answers();
        answers.issues = Some(Vec::new());
        answers.items.clear();
    }
    once_gone(cx, "item-tab-review");

    // Assert
    assert!(drawn(cx, "item-condition").is_none());
    assert!(drawn(cx, "item-tab-session").is_some());
    assert!(page_terminals(&view, cx, "session").is_empty());
}

#[test]
fn a_spec_is_approved_from_the_page() {
    with_a_runtime_dir("item_approves_spec");
}

#[gpui::test]
fn item_approves_spec(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_approves_spec") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_item(cx, work_item(528, Step::SpecReview), vec![spec_thread()]);
    once_drawn(cx, "item-revision");

    // Execute
    click(cx, "bar-att-1-0");

    // Assert
    assert_eq!(once_changed(cx, &daemon, 1), [verdict_on("att-1", "approve", None, "")]);
}

#[test]
fn a_spec_is_refused_from_the_page_with_a_reason() {
    with_a_runtime_dir("item_refuses_spec");
}

#[gpui::test]
fn item_refuses_spec(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_refuses_spec") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_item(cx, work_item(528, Step::SpecReview), vec![spec_thread()]);

    // Execute
    click(cx, "bar-att-1-1");
    tick(cx);
    cx.simulate_input("No tests");
    cx.simulate_keystrokes("enter");

    // Assert
    assert_eq!(once_changed(cx, &daemon, 1), [verdict_on("att-1", "refuse", None, "No tests")]);
}

#[test]
fn the_page_follows_the_issue_and_keeps_it_once_it_is_unlisted() {
    with_a_runtime_dir("item_follows_steps");
}

#[gpui::test]
fn item_follows_steps(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_follows_steps") {
        return;
    }
    // Setup
    let spec = WorkSpec { revision: 1, author: "scribe".into(), text: "# Spec".into(), created_at: 1, ruling: None };
    let at = |step| WorkItem { spec: Some(spec.clone()), ..work_item(528, step) };
    let (_view, daemon, cx) = open_item(cx, at(Step::SpecReview), Vec::new());
    once_drawn(cx, "item-spec");

    // Execute and assert
    serve_item(&daemon, WorkItem { agents: vec![agent("implement", "t2")], ..at(Step::Implementation) });
    once_drawn(cx, "item-session");
    serve_item(&daemon, at(Step::Merged));
    once_gone(cx, "item-spec");
    {
        let mut answers = daemon.answers();
        answers.issues = Some(Vec::new());
        answers.items.clear();
    }
    after_reads(cx, &daemon, 2);
    tick(cx);
    assert!(drawn(cx, "item-title").is_some());
}

#[test]
fn a_held_pull_request_shows_why_and_a_link_and_cannot_be_approved_here() {
    with_a_runtime_dir("item_held_pull_request");
}

#[gpui::test]
fn item_held_pull_request(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_held_pull_request") {
        return;
    }
    // Setup
    let mut item = work_item(528, Step::PullRequest);
    item.issue.conditions = vec![WorkCondition {
        name: "held_by_review_triage".into(),
        reason: "review triage holds it: the change is larger than 1,500 lines".into(),
        waits_on: WaitsOn::Operator,
        until: None,
    }];
    let url = "https://github.com/acme/egregore/pull/595".to_owned();
    item.pull_request = Some(WorkPullRequest { number: 595, url: url.clone() });

    // Execute
    let (_view, _daemon, cx) = open_item(cx, item, Vec::new());
    once_drawn(cx, "item-review");
    click(cx, "item-review-link");

    // Assert
    assert_eq!(cx.opened_url(), Some(url));
    assert!(drawn(cx, "item-answer").is_none());
}

#[test]
fn typed_text_and_the_keyboard_survive_a_read() {
    with_a_runtime_dir("item_typed_text");
}

#[gpui::test]
fn item_typed_text(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_typed_text") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_item(cx, work_item(528, Step::Implementation), vec![question_thread("thr-1")]);
    let send = once_drawn(cx, "send-thr-1");
    tick(cx);

    // Execute
    cx.simulate_click(gpui::point(send.left() - gpui::px(60.), send.center().y), gpui::Modifiers::default());
    tick(cx);
    cx.simulate_input("Use ");
    daemon.answers().thread("thr-1").replies.push("Hm.".into());
    after_reads(cx, &daemon, 2);
    tick(cx);
    cx.simulate_input("forks");
    cx.simulate_keystrokes("enter");

    // Assert
    assert_eq!(once_changed(cx, &daemon, 1), [reply_to("thr-1", "Use forks")]);
}

#[test]
fn the_reply_field_of_an_issue_lists_the_agents_and_escape_closes_the_list_before_the_field() {
    with_a_runtime_dir("item_names");
}

#[gpui::test]
fn item_names(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_names") {
        return;
    }
    // Setup
    let (_view, daemon, cx) = open_item(cx, work_item(528, Step::Implementation), vec![question_thread("thr-1")]);
    daemon.answers().mention_names = mention_names();
    // An input tells of its focus only in an active window.
    cx.update(|window, _| window.activate_window());
    after_reads(cx, &daemon, 1);
    let send = once_drawn(cx, "send-thr-1");
    tick(cx);

    // Execute
    cx.simulate_click(gpui::point(send.left() - gpui::px(60.), send.center().y), gpui::Modifiers::default());
    tick(cx);
    cx.simulate_input("@fuzz");
    once_drawn(cx, "inbox-names");
    cx.simulate_keystrokes("enter");
    once_gone(cx, "inbox-names");
    cx.simulate_input("@");
    once_drawn(cx, "inbox-names");
    cx.simulate_keystrokes("escape");
    once_gone(cx, "inbox-names");
    cx.simulate_input(" go");
    cx.simulate_keystrokes("enter");

    // Assert
    assert_eq!(once_changed(cx, &daemon, 1), [reply_to("thr-1", "@fuzzing @ go")]);
}

#[test]
fn without_a_daemon_the_page_of_an_issue_says_so_and_answers_nothing() {
    with_a_runtime_dir("item_no_daemon");
}

#[gpui::test]
fn item_no_daemon(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_no_daemon") {
        return;
    }
    // Setup
    let (_view, mut daemon, cx) =
        open_item(cx, work_item(528, Step::Implementation), vec![question_thread("thr-1")]);
    once_drawn(cx, "bar-att-thr-1-0");

    // Execute
    daemon.stop();
    once_drawn(cx, "item-error");
    click(cx, "bar-att-thr-1-0");
    tick(cx);

    // Assert
    assert_eq!(board_changes(&daemon), Vec::<serde_json::Value>::new());
    assert!(drawn(cx, "item-title").is_some());
}

#[test]
fn an_issue_that_egregore_does_not_list_has_a_page_that_says_so() {
    with_a_runtime_dir("item_unlisted");
}

#[gpui::test]
fn item_unlisted(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_unlisted") {
        return;
    }
    // Setup
    let daemon = inbox_daemon(Vec::new());
    daemon.answers().issues = Some(Vec::new());
    let (view, cx) = open_inbox_window(cx);

    // Execute
    let args = serde_json::json!({ "name": "Issue", "props": { "item": "acme/egregore#1" } });
    script(&view, cx, "page.open", args);

    // Assert
    once_drawn(cx, "item-text-quiet");
    assert!(drawn(cx, "item-title").is_none());
}

#[test]
fn the_page_starts_holds_and_pauses_its_issue() {
    with_a_runtime_dir("item_acts");
}

#[gpui::test]
fn item_acts(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_acts") {
        return;
    }
    // Setup
    const MENU: &str = "item-menu-acme/egregore#528";
    let (_view, daemon, cx) = open_item(cx, startable(528), Vec::new());

    // Execute and assert: what the page of a queued issue offers.
    click(cx, "item-hold-acme/egregore#528");
    once_changed(cx, &daemon, 1);
    click(cx, MENU);
    click(cx, &format!("{MENU}-start-skip-both"));
    once_gone(cx, "item-act-acme/egregore#528");

    // Execute and assert: what it offers once an agent works.
    serve_item(&daemon, at_work(528));
    once_gone(cx, MENU);
    click(cx, "item-act-acme/egregore#528");
    let expected = ["change_issue Hold acme/egregore#528", "start_issue acme/egregore#528 triage slots", "change_issue Pause acme/egregore#528"];
    assert_eq!(once_changed(cx, &daemon, 3), expected);
}

#[test]
fn the_page_approves_an_own_hold_and_starts_an_under_specified_issue_anyway() {
    with_a_runtime_dir("item_answers_work");
}

#[gpui::test]
fn item_answers_work(cx: &mut gpui::TestAppContext) {
    if !running_alone("item_answers_work") {
        return;
    }
    // Setup
    let of_528 = |ask| WorkForOperator { issue: Some("acme/egregore#528".into()), ..work_for_operator("work", "#528", ask) };
    let (_view, daemon, cx) = open_item(cx, waiting_with(startable(528), "under_specified"), Vec::new());
    daemon.answers().for_operator = Some(vec![of_528(OperatorAsk::UnderSpecifiedIssue)]);

    // Execute
    once_drawn(cx, "item-tab-work");
    click(cx, "bar-start-work");
    once_changed(cx, &daemon, 1);
    let mut held = waiting_with(work_item(528, Step::PullRequest), "held_by_operator");
    held.issue.actions = vec![IssueActionKind::Release];
    serve_item(&daemon, held);
    daemon.answers().for_operator = Some(vec![of_528(OperatorAsk::HeldPullRequest { hold: PullRequestHold::Operator, size: None })]);
    once_drawn(cx, "bar-approve-work");
    click(cx, "bar-approve-work");

    // Assert
    let expected = ["start_issue acme/egregore#528 triage", "change_issue Release acme/egregore#528"];
    assert_eq!(once_changed(cx, &daemon, 2), expected);
}

/// Returns the issues of the page's prototype, each at another step.
fn items_of_the_prototype(now: u64) -> Vec<WorkItem> {
    let ago = |minutes: u64| now - minutes * 60;
    let condition = |name: &str, reason: &str, waits_on| WorkCondition {
        name: name.into(),
        reason: reason.into(),
        waits_on,
        until: None,
    };
    let entered = |step, minutes, waited_on| WorkStepChange { step, at: ago(minutes), waited_on };
    let change = |minutes, subject: &str, field: &str, new: &str, reason: &str| WorkChange {
        id: 0,
        at: ago(minutes),
        subject: subject.into(),
        field: field.into(),
        old: None,
        new: Some(new.into()),
        reason: (!reason.is_empty()).then(|| reason.into()),
    };
    let sample = |number, title: &str, step, conditions| {
        let mut item = work_item(number, step);
        item.issue.title = Some(title.into());
        item.issue.conditions = conditions;
        item.issue.labels = vec!["bug".into(), "p1".into()];
        item.issue.actions = match step {
            Step::Queued => vec![IssueActionKind::Start, IssueActionKind::Hold, IssueActionKind::RemoveFromQueue],
            Step::Merged => Vec::new(),
            Step::Spec | Step::SpecReview | Step::Implementation | Step::PullRequest => {
                vec![IssueActionKind::Pause, IssueActionKind::Hold]
            }
        };
        item
    };
    let session = |stage: &str, number: u64| WorkAgent {
        name: format!("{stage}-{number}"),
        terminal: std::env::var("EGREGORE_SAMPLE_TERMINAL").unwrap_or_default(),
        stage: Some(stage.into()),
        harness: "claude".into(),
        model: Some("claude-opus-5-6".into()),
    };
    let spec = |revision, minutes| {
        let text = "A servitor cannot merge `main` when `main` changed a guarded file, because the sandbox mounts those \
                    files read-only.\n\n### Files\n\n```\ncrates/factory/workflows/src/\n  conflict_repair.rs     writes \
                    the guarded files before the hand-over\n```\n\n### Steps\n\n1. Read the list of guarded files from \
                    `main`, and not from the branch.\n2. Write each file that differs from `main` into the worktree.\n";
        Some(WorkSpec { revision, author: "spec-528".into(), text: text.into(), created_at: ago(minutes), ruling: None })
    };
    let title = "Let servitors merge the default branch when it changed guarded files";
    let question = condition("question", "question q-12", WaitsOn::Operator);
    let held = "review triage holds it: the change is larger than 1,500 lines";
    vec![
        WorkItem {
            agents: vec![session("implement", 528)],
            spec: spec(2, 290),
            steps: vec![
                entered(Step::Queued, 655, None),
                entered(Step::Spec, 651, Some(WaitsOn::Egregore)),
                entered(Step::SpecReview, 590, Some(WaitsOn::Agent)),
                entered(Step::Implementation, 290, Some(WaitsOn::Aeon)),
            ],
            history: vec![
                change(652, "#528", "issue triage", "ready", ""),
                change(650, "#528/spec-528", "spec", "working", "claude opus high"),
                change(591, "#528", "spec", "submitted", ""),
                change(560, "#528", "spec review", "denied", "AC2 had no test"),
                change(330, "#528", "spec", "submitted", ""),
                change(290, "#528", "spec review", "approved", ""),
                change(285, "#528/impl-528", "implement", "working", "claude opus high"),
            ],
            ..sample(528, title, Step::Implementation, vec![question, condition("implementing", "implementing", WaitsOn::Agent)])
        },
        WorkItem {
            spec: spec(1, 70),
            ..sample(547, "Update oneironautics together with egregore", Step::SpecReview, vec![condition(
                "spec_with_operator",
                "its spec waits for the operator's verdict",
                WaitsOn::Operator,
            )])
        },
        WorkItem {
            agents: vec![session("implement", 391)],
            ..sample(
                391,
                "A red default branch the project cannot fix stops every dispatch, and nothing overrides it",
                Step::Implementation,
                vec![condition("implementing", "implementing", WaitsOn::Agent)],
            )
        },
        WorkItem {
            pull_request: Some(WorkPullRequest { number: 595, url: "https://example.com/595".into() }),
            steps: vec![
                entered(Step::Implementation, 420, None),
                entered(Step::PullRequest, 298, Some(WaitsOn::Agent)),
            ],
            history: vec![
                change(419, "#594/impl-594", "implement", "working", ""),
                change(298, "PR 595", "state", "open", ""),
                change(262, "PR 595", "CI", "passed", ""),
                change(255, "PR 595", "review triage", "held", "the change is larger than 1,500 lines"),
            ],
            ..sample(594, "Fix the low-severity bugs the audit confirmed", Step::PullRequest, vec![condition(
                "held_by_review_triage",
                held,
                WaitsOn::Operator,
            )])
        },
        sample(585, "Run the mutation tests of the window on 4 runners", Step::Queued, vec![condition(
            "open_blockers",
            "blocked by #528",
            WaitsOn::Egregore,
        )]),
        sample(544, "Have agents run the mutation tests once before opening a pull request", Step::Queued, vec![condition(
            "under_specified",
            "issue triage found it under-specified",
            WaitsOn::Operator,
        )]),
    ]
}

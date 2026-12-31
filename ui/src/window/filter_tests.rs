const FILTER_MANIFEST: &str = "\
[pickup]
# Only what an agent can do alone.
labels = [\"agent\"]
";

/// Runs `name` alone, with a runtime directory and a machine config that lists `acme/app`, which has a filter, and
/// `acme/web`, which has none.
fn with_two_projects(name: &str) {
    let dir = crate::test_tmp().join(format!("egregore-ui-{name}-{}", std::process::id()));
    let sockets = egregore_test_support::temp_socket_dir("ui-filter");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&sockets).unwrap();
    let [app, web] = ["app", "web"].map(|folder| dir.join(folder));
    let machine = format!("[projects.\"acme/app\"]\npath = {app:?}\n[projects.\"acme/web\"]\npath = {web:?}\n");
    for (path, text) in [
        (dir.join("egregore/config.toml"), machine.as_str()),
        (app.join(".agents/egregore.toml"), FILTER_MANIFEST),
        (web.join(".agents/egregore.toml"), "default_branch = \"trunk\" # not main\n"),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let home = dir.to_str().unwrap();
    in_own_process_with(
        name,
        &[("XDG_CONFIG_HOME", home), ("HOME", home), ("XDG_RUNTIME_DIR", sockets.to_str().unwrap())],
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&sockets);
}

/// Returns a daemon whose tracker has 20 open issues, and which counts `passing` in turn.
fn counting_daemon(passing: &[u32]) -> FakeDaemon {
    let daemon = inbox_daemon(Vec::new());
    serve_queue(&daemon, two_queued());
    daemon.answers().pickup_choices = Some(egregore_client::PickupChoices {
        open: 20,
        labels: ["agent", "later", "p1"].map(str::to_owned).into(),
        creators: ["alice", "bob"].map(str::to_owned).into(),
        statuses: ["Backlog", "Todo"].map(str::to_owned).into(),
    });
    daemon.answers().passing_pickup = passing.iter().map(|&count| Ok(count)).collect();
    daemon
}

/// Opens Home with the Filter panel, which shows `acme/app`.
fn open_filter(cx: &mut gpui::TestAppContext) -> (gpui::Entity<super::AppWindow>, &mut gpui::VisualTestContext) {
    let (view, cx) = open_inbox_page(cx, "Home");
    // The config watcher and the preview answer from threads of their own.
    cx.executor().allow_parking();
    click(cx, "queue-filter");
    once_drawn(cx, "queue-filter-panel");
    (view, cx)
}

fn once_shown(view: &gpui::Entity<super::AppWindow>, cx: &mut gpui::VisualTestContext, text: &str) {
    once(cx, text, |cx| text_of_the_mods(view, cx).contains(text).then_some(()));
}

/// Saves the draft of the panel, once egregore has checked it.
fn save_filter(cx: &mut gpui::VisualTestContext) {
    once(cx, "the save", |cx| {
        if let Some(button) = drawn(cx, "config-save") {
            cx.simulate_click(button.center(), gpui::Modifiers::default());
        }
        drawn(cx, "config-undo").map(drop)
    });
}

#[test]
fn a_changed_filter_is_counted_before_it_is_saved_and_its_draft_outlives_the_panel() {
    with_two_projects("filter_counts");
}

#[gpui::test]
fn filter_counts(cx: &mut gpui::TestAppContext) {
    if !running_alone("filter_counts") {
        return;
    }
    // Setup
    let daemon = counting_daemon(&[8, 3]);
    let (view, cx) = open_filter(cx);
    once_shown(&view, cx, "8 of 20 issues match");

    // Execute
    click(cx, "filter-priority-p1");
    once_shown(&view, cx, "3 of 20 issues match");
    click(cx, "queue-view");
    once_gone(cx, "queue-filter-panel");

    // Assert
    assert!(drawn(cx, "queue-view-panel").is_some());
    assert!(drawn(cx, "config-save").is_some());
    assert_eq!(page_file("app/.agents/egregore.toml"), FILTER_MANIFEST);
    assert_eq!(
        pickup_questions(&daemon),
        [
            "pickup_choices acme/app",
            r#"count_passing acme/app {"labels":["agent"]}"#,
            r#"count_passing acme/app {"labels":["agent"],"priority":["p1"]}"#,
        ]
    );
}

#[test]
fn a_saved_filter_keeps_the_comments_of_the_manifest_and_undo_puts_the_old_file_back() {
    with_two_projects("filter_saves");
}

#[gpui::test]
fn filter_saves(cx: &mut gpui::TestAppContext) {
    if !running_alone("filter_saves") {
        return;
    }
    // Setup
    let _daemon = counting_daemon(&[8, 9, 2, 8]);
    let (_view, cx) = open_filter(cx);

    // Execute: a label from the menu, and an author through the menu that adds a condition.
    once(cx, "the labels", |cx| {
        if drawn(cx, "filter-labels-add-later").is_none() {
            click(cx, "filter-labels-add");
            tick(cx);
        }
        drawn(cx, "filter-labels-add-later")
    });
    click(cx, "filter-labels-add-later");
    once_drawn(cx, "filter-labels-later");
    click(cx, "filter-add");
    click(cx, "filter-add-creator");
    click(cx, "filter-creator");
    click(cx, "filter-creator-bob");
    save_filter(cx);
    let saved = page_file("app/.agents/egregore.toml");
    click(cx, "config-undo");
    once_drawn(cx, "config-discard");
    let restored = page_file("app/.agents/egregore.toml");
    save_filter(cx);
    click(cx, "queue-filter");
    once_gone(cx, "config-undo");

    // Assert
    let written = FILTER_MANIFEST.replace("[\"agent\"]\n", "[\"agent\", \"later\"]\ncreator = \"bob\"\n");
    assert_eq!(saved, written);
    assert_eq!(restored, FILTER_MANIFEST);
    assert_eq!(page_file("app/.agents/egregore.toml"), written);
}

#[test]
fn the_panel_stays_on_its_project_while_the_machine_config_cannot_be_read() {
    with_two_projects("filter_keeps_project");
}

#[gpui::test]
fn filter_keeps_project(cx: &mut gpui::TestAppContext) {
    if !running_alone("filter_keeps_project") {
        return;
    }
    // Setup
    let _daemon = counting_daemon(&[8, 0]);
    let (_view, cx) = open_filter(cx);
    click(cx, "filter-project-acme/web");
    once_gone(cx, "filter-row-labels");
    let machine = page_file("egregore/config.toml");

    // Execute and assert: the reason stands in the panel.
    std::fs::write(config_home().join("egregore/config.toml"), "[projects").unwrap();
    once_drawn(cx, "filter-error");

    // Execute and assert: the same project, which has no label, once the file is repaired.
    std::fs::write(config_home().join("egregore/config.toml"), machine).unwrap();
    once_drawn(cx, "filter-row-priority");
    assert!(drawn(cx, "filter-row-labels").is_none());
}

#[test]
fn a_search_that_egregore_refuses_cannot_be_saved_and_the_panel_says_why() {
    with_two_projects("filter_refuses");
}

#[gpui::test]
fn filter_refuses(cx: &mut gpui::TestAppContext) {
    if !running_alone("filter_refuses") {
        return;
    }
    // Setup
    let _daemon = counting_daemon(&[8]);
    let (_view, cx) = open_filter(cx);
    click(cx, "filter-add");
    click(cx, "filter-add-raw");

    // Execute
    click(cx, "filter-raw");
    tick(cx);
    cx.simulate_input("is:closed");
    cx.simulate_keystrokes("enter");
    once_drawn(cx, "save-error");
    click(cx, "config-save");
    tick(cx);

    // Assert
    assert!(drawn(cx, "config-undo").is_none());
    assert_eq!(page_file("app/.agents/egregore.toml"), FILTER_MANIFEST);
}

#[test]
fn without_a_daemon_a_project_without_a_filter_says_that_it_does_not_start_and_takes_its_first_one() {
    with_two_projects("filter_starts_a_project");
}

#[gpui::test]
fn filter_starts_a_project(cx: &mut gpui::TestAppContext) {
    if !running_alone("filter_starts_a_project") {
        return;
    }
    // Setup
    let (view, cx) = open_filter(cx);
    let of_app = text_of_the_mods(&view, cx);

    // Execute
    click(cx, "filter-project-acme/web");
    once_shown(&view, cx, "egregore will not start until this has a filter.");
    click(cx, "filter-priority-p0");
    save_filter(cx);
    let saved = page_file("web/.agents/egregore.toml");
    click(cx, "filter-project-acme/app");
    once_drawn(cx, "filter-labels-agent");

    // Assert
    assert!(!of_app.contains("egregore will not start"), "{of_app}");
    assert_eq!(saved, "default_branch = \"trunk\" # not main\n\n[pickup]\npriority = [\"p0\"]\n");
    assert_eq!(page_file("app/.agents/egregore.toml"), FILTER_MANIFEST);
}

#[test]
fn everything_takes_the_place_of_the_other_conditions_until_it_is_pressed_again() {
    with_two_projects("filter_takes_everything");
}

#[gpui::test]
fn filter_takes_everything(cx: &mut gpui::TestAppContext) {
    if !running_alone("filter_takes_everything") {
        return;
    }
    // Setup
    let daemon = counting_daemon(&[8, 20, 8]);
    let (view, cx) = open_filter(cx);
    once_shown(&view, cx, "8 of 20 issues match");

    // Execute
    click(cx, "filter-everything");
    once_shown(&view, cx, "20 of 20 issues match");
    let has_rows = drawn(cx, "filter-row-priority").is_some() || drawn(cx, "filter-row-labels").is_some();
    click(cx, "filter-everything");
    once_drawn(cx, "filter-labels-agent");

    // Assert
    assert!(!has_rows);
    assert!(drawn(cx, "config-discard").is_none(), "the filter is the one of the file again");
    assert_eq!(pickup_questions(&daemon)[2], r#"count_passing acme/app {"unfiltered":true}"#);
}

#[test]
fn the_queue_step_on_config_opens_the_filter_of_its_project() {
    with_two_projects("config_opens_filter");
}

#[gpui::test]
fn config_opens_filter(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_opens_filter") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    page.go("global", "flow");
    let has_button_on_global = page.bounds("open-filter").is_some();

    // Execute
    page.press("place-acme/web");
    page.press("open-filter");

    // Assert
    page.shows("egregore will not start until this has a filter.");
    assert!(page.bounds("queue-filter-panel").is_some());
    assert!(!has_button_on_global);
}

#[test]
fn the_filter_of_a_project_added_since_home_was_shown_opens_in_place_of_the_graph() {
    with_two_projects("config_opens_filter_of_new_project");
}

#[gpui::test]
fn config_opens_filter_of_new_project(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_opens_filter_of_new_project") {
        return;
    }
    // Setup
    let (mut page, space) = ConfigPage::beside(cx, "app");
    page.run("page.open", serde_json::json!({ "name": "Home" }));
    page.press("queue-graph");
    page.until("the graph", |page| page.bounds("home-graph").is_some());
    let folder = config_home().join("new");
    std::fs::create_dir_all(folder.join(".agents")).unwrap();
    std::fs::write(folder.join(".agents/egregore.toml"), "").unwrap();
    let machine = page_file("egregore/config.toml");
    let added = format!("{machine}[projects.\"acme/new\"]\npath = {folder:?}\n");
    std::fs::write(config_home().join("egregore/config.toml"), added).unwrap();

    // Execute
    page.run("app.config", serde_json::json!({ "space": space }));
    page.press("place-acme/new");
    page.go("acme/new", "flow");
    page.press("open-filter");
    page.press("filter-priority-p0");
    page.save();

    // Assert
    assert_eq!(page_file("new/.agents/egregore.toml"), "[pickup]\npriority = [\"p0\"]\n");
    assert_eq!(page_file("app/.agents/egregore.toml"), FILTER_MANIFEST);
}

#[test]
fn the_button_that_adds_a_label_opens_nothing_when_no_label_is_left() {
    with_two_projects("filter_has_no_label_left");
}

#[gpui::test]
fn filter_has_no_label_left(cx: &mut gpui::TestAppContext) {
    if !running_alone("filter_has_no_label_left") {
        return;
    }
    // Setup
    let daemon = counting_daemon(&[8]);
    daemon.answers().pickup_choices.as_mut().unwrap().labels = ["agent", "p1"].map(str::to_owned).into();
    let (view, cx) = open_filter(cx);
    once_shown(&view, cx, "8 of 20 issues match");

    // Execute
    click(cx, "filter-labels-add");

    // Assert
    assert!(drawn(cx, "filter-labels-add").is_some());
    assert!(drawn(cx, "filter-labels-add-menu").is_none());
}

#[test]
fn the_filter_panel_brings_back_removed_issues_only_for_a_project_that_has_some() {
    with_two_projects("filter_brings_back");
}

#[gpui::test]
fn filter_brings_back(cx: &mut gpui::TestAppContext) {
    if !running_alone("filter_brings_back") {
        return;
    }
    // Setup
    let daemon = counting_daemon(&[8]);
    daemon.answers().issue_control.outside = vec![egregore_client::IssueOutsideQueue {
        id: "acme/app#8".into(),
        project: "acme/app".into(),
        issue: "#8".into(),
        title: "Store the tags".into(),
        is_removed: true,
    }];
    let (_view, cx) = open_filter(cx);
    once_drawn(cx, "filter-bring-back");

    // Execute
    click(cx, "filter-project-acme/web");
    once_gone(cx, "filter-bring-back");
    click(cx, "filter-project-acme/app");
    once_drawn(cx, "filter-bring-back");
    click(cx, "filter-bring-back");

    // Assert
    once_gone(cx, "filter-bring-back");
    assert!(daemon.answers().asked.contains(&"bring_back_removed acme/app".to_owned()));
}

/// The Archons page in a real window, over the config files of a folder that the test owns and a fake daemon.
const ARCHONS_MACHINE: &str = "\
[aeon]
# Look at the work often.
watch_minutes = 30

[harnesses.claude]
daytime_slots = 1
nighttime_slots = 1

[harnesses.antigravity]
daytime_slots = 1
nighttime_slots = 1

[[role_slots]]
role = \"aeon\"
harness = \"claude\"
model = \"opus\"
daytime_slots = 1
nighttime_slots = 1
";
const TRIAGE: &str = "\
harness = \"claude\"
# Sort first, then answer.
prompt_file = \"triage.md\"
implement_in = [\"acme/app\"]

[watch.factory]
events = [\"pr_merged\"]
";
const DOCS: &str = "harness = \"claude\"\nprompt_file = \"docs.md\"\n\n[schedule]\ndaily_hours = [3]\n";

/// Runs `name` alone, with the aeon, the archon `triage` of this computer, and the archon `docs` of `acme/app`.
fn with_an_archons_page(name: &str) {
    let dir = crate::test_tmp().join(format!("egregore-ui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("app")).unwrap();
    let dir = std::fs::canonicalize(&dir).unwrap();
    let app = dir.join("app");
    for (path, text) in [
        (dir.join("egregore/config.toml"), format!("{ARCHONS_MACHINE}\n[projects.\"acme/app\"]\npath = {app:?}\n")),
        (dir.join("egregore/archons/triage.toml"), TRIAGE.to_owned()),
        (dir.join("egregore/archons/triage.md"), "# Goal\n\nKeep the queue short.\n".to_owned()),
        (app.join(".agents/egregore.toml"), "[pickup]\nunfiltered = true\n".to_owned()),
        (app.join(".agents/archons/docs.toml"), DOCS.to_owned()),
        (app.join(".agents/archons/docs.md"), "# Goal\n\nWrite the docs.\n".to_owned()),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    // The temporary directory of macOS alone takes half of the bytes that the socket path of a project's archon may have.
    let sockets = crate::test_tmp().join(format!("eg-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&sockets).unwrap();
    let home = dir.to_str().unwrap();
    in_own_process_with(name, &[("XDG_CONFIG_HOME", home), ("HOME", home), ("XDG_RUNTIME_DIR", sockets.to_str().unwrap())]);
    let _ = std::fs::remove_dir_all(&sockets);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Opens the Archons page in a window that also draws the undo bar.
fn open_archons(cx: &mut gpui::TestAppContext) -> ConfigPage<'_> {
    let (mut page, _) = ConfigPage::beside(cx, "app");
    page.run("page.open", serde_json::json!({ "name": "Archons" }));
    page.until("the archons", |page| page.bounds("archon-acme__app__docs").is_some());
    page
}

impl ConfigPage<'_> {
    /// Shows the page `part` of an archon.
    #[track_caller]
    fn part(&mut self, archon: &str, part: &str) {
        self.press(&format!("archon-{archon}"));
        self.press(&format!("part-{part}"));
    }

    /// Returns the ids of `ids` that are drawn, from the top to the bottom.
    fn from_top(&mut self, ids: &[&'static str]) -> Vec<&'static str> {
        let mut drawn: Vec<_> = ids.iter().filter_map(|&id| Some((self.bounds(id)?.top(), id))).collect();
        drawn.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        drawn.into_iter().map(|(_, id)| id).collect()
    }
}

fn config_path(path: &str) -> std::path::PathBuf {
    config_home().join(path)
}

#[test]
fn an_archon_is_edited_and_only_save_writes_its_files_and_keeps_their_comments() {
    with_an_archons_page("archons_page_saves");
}

#[gpui::test]
fn archons_page_saves(cx: &mut gpui::TestAppContext) {
    if !running_alone("archons_page_saves") {
        return;
    }
    // Setup
    let mut page = open_archons(cx);
    page.press("archon-triage");

    // Execute
    page.write("prompt-triage", "# Goal\n\nAnswer each issue.");
    page.shows("Answer each issue.");
    page.press("part-limits");
    page.press("set-global-triage-cpu_share-less");
    page.shows("2 changes");
    let before = page_file("egregore/archons/triage.toml");
    page.press("config-changes");
    page.shows("+ cpu_share = 0.7");
    page.save();

    // Assert
    assert_eq!(before, TRIAGE);
    assert_eq!(page_file("egregore/archons/triage.md"), "# Goal\n\nAnswer each issue.");
    let written = page_file("egregore/archons/triage.toml");
    assert!(written.contains("# Sort first, then answer.") && written.contains("cpu_share = 0.7"), "{written}");
    page.press("config-undo");
    page.until("the old files", |_| page_file("egregore/archons/triage.toml") == TRIAGE);
    page.shows("2 changes");
    page.discard();
}

#[test]
fn the_aeon_has_its_own_instructions_and_fallbacks_and_can_be_turned_off() {
    with_an_archons_page("archons_page_edits_the_aeon");
}

#[gpui::test]
fn archons_page_edits_the_aeon(cx: &mut gpui::TestAppContext) {
    if !running_alone("archons_page_edits_the_aeon") {
        return;
    }
    // Setup
    let mut page = open_archons(cx);
    for text in ["Custom instructions", "issue-authoring", "Instruction files", "MCP servers", "Prompts", "aeon_base"] {
        page.shows(text);
    }

    // Execute
    page.write("prompt-aeon", "Be brief.");
    page.press("part-harness");
    page.press("set-global-fallbacks-aeon-add");
    page.press("set-global-fallbacks-aeon-add");
    page.press("set-global-fallbacks-aeon-1-up");
    page.until("the mark of a changed page", |page| page.bounds("dot").is_some());
    page.press("set-global-fallbacks-aeon-0-remove");
    page.save();

    // Assert
    let written = page_file("egregore/config.toml");
    assert!(written.contains("instructions = \"Be brief.\"") && written.contains("# Look at the work often."), "{written}");
    let harnesses: Vec<_> = written.lines().filter(|line| line.starts_with("harness")).collect();
    assert_eq!(harnesses, ["harness = \"claude\"", "harness = \"antigravity\""], "{written}");
    page.press("part-instructions");
    page.press("aeon-off");
    page.save();
    let off = page_file("egregore/config.toml");
    assert!(!off.contains("[aeon]") && !off.contains("role = \"aeon\""), "{off}");
    page.press("aeon-on");
    page.shows("Custom instructions");
}

#[test]
fn an_archon_is_added_saved_and_removed_again() {
    with_an_archons_page("archons_page_adds");
}

#[gpui::test]
fn archons_page_adds(cx: &mut gpui::TestAppContext) {
    if !running_alone("archons_page_adds") {
        return;
    }
    // Setup
    let mut page = open_archons(cx);
    page.press("archon-new");

    // Execute and Assert
    for (name, reason) in [("Bad Name", "Use lowercase letters"), ("aeon", "egregore uses this name."), ("triage", "This name is taken.")] {
        page.write("archon-name", name);
        page.press("archon-add");
        page.shows(reason);
    }
    // A refused name stays in its box, where the person goes on typing.
    page.write("archon-name", "triage");
    page.cx.simulate_keystrokes("enter 2 enter");
    page.shows("archons/triage2.md");
    page.press("archon-remove");
    page.press("archon-new");
    page.press("archon-place");
    page.press("config-option-1");
    page.write("archon-name", "scribe");
    page.press("archon-add");
    page.shows("Not saved");
    page.shows("app/.agents/archons/scribe.md");
    page.shows("1 change");
    assert!(page.bounds("archon-wake").is_none() && page.bounds("archon-activity").is_none());
    page.save();
    let file = config_path("app/.agents/archons/scribe.toml");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "harness = \"claude\"\nprompt_file = \"scribe.md\"\n");
    page.until("its mailbox", |page| page.bounds("archon-activity").is_some());

    page.press("archon-remove");
    page.until("the archon to go", |page| page.bounds("archon-acme__app__scribe").is_none());
    page.shows("1 change");
    assert!(file.exists());
    page.save();
    assert!(!file.exists() && !file.with_extension("md").exists());
}

#[test]
fn the_page_wakes_messages_and_dismisses_and_the_daemon_opens_only_a_missing_terminal() {
    with_an_archons_page("archons_page_acts");
}

#[gpui::test]
fn archons_page_acts(cx: &mut gpui::TestAppContext) {
    if !running_alone("archons_page_acts") {
        return;
    }
    // Setup
    let daemon = daemon_with(&[]);
    daemon.answers().archons = vec![sleeping_archon()];
    daemon.answers().terminals.insert("triage".into(), "t9".into());
    let mut page = open_archons(cx);
    page.press("archon-triage");
    for text in ["Read #7", "It is about you.", "Schedule", "Usage limit, 12 tokens"] {
        page.shows(text);
    }

    // Execute
    page.press("archon-session");
    page.until("the terminal", |_| changes(&daemon) == ["open_terminal triage"]);
    crate::mods::publish_terminals(serde_json::json!([
        { "address": "t9", "state": "live", "labels": { "egregore.archon": "triage" } },
    ]));
    page.press("archon-session");
    page.press("mail-item-1-dismiss");
    page.write("message-triage", "Check serde");
    page.press("message-send");
    page.press("archon-wake");

    // Assert
    page.until("each change", |_| changes(&daemon).len() == 4);
    assert_eq!(
        changes(&daemon),
        ["open_terminal triage", "dismiss_mail triage item-1", "message_archon triage Check serde", "wake_archon triage"]
    );
    page.shows("Working");
}

#[test]
fn a_refused_message_comes_back_and_is_sent_again_as_it_is() {
    with_an_archons_page("archons_page_sends_again");
}

#[gpui::test]
fn archons_page_sends_again(cx: &mut gpui::TestAppContext) {
    if !running_alone("archons_page_sends_again") {
        return;
    }
    // Setup
    let daemon = daemon_with(&[]);
    daemon.answers().archons = vec![sleeping_archon()];
    daemon.answers().refusal = Some("The daemon is busy.".into());
    let mut page = open_archons(cx);
    page.press("archon-triage");

    // Execute
    page.write("message-triage", "Check serde");
    page.press("message-send");
    page.until("the refusal", |_| daemon.answers().asked.iter().any(|asked| asked == "refused_message"));
    daemon.answers().refusal = None;
    // The text is back in its box once the page has heard of the refusal, so press until the daemon gets it.
    page.until("the message", |page| {
        page.press("message-send");
        !changes(&daemon).is_empty()
    });

    // Assert
    assert_eq!(changes(&daemon), ["message_archon triage Check serde"]);
}

#[test]
fn without_a_daemon_an_archon_sleeps_and_can_neither_be_woken_nor_opened() {
    with_an_archons_page("archons_page_without_a_daemon");
}

#[gpui::test]
fn archons_page_without_a_daemon(cx: &mut gpui::TestAppContext) {
    if !running_alone("archons_page_without_a_daemon") {
        return;
    }
    // Setup
    let mut page = open_archons(cx);

    // Execute
    page.press("archon-triage");

    // Assert
    for text in ["Asleep until the daemon starts", "The daemon is not running"] {
        page.shows(text);
    }
}

#[test]
fn an_archon_of_a_project_keeps_to_it_and_its_hours_are_sorted() {
    with_an_archons_page("archons_page_of_a_project");
}

#[gpui::test]
fn archons_page_of_a_project(cx: &mut gpui::TestAppContext) {
    if !running_alone("archons_page_of_a_project") {
        return;
    }
    // Setup
    let mut page = open_archons(cx);
    assert_eq!(
        page.from_top(&["archon-acme__app__docs", "archon-triage", "archon-aeon"]),
        ["archon-aeon", "archon-triage", "archon-acme__app__docs"]
    );
    let hours = "set-global-acme__app__docs-schedule.daily_hours";
    let grants = "set-global-acme__app__docs-swarm_grants";

    // Execute
    page.part("acme__app__docs", "triggers");
    page.press(&format!("{hours}-new"));
    page.press("config-option-1");
    page.press("part-access");
    page.shows("The archon can read app, but does not write code.");
    page.press(&format!("{grants}-logs"));
    page.save();

    // Assert
    let written = page_file("app/.agents/archons/docs.toml");
    assert!(written.contains("daily_hours = [1, 3]") && written.contains("swarm_grants = [\"logs\"]"), "{written}");
    let machine = page_file("egregore/config.toml");
    assert!(machine.contains("[projects.\"acme/app\".archons.docs]\nswarm_grants = [\"logs\"]"), "{machine}");
}

#[test]
fn an_archon_that_asks_for_more_than_is_approved_shows_why_it_is_off_and_can_be_approved() {
    with_an_archons_page("archons_page_approves");
}

#[gpui::test]
fn archons_page_approves(cx: &mut gpui::TestAppContext) {
    if !running_alone("archons_page_approves") {
        return;
    }
    // Setup
    std::fs::write(config_path("app/.agents/archons/docs.toml"), format!("swarm_grants = [\"logs\"]\n{DOCS}")).unwrap();
    let mut page = open_archons(cx);
    page.press("archon-acme__app__docs");

    // Execute
    page.press("archon-approve");
    page.save();

    // Assert
    page.until("the archon to load", |page| page.bounds("archon-approve").is_none());
    let machine = page_file("egregore/config.toml");
    assert!(machine.contains("swarm_grants = [\"logs\"]"), "{machine}");
}

#[test]
fn a_limit_stays_in_its_range_and_no_page_scrolls_sideways() {
    with_an_archons_page("archons_page_fits");
}

#[gpui::test]
fn archons_page_fits(cx: &mut gpui::TestAppContext) {
    if !running_alone("archons_page_fits") {
        return;
    }
    // Setup
    let mut page = open_archons(cx);

    // Execute and Assert
    page.part("triage", "limits");
    page.write("set-global-triage-cpu_share", "0");
    page.cx.simulate_keystrokes("enter");
    page.press("config-changes");
    page.shows("+ cpu_share = 0.05");
    page.discard();
    for width in [1400., 1100., 800.] {
        page.cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(3000.)));
        for part in ["instructions", "harness", "triggers", "limits", "access"] {
            page.part("triage", part);
            let main = page.bounds("archons-main").unwrap();
            assert!(main.right() <= gpui::px(width), "{part} at {width}: {main:?}");
        }
        page.press("part-instructions");
        let (activity, prompt) = (page.bounds("archon-activity").unwrap(), page.bounds("prompt-triage").unwrap());
        assert_eq!(activity.bottom() <= prompt.top(), width < 898., "{width}: {activity:?} {prompt:?}");
        assert!(activity.right() <= gpui::px(width) && prompt.right() <= gpui::px(width), "{width}: {activity:?} {prompt:?}");
    }
}

#[test]
fn a_mod_with_a_page_named_archons_takes_the_place_of_the_shipped_one() {
    with_an_archons_page("archons_page_is_replaced");
}

#[gpui::test]
fn archons_page_is_replaced(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("archons_page_is_replaced") {
        return;
    }
    // Setup
    let mine = crate::mods::app_dir().join("mods/my-archons");
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::write(mine.join("mod.json"), r#"{ "page": { "name": "Archons", "icon": "mods/archons/archons.svg" }, "place": "none" }"#).unwrap();
    std::fs::write(mine.join("main.js"), "export default () => null;").unwrap();
    let (view, cx) = open_tabs(cx, &["a"]);

    // Execute
    script(&view, cx, "page.open", json!({ "name": "Archons" }));

    // Assert
    let shown = view.update(cx, |this, _| this.model.active_tab().unwrap().root.panes()[0].content().cloned());
    assert!(matches!(shown, Some(crate::layout::Content::Mod { name, .. }) if name == "my-archons"));
}

/// Returns what the archons of the prototype do, with the times that its screenshots show at `now`.
fn archons_of_the_prototype(now: u64) -> Vec<egregore_client::ArchonActivity> {
    use egregore_client::{ArchonActivity, ArchonWake, BatchOutcome, TriggerKind};
    let wake = |minutes: u64, trigger, outcome, tokens| ArchonWake { fired_at: now - minutes * 60, trigger, outcome, tokens };
    let archon = |name: &str, next: u64, wakes| ArchonActivity {
        name: name.into(),
        next_wake_at: Some(now + next * 60),
        mail: Vec::new(),
        wakes,
        ..sleeping_archon()
    };
    let mut notes = archon(
        "release-notes",
        4,
        vec![
            wake(1470, TriggerKind::Mailbox, BatchOutcome::Completed, 3120),
            wake(1509, TriggerKind::Mailbox, BatchOutcome::Completed, 4480),
            wake(2341, TriggerKind::Mailbox, BatchOutcome::Silent, 610),
        ],
    );
    notes.mail = sleeping_archon().mail;
    notes.mail[0].title = "Put #578 at the top of the next release. It changes the license.".into();
    notes.mail[0].body = String::new();
    notes.mail[0].arrived_at = now - 6 * 60;
    let watch = vec![wake(600, TriggerKind::Schedule, BatchOutcome::Completed, 5230), wake(2040, TriggerKind::Schedule, BatchOutcome::RateLimited, 0)];
    let fuzzing = vec![wake(960, TriggerKind::Schedule, BatchOutcome::Completed, 7940), wake(2400, TriggerKind::Schedule, BatchOutcome::Completed, 8310)];
    vec![notes, archon("dependency-watch", 840, watch), archon("acme__chorus-rust__fuzzing", 480, fuzzing)]
}

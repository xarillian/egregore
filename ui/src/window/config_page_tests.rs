/// The Config page in a real window, over the config files of a folder that the test owns.
struct ConfigPage<'a> {
    view: gpui::Entity<super::AppWindow>,
    cx: &'a mut gpui::VisualTestContext,
}

const PAGE_MACHINE: &str = "\
# How often the daemon looks for work.
poll_interval_secs = 300

[defaults.spec]
# Every project writes a spec.
enabled = true
";
const PAGE_MANIFEST: &str = "\
default_branch = \"trunk\" # not main

[review]
# Small changes only.
max_diff_lines = 200

[queue]
unfiltered = true
";
const PAGE_RULE: &str = "\
# Why this rule is here.
instructions: Is the issue clear?
criteria:
  clear: Someone could start.
  vague: Nobody could start.
starts_on: [clear]
";
const PAGE_LINT: &str = "\
instructions: Are the names clear?
criteria:
  clear: Each name says what it holds.
  vague: A name says nothing.
merges_on: [clear]
";

/// Runs `name` alone, with a machine config that lists the repository in `app` as `acme/app`.
fn with_a_config_page(name: &str) {
    let dir = crate::test_tmp().join(format!("egregore-ui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("app")).unwrap();
    let dir = std::fs::canonicalize(&dir).unwrap();
    let app = dir.join("app");
    let projects = format!("\n[projects.\"acme/app\"]\npath = {app:?}\n");
    for (path, text) in [
        (dir.join("egregore/config.toml"), format!("{PAGE_MACHINE}{projects}")),
        (app.join(".agents/egregore.toml"), PAGE_MANIFEST.to_owned()),
        (app.join(".agents/classifiers/issues/clear.yml"), PAGE_RULE.to_owned()),
        (app.join(".agents/lints/names.yml"), PAGE_LINT.to_owned()),
        (app.join("AGENTS.md"), "# Rules\n\nBe brief.\n".to_owned()),
        (app.join("notes.txt"), "old\n".to_owned()),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    page_git(&app, &["init", "--quiet", "--initial-branch=trunk"]);
    for (key, value) in [("user.name", "Test"), ("user.email", "test@example.invalid"), ("commit.gpgsign", "false")] {
        page_git(&app, &["config", key, value]);
    }
    page_git(&app, &["add", "--all"]);
    page_git(&app, &["commit", "--quiet", "-m", "start"]);
    let home = dir.to_str().unwrap();
    in_own_process_with(name, &[("XDG_CONFIG_HOME", home), ("HOME", home), ("GIT_CONFIG_GLOBAL", "/dev/null")]);
    let _ = std::fs::remove_dir_all(&dir);
}

fn page_git(folder: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git").arg("-C").arg(folder).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn page_file(path: &str) -> String {
    std::fs::read_to_string(config_home().join(path)).unwrap()
}

/// Returns what every mod on screen draws, as text.
fn text_of_the_mods(view: &gpui::Entity<super::AppWindow>, cx: &mut gpui::VisualTestContext) -> String {
    view.update_in(cx, |this, _, cx| {
        let trees = this.copies.values().filter_map(|copy| {
            let content = copy.root.as_ref()?.read(cx).content().clone();
            let view = content.downcast::<herdr_shell::ScriptView>().ok()?;
            view.read(cx).snapshot().map(herdr_shell::RenderSnapshot::debug_tree)
        });
        trees.collect::<Vec<_>>().join("\n")
    })
}

impl<'a> ConfigPage<'a> {
    /// Opens the page as `app.config` does from a space in `folder`.
    fn open(cx: &'a mut gpui::TestAppContext, folder: &str) -> Self {
        let (mut page, space) = Self::beside(cx, folder);
        page.run("app.config", serde_json::json!({ "space": space }));
        page.until("the places", |page| page.bounds("place-acme/app").is_some());
        page
    }

    #[track_caller]
    fn run(&mut self, command: &str, args: serde_json::Value) {
        let answer = script(&self.view, self.cx, command, args);
        assert_eq!(answer["error"], serde_json::Value::Null, "{answer}");
    }

    /// Opens a window with a space in `folder`, and returns the space too.
    fn beside(cx: &'a mut gpui::TestAppContext, folder: &str) -> (Self, serde_json::Value) {
        use serde_json::json;
        let layout = json!({ "id": "main", "type": "block", "content": { "tab": "active" } });
        let (view, cx) = open_window(cx, "blank", "export default () => null;", layout);
        // The config watcher, the preview, and git answer from threads of their own.
        cx.executor().allow_parking();
        // Tall enough that no part of a page is scrolled away from a press.
        cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(3000.)));
        let folder = config_home().join(folder);
        let space = view.update_in(cx, |this, window, cx| {
            this.core = crate::hc::answering(|_, _| json!({ "address": "t1" }));
            this.documents.get_mut("").unwrap().available = true;
            let folder = Some(folder.to_str().unwrap().into());
            let made = this.new_space("", folder, None, super::Program { argv: None, task: None }, None, super::TabSelection::Select, window);
            this.publish(cx);
            made.unwrap()["space"].clone()
        });
        (Self { view, cx }, space)
    }

    fn text(&mut self) -> String {
        text_of_the_mods(&self.view, self.cx)
    }

    fn bounds(&mut self, id: &str) -> Option<gpui::Bounds<gpui::Pixels>> {
        self.cx.debug_bounds(Box::leak(id.to_owned().into_boxed_str()))
    }

    #[track_caller]
    fn until(&mut self, wanted: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            self.cx.run_until_parked();
            if done(self) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "still waiting for {wanted} in:\n{}", self.text());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[track_caller]
    fn shows(&mut self, text: &str) {
        self.until(text, |page| page.text().contains(text));
    }

    /// Opens the page `part` of the place `place`.
    #[track_caller]
    fn go(&mut self, place: &str, part: &str) {
        self.press(&format!("place-{place}"));
        self.until(part, |page| {
            for group in ["Project", "Agents", "Workflow", "Projects", "Library", "Models", "System"] {
                if page.bounds(&format!("page-{part}")).is_none() && page.bounds(&format!("group-{group}")).is_some() {
                    page.press(&format!("group-{group}"));
                }
            }
            page.bounds(&format!("page-{part}")).is_some()
        });
        self.press(&format!("page-{part}"));
    }

    /// Saves the draft, once egregore has checked it.
    #[track_caller]
    fn save(&mut self) {
        self.until("the save", |page| {
            if let Some(button) = page.bounds("config-save") {
                page.cx.simulate_click(button.center(), gpui::Modifiers::default());
                page.cx.run_until_parked();
            }
            page.bounds("config-undo").is_some()
        });
    }

    #[track_caller]
    fn discard(&mut self) {
        self.press("config-discard");
        self.until("no draft", |page| page.bounds("savebar").is_none());
    }

    #[track_caller]
    fn hides(&mut self, text: &str) {
        self.until(&format!("{text} to go"), |page| !page.text().contains(text));
    }

    #[track_caller]
    fn press(&mut self, id: &str) {
        let mut last = None;
        self.until(id, |page| is_still(&mut last, page.bounds(id)));
        let at = self.bounds(id).unwrap().center();
        self.cx.simulate_click(at, gpui::Modifiers::default());
        self.cx.run_until_parked();
    }

    /// Opens the menu `id` and picks its option at `index`, counting the names of groups.
    #[track_caller]
    fn pick(&mut self, id: &str, index: usize) {
        self.press(id);
        self.press(&format!("config-option-{index}"));
    }

    /// Puts `text` in place of what the box `id` holds.
    #[track_caller]
    fn write(&mut self, id: &str, text: &str) {
        self.press(id);
        self.cx.simulate_keystrokes("secondary-a");
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
    }
}

#[test]
fn a_draft_waits_for_save_and_then_changes_both_files_and_keeps_their_comments() {
    with_a_config_page("config_page_saves");
}

#[gpui::test]
fn config_page_saves(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_saves") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    let files = || [page_file("egregore/config.toml"), page_file("app/.agents/egregore.toml")];
    let [machine, manifest] = files();

    // Execute
    page.write("set-acme/app-default_branch", "main");
    page.go("global", "daemon");
    page.press("set-global-poll_interval_secs-more");
    page.shows("2 changes");
    page.press("config-changes");
    page.shows("- poll_interval_secs = 300");
    let lines = page.text();
    let before_save = files();
    page.save();
    let saved = files();
    page.press("config-undo");
    // Wait for the draft first, because the bar after a save also says "2 changes".
    page.until("the draft again", |page| page.bounds("config-discard").is_some());
    page.shows("2 changes");

    // Assert
    for line in ["egregore/config.toml", "+ poll_interval_secs = 360", ".agents/egregore.toml", "+ default_branch = \"main\" # not main"] {
        assert!(lines.contains(line) || lines.contains(&line.replace('"', "\\\"")), "{line} in {lines}");
    }
    assert_eq!(before_save, [machine.clone(), manifest.clone()]);
    // Replace the whole line, since the path of the project holds the process id, which can contain "300".
    let machine_saved = machine.replace("poll_interval_secs = 300", "poll_interval_secs = 360");
    assert_eq!(saved, [machine_saved, manifest.replace("\"trunk\"", "\"main\"")]);
    assert_eq!(files(), [machine, manifest]);
}

#[test]
fn a_value_that_egregore_refuses_cannot_be_saved_and_the_page_says_why() {
    with_a_config_page("config_page_refuses");
}

#[gpui::test]
fn config_page_refuses(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_refuses") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    let manifest = page_file("app/.agents/egregore.toml");

    // Execute
    page.press("set-acme/app-forge.kind-forgejo");
    page.until("the reason", |page| page.bounds("set-acme/app-forge.kind-refusal").is_some());
    let refused = page.text();
    page.press("config-save");
    page.cx.run_until_parked();

    // Assert
    assert!(refused.contains("host"), "{refused}");
    assert!(page.bounds("config-undo").is_none());
    assert_eq!(page_file("app/.agents/egregore.toml"), manifest);
}

#[test]
fn a_reset_falls_back_to_global_and_then_to_egregore() {
    with_a_config_page("config_page_resets");
}

#[gpui::test]
fn config_page_resets(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_resets") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    page.go("acme/app", "spec");
    page.shows("From Global");

    // Execute
    page.press("set-acme/app-spec.enabled");
    page.until("the project's own value", |page| page.bounds("set-acme/app-spec.enabled-reset").is_some());
    let own = page.text();
    page.press("set-acme/app-spec.enabled-reset");
    page.shows("From Global");
    let is_clean = page.bounds("savebar").is_none();
    page.go("global", "spec");
    page.press("set-global-defaults.spec.enabled-reset");
    page.shows("1 change");
    page.save();

    // Assert
    assert!(!own.contains("From Global"), "{own}");
    assert!(is_clean);
    let machine = page_file("egregore/config.toml");
    assert!(!machine.contains("enabled") && machine.contains("[defaults.spec]"), "{machine}");
    page.go("acme/app", "spec");
    page.hides("From Global");
}

#[test]
fn an_item_typed_into_a_list_is_added_and_removed_again() {
    with_a_config_page("config_page_edits_a_list");
}

#[gpui::test]
fn config_page_edits_a_list(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_edits_a_list") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    let list = "set-acme/app-agents.implementation.context_files";
    page.go("acme/app", "build");

    // Execute
    page.write(&format!("{list}-new"), "docs/style.md");
    page.press(&format!("{list}-new-add"));
    page.shows("1 change");
    page.write(&format!("{list}-new"), "docs/names.md");
    page.cx.simulate_keystrokes("enter");
    page.until("the second item", |page| page.bounds(&format!("{list}-1-remove")).is_some());
    page.press(&format!("{list}-0-remove"));
    page.save();

    // Assert
    let manifest = page_file("app/.agents/egregore.toml");
    assert!(manifest.contains("context_files = [\"docs/names.md\"]"), "{manifest}");
}

#[test]
fn rules_lints_and_agent_files_change_only_where_they_are_edited() {
    with_a_config_page("config_page_edits_files");
}

#[gpui::test]
fn config_page_edits_files(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_edits_files") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    let rule = config_home().join("app/.agents/classifiers/issues/clear.yml");
    let document = config_home().join("app/AGENTS.md");

    // Execute
    page.go("acme/app", "issues");
    page.press("rule-clear");
    page.write(&format!("ask-{}", rule.display()), "Could someone start today?");
    page.go("acme/app", "lints");
    page.press("enable-names");
    page.go("acme/app", "files");
    page.write(&format!("document-{}", document.display()), "# Rules");
    page.shows("3 changes");
    page.save();

    // Assert
    assert_eq!(page_file("app/.agents/classifiers/issues/clear.yml"), PAGE_RULE.replace("Is the issue clear?", ">-\n  Could someone start today?"));
    assert_eq!(page_file("app/.agents/lints/names.yml"), format!("{PAGE_LINT}enabled: false\n"));
    assert_eq!(page_file("app/AGENTS.md"), "# Rules");
}

#[test]
fn a_new_rule_needs_a_question_and_leaves_no_draft_when_it_is_deleted() {
    with_a_config_page("config_page_adds_a_rule");
}

#[gpui::test]
fn config_page_adds_a_rule(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_adds_a_rule") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    page.go("acme/app", "issues");

    // Execute
    page.press("new-rule");
    page.shows("1 change");
    page.press("config-save");
    page.shows("instructions");
    let is_saved = page.bounds("config-undo").is_some();
    page.press("delete-new_rule_1");

    // Assert
    page.until("no draft", |page| page.bounds("savebar").is_none());
    assert!(!is_saved);
    assert!(page.bounds("rule-clear").is_some() && page.bounds("rule-new_rule_1").is_none());
}

#[test]
fn a_step_that_is_turned_off_is_marked_off_in_the_chart() {
    with_a_config_page("config_page_draws_the_workflow");
}

#[gpui::test]
fn config_page_draws_the_workflow(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_draws_the_workflow") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    page.go("acme/app", "flow");
    page.shows("Spec review");
    let on = page.text();

    // Execute
    page.press("node-spec");
    page.press("set-acme/app-spec.enabled");

    // Assert
    page.shows("Spec, off");
    assert!(!on.contains("Spec, off"), "{on}");
    page.discard();
}

#[test]
fn a_commit_holds_the_saved_files_and_leaves_other_staged_work_staged() {
    with_a_config_page("config_page_commits");
}

#[gpui::test]
fn config_page_commits(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_commits") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    let app = config_home().join("app");
    std::fs::write(app.join("notes.txt"), "new\n").unwrap();
    page_git(&app, &["add", "notes.txt"]);
    std::fs::write(app.join(".git/info/exclude"), ".agents/templates/\n").unwrap();

    // Execute
    page.write("set-acme/app-default_branch", "main");
    page.go("acme/app", "templates");
    page.press("template-snag");
    page.write(&format!("template-{}", app.join(".agents/templates/snag.md").display()), "A snag");
    page.save();
    let after_save = page_git(&app, &["rev-list", "--count", "HEAD"]);
    page.press("config-commit-acme/app");
    page.shows("Committed");
    page.shows("The commit leaves out");

    // Assert
    assert_eq!(after_save, "1\n");
    assert_eq!(page_git(&app, &["show", "--name-only", "--format=%s", "HEAD"]), "chore: change egregore settings\n\n.agents/egregore.toml\n");
    assert_eq!(page_git(&app, &["diff", "--cached", "--name-only"]), "notes.txt\n");
}

#[test]
fn a_template_of_global_reaches_the_projects_without_one() {
    with_a_config_page("config_page_edits_templates");
}

#[gpui::test]
fn config_page_edits_templates(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_edits_templates") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    let folder = config_home().join("egregore/templates/comment-signature.md");
    page.go("global", "templates");
    page.press("template-comment-signature");

    // Execute
    page.write(&format!("template-{}", folder.display()), "By {{nobody}}");
    page.shows("Nothing fills in {{nobody}}.");
    page.go("acme/app", "templates");
    page.shows("From Global");
    page.save();

    // Assert
    assert_eq!(page_file("egregore/templates/comment-signature.md"), "By {{nobody}}");
}

#[test]
fn an_issue_template_is_added_and_deleted_on_the_page() {
    with_a_config_page("config_page_adds_issue_templates");
}

#[gpui::test]
fn config_page_adds_issue_templates(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_adds_issue_templates") {
        return;
    }
    // Setup
    let folder = config_home().join("app/.github/ISSUE_TEMPLATE");
    let (old, new) = (folder.join("old.md"), folder.join("Bug-report.md"));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(&old, "---\nname: Chore template\nabout: Upkeep\n---\n").unwrap();
    let mut page = ConfigPage::open(cx, "app");
    page.go("acme/app", "templates");

    // Execute
    page.press("new-issue-template");
    page.write("issue-template-name", "Bug report");
    page.press("issue-template-add");
    page.press(&format!("template-{}", old.display()));
    page.press("template-delete");
    page.until("the old template to go", |page| page.bounds(&format!("template-{}", old.display())).is_none());
    let before_save = (new.exists(), old.exists());
    page.save();

    // Assert
    assert_eq!(before_save, (false, true));
    assert!(std::fs::read_to_string(&new).unwrap().starts_with("---\nname: \"Bug report\"\n"));
    assert!(!old.exists());
}

#[test]
fn the_page_opens_from_a_command_from_an_old_tab_and_on_global_without_a_project() {
    with_a_config_page("config_page_opens");
}

#[gpui::test]
fn config_page_opens(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("config_page_opens") {
        return;
    }
    // Setup
    std::fs::create_dir_all(config_home().join("plain")).unwrap();
    let mut page = ConfigPage::open(cx, "plain");

    // Execute
    let on_global = page.bounds("page-agents").is_some();
    page.press("place-acme/app");
    page.until("the project", |page| page.bounds("page-project").is_some());
    let on_project = page.bounds("page-agents").is_none();
    script(&page.view, page.cx, "app.config", json!({}));
    page.until("Global again", |page| page.bounds("page-agents").is_some());
    let old: crate::layout::Content = serde_json::from_value(json!({ "mod": "egregore:config" })).unwrap();

    // Assert
    assert!(on_global && on_project);
    assert!(matches!(old, crate::layout::Content::Mod { name, .. } if name == "config"));
}

#[test]
fn a_persons_page_named_config_opens_in_place_of_the_shipped_one() {
    with_a_config_page("config_page_is_replaced");
}

#[gpui::test]
fn config_page_is_replaced(cx: &mut gpui::TestAppContext) {
    use serde_json::json;
    if !running_alone("config_page_is_replaced") {
        return;
    }
    // Setup
    let mine = crate::mods::app_dir().join("mods/my-config");
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::write(mine.join("mod.json"), r#"{ "page": { "name": "Config", "icon": "mods/config/config.svg" }, "place": "none" }"#).unwrap();
    std::fs::write(mine.join("main.js"), "export default () => null;").unwrap();
    let (view, cx) = open_tabs(cx, &["a"]);

    // Execute
    script(&view, cx, "app.config", json!({}));

    // Assert
    let shown = view.update(cx, |this, _| this.model.active_tab().unwrap().root.panes()[0].content().cloned());
    assert!(matches!(shown, Some(crate::layout::Content::Mod { name, .. }) if name == "my-config"));
}

#[test]
fn hovering_a_setting_names_its_key_and_its_file() {
    with_a_config_page("config_page_names_the_file");
}

#[gpui::test]
fn config_page_names_the_file(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_names_the_file") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");

    // Execute
    page.until("the row", |page| page.bounds("set-acme/app-default_branch-name").is_some());
    let text = page.text();

    // Assert
    let line = text.lines().find(|line| line.contains("set-acme/app-default_branch-name")).unwrap();
    assert!(line.contains("default_branch") && line.contains("app/.agents/egregore.toml"), "{line}");
}

#[test]
fn an_outside_edit_keeps_the_draft_and_the_next_save_keeps_both() {
    with_a_config_page("config_page_survives_outside_edits");
}

#[gpui::test]
fn config_page_survives_outside_edits(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_survives_outside_edits") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    page.write("set-acme/app-default_branch", "main");
    page.shows("1 change");

    // Execute
    let edited = PAGE_MANIFEST.replace("max_diff_lines = 200", "max_diff_lines = 700");
    std::fs::write(config_home().join("app/.agents/egregore.toml"), &edited).unwrap();
    page.save();

    // Assert
    assert_eq!(page_file("app/.agents/egregore.toml"), edited.replace("trunk", "main"));
}

#[test]
fn a_project_without_a_filter_shows_why_the_daemon_skips_it() {
    with_a_config_page("config_page_warns_about_the_filter");
}

#[gpui::test]
fn config_page_warns_about_the_filter(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_warns_about_the_filter") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    let is_warned = page.text().contains("[queue]");

    // Execute
    let without = PAGE_MANIFEST.replace("[queue]\nunfiltered = true\n", "");
    std::fs::write(config_home().join("app/.agents/egregore.toml"), without).unwrap();

    // Assert
    page.shows("[queue]");
    assert!(!is_warned);
}

#[test]
fn a_project_that_is_added_is_shown_and_takes_no_filter_until_it_is_saved() {
    with_a_config_page("config_page_adds_a_project");
}

#[gpui::test]
fn config_page_adds_a_project(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_adds_a_project") {
        return;
    }
    // Setup
    let folder = config_home().join("other");
    std::fs::create_dir_all(&folder).unwrap();
    page_git(&folder, &["init", "--quiet"]);
    page_git(&folder, &["remote", "add", "origin", "https://github.com/acme/other.git"]);
    let machine = page_file("egregore/config.toml");
    let mut page = ConfigPage::open(cx, "app");
    page.press("place-global");
    // Only a project has protected files, so only a project lists their page.
    page.until("the page of this computer", |page| page.bounds("page-guard").is_none());

    // Execute
    page.press("add-project");
    page.until("the folder dialog", |page| page.cx.did_prompt_for_paths());
    page.cx.simulate_path_prompt_response(|_| Some(vec![folder.clone()]));

    // Assert
    page.until("the tab of the new project", |page| page.bounds("place-acme/other").is_some());
    page.until("the page of the new project", |page| page.bounds("page-guard").is_some());
    page.shows("2 changes");
    page.go("acme/other", "flow");
    page.until("why it takes no filter", |page| page.bounds("filter-unsaved").is_some());
    assert!(page.bounds("open-filter").is_none());
    assert_eq!(page_file("egregore/config.toml"), machine);
    assert!(!folder.join(".agents").exists());
}

#[test]
fn harnesses_take_slots_and_a_second_entry_for_a_role() {
    with_a_config_page("config_page_edits_harnesses");
}

#[gpui::test]
fn config_page_edits_harnesses(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_edits_harnesses") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    page.go("global", "agents");

    // Execute
    page.press("add-harness-implementation");
    page.shows("Claude Code has no slots");
    page.press("set-global-harnesses.claude.nighttime_slots-more");
    page.hides("Claude Code has no slots");
    page.press("add-harness-implementation");
    page.shows("Antigravity has no slots");
    page.press("remove-slot-1");
    page.hides("Antigravity has no slots");
    page.save();

    // Assert
    let machine = page_file("egregore/config.toml");
    let entry = "[[role_slots]]\nrole = \"implementation\"\nharness = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n";
    assert!(machine.contains(entry) && machine.matches("[[role_slots]]").count() == 1, "{machine}");
    assert!(machine.contains("[harnesses.claude]\nnighttime_slots = 1\ndaytime_slots = 0"), "{machine}");
}

#[test]
fn adversarial_review_saves_a_reviewer_its_model_and_the_list_for_random() {
    with_a_config_page("config_page_edits_the_adversarial_review");
}

#[gpui::test]
fn config_page_edits_the_adversarial_review(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_edits_the_adversarial_review") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    page.go("acme/app", "adversarial");
    let while_off = page.text();
    // Returns what the project's file holds of the page after a save.
    let saved = |page: &mut ConfigPage| {
        page.until("the draft", |page| page.bounds("config-discard").is_some());
        page.save();
        let manifest = page_file("app/.agents/egregore.toml");
        let (_, written) = manifest.split_once("[adversarial_review]\n").unwrap();
        written.to_owned()
    };

    // Execute
    page.press("set-acme/app-adversarial_review.enabled");
    page.shows("Assume that the change is wrong");
    page.press("set-acme/app-adversarial_review.reviews-less");
    page.pick("set-acme/app-adversarial_review.claude.by", 0);
    page.pick("set-acme/app-adversarial_review.claude.model", 2);
    let with_a_model = saved(&mut page);
    page.press("set-acme/app-adversarial_review.reviews-more");
    page.pick("set-acme/app-adversarial_review.claude.by", 1);
    let with_another_reviewer = saved(&mut page);
    page.pick("set-acme/app-adversarial_review.claude.by", 3);
    page.shows("Random picks from");
    page.pick("set-acme/app-adversarial_review.random-new", 1);
    page.shows("Claude Code, default model");
    page.pick("set-acme/app-adversarial_review.random-new", 1);
    page.shows("Claude Code, fable");
    page.press("set-acme/app-adversarial_review.random-1-remove");
    page.hides("Claude Code, fable");
    let with_random = saved(&mut page);

    // Assert
    assert!(!while_off.contains("Changes by"), "{while_off}");
    let on = |more: &str| format!("enabled = true\n{more}");
    assert_eq!(with_a_model, on("reviews = 1\n\n[adversarial_review.claude]\nby = \"claude\"\nmodel = \"opus\"\n"));
    assert_eq!(with_another_reviewer, on("reviews = 2\n\n[adversarial_review.claude]\nby = \"antigravity\"\n"));
    let random = "reviews = 2\nrandom = [\"claude:\"]\n\n[adversarial_review.claude]\nby = \"random\"\n";
    assert_eq!(with_random, on(random));
}

#[test]
fn a_typed_number_and_a_deleted_rule_are_saved() {
    with_a_config_page("config_page_types_a_number");
}

#[gpui::test]
fn config_page_types_a_number(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_types_a_number") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    page.go("acme/app", "lints");
    page.press("rule-names");
    page.press("delete-names");
    page.shows("1 change");
    page.go("global", "daemon");

    // Execute
    page.write("set-global-poll_interval_secs", "120");
    page.cx.simulate_keystrokes("enter");
    page.shows("2 changes");
    page.save();

    // Assert
    assert!(page_file("egregore/config.toml").contains("poll_interval_secs = 120"));
    assert!(!config_home().join("app/.agents/lints").exists());
}

#[test]
fn an_entry_that_changes_harness_drops_its_model_and_gets_it_back_on_the_old_one() {
    with_a_config_page("config_page_changes_a_harness");
}

#[gpui::test]
fn config_page_changes_a_harness(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_changes_a_harness") {
        return;
    }
    // Setup
    let slot = "\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\n[harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 1\n\n\
        [[role_slots]]\nrole = \"spec\"\nharness = \"claude\"\nmodel = \"opus\"\ndaytime_slots = 1\nnighttime_slots = 1\n";
    let machine = page_file("egregore/config.toml") + slot;
    std::fs::write(config_home().join("egregore/config.toml"), &machine).unwrap();
    let mut page = ConfigPage::open(cx, "app");
    page.go("global", "agents");

    // Execute
    page.press("set-global-role_slots-0-harness");
    page.press("config-option-2");
    page.shows("2 changes");
    page.press("config-changes");
    page.shows("+ harness = ");
    let lines = page.text();
    page.press("set-global-role_slots-0-harness");
    page.press("config-option-0");

    // Assert
    page.until("no draft", |page| page.bounds("savebar").is_none());
    for line in ["- model = ", "- harness = "] {
        assert!(lines.contains(line), "{line} in {lines}");
    }
    assert_eq!(page_file("egregore/config.toml"), machine);
}

#[test]
fn a_heading_opens_and_closes_its_group_and_marks_a_change_inside_it() {
    with_a_config_page("config_page_folds_groups");
}

#[gpui::test]
fn config_page_folds_groups(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_folds_groups") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    page.write("set-acme/app-default_branch", "main");
    page.shows("1 change");
    let shown = |page: &mut ConfigPage| ["page-project", "page-flow", "dot"].map(|id| page.bounds(id).is_some());

    // Execute
    let at_first = shown(&mut page);
    page.press("group-Workflow");
    let both = shown(&mut page);
    page.press("group-Project");
    page.press("group-Workflow");
    let neither = shown(&mut page);

    // Assert
    assert_eq!([at_first, both, neither], [[true, false, true], [true, true, true], [false, false, true]]);
    assert!(page.bounds("set-acme/app-default_branch").is_some(), "the page stays");
}

#[test]
fn a_skill_an_mcp_server_and_a_command_go_to_the_place_that_is_shown() {
    with_a_config_page("config_page_gives_skills");
}

#[gpui::test]
fn config_page_gives_skills(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_gives_skills") {
        return;
    }
    // Setup
    let home = config_home();
    let skill = home.join(".claude/skills/workstation");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "---\nname: workstation\ndescription: Knows this desk.\n---\n").unwrap();
    std::fs::create_dir_all(home.join(".claude/commands")).unwrap();
    std::fs::write(home.join(".claude/commands/mend.md"), "Mend it.\n").unwrap();
    let mut page = ConfigPage::open(cx, "app");

    // Execute
    page.go("global", "skills");
    page.press("tick-skills-Yours-workstation-spec");
    page.go("global", "commands");
    page.press("tick-commands-Yours-mend-aeon");
    page.go("acme/app", "build");
    page.press("set-acme/app-agents.implementation.user_mcp_servers-new");
    page.press("config-option-0");
    page.write("set-acme/app-agents.implementation.user_mcp_servers-name", "figma");
    page.write("set-acme/app-agents.implementation.user_mcp_servers-run", "https://example.com/mcp");
    page.press("set-acme/app-agents.implementation.user_mcp_servers-save");
    page.shows("figma");
    page.go("acme/app", "skills");
    page.press("tick-skills-Yours-workstation-implementation");
    page.press("tick-skills-Yours-workstation-spec");
    page.save();

    // Assert
    let machine = page_file("egregore/config.toml");
    assert!(machine.contains("[agents.spec]\nskills = [\"~/.claude/skills/workstation\"]"), "{machine}");
    assert!(machine.contains("[agents.aeon]\ncommands = [\"~/.claude/commands/mend.md\"]"), "{machine}");
    assert!(
        machine.contains("[projects.\"acme/app\".agents.implementation]\nskills = [\"~/.claude/skills/workstation\"]"),
        "{machine}"
    );
    assert!(
        machine.contains("[projects.\"acme/app\".agents.spec]\nexclude_skills = [\"~/.claude/skills/workstation\"]"),
        "a project can leave out what Global gives: {machine}"
    );
    let manifest = page_file("app/.agents/egregore.toml");
    assert!(!manifest.contains("workstation"), "{manifest}");
    assert!(manifest.contains("[agents.implementation.mcp_servers.figma]\nurl = \"https://example.com/mcp\""), "{manifest}");
}

#[test]
fn lint_thresholds_are_added_below_the_first_and_saved_as_one_list() {
    with_a_config_page("config_page_edits_thresholds");
}

#[gpui::test]
fn config_page_edits_thresholds(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_edits_thresholds") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    page.go("acme/app", "lints");

    // Execute
    page.press("set-acme/app-lint.thresholds-add");
    page.shows("1 change");
    page.press("config-changes");
    page.shows("thresholds = [");
    page.save();

    // Assert
    let manifest = page_file("app/.agents/egregore.toml");
    assert_eq!(manifest.matches("at_least").count(), 3, "{manifest}");
    assert!(manifest.contains("# Small changes only."));
}

#[test]
fn each_triage_gets_its_own_thresholds_and_a_new_one_has_the_result_between_the_others() {
    with_a_config_page("config_page_edits_triage_thresholds");
}

#[gpui::test]
fn config_page_edits_triage_thresholds(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_edits_triage_thresholds") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");

    // Execute
    page.go("acme/app", "issues");
    page.press("set-acme/app-triage.thresholds-add");
    page.shows("1 change");
    page.go("acme/app", "review");
    page.press("set-acme/app-review.thresholds-add");
    page.shows("2 changes");
    page.save();

    // Assert
    let manifest = page_file("app/.agents/egregore.toml");
    let results: Vec<&str> = manifest.split("result = \"").skip(1).filter_map(|rest| rest.split('"').next()).collect();
    let of_triage = ["pass", "ask", "fail"];
    let of_review = ["pass", "fix", "hold"];
    assert!(results == [of_triage, of_review].concat() || results == [of_review, of_triage].concat(), "{manifest}");
}

#[test]
fn a_search_finds_settings_pages_and_placeholders() {
    with_a_config_page("config_page_searches");
}

#[gpui::test]
fn config_page_searches(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_searches") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");

    // Execute and assert
    page.write("config-find", "effort");
    page.shows("No setting matches.");
    page.write("config-find", "repair");
    page.shows("Wait before repairing");
    page.write("config-find", "snags");
    page.until("the page", |page| page.bounds("found-snags").is_some());
    page.write("config-find", "head_sha");
    page.shows("{{head_sha}}");
    page.press("group-Library");
    page.until("the group", |page| page.bounds("page-placeholders").is_some());
}

#[test]
fn a_placeholder_leads_to_the_prompts_and_the_template_that_use_it() {
    with_a_config_page("config_page_links_placeholders");
}

#[gpui::test]
fn config_page_links_placeholders(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_links_placeholders") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    page.go("global", "placeholders");

    // Execute
    page.press("used-agent_marker");
    page.press("used-agent_marker-ci_repair_prompt");
    page.until("the prompt", |page| page.bounds("text-ci_repair_prompt").is_some());
    page.press("template-of-agent_marker");

    // Assert
    page.shows("Agents end every comment");
}

#[test]
fn a_person_adds_a_placeholder_in_global_that_a_project_gets_and_deletes_it_again() {
    with_a_config_page("config_page_adds_a_placeholder");
}

#[gpui::test]
fn config_page_adds_a_placeholder(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_adds_a_placeholder") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    page.go("global", "placeholders");

    // Execute
    page.write("own-new", "{{team}}");
    page.press("own-new-add");
    page.write("own-text-team", "Platform");
    page.shows("1 change");
    page.save();
    let added = page_file("egregore/templates/placeholders.ftl");
    page.go("acme/app", "placeholders");
    page.until("the placeholder of Global", |page| page.bounds("global-team").is_some());
    let is_deletable_in_the_project = page.bounds("own-delete-team").is_some();
    page.go("global", "placeholders");
    page.press("own-delete-team");
    page.save();

    // Assert
    assert_eq!(added, "team = Platform\n");
    assert!(!is_deletable_in_the_project);
    assert!(page.bounds("own-team").is_none() && page.bounds("own-delete-agent_marker").is_none());
    assert_eq!(page_file("egregore/templates/placeholders.ftl"), "");
}

#[test]
fn a_placeholder_with_a_name_of_egregores_is_refused_on_the_page() {
    with_a_config_page("config_page_refuses_a_placeholder");
}

#[gpui::test]
fn config_page_refuses_a_placeholder(cx: &mut gpui::TestAppContext) {
    if !running_alone("config_page_refuses_a_placeholder") {
        return;
    }
    // Setup
    let mut page = ConfigPage::open(cx, "app");
    page.go("acme/app", "placeholders");

    // Execute
    page.write("own-new", "model");
    page.press("own-new-add");

    // Assert
    page.shows("so pick another name");
    page.press("own-delete-model");
    page.until("no draft", |page| page.bounds("savebar").is_none());
}

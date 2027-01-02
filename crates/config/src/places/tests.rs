use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;

use super::{Listing, MachineFiles, Place, Texts, ValueSource, places};
use crate::config::MISSING_MAINTAINER;
use crate::library::LibraryEntry;
use crate::queue::MISSING_QUEUE;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("egregore-places-{name}-{}", std::process::id()));
    drop(fs::remove_dir_all(&dir));
    fs::create_dir_all(&dir).expect("scratch directory");
    fs::canonicalize(dir).expect("canonical scratch directory")
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("directory");
    fs::write(path, text).expect("file");
}

/// Writes a machine config that lists the project `acme/app`, whose manifest is `manifest`.
fn machine_with_a_project(dir: &Path, machine: &str, manifest: &str) -> MachineFiles {
    let root = dir.join("app");
    write(&root.join(".agents/egregore.toml"), manifest);
    let config = dir.join("config.toml");
    write(&config, &format!("{machine}\n[projects.\"acme/app\"]\npath = {root:?}\n"));
    MachineFiles { config, home: dir.join("home") }
}

fn read(machine: &MachineFiles) -> Vec<Place> {
    places(machine, &Texts::default(), Listing::Fresh).expect("places")
}

#[test]
fn a_setting_names_the_file_that_its_value_comes_from() {
    // Setup
    let dir = scratch("sources");
    let machine = machine_with_a_project(
        &dir,
        "poll_interval_secs = 60\n[defaults.review]\nmax_diff_lines = 900",
        "[ci]\nmax_repair_attempts = 7\n",
    );

    // Execute
    let places = read(&machine);

    // Assert
    let setting = |place: usize, key: &str| {
        let placed = &places[place].settings[key];
        (placed.value.clone(), placed.source)
    };
    assert_eq!(setting(0, "poll_interval_secs"), (json!(60), ValueSource::File));
    assert_eq!(setting(0, "defaults.review.max_diff_lines"), (json!(900), ValueSource::File));
    assert_eq!(setting(0, "defaults.ci.max_repair_attempts").1, ValueSource::Egregore);
    assert!(setting(0, "defaults.ci.max_repair_attempts").0.is_number());
    let root = dir.join("app");
    assert_eq!([&places[0].path, &places[1].path], [&machine.config, &root.join(".agents/egregore.toml")]);
    assert_eq!(setting(1, "review.max_diff_lines"), (json!(900), ValueSource::Defaults));
    assert_eq!(setting(1, "ci.max_repair_attempts"), (json!(7), ValueSource::File));
    assert_eq!(setting(1, "spec.enabled").1, ValueSource::Egregore);
}

#[test]
fn the_machine_config_offers_a_default_for_no_key_that_belongs_to_one_project() {
    // Setup
    let machine = machine_with_a_project(&scratch("project-keys"), "", "");

    // Execute
    let places = read(&machine);

    // Assert
    for key in ["default_branch", "tracker.kind", "labels.ready", "snags.repair_priority", "queue.assignee"] {
        assert!(!places[0].settings.contains_key(&format!("defaults.{key}")), "{key}");
    }
    assert!(places[0].settings.contains_key("defaults.snags.target"));
}

#[test]
fn a_file_that_does_not_load_keeps_its_place_with_the_reason() {
    // Setup
    let machine = machine_with_a_project(&scratch("broken"), "", "[review]\nmax_diff_lines = \"many\"\n");

    // Execute
    let places = read(&machine);

    // Assert
    assert_eq!(places[0].error, None);
    assert!(places[1].error.as_ref().is_some_and(|reason| reason.contains("max_diff_lines")), "{:?}", places[1].error);
}

#[test]
fn a_project_without_a_filter_or_maintainer_has_a_warning() {
    // Setup
    let dir = scratch("filter");
    let neither = machine_with_a_project(&dir.join("neither"), "", "");
    let no_maintainer = machine_with_a_project(&dir.join("no-maintainer"), "", "[queue]\nunfiltered = true\n");
    let no_filter = machine_with_a_project(&dir.join("no-filter"), "", "[tracker]\nmaintainer = \"alice\"\n");
    let both = machine_with_a_project(
        &dir.join("both"),
        "",
        "[tracker]\nmaintainer = \"alice\"\n[queue]\nunfiltered = true\n",
    );

    // Execute
    let warnings = [neither, no_maintainer, no_filter, both].map(|machine| read(&machine)[1].warning.clone());

    // Assert
    assert_eq!(
        warnings,
        [
            Some(format!("{MISSING_QUEUE}\n{MISSING_MAINTAINER}")),
            Some(MISSING_MAINTAINER.to_owned()),
            Some(MISSING_QUEUE.to_owned()),
            None,
        ]
    );
}

#[test]
fn the_definition_of_an_mcp_server_never_leaves_the_file() {
    // Setup
    let server =
        "[agents.spec.mcp_servers.\"my.tracker\"]\ncommand = [\"serve\", \"hush\"]\nenv = { TOKEN = \"hush\" }";
    let machine = machine_with_a_project(&scratch("secrets"), server, server);

    // Execute
    let places = read(&machine);

    // Assert
    for place in &places {
        assert_eq!(place.error, None);
        assert_eq!(place.settings["agents.spec.mcp_servers"].value, json!(["my.tracker"]));
        assert!(!serde_json::to_string(place).expect("json").contains("hush"));
    }
}

#[test]
fn what_ci_reads_leaves_out_the_machine_config() {
    // Setup
    let machine =
        machine_with_a_project(&scratch("ci"), "[defaults.review]\nmax_diff_lines = 900", "[review]\nruns = \"ci\"\n");

    // Execute
    let places = read(&machine);

    // Assert
    let ci = places[1].ci.as_ref().expect("review triage runs in CI");
    assert_ne!(ci["review.max_diff_lines"], json!(900));
    assert_eq!(places[1].settings["review.max_diff_lines"].value, json!(900));
}

#[test]
fn a_rule_that_does_not_load_is_listed_with_the_reason() {
    // Setup
    let dir = scratch("rules");
    let machine = machine_with_a_project(&dir, "", "");
    let rules = dir.join("app/.agents/classifiers/issues");
    write(&rules.join("scope.yml"), "instructions: Is it?\ncriteria: {a: one}\nstarts_on: [a]\n");
    write(&rules.join("broken.yml"), "instructions: Is it?\ncriteria: {a: one}\nstarts_on: [b]\n");

    // Execute
    let places = read(&machine);

    // Assert
    let listed: Vec<_> = places[1].rules.iter().map(|rule| (rule.name.as_str(), rule.rule.is_some())).collect();
    assert_eq!(listed, [("broken", false), ("scope", true)]);
    assert!(places[1].rules[0].error.as_ref().is_some_and(|reason| reason.contains("lists `b` in `starts_on`")));
}

#[cfg(unix)]
#[test]
fn instruction_files_are_the_ones_git_lists_without_links_to_another() {
    // Setup
    let dir = scratch("documents");
    let machine = machine_with_a_project(&dir, "", "");
    let root = dir.join("app");
    let git = Command::new("git").args(["init", "-q"]).arg(&root).status().expect("git");
    assert!(git.success());
    write(&root.join(".gitignore"), "target/\n");
    write(&root.join("target/AGENTS.md"), "ignored");
    write(&root.join("ui/AGENTS.md"), "window");
    write(&root.join("AGENTS.md"), "rules");
    std::os::unix::fs::symlink("AGENTS.md", root.join("CLAUDE.md")).expect("link");
    write(&root.join("docs/rules.md"), "shared");
    std::os::unix::fs::symlink("rules.md", root.join("docs/AGENTS.md")).expect("link");

    // Execute
    let places = read(&machine);

    // Assert
    let texts: Vec<_> = places[1].documents.iter().map(|document| document.text.as_str()).collect();
    assert_eq!(texts, ["rules", "shared", "window"]);
}

#[test]
fn each_triage_has_its_own_list_of_thresholds_in_every_place() {
    // Setup
    let dir = scratch("triage-thresholds");
    let asks = "[triage]\nthresholds = [{ at_least = 0.9, result = \"pass\" }, { at_least = 0, result = \"ask\" }]";
    let machine = machine_with_a_project(&dir, "", asks);

    // Execute
    let places = read(&machine);

    // Assert
    let list = |below: &str| json!([{ "at_least": 0.8, "result": "pass" }, { "at_least": 0.0, "result": below }]);
    let own_list = json!([{ "at_least": 0.9, "result": "pass" }, { "at_least": 0, "result": "ask" }]);
    assert_eq!(places[0].settings["defaults.triage.thresholds"].value, list("fail"));
    assert_eq!(places[0].settings["defaults.review.thresholds"].value, list("hold"));
    let [issues, review] = ["triage.thresholds", "review.thresholds"].map(|key| &places[1].settings[key]);
    assert_eq!((&issues.value, issues.source), (&own_list, ValueSource::File));
    assert_eq!((&review.value, review.source), (&list("hold"), ValueSource::Egregore));
}

#[test]
fn lint_thresholds_are_one_list_in_every_place() {
    // Setup
    let dir = scratch("thresholds");
    let strict = "[lint]\nthresholds = [{ at_least = 0.9, result = \"pass\" }, { at_least = 0, result = \"hold\" }]";
    let machine = machine_with_a_project(&dir, "", strict);

    // Execute
    let places = read(&machine);

    // Assert
    let defaults = &places[0].settings["defaults.lint.thresholds"];
    let own = &places[1].settings["lint.thresholds"];
    let default_list = json!([{ "at_least": 0.8, "result": "pass" }, { "at_least": 0.0, "result": "fail" }]);
    assert_eq!((&defaults.value, defaults.source), (&default_list, ValueSource::Egregore));
    let own_list = json!([{ "at_least": 0.9, "result": "pass" }, { "at_least": 0, "result": "hold" }]);
    assert_eq!((&own.value, own.source), (&own_list, ValueSource::File));
    assert!(!places[1].settings.contains_key("lint.thresholds[0].result"));
}

#[test]
fn a_template_comes_from_the_project_then_the_machine_then_egregore() {
    // Setup
    let dir = scratch("templates");
    let machine = machine_with_a_project(&dir, "", "");
    let snag = |place: &Place| place.templates.iter().find(|template| template.name == "snag").cloned().expect("snag");
    let state = |machine: &MachineFiles| {
        read(machine).iter().map(|place| (snag(place).source, snag(place).text)).collect::<Vec<_>>()
    };
    let shipped = crate::templates::SNAG.shipped().to_owned();

    // Execute
    let with_none = state(&machine);
    write(&machine.templates_dir().join("snag.md"), "machine");
    let with_machine = state(&machine);
    let root = read(&machine)[1].root.clone().expect("root");
    write(&root.join(".agents/templates/snag.md"), "project {{nobody}}");
    let with_project = snag(&read(&machine)[1]);

    // Assert
    assert_eq!(with_none, [(ValueSource::Egregore, shipped.clone()), (ValueSource::Egregore, shipped)]);
    assert_eq!(with_machine, [(ValueSource::File, "machine".into()), (ValueSource::Defaults, "machine".into())]);
    assert_eq!((with_project.source, with_project.inherited.as_str()), (ValueSource::File, "machine"));
    assert_eq!(with_project.unfilled, ["nobody"]);
}

#[test]
fn a_new_pull_request_template_goes_where_the_forge_reads_it() {
    // Setup
    let path = |manifest: &str, name: &str| {
        let machine = machine_with_a_project(&scratch(name), "", manifest);
        let place = read(&machine).remove(1);
        let path = place.templates[0].path.clone();
        path.strip_prefix(place.root.expect("root")).expect("in the project").to_path_buf()
    };

    // Execute
    let paths = [
        path("", "forge-github"),
        path("[forge]\nkind = \"gitlab\"\nhost = \"https://git.example\"\n", "forge-gitlab"),
    ];

    // Assert
    assert_eq!(
        paths,
        [Path::new(".github/pull_request_template.md"), Path::new(".gitlab/merge_request_templates/default.md")]
    );
}

#[test]
fn issue_templates_come_from_where_the_forge_reads_them_and_are_called_what_they_say() {
    // Setup
    let dir = scratch("issue-templates");
    let machine = machine_with_a_project(&dir, "", "");
    let folder = dir.join("app/.github/ISSUE_TEMPLATE");
    write(&folder.join("bug.md"), "---\nname: \"Bug: a crash\"\nabout: Something broke\n---\n\n# Steps\n");
    write(&folder.join("plain.md"), "# What\n");
    write(&folder.join("config.yml"), "blank_issues_enabled: false\n");
    write(&dir.join("app/.gitlab/issue_templates/Other.md"), "# Other\n");

    // Execute
    let places = read(&machine);

    // Assert
    let templates = places[1].issue_templates.as_ref().expect("a project has issue templates");
    assert_eq!(templates.folder, folder);
    assert_eq!(templates.files.iter().map(|file| file.name.as_str()).collect::<Vec<_>>(), ["Bug: a crash", "plain"]);
    assert_eq!(places[0].issue_templates, None);
}

#[test]
fn a_new_issue_template_goes_to_the_first_folder_of_the_forge_or_to_the_one_in_use() {
    // Setup
    let forgejo = "[forge]\nkind = \"forgejo\"\nhost = \"https://git.example\"\n";
    let dir = scratch("issue-template-folder");
    let machine = machine_with_a_project(&dir, "", forgejo);
    let folder = || read(&machine).remove(1).issue_templates.expect("a project has issue templates").folder;

    // Execute
    let without_any = folder();
    write(&dir.join("app/.gitea/ISSUE_TEMPLATE/bug.md"), "# Steps\n");
    let with_one = folder();

    // Assert
    assert_eq!(without_any, dir.join("app/.forgejo/ISSUE_TEMPLATE"));
    assert_eq!(with_one, dir.join("app/.gitea/ISSUE_TEMPLATE"));
}

#[test]
fn a_file_that_cannot_be_read_is_named_and_the_rest_stays_editable() {
    // Setup
    let dir = scratch("unreadable");
    let machine = machine_with_a_project(&dir, "poll_interval_secs = 60", "default_branch = \"trunk\"\n");
    let root = dir.join("app");
    fs::write(root.join("AGENTS.md"), [0xff, 0xfe]).expect("file that is not text");
    write(&root.join("CLAUDE.md"), "Be brief.\n");
    let rule = root.join(".agents/lints/names.yml");
    write(&rule, "");
    fs::write(&rule, [0xff, 0xfe]).expect("rule that is not text");

    // Execute
    let places = read(&machine);

    // Assert
    assert!(places[1].error.as_ref().is_some_and(|error| error.contains("AGENTS.md")), "{:?}", places[1].error);
    assert_eq!(places[1].settings["default_branch"].value, json!("trunk"));
    assert_eq!(places[1].documents.iter().map(|file| file.path.clone()).collect::<Vec<_>>(), [root.join("CLAUDE.md")]);
    assert!(places[1].rules[0].error.as_ref().is_some_and(|error| error.contains("names.yml")));
    assert_eq!(places[0].error, None);
}

#[test]
fn an_instruction_file_belongs_to_the_nearest_project_and_counts_at_the_root_when_git_ignores_it() {
    // Setup
    let dir = scratch("nested");
    let root = dir.join("app");
    write(&root.join(".gitignore"), "/AGENTS.md\n");
    write(&root.join("AGENTS.md"), "outer\n");
    write(&root.join("inner/AGENTS.md"), "inner\n");
    let ran = Command::new("git").args(["init", "--quiet"]).current_dir(&root).status().expect("git runs");
    assert!(ran.success());
    let inner = format!("[projects.\"acme/inner\"]\npath = {:?}\n", root.join("inner"));
    let machine = machine_with_a_project(&dir, &inner, "");

    // Execute
    let places = read(&machine);

    // Assert
    let documents = |project: &str| -> Vec<PathBuf> {
        let place = places.iter().find(|place| place.project.as_deref() == Some(project)).expect("place");
        place.documents.iter().map(|file| file.path.clone()).collect()
    };
    assert_eq!(documents("acme/app"), [root.join("AGENTS.md")]);
    assert_eq!(documents("acme/inner"), [root.join("inner/AGENTS.md")]);
}

#[test]
fn a_project_without_a_known_place_is_listed_afresh() {
    // Setup
    let dir = scratch("added");
    let machine = machine_with_a_project(&dir, "", "");
    write(&dir.join("app/AGENTS.md"), "Be brief.\n");
    write(&dir.join("app/.agents/skills/desk/SKILL.md"), "---\ndescription: Knows the desk.\n---\n");
    let known = [Place::default()];

    // Execute
    let places = places(&machine, &Texts::default(), Listing::Known(&known)).expect("places");

    // Assert
    assert_eq!((places[1].documents.len(), places[1].skills.len()), (1, 1));
}

#[test]
fn a_manifest_that_cannot_be_read_keeps_its_place_with_the_reason() {
    // Setup
    let dir = scratch("unreadable-manifest");
    let machine = machine_with_a_project(&dir, "", "");
    let manifest = dir.join("app/.agents/egregore.toml");
    fs::write(&manifest, [0xff, 0xfe]).expect("file that is not text");

    // Execute
    let place = read(&machine).remove(1);

    // Assert
    assert_eq!(
        (place.project.as_deref(), place.root, &place.path),
        (Some("acme/app"), Some(dir.join("app")), &manifest)
    );
    assert!(place.error.as_ref().is_some_and(|error| error.contains("egregore.toml")), "{:?}", place.error);
}

#[test]
fn known_places_give_the_instruction_files_and_the_library_and_drafts_join_them() {
    // Setup
    let dir = scratch("known");
    let other = format!("[projects.\"acme/other\"]\npath = {:?}\n", dir.join("other"));
    let machine = machine_with_a_project(&dir, &other, "");
    let (app, other) = (dir.join("app"), dir.join("other"));
    write(&app.join("AGENTS.md"), "app");
    write(&app.join(".agents/protected"), "src/\n");
    write(&app.join(".agents/templates/snag.md"), "own");
    write(&other.join("AGENTS.md"), "other");
    let mut known = read(&machine);
    let entry = LibraryEntry { name: "desk".into(), description: String::new(), path: "desk".into() };
    known.iter_mut().for_each(|place| place.skills = vec![entry.clone()]);
    let mut texts = Texts::default();
    texts.draft(app.join("ui/AGENTS.md"), Some("window".to_owned()));
    texts.draft(app.join(".agents/lints/names.yml"), Some(String::new()));
    texts.draft(app.join(".agents/templates/snag.md"), None);

    // Execute
    let places = places(&machine, &texts, Listing::Known(&known)).expect("places");

    // Assert
    let place = |project: &str| places.iter().find(|place| place.project.as_deref() == Some(project)).expect("place");
    let documents = |project: &str| place(project).documents.iter().map(|file| file.text.as_str()).collect::<Vec<_>>();
    assert_eq!((documents("acme/app"), documents("acme/other")), (vec!["app", "window"], vec!["other"]));
    assert_eq!(
        places.iter().map(|place| place.skills.as_slice()).collect::<Vec<_>>(),
        [[entry.clone()], [entry.clone()], [entry]]
    );
    assert_eq!(place("acme/app").lists.iter().map(|list| list.text.as_str()).collect::<Vec<_>>(), ["src/\n"]);
    let snag = place("acme/app").templates.iter().find(|template| template.name == "snag").expect("snag");
    assert_eq!(snag.source, ValueSource::Egregore);
}

#[test]
fn a_skill_that_a_role_names_is_listed_wherever_it_is() {
    // Setup
    let dir = scratch("declared");
    let machine = machine_with_a_project(&dir, "", "[agents.spec]\nskills = [\"tools/desk\"]\n");
    write(&dir.join("app/tools/desk/SKILL.md"), "---\ndescription: Knows the desk.\n---\n");

    // Execute
    let places = read(&machine);

    // Assert
    assert_eq!(places[1].skills.iter().map(|skill| skill.path.as_str()).collect::<Vec<_>>(), ["tools/desk"]);
}

#[test]
fn places_list_an_archon_from_a_table_and_from_a_file_with_every_setting() {
    // Setup
    let dir = scratch("archons");
    let table =
        "[archons.mail]\neffort = \"low\"\nprompt_file = \"~/mail.md\"\n[archons.mail.schedule]\nevery_minutes = 5";
    let machine = machine_with_a_project(&dir, table, "");
    write(
        &dir.join("archons/docs.toml"),
        "effort = \"low\"\nprompt_file = \"docs.md\"\n[schedule]\nevery_minutes = 5\n",
    );
    write(&dir.join("archons/docs.md"), "Tend the docs.\n");
    write(&dir.join("home/mail.md"), "Read the mail.\n");
    write(&dir.join("app/.agents/archons/fuzzing.toml"), "");

    // Execute
    let places = read(&machine);

    // Assert
    let [docs, mail] = places[0].archons.as_slice() else { panic!("{:?}", places[0].archons) };
    assert_eq!([&docs.path, &mail.path], [&dir.join("archons/docs.toml"), &machine.config]);
    assert_eq!((docs.key.as_slice(), mail.key.as_slice()), (&[][..], &["archons".to_owned(), "mail".to_owned()][..]));
    assert_eq!(docs.settings.keys().collect::<Vec<_>>(), mail.settings.keys().collect::<Vec<_>>());
    assert_eq!(docs.settings["schedule.every_minutes"], mail.settings["schedule.every_minutes"]);
    assert_eq!(docs.settings["wake.settle_secs"].source, ValueSource::Egregore);
    assert_eq!(docs.settings["model"].value, json!(null));
    assert_eq!(
        [&docs.prompt.text, &mail.prompt.text].map(|text| text.as_deref()),
        [Some("Tend the docs.\n"), Some("Read the mail.\n")]
    );
    let fuzzing = &places[1].archons[0];
    assert_eq!((fuzzing.name.as_str(), fuzzing.full_name.as_str()), ("fuzzing", "acme__app__fuzzing"));
    assert_eq!((&fuzzing.prompt.path, &fuzzing.prompt.text), (&dir.join("app/.agents/archons/fuzzing.md"), &None));
}

#[test]
fn an_archon_file_that_does_not_parse_is_listed_with_its_error() {
    // Setup
    let dir = scratch("broken-archons");
    let machine = machine_with_a_project(&dir, "", "");
    write(&dir.join("archons/docs.toml"), "effort =");
    write(
        &dir.join("app/.agents/archons/greedy.toml"),
        "swarm_grants = [\"logs\"]\nprompt_file = \"../../../secret.md\"\n",
    );
    write(&dir.join("secret.md"), "secret");
    write(&dir.join("app/.agents/archons/fine.toml"), "");

    // Execute
    let places = read(&machine);

    // Assert
    assert!(places[0].archons[0].error.is_some());
    assert_eq!(places[0].archons[0].settings["effort"].value, json!(null));
    let [fine, greedy] = places[1].archons.as_slice() else { panic!("{:?}", places[1].archons) };
    assert_eq!(fine.error, None);
    assert!(greedy.error.as_ref().is_some_and(|reason| reason.contains("does not approve")), "{:?}", greedy.error);
    assert_eq!(greedy.settings["swarm_grants"].value, json!(["logs"]));
    assert_eq!(greedy.prompt.text, None, "a prompt outside the archons folder stays unread");
}

#[test]
fn an_archons_folder_that_cannot_be_listed_is_the_error_of_its_own_place() {
    // Setup
    let dir = scratch("archons-folder");
    let machine = machine_with_a_project(&dir, "", "");
    write(&dir.join("app/.agents/archons"), "a file, not a folder");

    // Execute
    let places = read(&machine);

    // Assert
    let error = places[1].error.as_ref();
    assert!(error.is_some_and(|error| error.contains("app/.agents/archons: cannot read the folder")), "{error:?}");
}

#[test]
fn a_relative_prompt_of_a_table_stays_unread_because_only_the_daemon_knows_its_folder() {
    // Setup
    let dir = scratch("relative-prompt");
    let machine = machine_with_a_project(&dir, "[archons.mail]\nprompt_file = \"mail.md\"", "");
    write(&dir.join("archons/mail.md"), "Read the mail.\n");

    // Execute
    let mail = read(&machine).remove(0).archons.remove(0);

    // Assert
    assert_eq!((mail.prompt.path, mail.prompt.text), (PathBuf::from("mail.md"), None));
}

#[test]
fn a_missing_path_leads_somewhere_only_when_a_draft_needs_it() {
    // Setup
    let dir = scratch("drafted-paths");
    let mut texts = Texts::default();
    texts.draft(dir.join("new/docs.md"), Some("Tend.\n".to_owned()));
    texts.draft(dir.join("old/docs.md"), None);

    // Execute
    let found =
        ["new", "new/docs.md", "old", "old/docs.md", "other"].map(|path| texts.canonicalize(&dir.join(path)).ok());

    // Assert
    assert_eq!(found, [Some(dir.join("new")), Some(dir.join("new/docs.md")), None, None, None]);
}

#[test]
fn a_template_keeps_a_persons_placeholder_as_written_and_does_not_count_it_as_unfilled() {
    // Setup
    let dir = scratch("placeholders");
    let machine = machine_with_a_project(&dir, "", "");
    write(&machine.templates_dir().join("placeholders.ftl"), "team = Platform\n");
    write(&dir.join("app/.agents/templates/snag.md"), "{{team}} {{nobody}}");

    // Execute
    let places = read(&machine);

    // Assert
    let snag = places[1].templates.iter().find(|template| template.name == "snag").expect("snag");
    assert_eq!((snag.text.as_str(), snag.unfilled.as_slice()), ("{{team}} {{nobody}}", &["nobody".to_owned()][..]));
    assert_eq!(places[0].placeholders.texts.get("team").map(String::as_str), Some("Platform"));
}

#[test]
fn a_placeholders_file_that_does_not_parse_keeps_its_place_with_the_reason() {
    // Setup
    let dir = scratch("broken-placeholders");
    let machine = machine_with_a_project(&dir, "", "");
    write(&dir.join("app/.agents/templates/placeholders.ftl"), "not fluent\n");

    // Execute
    let place = read(&machine).remove(1);

    // Assert
    let error = place.placeholders.error.as_deref();
    assert!(error.is_some_and(|error| error.contains("line 1")), "{error:?}");
    assert!(place.templates.iter().all(|template| template.error.is_none()));
}

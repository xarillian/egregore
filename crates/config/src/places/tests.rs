use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;

use super::{Listing, MachineFiles, Place, Texts, ValueSource, places};
use crate::pickup::MISSING_PICKUP;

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
    for key in ["default_branch", "tracker.kind", "labels.ready", "snags.repair_priority", "pickup.assignee"] {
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
fn a_project_without_a_filter_has_a_warning() {
    // Setup
    let dir = scratch("filter");
    let without = machine_with_a_project(&dir.join("without"), "", "");
    let with = machine_with_a_project(&dir.join("with"), "", "[pickup]\nunfiltered = true\n");

    // Execute
    let warnings = [without, with].map(|machine| read(&machine)[1].warning.clone());

    // Assert
    assert_eq!(warnings, [Some(MISSING_PICKUP.to_owned()), None]);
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

    // Execute
    let places = read(&machine);

    // Assert
    let texts: Vec<_> = places[1].documents.iter().map(|document| document.text.as_str()).collect();
    assert_eq!(texts, ["rules", "window"]);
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

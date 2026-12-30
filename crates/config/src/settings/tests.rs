use std::fs;
use std::path::{Path, PathBuf};

use proptest::prelude::*;
use serde_json::json;

use super::SettingsFile;
use crate::migration::ConfigFile;
use crate::resolved::ResolvedConfig;
use crate::schema::{Fallback, Field, Source};

const MACHINE: &str = "\
poll_interval_secs = 300 # seconds

[aeon]
effort = \"high\" # raise for hard weeks

[interface]
show = \"daemon\"
";

fn machine(name: &str) -> SettingsFile {
    let dir = std::env::temp_dir().join(format!("egregore-settings-{name}-{}", std::process::id()));
    drop(fs::remove_dir_all(&dir));
    fs::create_dir_all(&dir).expect("scratch directory");
    fs::write(dir.join("config.toml"), MACHINE).expect("machine config");
    read(&dir.join("config.toml"))
}

fn read(path: &Path) -> SettingsFile {
    SettingsFile::read(ConfigFile::Machine, path).expect("settings")
}

fn field<'a>(settings: &'a SettingsFile, key: &str) -> &'a Field {
    settings.fields.iter().find(|field| field.setting.key == key).expect("field")
}

#[test]
fn a_typed_string_needs_no_quotes_and_keeps_the_comment_on_its_line() {
    // Setup
    let settings = machine("typed");

    // Execute
    settings.set(field(&settings, "aeon.effort"), Some("low")).expect("sets");

    // Assert
    let text = fs::read_to_string(&settings.path).expect("config");
    assert_eq!(text, MACHINE.replace("\"high\"", "\"low\""));
}

#[test]
fn a_value_the_setting_does_not_accept_names_the_reason_and_leaves_the_file() {
    // Setup
    let settings = machine("refused");

    // Execute
    let interval = settings.set(field(&settings, "poll_interval_secs"), Some("often"));
    let show = settings.set(field(&settings, "interface.show"), Some("nothing"));

    // Assert
    let interval = interval.expect_err("not a number").to_string();
    assert!(interval.contains("`poll_interval_secs` takes a value of type integer"), "{interval}");
    assert!(show.expect_err("not a pane").to_string().contains("daemon"));
    assert_eq!(fs::read_to_string(&settings.path).expect("config"), MACHINE);
}

#[test]
fn a_setting_back_at_its_default_leaves_the_file() {
    // Setup
    let settings = machine("default");
    let effort = field(&settings, "aeon.effort");

    // Execute
    settings.set(effort, None).expect("resets");

    // Assert
    let after = read(&settings.path);
    assert!(effort.is_set() && !field(&after, "aeon.effort").is_set());
    assert_eq!(field(&after, "aeon.effort").text(), "");
}

#[test]
fn a_setting_with_fixed_values_offers_them() {
    // Setup
    let settings = machine("choices");

    // Execute
    let choices = ["interface.show", "digest.enabled", "poll_interval_secs"].map(|key| field(&settings, key).choices());

    // Assert
    assert_eq!(choices, [vec!["daemon", "aeon"], vec!["true", "false"], vec![]]);
}

#[test]
fn json_keeps_each_values_type() {
    // Setup
    let settings = machine("json");

    // Execute
    let values = ["poll_interval_secs", "aeon.effort", "aeon.watch_minutes"].map(|key| field(&settings, key).json());

    // Assert
    assert_eq!(values, [json!(300), json!("high"), json!(15)]);
}

#[test]
fn a_project_lists_its_manifest_before_the_machine_config() {
    // Setup
    let settings = machine("project");
    let root = settings.path.with_file_name("app");
    fs::create_dir_all(root.join(".git")).expect("checkout");
    fs::create_dir_all(root.join(".agents")).expect("manifest directory");
    fs::write(root.join(".agents/egregore.toml"), "default_branch = \"trunk\"\n").expect("manifest");

    // Execute
    let files = ResolvedConfig::resolve(&root, &settings.path).and_then(|resolved| resolved.settings_files());

    // Assert
    let files: Vec<ConfigFile> = files.expect("files").into_iter().map(|settings| settings.file).collect();
    assert_eq!(files, [ConfigFile::Manifest, ConfigFile::Machine]);
}

proptest! {
    #[test]
    fn a_string_reads_back_as_it_was_typed(typed in any::<String>()) {
        // Setup
        let settings = machine("round-trip");

        // Execute
        settings.set(field(&settings, "aeon.effort"), Some(&typed)).expect("sets");

        // Assert
        prop_assert_eq!(field(&read(&settings.path), "aeon.effort").text(), typed);
    }
}

/// Returns the settings file of a machine config that holds `defaults`, and the checkout of a project beside it whose
/// manifest sets only its branch.
fn machine_and_project(name: &str, defaults: &str) -> (SettingsFile, PathBuf) {
    let settings = machine(name);
    fs::write(&settings.path, defaults).expect("machine config");
    let root = settings.path.with_file_name("app");
    fs::create_dir_all(root.join(".git")).expect("checkout");
    fs::create_dir_all(root.join(".agents")).expect("manifest directory");
    fs::write(root.join(".agents/egregore.toml"), "default_branch = \"trunk\"\n").expect("manifest");
    (settings, root)
}

#[test]
fn an_inherited_list_two_tables_deep_is_set_in_the_manifest_and_reset_to_the_default_again() {
    // Setup
    let (settings, root) = machine_and_project("inherited-steps", "[defaults.review.passes]\nclaude = [\"/a\"]\n");
    let manifest = || {
        let resolved = ResolvedConfig::resolve(&root, &settings.path).expect("resolved");
        resolved.settings_files().expect("files").remove(0)
    };
    let inherited = field(&manifest(), "review.passes.claude").clone();

    // Execute
    manifest().set(&inherited, Some("[\"/b\"]")).expect("sets");
    let set = field(&manifest(), "review.passes.claude").clone();
    manifest().set(&set, None).expect("resets");
    let reset = field(&manifest(), "review.passes.claude").clone();

    // Assert
    assert_eq!((inherited.json(), inherited.setting.source), (json!(["/a"]), Source::Defaults(2)));
    assert_eq!((set.json(), set.is_set(), set.fallback), (json!(["/b"]), true, Fallback::Defaults));
    assert_eq!(reset, inherited);
    let own = field(&manifest(), "review.passes.pi").clone();
    assert_eq!((own.is_inherited(), own.fallback), (false, Fallback::Egregore));
}

#[test]
fn an_inherited_setting_is_set_in_the_manifest_and_reset_to_the_default_again() {
    // Setup
    let (settings, root) = machine_and_project("inherited", "[defaults.spec]\nenabled = true\n");
    let manifest = || {
        let resolved = ResolvedConfig::resolve(&root, &settings.path).expect("resolved");
        resolved.settings_files().expect("files").remove(0)
    };
    let inherited = field(&manifest(), "spec.enabled").clone();

    // Execute
    manifest().set(&inherited, Some("false")).expect("sets");
    let set = field(&manifest(), "spec.enabled").clone();
    manifest().set(&set, None).expect("resets");
    let reset = field(&manifest(), "spec.enabled").clone();

    // Assert
    assert_eq!((inherited.text().as_str(), inherited.setting.source), ("true", Source::Defaults(2)));
    assert_eq!((set.text().as_str(), set.setting.source, set.fallback), ("false", Source::Line(4), Fallback::Defaults));
    assert_eq!(reset, inherited);
    assert_eq!((inherited.is_set(), inherited.is_inherited()), (false, true));
    assert_eq!((set.is_set(), set.is_inherited()), (true, false));
    let own = field(&manifest(), "spec.dir").clone();
    assert_eq!((own.is_set(), own.is_inherited(), own.fallback), (false, false, Fallback::Egregore));
}

use std::fs;
use std::path::Path;

use serde_json::json;

use super::SettingsFile;
use crate::migration::ConfigFile;
use crate::resolved::ResolvedConfig;
use crate::schema::{Field, Source};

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

#[test]
fn an_inherited_setting_two_tables_deep_names_its_line_in_the_machine_config() {
    // Setup
    let settings = machine("inherited");
    fs::write(&settings.path, "[defaults.review.passes]\nclaude = [\"/a\"]\n").expect("machine config");
    let root = settings.path.with_file_name("app");
    fs::create_dir_all(root.join(".git")).expect("checkout");
    fs::create_dir_all(root.join(".agents")).expect("manifest directory");
    fs::write(root.join(".agents/egregore.toml"), "default_branch = \"trunk\"\n").expect("manifest");

    // Execute
    let files = ResolvedConfig::resolve(&root, &settings.path).and_then(|resolved| resolved.settings_files());

    // Assert
    let manifest = files.expect("files").remove(0);
    let inherited = field(&manifest, "review.passes.claude");
    assert_eq!((inherited.json(), inherited.setting.source), (json!(["/a"]), Source::Defaults(2)));
    assert_eq!(field(&manifest, "default_branch").setting.source, Source::Line(1));
    assert_eq!(field(&manifest, "spec.dir").setting.source, Source::Default);
}

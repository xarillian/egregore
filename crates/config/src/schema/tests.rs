use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{REFERENCE_END, REFERENCE_START, explain, generated_files, keys, names, reference};
use crate::migration::ConfigFile;

const FILES: [ConfigFile; 3] = [ConfigFile::Machine, ConfigFile::Manifest, ConfigFile::Archon];
const NOTES: [&str; 2] = ["docs/wiki/Configuration/Machine config.md", "docs/wiki/Configuration/Project manifest.md"];

/// A checkout holding only the two notes, removed when the test ends.
struct Checkout(PathBuf);

impl Checkout {
    fn with_notes(text: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("egregore-schema-{}-{id}", std::process::id()));
        fs::create_dir_all(root.join("docs/wiki/Configuration")).expect("directory");
        for note in NOTES {
            fs::write(root.join(note), text).expect("note");
        }
        Self(root)
    }
}

impl Drop for Checkout {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

#[test]
fn every_key_in_every_file_has_a_description() {
    // Execute
    let undocumented = FILES.map(|file| {
        let keys = keys(file).iter().filter(|doc| doc.description.is_none());
        (file, keys.map(|doc| doc.key.as_str()).collect::<Vec<_>>())
    });

    // Assert
    for (file, keys) in undocumented {
        assert!(keys.is_empty(), "{file:?} keys without a description: {keys:?}");
    }
}

#[test]
fn the_committed_schemas_and_reference_match_the_config_types() {
    // Setup
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");

    // Execute
    let generated = generated_files(&root).expect("generated files");

    // Assert
    for file in generated {
        let committed = fs::read_to_string(&file.path).expect("committed file");
        assert!(committed == file.content, "{} is stale. Run `cargo xtask schemas`.", file.path.display());
    }
}

#[test]
fn generated_files_replace_only_the_text_between_the_markers() {
    // Setup
    let checkout = Checkout::with_notes(&format!("before\n{REFERENCE_START}\nold\n{REFERENCE_END}\nafter\n"));

    // Execute
    let files = generated_files(&checkout.0).expect("generated files");

    // Assert
    let paths: Vec<&Path> = files.iter().filter_map(|file| file.path.strip_prefix(&checkout.0).ok()).collect();
    let [machine_note, manifest_note] = NOTES.map(Path::new);
    let [machine, manifest, archon] =
        ["machine", "manifest", "archon"].map(|file| PathBuf::from(format!("schemas/{file}.schema.json")));
    assert_eq!(paths, [machine.as_path(), machine_note, &manifest, manifest_note, &archon]);
    let table = reference(ConfigFile::Machine);
    assert_eq!(files[1].content, format!("before\n{REFERENCE_START}\n\n{table}\n{REFERENCE_END}\nafter\n"));
}

#[test]
fn a_note_without_a_marker_is_an_error_that_names_it() {
    // Setup
    let checkout = Checkout::with_notes(&format!("{REFERENCE_START}\nno end\n"));

    // Execute
    let refused = generated_files(&checkout.0).expect_err("no end marker").to_string();

    // Assert
    assert!(refused.contains("Machine config.md") && refused.contains(REFERENCE_END), "{refused}");
}

fn explained_keys(file: ConfigFile, dotted: &str) -> Vec<String> {
    explain(file, dotted).into_iter().map(|doc| doc.key).collect()
}

#[test]
fn explain_finds_a_key_under_a_name_the_file_chooses() {
    // Execute
    let path = explain(ConfigFile::Machine, "projects.\"acme/app\".path");
    let passes = explain(ConfigFile::Manifest, "review.passes.claude");
    let auto_merge = explain(ConfigFile::Manifest, "review.auto_merge");
    let unknown = explain(ConfigFile::Machine, "review.passes");

    // Assert
    let [path] = path.as_slice() else { panic!("one projects path, got {path:?}") };
    assert_eq!(path.key, "projects.<name>.path");
    assert_eq!(path.kind, "string");
    let [passes] = passes.as_slice() else { panic!("one list of steps, got {passes:?}") };
    assert_eq!(passes.default.as_deref(), Some("[\"/simplify\",\"/code-review medium\"]"));
    assert_eq!(passes.kind, "list of strings");
    let [auto_merge] = auto_merge.as_slice() else { panic!("one auto merge, got {auto_merge:?}") };
    let allowed: Vec<&str> = auto_merge.allowed.iter().map(|(value, _)| value.as_str()).collect();
    assert_eq!(allowed, ["off", "merge", "squash", "rebase"]);
    assert!(unknown.is_empty(), "the machine config has no review table");
}

#[test]
fn explain_finds_a_list_entry_key_without_its_list_marker() {
    // Execute
    let without_marker = explained_keys(ConfigFile::Machine, "role_slots.role");
    let with_marker = explained_keys(ConfigFile::Machine, "role_slots[].role");

    // Assert
    assert_eq!(without_marker, ["role_slots[].role"]);
    assert_eq!(with_marker, ["role_slots[].role"]);
}

#[test]
fn explain_lists_every_key_under_a_table() {
    // Execute
    let project = explained_keys(ConfigFile::Machine, "projects.\"acme/app\"");
    let review = explained_keys(ConfigFile::Manifest, "review");
    let partial_segment = explained_keys(ConfigFile::Manifest, "rev");

    // Assert
    assert!(project.contains(&"projects.<name>.path".to_owned()), "{project:?}");
    assert!(project.iter().all(|key| key.starts_with("projects.<name>.")), "{project:?}");
    assert_eq!(review.first().map(String::as_str), Some("review"));
    assert!(review.contains(&"review.passes".to_owned()), "{review:?}");
    assert!(review.iter().skip(1).all(|key| key.starts_with("review.")), "{review:?}");
    assert!(partial_segment.is_empty(), "a prefix matches whole segments only: {partial_segment:?}");
}

#[test]
fn a_key_with_keys_under_it_as_a_table_or_a_list_is_not_a_leaf() {
    // Setup
    let docs = keys(ConfigFile::Machine);
    let is_leaf = |key: &str| docs.iter().find(|doc| doc.key == key).map(|doc| doc.is_leaf(docs));

    // Execute
    let leaves = ["projects", "role_slots", "poll_interval_secs"].map(is_leaf);

    // Assert
    assert_eq!(leaves, [Some(false), Some(false), Some(true)]);
}

#[test]
fn a_wanted_key_names_only_the_settings_at_or_under_it() {
    // Setup
    let settings = [r#"projects."acme/app".path"#, r#"projects."acme/other".path"#, "role_slots[0].harness"];

    // Execute
    let named = |wanted: &str| settings.map(|setting| names(wanted, setting));

    // Assert
    assert_eq!(named(r#"projects."acme/app""#), [true, false, false]);
    assert_eq!(named("projects.<name>.path"), [true, true, false]);
    assert_eq!(named("role_slots.harness"), [false, false, true]);
}

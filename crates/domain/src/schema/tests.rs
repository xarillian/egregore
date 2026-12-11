use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Once;

use super::{REFERENCE_END, REFERENCE_START, explain, file_stem, pretty, reference, undocumented_keys};
use crate::migration::ConfigFile;

const FILES: [ConfigFile; 2] = [ConfigFile::Machine, ConfigFile::Manifest];

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn committed_schema(file: ConfigFile) -> PathBuf {
    repository_root().join("schemas").join(format!("{}.schema.json", file_stem(file)))
}

fn reference_note(file: ConfigFile) -> PathBuf {
    let note = match file {
        ConfigFile::Machine => "Machine config.md",
        ConfigFile::Manifest => "Project manifest.md",
    };
    repository_root().join("docs/egregore-spec/Configuration").join(note)
}

/// Returns the note's text with its generated section replaced by `generated`.
fn with_reference(note: &str, generated: &str) -> Option<String> {
    let start = note.find(REFERENCE_START)? + REFERENCE_START.len();
    let end = note.find(REFERENCE_END)?;
    Some(format!("{}\n\n{generated}\n{}", note.get(..start)?, note.get(end..)?))
}

/// Rewrites the committed schemas and the generated reference sections when `EGREGORE_BLESS` is set, so a change to
/// a config type regenerates its documentation in one run. Runs once per test binary, since tests run in parallel and
/// one test's write would truncate a file another test is reading.
fn bless() {
    static BLESSED: Once = Once::new();
    BLESSED.call_once(|| {
        if std::env::var_os("EGREGORE_BLESS").is_some() {
            write_blessed();
        }
    });
}

fn write_blessed() {
    for file in FILES {
        fs::write(committed_schema(file), pretty(file).expect("schema")).expect("write schema");
        let note = fs::read_to_string(reference_note(file)).expect("note");
        let blessed = with_reference(&note, &reference(file)).expect("reference markers");
        fs::write(reference_note(file), blessed).expect("write note");
    }
}

#[test]
fn every_key_in_both_files_has_a_description() {
    // Execute
    let undocumented: Vec<(ConfigFile, Vec<String>)> =
        FILES.into_iter().map(|file| (file, undocumented_keys(file))).collect();

    // Assert
    for (file, keys) in undocumented {
        assert!(keys.is_empty(), "{file:?} keys without a description: {keys:?}");
    }
}

#[test]
fn the_committed_schemas_match_the_config_types() {
    // Setup
    bless();

    // Execute
    let committed: Vec<(ConfigFile, String)> = FILES
        .into_iter()
        .map(|file| (file, fs::read_to_string(committed_schema(file)).expect("schema file")))
        .collect();

    // Assert
    for (file, text) in committed {
        assert!(
            text == pretty(file).expect("schema"),
            "schemas/{}.schema.json is stale. Run `EGREGORE_BLESS=1 cargo test -p egregore-domain schema`.",
            file_stem(file)
        );
    }
}

#[test]
fn the_generated_reference_sections_match_the_config_types() {
    // Setup
    bless();

    // Execute
    let notes: Vec<(ConfigFile, String)> =
        FILES.into_iter().map(|file| (file, fs::read_to_string(reference_note(file)).expect("note"))).collect();

    // Assert
    for (file, note) in notes {
        let expected = with_reference(&note, &reference(file)).expect("reference markers");
        assert!(
            note == expected,
            "the reference in {} is stale. Run `EGREGORE_BLESS=1 cargo test -p egregore-domain schema`.",
            reference_note(file).display()
        );
    }
}

fn explained_keys(file: ConfigFile, dotted: &str) -> Vec<String> {
    explain(file, dotted).into_iter().map(|doc| doc.key).collect()
}

#[test]
fn explain_finds_a_key_under_a_name_the_file_chooses() {
    // Execute
    let path = explain(ConfigFile::Machine, "projects.\"acme/app\".path");
    let passes = explain(ConfigFile::Manifest, "review.passes");
    let auto_merge = explain(ConfigFile::Manifest, "review.auto_merge");
    let unknown = explain(ConfigFile::Machine, "review.passes");

    // Assert
    let [path] = path.as_slice() else { panic!("one projects path, got {path:?}") };
    assert_eq!(path.key, "projects.<name>.path");
    assert_eq!(path.kind, "string");
    let [passes] = passes.as_slice() else { panic!("one review passes, got {passes:?}") };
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

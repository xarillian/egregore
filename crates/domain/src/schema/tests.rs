use std::fs;
use std::path::{Path, PathBuf};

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
/// a config type regenerates its documentation in one run.
fn bless() {
    if std::env::var_os("EGREGORE_BLESS").is_none() {
        return;
    }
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

#[test]
fn explain_finds_a_key_under_a_name_the_file_chooses() {
    // Execute
    let path = explain(ConfigFile::Machine, "projects.\"acme/app\".path").expect("projects path");
    let passes = explain(ConfigFile::Manifest, "review.passes").expect("review passes");
    let auto_merge = explain(ConfigFile::Manifest, "review.auto_merge").expect("auto merge");
    let unknown = explain(ConfigFile::Machine, "review.passes");

    // Assert
    assert_eq!(path.key, "projects.<name>.path");
    assert_eq!(path.kind, "string");
    assert_eq!(passes.default.as_deref(), Some("[\"/simplify\",\"/code-review medium\"]"));
    assert_eq!(passes.kind, "list of strings");
    let allowed: Vec<&str> = auto_merge.allowed.iter().map(|(value, _)| value.as_str()).collect();
    assert_eq!(allowed, ["off", "merge", "squash", "rebase"]);
    assert!(unknown.is_none(), "the machine config has no review table");
}

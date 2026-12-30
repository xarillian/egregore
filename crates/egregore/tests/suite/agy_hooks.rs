//! Runs `egregore diagnose` with a stand-in `agy` on `PATH`.

use std::fs;
use std::io;
use std::path::Path;
use std::process::Output;

use egregore_test_support::temp_socket_dir;

use crate::isolated;
use crate::support::{text, write_stand_in};

/// Prints the hooks of the `hooks.json` in the directory that `--gemini_dir` names, as `agy` does.
const LISTS_ITS_GEMINI_DIR: &str = r#"[ "$1" = --version ] && { echo 1.6.6; exit 0; }
[ "$1" = --gemini_dir ] || exit 2
source="$2/config/hooks.json"
actions=$(grep -o '"command": *"[^"]*hook antigravity [^"]*"' "$source" | sed 's/.*/{&}/' | paste -sd, -)
echo "{\"status\":\"SUCCESS\",\"command\":{\"data\":{\"hooks\":[{\"name\":\"egregore\",\"enabled\":true,\"source\":\"$source\",\"actions\":[$actions]}]}}}""#;

/// Lists the operator's own hooks whatever its flags, as `agy` 1.6.5 does with an environment variable it ignores.
const IGNORES_THE_FLAG: &str = r#"[ "$1" = --version ] && { echo 1.6.5; exit 0; }
echo '{"status":"SUCCESS","command":{"data":{"hooks":[{"name":"memory","enabled":true,"source":"/home/me/.gemini/config/hooks.json","actions":[]}]}}}'"#;

const REFUSES_THE_FLAG: &str = r#"[ "$1" = --version ] && { echo 1.7.0; exit 0; }
echo 'flags provided but not defined: -gemini_dir' >&2
echo 'Usage of agy:' >&2
exit 2"#;

const SIGNED_OUT: &str = r#"[ "$1" = --version ] && { echo 1.6.6; exit 0; }
echo '{"status":"ERROR","error":"authentication failed or timed out"}'
exit 1"#;

/// Runs `egregore diagnose` where `agy` is `script`, and returns its output and its `agy-hooks` line.
fn diagnose_with(script: &str) -> io::Result<(Output, String)> {
    diagnose_at(&temp_socket_dir("agy-hooks"), script)
}

/// Does what [`diagnose_with`] does with the home directory `home`, and removes it.
fn diagnose_at(home: &Path, script: &str) -> io::Result<(Output, String)> {
    write_stand_in(&home.join("bin/agy"), script)?;
    let output = isolated::egregore(home)
        .arg("diagnose")
        .env("PATH", format!("{}:/usr/bin:/bin", home.join("bin").display()))
        .current_dir(home)
        .output()?;
    fs::remove_dir_all(home)?;
    let printed = text(&output);
    let line =
        printed.lines().find(|line| line.contains("agy-hooks")).ok_or_else(|| io::Error::other(printed.clone()))?;
    Ok((output, line.to_owned()))
}

#[test]
fn diagnose_passes_an_agy_that_loads_the_hooks_of_the_environment_it_is_given() {
    // Setup / Execute
    let (_, line) = diagnose_with(LISTS_ITS_GEMINI_DIR).expect("diagnose");

    // Assert
    assert!(line.contains("[PASS]") && line.contains("1.6.6"), "{line}");
}

#[test]
fn diagnose_fails_and_names_the_version_of_an_agy_that_does_not_load_egregores_hooks() {
    // Setup
    let cases = [(IGNORES_THE_FLAG, "1.6.5"), (REFUSES_THE_FLAG, "1.7.0")];

    // Execute
    let ran = cases.map(|(script, version)| (diagnose_with(script).expect("diagnose"), version));

    // Assert
    for ((output, line), version) in &ran {
        assert!(!output.status.success(), "{line}");
        assert!(line.contains("[FAIL]") && line.contains(version), "{line}");
    }
    let ((_, refused), _) = &ran[1];
    assert!(refused.contains("flags provided but not defined: -gemini_dir"), "{refused}");
}

#[test]
fn diagnose_skips_an_agy_that_is_signed_out() {
    // Setup / Execute
    let (_, line) = diagnose_with(SIGNED_OUT).expect("diagnose");

    // Assert
    assert!(line.contains("[SKIP]") && line.contains("authentication failed"), "{line}");
}

#[test]
fn diagnose_skips_agy_when_the_operators_own_hooks_file_keeps_egregore_from_building_an_environment() {
    // Setup
    let home = temp_socket_dir("agy-bad-hooks");
    fs::create_dir_all(home.join(".gemini/config")).expect("config");
    fs::write(home.join(".gemini/config/hooks.json"), "{not json").expect("hooks");

    // Execute
    let (_, line) = diagnose_at(&home, LISTS_ITS_GEMINI_DIR).expect("diagnose");

    // Assert
    assert!(line.contains("[SKIP]") && line.contains("hooks.json"), "{line}");
}

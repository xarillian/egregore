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

const GROUPS_A_STOP_HANDLER: &str = r#"{"notify":{"Stop":[{"hooks":[{"command":"notify.sh"}]}]}}"#;
const VALID_HOOKS: &str = r#"{"notify":{"Stop":[{"command":"notify.sh"}]}}"#;

/// Runs `egregore diagnose` where `agy` is `script`, and returns its output and its `agy-hooks` line.
fn diagnose_with(script: &str) -> io::Result<(Output, String)> {
    diagnose_at(&temp_socket_dir("agy-hooks"), script)
}

/// Does what [`diagnose_with`] does with the home directory `home`, and removes it.
fn diagnose_at(home: &Path, script: &str) -> io::Result<(Output, String)> {
    let output = diagnose_in(home, script)?;
    let line = line_of(&output, "agy-hooks")?;
    Ok((output, line))
}

/// Runs `egregore diagnose` in the home directory `home` where `agy` is `script`, and removes `home`.
fn diagnose_in(home: &Path, script: &str) -> io::Result<Output> {
    write_stand_in(&home.join("bin/agy"), script)?;
    let output = isolated::egregore(home)
        .arg("diagnose")
        .env("PATH", format!("{}:/usr/bin:/bin", home.join("bin").display()))
        .current_dir(home)
        .output()?;
    fs::remove_dir_all(home)?;
    Ok(output)
}

/// Returns the line that `output` prints for `check`, whose name follows the badge.
fn line_of(output: &Output, check: &str) -> io::Result<String> {
    let printed = text(output);
    let line = printed.lines().find(|line| line.split_whitespace().nth(1) == Some(check)).map(str::to_owned);
    line.ok_or_else(|| io::Error::other(format!("no {check} line in {printed}")))
}

fn write_in(home: &Path, relative: &str, content: &str) -> io::Result<()> {
    let path = home.join(relative);
    fs::create_dir_all(path.parent().ok_or_else(|| io::Error::other("no parent"))?)?;
    fs::write(path, content)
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
    write_in(&home, ".gemini/config/hooks.json", "{not json").expect("hooks");

    // Execute
    let (output, line) = diagnose_at(&home, LISTS_ITS_GEMINI_DIR).expect("diagnose");

    // Assert
    let own = line_of(&output, "antigravity.hooks").expect("the operator's file");
    assert!(line.contains("[SKIP]") && line.contains("hooks.json"), "{line}");
    assert!(own.contains("[FAIL]") && own.contains("hooks.json is not valid JSON"), "{own}");
}

#[test]
fn diagnose_fails_with_the_launchs_reason_for_each_hooks_file_that_agy_refuses() {
    // Setup
    let home = temp_socket_dir("agy-refused");
    let config = "[agents.spec.antigravity]\nhooks = \"~/spec.json\"\n[archons.herald]\n[agents.herald.antigravity]\nhooks = \"~/herald.json\"\n";
    write_in(&home, ".config/egregore/config.toml", config).expect("machine config");
    let files = [
        ("antigravity.hooks", ".gemini/config/hooks.json"),
        ("agents.spec.antigravity.hooks", "spec.json"),
        ("agents.herald.antigravity.hooks", "herald.json"),
    ];
    for (_, file) in files {
        write_in(&home, file, GROUPS_A_STOP_HANDLER).expect("hooks");
    }

    // Execute
    let output = diagnose_in(&home, LISTS_ITS_GEMINI_DIR).expect("diagnose");

    // Assert
    assert!(!output.status.success());
    for (check, file) in files {
        let line = line_of(&output, check).expect("a finding");
        let reason = format!("agy refuses {}: `notify` holds a group at Stop[0]", home.join(file).display());
        assert!(line.starts_with("[FAIL]") && line.contains(&reason), "{line}");
    }
}

#[test]
fn diagnose_passes_a_role_hooks_file_that_agy_accepts_and_skips_one_that_is_absent() {
    // Setup
    let home = temp_socket_dir("agy-accepted");
    let manifest = "[agents.spec.antigravity]\nhooks = \"hooks/spec.json\"\n[agents.aeon.antigravity]\nhooks = \"hooks/absent.json\"\n";
    write_in(&home, ".agents/egregore.toml", manifest).expect("manifest");
    write_in(&home, "hooks/spec.json", VALID_HOOKS).expect("hooks");

    // Execute
    let output = diagnose_in(&home, LISTS_ITS_GEMINI_DIR).expect("diagnose");

    // Assert
    let valid = line_of(&output, "agents.spec.antigravity.hooks").expect("the spec role's file");
    let absent = line_of(&output, "agents.aeon.antigravity.hooks").expect("the aeon's file");
    assert!(valid.starts_with("[PASS]") && valid.contains("hooks/spec.json"), "{valid}");
    assert!(absent.starts_with("[SKIP]") && absent.contains("hooks/absent.json is not a file"), "{absent}");
    assert!(line_of(&output, "agents.implementation.antigravity.hooks").is_err(), "the role sets no hooks file");
}

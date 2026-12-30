//! Asks the installed `agy` which hooks it loads from an environment that egregore built.

use std::path::Path;
use std::process::Output;

use egregore_contracts::error::Result;
use egregore_harness_adapters::loaded_hooks::{AntigravityHooks, HookListing};

use crate::agy::{ANSWERS_WITHIN, output_within};

/// Returns the version that `agy --version` prints, where `agy` is the path of the program, or `None` when it fails or
/// takes over 30 seconds.
#[must_use]
pub fn agy_version(agy: &Path) -> Option<String> {
    let output = output_within(&[agy.to_str()?, "--version"], ANSWERS_WITHIN).ok()?;
    let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.success() && !version.is_empty()).then_some(version)
}

/// Returns whether the installed `agy` loads `hooks`. An `agy` that prints no JSON does not load them.
///
/// # Errors
///
/// Returns [`Error::Config`](egregore_contracts::error::Error::Config) if `agy` does not run or takes over 30 seconds.
pub fn agy_listing(hooks: &AntigravityHooks) -> Result<HookListing> {
    let argv: Vec<&str> = hooks.listing_command().iter().map(String::as_str).collect();
    let output = output_within(&argv, ANSWERS_WITHIN)?;
    Ok(serde_json::from_slice(&output.stdout)
        .map_or_else(|_| HookListing::NotLoaded(without_json(&output)), |reply| hooks.read_listing(&reply)))
}

/// Says how `agy` ended without a JSON reply, with the first line of its errors. The rest is its usage text.
fn without_json(output: &Output) -> String {
    let errors = String::from_utf8_lossy(&output.stderr);
    let said = errors.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("nothing on stderr");
    format!("it printed no JSON and ended with {} ({said})", output.status)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use egregore_test_support::{temp_socket_dir, write_executable};

    use super::{agy_version, without_json};
    use crate::agy::{ANSWERS_WITHIN, output_within};

    #[test]
    fn agy_has_a_version_only_when_it_succeeds_and_prints_one() {
        // Setup
        let dir = temp_socket_dir("agy-version");
        let bodies = [("prints", "echo ' 1.6.6 '"), ("fails", "echo 1.6.6; exit 3"), ("silent", "exit 0")];

        // Execute
        let versions = bodies.map(|(name, body)| {
            let agy = dir.join(name);
            write_executable(&agy, &format!("#!/bin/sh\n[ \"$*\" = --version ] || exit 9\n{body}\n"))
                .expect("stand-in");
            agy_version(&agy)
        });
        let missing = agy_version(&dir.join("missing"));

        // Assert
        assert_eq!(versions, [Some("1.6.6".to_owned()), None, None]);
        assert_eq!(missing, None);
        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn an_agy_without_a_json_reply_is_described_by_its_status_and_its_first_error() {
        // Setup
        let ends = |script: &str| output_within(&["sh", "-c", script], ANSWERS_WITHIN).expect("sh");

        // Execute
        let refused = without_json(&ends("printf '\\n  no such flag\\nUsage of agy:\\n' >&2; exit 2"));
        let silent = without_json(&ends("exit 0"));

        // Assert
        assert_eq!(refused, "it printed no JSON and ended with exit status: 2 (no such flag)");
        assert_eq!(silent, "it printed no JSON and ended with exit status: 0 (nothing on stderr)");
    }
}

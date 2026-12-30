//! The version of the mod API, and which mods this window supports.

use serde_json::Value;

/// The version of the mod API that this window supports. It covers `herdr`, `egregore`, and `gpui-kit`.
/// `ui/AGENTS.md` says when to raise it, and which other files change with it.
pub(crate) const MOD_API_VERSION: u32 = 1;

/// Returns the reason when the window does not support the `api_version` of a mod.json.
///
/// A manifest that is missing, is not JSON, or names no version is supported.
pub(super) fn check_api_version(manifest: &std::io::Result<String>) -> Result<(), String> {
    let manifest = manifest.as_ref().ok().and_then(|source| serde_json::from_str::<Value>(source).ok());
    let Some(version) = manifest.as_ref().and_then(|manifest| manifest.get("api_version")) else { return Ok(()) };
    let needed = version
        .as_u64()
        .filter(|&version| version > 0)
        .ok_or("mod.json api_version: expected a whole number, 1 or more")?;
    check_supported(needed, MOD_API_VERSION.into())
}

fn check_supported(needed: u64, supported: u64) -> Result<(), String> {
    let advice = match needed.cmp(&supported) {
        std::cmp::Ordering::Equal => return Ok(()),
        std::cmp::Ordering::Greater => "Update egregore to use it.",
        std::cmp::Ordering::Less => "mod-api-changelog.md in the window's home says what to change.",
    };
    Err(format!(
        "This mod needs version {needed} of the mod API, and this window supports version {supported}. {advice}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{layout_sync::property_tests::json_with, mods::EGREGORE_DECLARATIONS};
    use proptest::prelude::*;

    fn manifest(version: &Value) -> std::io::Result<String> {
        Ok(serde_json::json!({ "place": "none", "api_version": version }).to_string())
    }

    #[test]
    fn the_declared_version_is_the_one_the_window_supports() {
        let declaration = format!("export function apiVersion(): {MOD_API_VERSION};");

        assert!(EGREGORE_DECLARATIONS.lines().any(|line| line == declaration), "no line {declaration:?}");
    }

    #[test]
    fn the_changelog_has_an_entry_for_every_version_with_the_newest_first() {
        // Setup
        let expected: Vec<String> =
            (1..=MOD_API_VERSION).rev().map(|version| format!("## Version {version}")).collect();

        // Execute
        let entries: Vec<&str> =
            crate::mods::MOD_API_CHANGELOG.lines().filter(|line| line.starts_with("## ")).collect();

        // Assert
        assert_eq!(entries, expected);
    }

    #[test]
    fn every_shipped_mod_names_the_supported_version() {
        // Setup
        let manifests = || crate::mods::DEFAULT_MODS.iter().filter(|(path, _)| path.ends_with("/mod.json"));
        let mods: std::collections::BTreeSet<&str> =
            crate::mods::DEFAULT_MODS.iter().filter_map(|(path, _)| Some(path.split_once('/')?.0)).collect();

        // Execute
        let outdated: Vec<&str> = manifests()
            .filter(|(_, bytes)| {
                let manifest: Value = serde_json::from_slice(bytes).unwrap();
                manifest["api_version"] != MOD_API_VERSION
            })
            .map(|(path, _)| *path)
            .collect();

        // Assert
        assert_eq!(manifests().count(), mods.len(), "a shipped mod has no mod.json");
        assert_eq!(outdated, [""; 0]);
    }

    #[test]
    fn a_mod_for_another_version_is_told_which_side_to_change() {
        let newer = check_supported(3, 2).unwrap_err();
        let older = check_supported(1, 2).unwrap_err();

        assert_eq!(
            newer,
            "This mod needs version 3 of the mod API, and this window supports version 2. Update egregore to use it."
        );
        assert_eq!(
            older,
            "This mod needs version 1 of the mod API, and this window supports version 2. mod-api-changelog.md in the \
             window's home says what to change."
        );
    }

    #[test]
    fn a_missing_manifest_is_supported() {
        assert_eq!(check_api_version(&Err(std::io::ErrorKind::NotFound.into())), Ok(()));
    }

    proptest! {
        #[test]
        fn only_the_mod_api_version_is_supported(version in prop_oneof![1..5u64, 1..=u64::MAX]) {
            let checked = check_api_version(&manifest(&version.into()));

            prop_assert_eq!(checked.is_ok(), version == u64::from(MOD_API_VERSION), "{:?}", checked);
        }

        #[test]
        fn a_version_that_is_not_a_whole_number_from_1_is_refused(
            version in json_with(prop_oneof![
                (i64::MIN..=0).prop_map(Value::from),
                any::<f64>().prop_filter("a fraction", |n| n.fract() != 0.0).prop_map(Value::from),
            ]),
        ) {
            let checked = check_api_version(&manifest(&version));

            prop_assert_eq!(checked.unwrap_err(), "mod.json api_version: expected a whole number, 1 or more");
        }

        #[test]
        fn a_manifest_that_names_no_version_is_supported(source in "\\PC*") {
            // Text that names a version is not what this property covers.
            prop_assume!(!source.contains("api_version"));

            prop_assert_eq!(check_api_version(&Ok(source)), Ok(()));
        }
    }
}

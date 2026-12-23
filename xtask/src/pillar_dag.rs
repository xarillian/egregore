//! Pillar architecture DAG validator enforced by `cargo xtask pillar-dag`, the pre-commit hook, and CI.

use std::path::Path;

use serde_json::Value;

use crate::runner::{Invocation, Result, Runner, read};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pillar {
    Foundation,
    FoundationStyle,
    Harness,
    Oneironautics,
    Swarm,
    Divining,
    Factory,
    Interface,
    App,
    Xtask,
    Unknown,
}

fn classify_package(workspace_root: &Path, manifest_path: &Path) -> Pillar {
    let rel = manifest_path.strip_prefix(workspace_root).unwrap_or(manifest_path);
    let parts: Vec<&str> = rel.components().filter_map(|c| c.as_os_str().to_str()).collect();
    match parts.as_slice() {
        ["crates", "foundation", "style", ..] => Pillar::FoundationStyle,
        ["crates", "foundation", ..] => Pillar::Foundation,
        ["crates", "harness", ..] => Pillar::Harness,
        ["crates", "swarm", ..] => Pillar::Swarm,
        ["crates", "divining", ..] => Pillar::Divining,
        ["crates", "factory", ..] => Pillar::Factory,
        ["crates", "interface", ..] => Pillar::Interface,
        ["crates", "egregore" | "integration", ..] => Pillar::App,
        ["oneironautics", ..] => Pillar::Oneironautics,
        ["xtask", ..] => Pillar::Xtask,
        _ => Pillar::Unknown,
    }
}

/// Validates the pillar dependency DAG against `cargo metadata --format-version 1 --no-deps` JSON.
///
/// Returns an empty vector when every workspace package respects the pillar boundary rules, or a list of
/// human-readable violation strings otherwise.
///
/// # Errors
///
/// Returns a message if `metadata_json` is not valid `cargo metadata` JSON.
fn validate_pillar_dag(metadata_json: &str) -> Result<Vec<String>> {
    let doc: Value =
        serde_json::from_str(metadata_json).map_err(|err| format!("invalid cargo metadata JSON: {err}"))?;
    let root_str = doc
        .get("workspace_root")
        .and_then(Value::as_str)
        .ok_or_else(|| "cargo metadata missing workspace_root".to_owned())?;
    let workspace_root = Path::new(root_str);
    let packages =
        doc.get("packages").and_then(Value::as_array).ok_or_else(|| "cargo metadata missing packages".to_owned())?;

    let mut pkg_pillar = std::collections::BTreeMap::new();
    let mut violations = Vec::new();
    for pkg in packages {
        let Some(name) = pkg.get("name").and_then(Value::as_str) else { continue };
        let Some(manifest) = pkg.get("manifest_path").and_then(Value::as_str) else { continue };
        let pillar = classify_package(workspace_root, Path::new(manifest));
        if pillar == Pillar::Unknown {
            violations.push(format!("{name}: {manifest} is outside every pillar directory"));
        }
        pkg_pillar.insert(name.to_owned(), pillar);
    }

    for pkg in packages {
        let Some(from_name) = pkg.get("name").and_then(Value::as_str) else { continue };
        let Some(&from_pillar) = pkg_pillar.get(from_name) else { continue };
        let Some(deps) = pkg.get("dependencies").and_then(Value::as_array) else { continue };
        for dep in deps {
            let Some(to_name) = dep.get("name").and_then(Value::as_str) else { continue };
            if from_pillar == Pillar::Swarm && to_name == "rusqlite" {
                violations.push(format!("{from_name} (swarm) must not depend on rusqlite (zero SQLite tables)"));
                continue;
            }
            let Some(&to_pillar) = pkg_pillar.get(to_name) else { continue };
            if !edge_allowed(from_pillar, to_pillar) {
                violations
                    .push(format!("{from_name} ({from_pillar:?}) -> {to_name} ({to_pillar:?}) violates pillar DAG"));
            }
        }
    }
    Ok(violations)
}

const fn edge_allowed(from: Pillar, to: Pillar) -> bool {
    match from {
        Pillar::App | Pillar::Unknown => !matches!(to, Pillar::Xtask),
        // `cargo xtask setup` must compile on a machine without `capnp`, which `egregore-contracts` needs.
        Pillar::Xtask => false,
        Pillar::Foundation => matches!(to, Pillar::Foundation),
        Pillar::FoundationStyle => matches!(to, Pillar::Foundation | Pillar::FoundationStyle),
        Pillar::Harness => matches!(to, Pillar::Foundation | Pillar::Harness),
        Pillar::Oneironautics => matches!(to, Pillar::Foundation | Pillar::Harness | Pillar::Oneironautics),
        Pillar::Swarm => matches!(to, Pillar::Foundation | Pillar::Harness | Pillar::Swarm),
        Pillar::Divining => matches!(to, Pillar::Foundation | Pillar::Divining),
        Pillar::Factory => matches!(to, Pillar::Foundation | Pillar::Factory),
        Pillar::Interface => matches!(to, Pillar::Foundation | Pillar::FoundationStyle | Pillar::Interface),
    }
}

/// Checks the workspace against the pillar DAG. The error lists one violation on each line.
pub(crate) fn check(runner: &dyn Runner) -> Result<()> {
    let metadata = Invocation::new("cargo", ["metadata", "--format-version", "1", "--no-deps", "--locked"]);
    let violations = validate_pillar_dag(&read(runner, &metadata)?)?;
    if violations.is_empty() { Ok(()) } else { Err(violations.join("\n")) }
}

#[cfg(test)]
mod tests {
    use super::{check, validate_pillar_dag};
    use crate::runner::SystemRunner;
    use crate::runner::fake::FakeRunner;

    fn metadata(packages: &str) -> String {
        format!(r#"{{"workspace_root":"/repo","packages":[{packages}]}}"#)
    }

    fn pkg(name: &str, rel_manifest: &str, deps: &str) -> String {
        format!(r#"{{"name":"{name}","manifest_path":"/repo/{rel_manifest}","dependencies":[{deps}]}}"#)
    }

    fn dep(name: &str) -> String {
        format!(r#"{{"name":"{name}","kind":null}}"#)
    }

    fn dev_dep(name: &str) -> String {
        format!(r#"{{"name":"{name}","kind":"dev"}}"#)
    }

    #[test]
    fn valid_pillar_graph_passes_including_test_support_dev_dep() {
        // Setup
        let json = metadata(
            &[
                pkg("egregore-contracts", "crates/foundation/contracts/Cargo.toml", ""),
                pkg("egregore-style", "crates/foundation/style/Cargo.toml", &dep("egregore-contracts")),
                pkg("egregore-test-support", "crates/foundation/test-support/Cargo.toml", ""),
                pkg("egregore-harness-core", "crates/harness/core/Cargo.toml", &dep("egregore-contracts")),
                pkg(
                    "egregore-swarm-core",
                    "crates/swarm/core/Cargo.toml",
                    &format!("{},{}", dep("egregore-harness-core"), dev_dep("egregore-test-support")),
                ),
                pkg("egregore-factory-rules", "crates/factory/rules/Cargo.toml", &dep("egregore-contracts")),
                pkg("egregore-divining-domain", "crates/divining/domain/Cargo.toml", &dep("egregore-contracts")),
                pkg("egregore-interface", "crates/interface/Cargo.toml", &dep("egregore-style")),
                pkg("oneironautics", "oneironautics/Cargo.toml", &dep("egregore-harness-core")),
            ]
            .join(","),
        );

        // Execute
        let violations = validate_pillar_dag(&json).expect("valid metadata");

        // Assert
        assert!(violations.is_empty(), "{violations:?}");
    }

    #[test]
    fn forbidden_cross_pillar_edges_and_swarm_rusqlite_are_reported() {
        // Setup
        let json = metadata(
            &[
                pkg("egregore-contracts", "crates/foundation/contracts/Cargo.toml", &dep("egregore-style")),
                pkg("egregore-style", "crates/foundation/style/Cargo.toml", ""),
                pkg("egregore-harness-core", "crates/harness/core/Cargo.toml", ""),
                pkg(
                    "egregore-swarm-runtime",
                    "crates/swarm/runtime/Cargo.toml",
                    &format!("{},{}", dep("rusqlite"), dep("egregore-factory-rules")),
                ),
                pkg("egregore-factory-rules", "crates/factory/rules/Cargo.toml", &dep("egregore-harness-core")),
                pkg("egregore-divining-domain", "crates/divining/domain/Cargo.toml", &dep("egregore-harness-core")),
                pkg("egregore-interface", "crates/interface/Cargo.toml", &dep("egregore-factory-rules")),
            ]
            .join(","),
        );

        // Execute
        let violations = validate_pillar_dag(&json).expect("valid metadata");

        // Assert
        assert!(violations.iter().any(|v| v.contains("egregore-contracts")), "{violations:?}");
        assert!(violations.iter().any(|v| v.contains("rusqlite")), "{violations:?}");
        assert!(
            violations.iter().any(|v| v.contains("egregore-swarm-runtime") && v.contains("egregore-factory-rules")),
            "{violations:?}"
        );
        assert!(
            violations.iter().any(|v| v.contains("egregore-factory-rules") && v.contains("egregore-harness-core")),
            "{violations:?}"
        );
        assert!(
            violations.iter().any(|v| v.contains("egregore-divining-domain") && v.contains("egregore-harness-core")),
            "{violations:?}"
        );
        assert!(
            violations.iter().any(|v| v.contains("egregore-interface") && v.contains("egregore-factory-rules")),
            "{violations:?}"
        );
    }

    #[test]
    fn xtask_neither_depends_on_a_workspace_package_nor_is_depended_on() {
        // Setup
        let json = metadata(
            &[
                pkg("egregore-config", "crates/foundation/config/Cargo.toml", ""),
                pkg("egregore-test-support", "crates/foundation/test-support/Cargo.toml", ""),
                pkg("egregore", "crates/egregore/Cargo.toml", &dep("xtask")),
                pkg(
                    "xtask",
                    "xtask/Cargo.toml",
                    &[dep("clap"), dep("egregore-config"), dep("egregore"), dev_dep("egregore-test-support")].join(","),
                ),
            ]
            .join(","),
        );

        // Execute
        let violations = validate_pillar_dag(&json).expect("valid metadata");

        // Assert
        assert_eq!(
            violations,
            [
                "egregore (App) -> xtask (Xtask) violates pillar DAG",
                "xtask (Xtask) -> egregore-config (Foundation) violates pillar DAG",
                "xtask (Xtask) -> egregore (App) violates pillar DAG",
                "xtask (Xtask) -> egregore-test-support (Foundation) violates pillar DAG",
            ]
        );
    }

    #[test]
    fn a_crate_under_crates_without_a_pillar_and_a_pillar_directory_at_the_top_level_are_reported() {
        // Setup
        let json = metadata(
            &[
                pkg("stray", "crates/stray/Cargo.toml", ""),
                pkg("egregore-config", "foundation/config/Cargo.toml", ""),
                pkg("egregore", "crates/egregore/Cargo.toml", ""),
                pkg("egregore-integration", "crates/integration/Cargo.toml", ""),
            ]
            .join(","),
        );

        // Execute
        let violations = validate_pillar_dag(&json).expect("valid metadata");

        // Assert
        assert_eq!(
            violations,
            [
                "stray: /repo/crates/stray/Cargo.toml is outside every pillar directory",
                "egregore-config: /repo/foundation/config/Cargo.toml is outside every pillar directory",
            ]
        );
    }

    #[test]
    fn violations_and_unreadable_metadata_fail_the_check() {
        // Setup
        let strays = metadata(&[pkg("a", "crates/a/Cargo.toml", ""), pkg("b", "crates/b/Cargo.toml", "")].join(","));
        let violating = FakeRunner::default().answer("cargo metadata", 0, &strays);
        let broken = FakeRunner::default().answer("cargo metadata", 101, "");

        // Execute
        let [violations, unreadable] = [&violating, &broken].map(|runner| check(runner).expect_err("check fails"));

        // Assert
        assert_eq!(
            violations,
            "a: /repo/crates/a/Cargo.toml is outside every pillar directory\n\
             b: /repo/crates/b/Cargo.toml is outside every pillar directory"
        );
        assert!(unreadable.contains("exited with 101: fake stderr"), "{unreadable}");
    }

    #[test]
    fn the_live_workspace_respects_the_dag() {
        // Setup
        let runner = SystemRunner::new(crate::workspace_root().expect("workspace root"));

        // Execute
        let outcome = check(&runner);

        // Assert
        assert_eq!(outcome, Ok(()));
    }
}

//! Pillar architecture DAG validator enforced by `egregore diagnose --pillar-dag`, pre-commit hook, and CI.

use std::path::Path;
use std::process::Command;

use egregore_contracts::error::{Error, Result};
use serde_json::Value;

use crate::diagnose::DoctorFinding;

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
    LegacyCrates,
    Unknown,
}

fn classify_package(workspace_root: &Path, manifest_path: &Path) -> Pillar {
    let rel = manifest_path.strip_prefix(workspace_root).unwrap_or(manifest_path);
    let mut parts = rel.components().filter_map(|c| c.as_os_str().to_str());
    let Some(top) = parts.next() else {
        return Pillar::Unknown;
    };
    match top {
        "foundation" if parts.next() == Some("style") => Pillar::FoundationStyle,
        "foundation" => Pillar::Foundation,
        "harness" => Pillar::Harness,
        "oneironautics" => Pillar::Oneironautics,
        "swarm" => Pillar::Swarm,
        "divining" => Pillar::Divining,
        "factory" => Pillar::Factory,
        "interface" => Pillar::Interface,
        "apps" => Pillar::App,
        "crates" => Pillar::LegacyCrates,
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
/// Returns [`Error::Validation`] if `metadata_json` is not valid `cargo metadata` JSON.
fn validate_pillar_dag(metadata_json: &str) -> Result<Vec<String>> {
    let doc: Value = serde_json::from_str(metadata_json)
        .map_err(|err| Error::Validation(format!("invalid cargo metadata JSON: {err}")))?;
    let root_str = doc
        .get("workspace_root")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Validation("cargo metadata missing workspace_root".to_owned()))?;
    let workspace_root = Path::new(root_str);
    let packages = doc
        .get("packages")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Validation("cargo metadata missing packages".to_owned()))?;

    let mut pkg_pillar = std::collections::BTreeMap::new();
    let mut violations = Vec::new();
    for pkg in packages {
        let Some(name) = pkg.get("name").and_then(Value::as_str) else { continue };
        let Some(manifest) = pkg.get("manifest_path").and_then(Value::as_str) else { continue };
        let pillar = classify_package(workspace_root, Path::new(manifest));
        if pillar == Pillar::LegacyCrates {
            violations.push(format!("{name}: legacy crates/* package still exists"));
        }
        pkg_pillar.insert(name.to_owned(), pillar);
    }

    for pkg in packages {
        let Some(from_name) = pkg.get("name").and_then(Value::as_str) else { continue };
        let Some(&from_pillar) = pkg_pillar.get(from_name) else { continue };
        let Some(deps) = pkg.get("dependencies").and_then(Value::as_array) else { continue };
        for dep in deps {
            let Some(to_name) = dep.get("name").and_then(Value::as_str) else { continue };
            let kind = dep.get("kind").and_then(Value::as_str);
            let is_dev = kind == Some("dev");
            if from_pillar == Pillar::Swarm && to_name == "rusqlite" {
                violations.push(format!("{from_name} (swarm) must not depend on rusqlite (zero SQLite tables)"));
                continue;
            }
            if is_dev && to_name == "egregore-test-support" {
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
        Pillar::App | Pillar::Unknown | Pillar::LegacyCrates => true,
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

/// Returns whether `repo_path` holds the egregore workspace, the only one these self-hosting checks describe.
pub(crate) fn is_egregore_workspace(repo_path: &Path) -> bool {
    repo_path.join("Cargo.toml").is_file() && repo_path.join("foundation").is_dir()
}

/// Runs the pillar DAG check against `repo_path` when it contains an egregore pillar workspace.
#[must_use]
pub fn check_pillar_dag(repo_path: &Path) -> Option<DoctorFinding> {
    if !is_egregore_workspace(repo_path) {
        return None;
    }
    let output = Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--no-deps", "--manifest-path"])
        .arg(repo_path.join("Cargo.toml"))
        .output();
    let output = match output {
        Ok(out) => out,
        Err(err) => return Some(DoctorFinding::fail("pillar-dag", format!("failed to run cargo metadata: {err}"))),
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Some(DoctorFinding::fail("pillar-dag", format!("cargo metadata failed: {}", stderr.trim())));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    match validate_pillar_dag(&stdout) {
        Ok(violations) if violations.is_empty() => {
            Some(DoctorFinding::pass("pillar-dag", "all workspace packages respect the pillar dependency DAG"))
        }
        Ok(violations) => Some(DoctorFinding::fail("pillar-dag", violations.join("; "))),
        Err(err) => Some(DoctorFinding::fail("pillar-dag", err.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::validate_pillar_dag;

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
                pkg("egregore-contracts", "foundation/contracts/Cargo.toml", ""),
                pkg("egregore-style", "foundation/style/Cargo.toml", &dep("egregore-contracts")),
                pkg("egregore-test-support", "foundation/test-support/Cargo.toml", ""),
                pkg("egregore-harness-core", "harness/core/Cargo.toml", &dep("egregore-contracts")),
                pkg(
                    "egregore-swarm-core",
                    "swarm/core/Cargo.toml",
                    &format!("{},{}", dep("egregore-harness-core"), dev_dep("egregore-test-support")),
                ),
                pkg("egregore-factory-rules", "factory/rules/Cargo.toml", &dep("egregore-contracts")),
                pkg("egregore-divining-domain", "divining/domain/Cargo.toml", &dep("egregore-contracts")),
                pkg("egregore-interface", "interface/Cargo.toml", &dep("egregore-style")),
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
                pkg("egregore-contracts", "foundation/contracts/Cargo.toml", &dep("egregore-style")),
                pkg("egregore-style", "foundation/style/Cargo.toml", ""),
                pkg("egregore-harness-core", "harness/core/Cargo.toml", ""),
                pkg(
                    "egregore-swarm-runtime",
                    "swarm/runtime/Cargo.toml",
                    &format!("{},{}", dep("rusqlite"), dep("egregore-factory-rules")),
                ),
                pkg("egregore-factory-rules", "factory/rules/Cargo.toml", &dep("egregore-harness-core")),
                pkg("egregore-divining-domain", "divining/domain/Cargo.toml", &dep("egregore-harness-core")),
                pkg("egregore-interface", "interface/Cargo.toml", &dep("egregore-factory-rules")),
                pkg("egregore-legacy", "crates/legacy/Cargo.toml", ""),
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
        assert!(violations.iter().any(|v| v.contains("legacy crates/*")), "{violations:?}");
    }
}

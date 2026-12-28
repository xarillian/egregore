//! Subsystem architecture DAG validator enforced by `cargo xtask crate-boundaries`, the pre-commit hook, and CI.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

use serde_json::Value;

use crate::runner::{Invocation, Result, Runner, read};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subsystem {
    Foundation,
    FoundationStyle,
    Harness,
    Oneironautics,
    Swarm,
    Divining,
    Factory,
    Interface,
    Client,
    Ui,
    Egregore,
    Xtask,
    Unknown,
}

fn classify_package(workspace_root: &Path, manifest_path: &Path) -> Subsystem {
    let rel = manifest_path.strip_prefix(workspace_root).unwrap_or(manifest_path);
    let parts: Vec<&str> = rel.components().filter_map(|c| c.as_os_str().to_str()).collect();
    match parts.as_slice() {
        ["crates", "foundation", "style", ..] => Subsystem::FoundationStyle,
        ["crates", "config" | "foundation", ..] => Subsystem::Foundation,
        ["crates", "harness", ..] => Subsystem::Harness,
        ["crates", "swarm", ..] => Subsystem::Swarm,
        ["crates", "divining", ..] => Subsystem::Divining,
        ["crates", "factory", ..] => Subsystem::Factory,
        ["crates", "interface", ..] => Subsystem::Interface,
        ["crates", "client", ..] => Subsystem::Client,
        ["ui", ..] => Subsystem::Ui,
        ["crates", "egregore" | "integration", ..] => Subsystem::Egregore,
        ["oneironautics", ..] => Subsystem::Oneironautics,
        ["xtask", ..] => Subsystem::Xtask,
        _ => Subsystem::Unknown,
    }
}

/// Whether a dependency is linked into its package, or only into the package's tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DependencyKind {
    Linked,
    TestOnly,
}

struct Dependency {
    name: String,
    kind: DependencyKind,
}

struct Package {
    name: String,
    manifest: String,
    subsystem: Subsystem,
    dependencies: Vec<Dependency>,
}

/// Validates the subsystem dependency DAG against the `cargo metadata --format-version 1 --no-deps` JSON of each Cargo
/// workspace, the root workspace first. Directories are read relative to the root workspace.
///
/// Returns an empty vector when every workspace package respects the subsystem boundary rules, or a list of
/// human-readable violation strings otherwise.
///
/// # Errors
///
/// Returns a message if a `workspaces` entry is not valid `cargo metadata` JSON.
fn validate_crate_boundaries(workspaces: &[String]) -> Result<Vec<String>> {
    let packages = read_packages(workspaces)?;
    let by_name: BTreeMap<&str, &Package> = packages.iter().map(|package| (package.name.as_str(), package)).collect();
    let strays = packages
        .iter()
        .filter(|package| package.subsystem == Subsystem::Unknown)
        .map(|package| format!("{}: {} is outside every subsystem directory", package.name, package.manifest));
    let edges = packages.iter().flat_map(|package| forbidden_edges(package, &by_name));
    let sqlite = packages
        .iter()
        .filter(|package| matches!(package.subsystem, Subsystem::Client | Subsystem::Ui))
        .filter_map(|package| path_to_sqlite(package, &by_name));
    Ok(strays.chain(edges).chain(sqlite).collect())
}

fn read_packages(workspaces: &[String]) -> Result<Vec<Package>> {
    let docs = workspaces
        .iter()
        .map(|json| serde_json::from_str::<Value>(json).map_err(|err| format!("invalid cargo metadata JSON: {err}")))
        .collect::<Result<Vec<_>>>()?;
    let root = docs
        .first()
        .and_then(|doc| doc.get("workspace_root"))
        .and_then(Value::as_str)
        .ok_or_else(|| "cargo metadata missing workspace_root".to_owned())?;
    let mut packages = Vec::new();
    for doc in &docs {
        let listed = doc
            .get("packages")
            .and_then(Value::as_array)
            .ok_or_else(|| "cargo metadata missing packages".to_owned())?;
        packages.extend(listed.iter().filter_map(|package| read_package(Path::new(root), package)));
    }
    Ok(packages)
}

fn read_package(root: &Path, package: &Value) -> Option<Package> {
    let name = package.get("name")?.as_str()?.to_owned();
    let manifest = package.get("manifest_path")?.as_str()?.to_owned();
    let subsystem = classify_package(root, Path::new(&manifest));
    let dependencies = package.get("dependencies").and_then(Value::as_array).into_iter().flatten();
    let dependencies = dependencies.filter_map(read_dependency).collect();
    Some(Package { name, manifest, subsystem, dependencies })
}

fn read_dependency(dependency: &Value) -> Option<Dependency> {
    let name = dependency.get("name")?.as_str()?.to_owned();
    let kind = match dependency.get("kind").and_then(Value::as_str) {
        Some("dev") => DependencyKind::TestOnly,
        _ => DependencyKind::Linked,
    };
    Some(Dependency { name, kind })
}

fn forbidden_edges(from: &Package, packages: &BTreeMap<&str, &Package>) -> Vec<String> {
    let mut violations = Vec::new();
    for dependency in &from.dependencies {
        if from.subsystem == Subsystem::Swarm && from.name != "egregore-swarm-store" && dependency.name == "rusqlite" {
            violations.push(format!(
                "{} (swarm) must not depend on rusqlite (only egregore-swarm-store owns SQLite tables)",
                from.name
            ));
            continue;
        }
        let Some(to) = packages.get(dependency.name.as_str()) else { continue };
        if !edge_allowed(from.subsystem, to.subsystem)
            && !tests_through_client(from.subsystem, to.subsystem, dependency)
        {
            violations.push(format!(
                "{} ({:?}) -> {} ({:?}) violates subsystem DAG",
                from.name, from.subsystem, to.name, to.subsystem
            ));
        }
    }
    violations
}

/// Returns whether a server crate calls its own socket through the client in its tests.
fn tests_through_client(from: Subsystem, to: Subsystem, dependency: &Dependency) -> bool {
    matches!(from, Subsystem::Divining | Subsystem::Swarm | Subsystem::Factory)
        && to == Subsystem::Client
        && dependency.kind == DependencyKind::TestOnly
}

/// Returns the shortest chain of dependencies from `from` to `rusqlite`, such as
/// `egregore-client -> egregore-divining-store -> rusqlite`. Follows every dependency of `from`, and the linked ones of
/// each workspace package they lead to.
fn path_to_sqlite(from: &Package, packages: &BTreeMap<&str, &Package>) -> Option<String> {
    let mut seen = BTreeSet::from([from.name.as_str()]);
    let mut pending: VecDeque<Vec<&str>> =
        from.dependencies.iter().map(|dependency| vec![from.name.as_str(), dependency.name.as_str()]).collect();
    while let Some(path) = pending.pop_front() {
        let name = *path.last()?;
        if name == "rusqlite" {
            return Some(format!("{} must not reach SQLite: {}", from.name, path.join(" -> ")));
        }
        let Some(package) = packages.get(name).filter(|_| seen.insert(name)) else { continue };
        let linked = package.dependencies.iter().filter(|dependency| dependency.kind == DependencyKind::Linked);
        pending.extend(linked.map(|dependency| [path.as_slice(), &[dependency.name.as_str()]].concat()));
    }
    None
}

const fn edge_allowed(from: Subsystem, to: Subsystem) -> bool {
    match from {
        Subsystem::Egregore | Subsystem::Unknown => !matches!(to, Subsystem::Xtask),
        // `cargo xtask setup` must compile on a machine without `capnp`, which `egregore-contracts` needs.
        Subsystem::Xtask => false,
        Subsystem::Foundation => matches!(to, Subsystem::Foundation),
        Subsystem::FoundationStyle => matches!(to, Subsystem::Foundation | Subsystem::FoundationStyle),
        Subsystem::Harness => matches!(to, Subsystem::Foundation | Subsystem::Harness),
        Subsystem::Oneironautics => matches!(to, Subsystem::Foundation | Subsystem::Harness | Subsystem::Oneironautics),
        Subsystem::Swarm => matches!(to, Subsystem::Foundation | Subsystem::Harness | Subsystem::Swarm),
        Subsystem::Divining => matches!(to, Subsystem::Foundation | Subsystem::Divining),
        Subsystem::Factory => matches!(to, Subsystem::Foundation | Subsystem::Factory),
        Subsystem::Interface => matches!(to, Subsystem::Foundation | Subsystem::FoundationStyle | Subsystem::Interface),
        // The SQLite rule of `path_to_sqlite` rejects the store and server crates of `divining` and `swarm`.
        Subsystem::Client => {
            matches!(to, Subsystem::Foundation | Subsystem::Divining | Subsystem::Swarm | Subsystem::Client)
        }
        Subsystem::Ui => matches!(to, Subsystem::Foundation | Subsystem::Client | Subsystem::Ui),
    }
}

/// Checks the root workspace and the window's, `ui/`, against the subsystem DAG. The error lists one violation on each
/// line.
pub(crate) fn check(runner: &dyn Runner) -> Result<()> {
    let metadata = ["--format-version", "1", "--no-deps", "--locked"];
    let root = Invocation::new("cargo", ["metadata"]).args(metadata);
    let window = Invocation::new("cargo", ["metadata", "--manifest-path", "ui/Cargo.toml"]).args(metadata);
    let violations = validate_crate_boundaries(&[read(runner, &root)?, read(runner, &window)?])?;
    if violations.is_empty() { Ok(()) } else { Err(violations.join("\n")) }
}

#[cfg(test)]
mod tests {
    use super::{check, validate_crate_boundaries};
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

    fn window_metadata(packages: &str) -> String {
        format!(r#"{{"workspace_root":"/repo/ui","packages":[{packages}]}}"#)
    }

    const ROOT: &str = "cargo metadata --format-version";
    const WINDOW: &str = "cargo metadata --manifest-path ui/Cargo.toml";

    #[test]
    fn valid_subsystem_graph_passes_including_test_support_dev_dep() {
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
                pkg(
                    "egregore-swarm-store",
                    "crates/swarm/store/Cargo.toml",
                    &format!("{},{}", dep("egregore-swarm-core"), dep("rusqlite")),
                ),
                pkg("egregore-factory-rules", "crates/factory/rules/Cargo.toml", &dep("egregore-contracts")),
                pkg("egregore-divining-domain", "crates/divining/domain/Cargo.toml", &dep("egregore-contracts")),
                pkg("egregore-interface", "crates/interface/Cargo.toml", &dep("egregore-style")),
                pkg("oneironautics", "oneironautics/Cargo.toml", &dep("egregore-harness-core")),
            ]
            .join(","),
        );

        // Execute
        let violations = validate_crate_boundaries(&[json]).expect("valid metadata");

        // Assert
        assert!(violations.is_empty(), "{violations:?}");
    }

    #[test]
    fn forbidden_cross_subsystem_edges_and_swarm_rusqlite_are_reported() {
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
        let violations = validate_crate_boundaries(&[json]).expect("valid metadata");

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
                pkg("egregore-config", "crates/config/Cargo.toml", ""),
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
        let violations = validate_crate_boundaries(&[json]).expect("valid metadata");

        // Assert
        assert_eq!(
            violations,
            [
                "egregore (Egregore) -> xtask (Xtask) violates subsystem DAG",
                "xtask (Xtask) -> egregore-config (Foundation) violates subsystem DAG",
                "xtask (Xtask) -> egregore (Egregore) violates subsystem DAG",
                "xtask (Xtask) -> egregore-test-support (Foundation) violates subsystem DAG",
            ]
        );
    }

    #[test]
    fn a_crate_under_crates_without_a_subsystem_and_a_subsystem_directory_at_the_top_level_are_reported() {
        // Setup
        let json = metadata(
            &[
                pkg("stray", "crates/stray/Cargo.toml", ""),
                pkg("egregore-ipc", "foundation/ipc/Cargo.toml", ""),
                pkg("egregore", "crates/egregore/Cargo.toml", ""),
                pkg("egregore-integration", "crates/integration/Cargo.toml", ""),
            ]
            .join(","),
        );

        // Execute
        let violations = validate_crate_boundaries(&[json]).expect("valid metadata");

        // Assert
        assert_eq!(
            violations,
            [
                "stray: /repo/crates/stray/Cargo.toml is outside every subsystem directory",
                "egregore-ipc: /repo/foundation/ipc/Cargo.toml is outside every subsystem directory",
            ]
        );
    }

    #[test]
    fn the_window_may_depend_on_the_client_and_on_foundation_crates() {
        // Setup
        let root = metadata(
            &[
                pkg("egregore-config", "crates/config/Cargo.toml", ""),
                pkg("egregore-contracts", "crates/foundation/contracts/Cargo.toml", ""),
                pkg("egregore-divining-domain", "crates/divining/domain/Cargo.toml", &dep("egregore-contracts")),
                pkg("egregore-swarm-core", "crates/swarm/core/Cargo.toml", &dep("egregore-contracts")),
                pkg(
                    "egregore-client",
                    "crates/client/Cargo.toml",
                    &[dep("egregore-contracts"), dep("egregore-divining-domain"), dep("egregore-swarm-core")].join(","),
                ),
            ]
            .join(","),
        );
        let window = window_metadata(&pkg(
            "egregore-ui",
            "ui/Cargo.toml",
            &[dep("egregore-client"), dep("egregore-config"), dep("egregore-contracts"), dep("terminal")].join(","),
        ));
        let terminal = window_metadata(&pkg("terminal", "ui/crates/terminal/Cargo.toml", ""));

        // Execute
        let violations = validate_crate_boundaries(&[root, window, terminal]).expect("valid metadata");

        // Assert
        assert!(violations.is_empty(), "{violations:?}");
    }

    #[test]
    fn the_window_may_not_depend_on_a_divining_swarm_or_factory_crate() {
        // Setup
        let root = metadata(
            &[
                pkg("egregore-divining-domain", "crates/divining/domain/Cargo.toml", ""),
                pkg("egregore-swarm-core", "crates/swarm/core/Cargo.toml", ""),
                pkg("egregore-factory-graph", "crates/factory/graph/Cargo.toml", ""),
            ]
            .join(","),
        );
        let window = window_metadata(&pkg(
            "egregore-ui",
            "ui/Cargo.toml",
            &[dep("egregore-divining-domain"), dep("egregore-swarm-core"), dev_dep("egregore-factory-graph")].join(","),
        ));

        // Execute
        let violations = validate_crate_boundaries(&[root, window]).expect("valid metadata");

        // Assert
        assert_eq!(
            violations,
            [
                "egregore-ui (Ui) -> egregore-divining-domain (Divining) violates subsystem DAG",
                "egregore-ui (Ui) -> egregore-swarm-core (Swarm) violates subsystem DAG",
                "egregore-ui (Ui) -> egregore-factory-graph (Factory) violates subsystem DAG",
            ]
        );
    }

    #[test]
    fn a_client_that_reaches_sqlite_through_a_store_is_reported_with_the_path_and_so_is_the_window() {
        // Setup
        let root = metadata(
            &[
                pkg("egregore-divining-store", "crates/divining/store/Cargo.toml", &dep("rusqlite")),
                pkg("egregore-client", "crates/client/Cargo.toml", &dev_dep("egregore-divining-store")),
            ]
            .join(","),
        );
        let window = window_metadata(&pkg("egregore-ui", "ui/Cargo.toml", &dep("egregore-client")));
        let linked = root.replace(r#""kind":"dev""#, r#""kind":null"#);

        // Execute
        let [tested, linked] =
            [root, linked].map(|root| validate_crate_boundaries(&[root, window.clone()]).expect("valid metadata"));

        // Assert
        assert_eq!(
            tested,
            ["egregore-client must not reach SQLite: egregore-client -> egregore-divining-store -> rusqlite"],
            "the client's test dependencies are not linked into the window"
        );
        assert_eq!(
            linked,
            [
                "egregore-client must not reach SQLite: egregore-client -> egregore-divining-store -> rusqlite",
                "egregore-ui must not reach SQLite: egregore-ui -> egregore-client -> egregore-divining-store -> rusqlite",
            ]
        );
    }

    #[test]
    fn a_server_may_depend_on_the_client_for_its_tests_and_not_otherwise() {
        // Setup
        let servers = [
            ("egregore-divining-server", "crates/divining/server/Cargo.toml"),
            ("egregore-swarm-server", "crates/swarm/server/Cargo.toml"),
            ("egregore-factory-graph", "crates/factory/graph/Cargo.toml"),
        ];
        let workspace = |client: String| {
            let mut packages: Vec<String> = servers.iter().map(|(name, path)| pkg(name, path, &client)).collect();
            packages.push(pkg("egregore-client", "crates/client/Cargo.toml", ""));
            metadata(&packages.join(","))
        };

        // Execute
        let [tested, linked] = [dev_dep("egregore-client"), dep("egregore-client")]
            .map(|client| validate_crate_boundaries(&[workspace(client)]).expect("valid metadata"));

        // Assert
        assert!(tested.is_empty(), "{tested:?}");
        assert_eq!(
            linked,
            [
                "egregore-divining-server (Divining) -> egregore-client (Client) violates subsystem DAG",
                "egregore-swarm-server (Swarm) -> egregore-client (Client) violates subsystem DAG",
                "egregore-factory-graph (Factory) -> egregore-client (Client) violates subsystem DAG",
            ]
        );
    }

    #[test]
    fn violations_in_either_workspace_and_unreadable_metadata_from_either_fail_the_check() {
        // Setup
        let stray = metadata(&pkg("a", "crates/a/Cargo.toml", ""));
        let window_stray = window_metadata(&pkg("b", "stray/Cargo.toml", ""));
        let empty = metadata("");
        let violating = FakeRunner::default().answer(ROOT, 0, &stray).answer(WINDOW, 0, &window_stray);
        let broken_root = FakeRunner::default().answer(ROOT, 101, "").answer(WINDOW, 0, &empty);
        let broken_window = FakeRunner::default().answer(ROOT, 0, &empty).answer(WINDOW, 101, "");

        // Execute
        let [violations, root, window] =
            [&violating, &broken_root, &broken_window].map(|runner| check(runner).expect_err("check fails"));

        // Assert
        assert_eq!(
            violations,
            "a: /repo/crates/a/Cargo.toml is outside every subsystem directory\n\
             b: /repo/stray/Cargo.toml is outside every subsystem directory"
        );
        assert!(root.contains("exited with 101: fake stderr"), "{root}");
        assert!(window.contains("ui/Cargo.toml") && window.contains("exited with 101"), "{window}");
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

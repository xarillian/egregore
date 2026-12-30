//! Shares compiled dependencies between the worktrees of a project, while each worktree builds in its own `target/`.
//!
//! Cargo names a workspace's own crates alike in every worktree, so worktrees that build in one directory run each
//! other's programs. This module therefore copies single units, which are Cargo's compiled crates and build script
//! runs, and only those of packages that depend on no package of the worktree.
//!
//! The layout inside `target/` is private to Cargo, and no other module may rely on it. `tests/shared_units.rs`
//! builds packages with the pinned toolchain, so an update that changes the layout fails there.

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::hash::{BuildHasher as _, RandomState};
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::Duration;

use egregore_contracts::error::{Error, Result};

use crate::guardrails::run_git;

const FINGERPRINTS: &str = ".fingerprint";
const DEPS: &str = "deps";
const BUILD: &str = "build";
/// The file that every Cargo version locks while it builds in a profile's directory.
const CARGO_LOCK: &str = ".cargo-lock";
/// The length of the hash that ends a unit's name.
const HASH_LEN: usize = 16;

/// Lists, in a profile's directory, the units that need no copy to the store.
const SETTLED_UNITS: &str = ".egregore-settled-units";
/// Holds a fingerprint in a profile's directory until all of it is there.
const PARTIAL_FINGERPRINT: &str = ".egregore-partial";

/// The part of the shared directory that holds units, laid out like the worktree they came from.
const STORE: &str = "store";
/// Holds each complete unit of a profile in the store.
const UNITS: &str = "units";
/// Holds each unit of a profile in the store until all of it is there.
const PARTIAL_UNITS: &str = "partial";
/// The file whose age is the age of the store.
const STARTED: &str = "started";
const EXPIRED_STORE: &str = "expired";
/// How long a store lasts. Every toolchain and every change to `Cargo.lock` adds units, and nothing in a unit says
/// whether a build still needs it.
const STORE_LIFETIME: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// Copies the units in `shared_target` that `worktree` lacks and may share into its `target/` directories. Skips a
/// `target/` that Cargo is building in. Empties a store that has reached the end of its lifetime first.
///
/// # Errors
///
/// Returns [`Error::Git`], [`Error::Config`], or [`Error::Io`] if a lockfile cannot be read or a copy fails. A unit
/// whose copy failed is absent to Cargo, which compiles it.
pub fn take_units(worktree: &Path, shared_target: &Path) -> Result<()> {
    expire_store(shared_target)?;
    for workspace in cargo_workspaces(worktree)? {
        let store = workspace.store_in(shared_target);
        let profiles = profiles_with(&store, UNITS)?;
        if profiles.is_empty() {
            continue;
        }
        let shareable = workspace.shareable_packages()?;
        for profile in profiles {
            take_profile(&store.join(&profile), &workspace.target().join(&profile), &shareable)?;
        }
    }
    Ok(())
}

/// Copies the units that `worktree` compiled and may share to `shared_target`, unless they are there. Skips a
/// `target/` that Cargo is building in, whose units the next call copies.
///
/// # Errors
///
/// Returns [`Error::Git`], [`Error::Config`], or [`Error::Io`] if a lockfile cannot be read or a copy fails. The
/// store never holds part of a unit.
pub fn store_units(worktree: &Path, shared_target: &Path) -> Result<()> {
    for workspace in cargo_workspaces(worktree)? {
        let store = workspace.store_in(shared_target);
        let profiles = profiles_with(&workspace.target(), FINGERPRINTS)?;
        if profiles.is_empty() {
            continue;
        }
        let shareable = workspace.shareable_packages()?;
        start_store(shared_target)?;
        for profile in profiles {
            store_profile(&workspace.target().join(&profile), &store.join(&profile), &shareable)?;
        }
    }
    Ok(())
}

/// A directory of a worktree that holds a `Cargo.lock`.
struct CargoWorkspace {
    root: PathBuf,
    /// The path of `root` below the worktree.
    relative: PathBuf,
}

impl CargoWorkspace {
    fn target(&self) -> PathBuf {
        self.root.join("target")
    }

    fn store_in(&self, shared_target: &Path) -> PathBuf {
        shared_target.join(STORE).join(&self.relative).join("target")
    }

    fn shareable_packages(&self) -> Result<BTreeSet<String>> {
        let path = self.root.join("Cargo.lock");
        shareable_packages(&fs::read_to_string(&path)?)
            .map_err(|err| Error::Config(format!("cannot read {}: {err}", path.display())))
    }
}

/// Returns the Cargo workspaces of `worktree` whose `Cargo.lock` git tracks.
fn cargo_workspaces(worktree: &Path) -> Result<Vec<CargoWorkspace>> {
    let lockfiles = run_git(worktree, &["ls-files", "-z", "--", ":(glob)**/Cargo.lock"], None)?;
    let directories = lockfiles.split_terminator('\0').filter_map(|lockfile| Path::new(lockfile).parent());
    Ok(directories
        .map(|relative| CargoWorkspace { root: worktree.join(relative), relative: relative.to_owned() })
        .filter(|workspace| workspace.root.join("Cargo.lock").is_file())
        .collect())
}

/// Returns the packages in `lockfile` that depend on no path package, directly or through others. A package shares its
/// name's answer with its other versions.
fn shareable_packages(lockfile: &str) -> std::result::Result<BTreeSet<String>, toml::de::Error> {
    let lockfile: toml::Table = toml::from_str(lockfile)?;
    let packages: Vec<LockedPackage<'_>> =
        lockfile.get("package").and_then(toml::Value::as_array).into_iter().flatten().filter_map(locked).collect();
    // Cargo records no source for a path package.
    let mut unshared: BTreeSet<&str> =
        packages.iter().filter(|package| !package.has_source).map(|package| package.name).collect();
    loop {
        let dependents: Vec<&str> = packages
            .iter()
            .filter(|package| !unshared.contains(package.name))
            .filter(|package| package.dependencies.iter().any(|name| unshared.contains(name)))
            .map(|package| package.name)
            .collect();
        if dependents.is_empty() {
            break;
        }
        unshared.extend(dependents);
    }
    let names = packages.iter().map(|package| package.name);
    Ok(names.filter(|name| !unshared.contains(name)).map(str::to_owned).collect())
}

struct LockedPackage<'a> {
    name: &'a str,
    has_source: bool,
    dependencies: Vec<&'a str>,
}

fn locked(package: &toml::Value) -> Option<LockedPackage<'_>> {
    let dependencies = package.get("dependencies").and_then(toml::Value::as_array);
    Some(LockedPackage {
        name: package.get("name")?.as_str()?,
        has_source: package.get("source").is_some(),
        // An entry is a name, followed by a version and a source when the name alone is ambiguous.
        dependencies: dependencies
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.as_str()?.split_whitespace().next())
            .collect(),
    })
}

/// Returns the profile directories below `target` that hold a `marker` directory, such as `debug` and, for a build
/// with `--target`, `x86_64-unknown-linux-gnu/debug`.
fn profiles_with(target: &Path, marker: &str) -> Result<Vec<PathBuf>> {
    let mut profiles = Vec::new();
    for name in names_in(target)? {
        if target.join(&name).join(marker).is_dir() {
            profiles.push(PathBuf::from(name));
            continue;
        }
        let nested = names_in(&target.join(&name))?.into_iter().map(|profile| Path::new(&name).join(profile));
        profiles.extend(nested.filter(|profile| target.join(profile).join(marker).is_dir()));
    }
    Ok(profiles)
}

fn take_profile(stored: &Path, profile: &Path, shareable: &BTreeSet<String>) -> Result<()> {
    fs::create_dir_all(profile.join(FINGERPRINTS))?;
    let Some(_building) = lock_out_cargo(profile)? else {
        return Ok(());
    };
    let mut settled = SettledUnits::open(profile)?;
    for unit in names_in(&stored.join(UNITS))? {
        if is_shareable(&unit, shareable) && !profile.join(FINGERPRINTS).join(&unit).exists() {
            take_unit(&stored.join(UNITS).join(&unit), profile, &unit)?;
            settled.add(&unit)?;
        }
    }
    Ok(())
}

/// Copies `unit` into `profile`. Cargo ignores a unit without a fingerprint, so the fingerprint goes in last and whole.
fn take_unit(stored: &Path, profile: &Path, unit: &str) -> Result<()> {
    let fingerprint = profile.join(PARTIAL_FINGERPRINT);
    remove_tree(&fingerprint)?;
    remove_tree(&profile.join(BUILD).join(unit))?;
    for part in [DEPS, BUILD] {
        if stored.join(part).is_dir() {
            copy_tree(&stored.join(part), &profile.join(part))?;
        }
    }
    copy_tree(&stored.join(FINGERPRINTS), &fingerprint)?;
    Ok(fs::rename(&fingerprint, profile.join(FINGERPRINTS).join(unit))?)
}

fn store_profile(profile: &Path, stored: &Path, shareable: &BTreeSet<String>) -> Result<()> {
    let mut settled = SettledUnits::open(profile)?;
    let mut fresh = names_in(&profile.join(FINGERPRINTS))?;
    fresh.retain(|unit| is_shareable(unit, shareable) && !settled.names.contains(unit));
    if fresh.is_empty() {
        return Ok(());
    }
    let Some(_building) = lock_out_cargo(profile)? else {
        return Ok(());
    };
    let artifacts = artifacts_by_hash(&profile.join(DEPS))?;
    for unit in fresh {
        if is_complete(&profile.join(FINGERPRINTS).join(&unit))? {
            store_unit(profile, stored, &unit, &artifacts)?;
            settled.add(&unit)?;
        }
    }
    Ok(())
}

/// Copies `unit` to the store under a name of its own, then renames it, so that two worktrees can store it at once.
/// Leaves out a unit without artifacts, such as documentation.
fn store_unit(profile: &Path, stored: &Path, unit: &str, artifacts: &HashMap<String, Vec<String>>) -> Result<()> {
    let destination = stored.join(UNITS).join(unit);
    let artifacts = hash_of(unit).and_then(|hash| artifacts.get(hash));
    if destination.exists() || (artifacts.is_none() && !profile.join(BUILD).join(unit).is_dir()) {
        return Ok(());
    }
    let partial = stored.join(PARTIAL_UNITS).join(format!("{unit}.{:x}", RandomState::new().hash_one(unit)));
    let artifacts = artifacts.into_iter().flatten();
    fs::create_dir_all(stored.join(UNITS))?;
    let stored = gather_unit(profile, unit, artifacts, &partial).and_then(|()| fs::rename(&partial, &destination));
    if let Err(err) = stored {
        remove_tree(&partial)?;
        // The rename fails when another worktree stored the unit first.
        if !destination.exists() {
            return Err(err.into());
        }
    }
    Ok(())
}

/// Copies every file of `unit` from `profile` into the directory `gathered`.
fn gather_unit<'a>(
    profile: &Path,
    unit: &str,
    artifacts: impl Iterator<Item = &'a String>,
    gathered: &Path,
) -> io::Result<()> {
    fs::create_dir_all(gathered.join(DEPS))?;
    for artifact in artifacts {
        copy_tree(&profile.join(DEPS).join(artifact), &gathered.join(DEPS).join(artifact))?;
    }
    let build = profile.join(BUILD).join(unit);
    if build.is_dir() {
        copy_tree(&build, &gathered.join(BUILD).join(unit))?;
    }
    copy_tree(&profile.join(FINGERPRINTS).join(unit), &gathered.join(FINGERPRINTS))
}

/// Returns whether Cargo finished the unit with this fingerprint. Cargo empties the hash beside the `.json` file before
/// it compiles the unit, and writes it afterwards.
fn is_complete(fingerprint: &Path) -> Result<bool> {
    let names = names_in(fingerprint)?;
    let Some(hash) = names.iter().find_map(|name| name.strip_suffix(".json")) else {
        return Ok(false);
    };
    Ok(fs::metadata(fingerprint.join(hash)).is_ok_and(|hash| hash.len() > 0))
}

/// Returns the entries of `deps` under the hash of the unit that wrote them.
fn artifacts_by_hash(deps: &Path) -> Result<HashMap<String, Vec<String>>> {
    let mut artifacts: HashMap<String, Vec<String>> = HashMap::new();
    for name in names_in(deps)? {
        let stem = name.split_once('.').map_or(name.as_str(), |(stem, _)| stem);
        if let Some(hash) = hash_of(stem) {
            artifacts.entry(hash.to_owned()).or_default().push(name);
        }
    }
    Ok(artifacts)
}

fn is_shareable(unit: &str, shareable: &BTreeSet<String>) -> bool {
    split_unit(unit).is_some_and(|(package, _)| shareable.contains(package))
}

fn hash_of(unit: &str) -> Option<&str> {
    split_unit(unit).map(|(_, hash)| hash)
}

/// Splits a unit's name, such as `serde-023b3335a8f95364`, into its package and hash.
fn split_unit(unit: &str) -> Option<(&str, &str)> {
    unit.rsplit_once('-')
        .filter(|(_, hash)| hash.len() == HASH_LEN && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// Locks `profile` against builds until the file is dropped, or returns `None` while Cargo builds in it.
fn lock_out_cargo(profile: &Path) -> Result<Option<File>> {
    let lock = OpenOptions::new().create(true).truncate(false).write(true).open(profile.join(CARGO_LOCK))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => Err(err.into()),
    }
}

/// The units of a profile that came from the store or that [`store_units`] has dealt with. A copied unit never goes back
/// to the store, so a store that was emptied fills only with units that a build still compiles.
struct SettledUnits {
    names: BTreeSet<String>,
    list: File,
}

impl SettledUnits {
    fn open(profile: &Path) -> Result<Self> {
        let path = profile.join(SETTLED_UNITS);
        let list = OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self { names: fs::read_to_string(&path)?.lines().map(str::to_owned).collect(), list })
    }

    fn add(&mut self, unit: &str) -> Result<()> {
        Ok(writeln!(self.list, "{unit}")?)
    }
}

fn start_store(shared_target: &Path) -> Result<()> {
    let store = shared_target.join(STORE);
    fs::create_dir_all(&store)?;
    match File::create_new(store.join(STARTED)) {
        Err(err) if err.kind() != ErrorKind::AlreadyExists => Err(err.into()),
        Ok(_) | Err(_) => Ok(()),
    }
}

/// Deletes a store older than [`STORE_LIFETIME`], and what an interrupted deletion left.
fn expire_store(shared_target: &Path) -> Result<()> {
    let expired = shared_target.join(EXPIRED_STORE);
    remove_tree(&expired)?;
    let store = shared_target.join(STORE);
    let Ok(started) = fs::metadata(store.join(STARTED)) else {
        return Ok(());
    };
    if started.modified()?.elapsed().is_ok_and(|age| age > STORE_LIFETIME) {
        fs::rename(&store, &expired)?;
        remove_tree(&expired)?;
    }
    Ok(())
}

/// Returns the names in `directory`, sorted, or none when it is not a directory.
fn names_in(directory: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(directory) {
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Ok(Vec::new()),
        entries => entries?,
    };
    let names = entries.map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()));
    let mut names = names.collect::<io::Result<Vec<_>>>()?;
    names.sort_unstable();
    Ok(names)
}

/// Copies a file, a symlink, or a directory with everything below it. Keeps the modification time of each file, which
/// Cargo compares.
fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(from)?;
    if metadata.is_symlink() {
        return symlink(fs::read_link(from)?, to);
    }
    if metadata.is_file() {
        fs::copy(from, to)?;
        return File::open(to)?.set_modified(metadata.modified()?);
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let name = entry?.file_name();
        copy_tree(&from.join(&name), &to.join(&name))?;
    }
    Ok(())
}

fn remove_tree(directory: &Path) -> io::Result<()> {
    match fs::remove_dir_all(directory) {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use proptest::prelude::*;

    use super::shareable_packages;

    /// Returns whether package `from` is a path package or reaches one through `edges`.
    fn reaches_a_path_package(from: usize, is_path: &[bool], edges: &[(usize, usize)]) -> bool {
        let mut seen = BTreeSet::new();
        let mut next = vec![from];
        while let Some(package) = next.pop() {
            if is_path[package] {
                return true;
            }
            if seen.insert(package) {
                next.extend(edges.iter().filter(|(dependent, _)| *dependent == package).map(|(_, on)| *on));
            }
        }
        false
    }

    proptest! {
        #[test]
        fn a_package_is_shareable_exactly_when_it_reaches_no_path_package(
            is_path in prop::collection::vec(any::<bool>(), 8),
            edges in prop::collection::vec((0..8usize, 0..8usize), 0..16),
        ) {
            // Setup
            let package = |index: usize| {
                let source = if is_path[index] { "" } else { "source = \"registry\"\n" };
                let on: Vec<String> =
                    edges.iter().filter(|(from, _)| *from == index).map(|(_, on)| format!("\"p{on} 0.1.0\"")).collect();
                format!("[[package]]\nname = \"p{index}\"\n{source}dependencies = [{}]\n", on.join(", "))
            };
            let lockfile: String = (0..8).map(package).collect();

            // Execute
            let shareable = shareable_packages(&lockfile).expect("a lockfile");

            // Assert
            for index in 0..8 {
                let expected = !reaches_a_path_package(index, &is_path, &edges);
                prop_assert_eq!(shareable.contains(&format!("p{index}")), expected);
            }
        }
    }
}

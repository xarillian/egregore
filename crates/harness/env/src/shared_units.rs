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
use std::time::{Duration, SystemTime};

use serde::Deserialize;

use egregore_contracts::error::{Error, Result};

use crate::environment::{remove_if_present, settle};
use crate::guardrails::run_git;

const FINGERPRINTS: &str = ".fingerprint";
const DEPS: &str = "deps";
const BUILD: &str = "build";
/// The file that every Cargo version locks while it builds in a profile's directory.
const CARGO_LOCK: &str = ".cargo-lock";

/// Lists, in a profile's directory, the units that never go to the store again.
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
/// Holds a store that has expired until [`store_units`] deletes it.
const EXPIRED_STORE: &str = "expired";
/// How long a store lasts. Every toolchain and every change to `Cargo.lock` adds units, and nothing in a unit says
/// whether a build still needs it.
const STORE_LIFETIME: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// Copies the units in `shared_target` that `worktree` lacks and may share into its `target/` directories, until
/// `limit` has passed. Skips a `target/` that Cargo is building in. Takes nothing from a store that has reached the end
/// of its lifetime.
///
/// # Errors
///
/// Returns [`Error::Git`], [`Error::Config`], or [`Error::Io`] if a lockfile cannot be read or a copy fails. A unit
/// whose copy failed is absent to Cargo, which compiles it.
pub fn take_units(worktree: &Path, shared_target: &Path, limit: Duration) -> Result<()> {
    let taking = Taking { since: SystemTime::now(), limit };
    expire_store(shared_target)?;
    for workspace in cargo_workspaces(worktree)? {
        let store = workspace.store_in(shared_target);
        for profile in profiles_with(&store, UNITS)? {
            take_profile(&workspace, &store.join(&profile), &workspace.target().join(&profile), &taking)?;
        }
    }
    Ok(())
}

/// Copies the units that `worktree` compiled and may share to `shared_target`, unless they are there. Skips a
/// `target/` that Cargo is building in, whose units the next call copies. Deletes a store that has expired.
///
/// # Errors
///
/// Returns [`Error::Git`], [`Error::Config`], or [`Error::Io`] if a lockfile cannot be read or a copy fails. The
/// store never holds part of a unit.
pub fn store_units(worktree: &Path, shared_target: &Path) -> Result<()> {
    remove_expired_stores(shared_target)?;
    for workspace in cargo_workspaces(worktree)? {
        let store = workspace.store_in(shared_target);
        for profile in profiles_with(&workspace.target(), FINGERPRINTS)? {
            start_store(shared_target)?;
            store_profile(&workspace, &workspace.target().join(&profile), &store.join(&profile))?;
        }
    }
    Ok(())
}

/// One call of [`take_units`].
struct Taking {
    /// The modification time of every file that the call copies. Cargo compiles a unit again when a dependency is newer,
    /// and the store holds units from several worktrees, whose times contradict each other.
    since: SystemTime,
    limit: Duration,
}

impl Taking {
    fn is_over(&self) -> bool {
        self.since.elapsed().is_ok_and(|elapsed| elapsed >= self.limit)
    }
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
    let packages = toml::from_str::<Lockfile>(lockfile)?.package;
    // Cargo records no source for a path package.
    let mut unshared: BTreeSet<&str> =
        packages.iter().filter(|package| package.source.is_none()).map(|package| package.name.as_str()).collect();
    loop {
        let dependents: Vec<&str> = packages
            .iter()
            .filter(|package| !unshared.contains(package.name.as_str()))
            .filter(|package| package.dependency_names().any(|name| unshared.contains(name)))
            .map(|package| package.name.as_str())
            .collect();
        if dependents.is_empty() {
            break;
        }
        unshared.extend(dependents);
    }
    let names = packages.iter().map(|package| package.name.as_str());
    Ok(names.filter(|name| !unshared.contains(name)).map(str::to_owned).collect())
}

#[derive(Deserialize)]
struct Lockfile {
    #[serde(default)]
    package: Vec<LockedPackage>,
}

#[derive(Deserialize)]
struct LockedPackage {
    name: String,
    source: Option<String>,
    /// Each entry is a name, followed by a version and a source when the name alone is ambiguous.
    #[serde(default)]
    dependencies: Vec<String>,
}

impl LockedPackage {
    fn dependency_names(&self) -> impl Iterator<Item = &str> {
        self.dependencies.iter().filter_map(|entry| entry.split_whitespace().next())
    }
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

fn take_profile(workspace: &CargoWorkspace, stored: &Path, profile: &Path, taking: &Taking) -> Result<()> {
    let mut missing = names_in(&stored.join(UNITS))?;
    missing.retain(|unit| !profile.join(FINGERPRINTS).join(unit).exists());
    // Reading the lockfile takes longer than the rest of a call that finds nothing to copy.
    if missing.is_empty() {
        return Ok(());
    }
    let shareable = workspace.shareable_packages()?;
    fs::create_dir_all(profile.join(FINGERPRINTS))?;
    let Some(_building) = lock_out_cargo(profile)? else {
        return Ok(());
    };
    let mut settled = SettledUnits::open(profile)?;
    for unit in missing.iter().filter(|unit| is_shareable(unit, &shareable)) {
        if taking.is_over() {
            break;
        }
        let stored = stored.join(UNITS).join(unit);
        if !is_outdated(&stored.join(BUILD).join(unit))? {
            take_unit(&stored, profile, unit, taking.since)?;
            settled.add(unit)?;
        }
    }
    Ok(())
}

/// Copies `unit` into `profile`. Cargo ignores a unit without a fingerprint, so the fingerprint goes in last and whole.
fn take_unit(stored: &Path, profile: &Path, unit: &str, modified: SystemTime) -> Result<()> {
    let fingerprint = profile.join(PARTIAL_FINGERPRINT);
    remove_if_present(&fingerprint)?;
    remove_if_present(&profile.join(BUILD).join(unit))?;
    for part in [DEPS, BUILD] {
        if stored.join(part).is_dir() {
            copy_tree(&stored.join(part), &profile.join(part), Some(modified))?;
        }
    }
    copy_tree(&stored.join(FINGERPRINTS), &fingerprint, Some(modified))?;
    Ok(fs::rename(&fingerprint, profile.join(FINGERPRINTS).join(unit))?)
}

fn store_profile(workspace: &CargoWorkspace, profile: &Path, stored: &Path) -> Result<()> {
    let already_settled = settled_units(profile)?;
    let mut fresh = names_in(&profile.join(FINGERPRINTS))?;
    fresh.retain(|unit| !already_settled.contains(unit));
    if fresh.is_empty() {
        return Ok(());
    }
    let shareable = workspace.shareable_packages()?;
    let Some(_building) = lock_out_cargo(profile)? else {
        return Ok(());
    };
    let artifacts = artifacts_by_hash(&profile.join(DEPS))?;
    let mut settled = SettledUnits::open(profile)?;
    for unit in fresh {
        if is_shareable(&unit, &shareable) {
            if !is_complete(&profile.join(FINGERPRINTS).join(&unit))? {
                continue;
            }
            if !is_portable(profile, &profile.join(BUILD).join(&unit))? {
                settled.add(&unit)?;
                continue;
            }
            let artifacts = hash_of(&unit).and_then(|hash| artifacts.get(hash)).map_or(&[][..], Vec::as_slice);
            store_unit(profile, stored, &unit, artifacts)?;
        }
        settled.add(&unit)?;
    }
    Ok(())
}

/// Copies `unit` to the store under a name of its own, then renames it, so that two worktrees can store it at once.
/// Leaves out a unit without artifacts, such as documentation.
fn store_unit(profile: &Path, stored: &Path, unit: &str, artifacts: &[String]) -> Result<()> {
    let destination = stored.join(UNITS).join(unit);
    if destination.exists() || (artifacts.is_empty() && !profile.join(BUILD).join(unit).is_dir()) {
        return Ok(());
    }
    fs::create_dir_all(stored.join(UNITS))?;
    // A process ID would not tell two agents apart, because each sandbox counts its own.
    let partial = stored.join(PARTIAL_UNITS).join(format!("{unit}.{:x}", RandomState::new().hash_one(unit)));
    let copied = gather_unit(profile, unit, artifacts, &partial).and_then(|()| settle(&partial, &destination));
    if copied.is_err() {
        remove_if_present(&partial)?;
    }
    copied
}

/// Copies every file of `unit` from `profile` into the directory `gathered`.
fn gather_unit(profile: &Path, unit: &str, artifacts: &[String], gathered: &Path) -> Result<()> {
    fs::create_dir_all(gathered.join(DEPS))?;
    for artifact in artifacts {
        copy_tree(&profile.join(DEPS).join(artifact), &gathered.join(DEPS).join(artifact), None)?;
    }
    let build = profile.join(BUILD).join(unit);
    if build.is_dir() {
        copy_tree(&build, &gathered.join(BUILD).join(unit), None)?;
    }
    Ok(copy_tree(&profile.join(FINGERPRINTS).join(unit), &gathered.join(FINGERPRINTS), None)?)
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

/// Returns whether `build`, the directory of a build script's run, works without the `profile` it ran in. Cargo adjusts
/// only the run's own output directory in what the script printed, so a path to another unit, or a path in a file that
/// the script wrote for other packages, would point into the worktree that compiled it.
///
/// Rust sources may name the profile. They are compiled into the unit's own package, and generators name their input in
/// comments.
fn is_portable(profile: &Path, build: &Path) -> Result<bool> {
    let out = build.join("out");
    let Some(printed) = read_text(&build.join("output"))? else {
        return Ok(true);
    };
    let (profile, own) = (profile.to_string_lossy(), out.to_string_lossy());
    Ok(!printed.replace(&*own, "").contains(&*profile) && !names_path(&out, &profile)?)
}

/// Returns whether a text file below `directory`, Rust sources aside, contains `path`.
fn names_path(directory: &Path, path: &str) -> Result<bool> {
    for name in names_in(directory)? {
        let entry = directory.join(&name);
        let found = if fs::symlink_metadata(&entry)?.is_dir() {
            names_path(&entry, path)?
        } else {
            !name.ends_with(".rs") && read_text(&entry)?.is_some_and(|text| text.contains(path))
        };
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Returns the content of `file`, or `None` when there is no such file or it is not text.
fn read_text(file: &Path) -> Result<Option<String>> {
    match fs::read_to_string(file) {
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::InvalidData | ErrorKind::IsADirectory) => {
            Ok(None)
        }
        text => Ok(Some(text?)),
    }
}

/// Returns whether an absolute path that the build script asked Cargo to watch changed after the run in `build`.
/// Relative paths (such as `build.rs` inside a registry crate) belong to the crate's manifest directory, not the
/// daemon's working directory, so they are skipped. The copy gets a later time, which would hide a change from Cargo.
fn is_outdated(build: &Path) -> Result<bool> {
    let output = build.join("output");
    let Some(printed) = read_text(&output)? else {
        return Ok(false);
    };
    let ran = fs::metadata(&output)?.modified()?;
    let watched = printed.lines().filter_map(|line| {
        let instruction = line.strip_prefix("cargo::").or_else(|| line.strip_prefix("cargo:"))?;
        let path = instruction.strip_prefix("rerun-if-changed=")?;
        Path::new(path).is_absolute().then_some(path)
    });
    let mut changed = watched.filter_map(|path| fs::metadata(path).and_then(|file| file.modified()).ok());
    Ok(changed.any(|changed| changed > ran))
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

/// The list of a profile's units that never go to the store again: those from the store, those that [`store_units`]
/// copied, and those that stay in the worktree. A store that was emptied therefore fills only with units that a build
/// still compiles.
struct SettledUnits(File);

impl SettledUnits {
    fn open(profile: &Path) -> Result<Self> {
        Ok(Self(OpenOptions::new().create(true).append(true).open(profile.join(SETTLED_UNITS))?))
    }

    fn add(&mut self, unit: &str) -> Result<()> {
        Ok(writeln!(self.0, "{unit}")?)
    }
}

/// Returns the units that [`SettledUnits`] lists in `profile`.
fn settled_units(profile: &Path) -> Result<BTreeSet<String>> {
    match fs::read_to_string(profile.join(SETTLED_UNITS)) {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(BTreeSet::new()),
        list => Ok(list?.lines().map(str::to_owned).collect()),
    }
}

/// Starts a store, unless there is one, whose age stays as it is.
fn start_store(shared_target: &Path) -> Result<()> {
    let store = shared_target.join(STORE);
    fs::create_dir_all(&store)?;
    OpenOptions::new().create(true).append(true).open(store.join(STARTED))?;
    Ok(())
}

/// Takes a store older than [`STORE_LIFETIME`] out of use. Deleting it can take longer than an agent's start may.
/// Falls back to a unique target name if an uncollected expired store is still present, and ignores `NotFound` when a
/// concurrent launch already moved it.
fn expire_store(shared_target: &Path) -> Result<()> {
    let store = shared_target.join(STORE);
    let Ok(started) = fs::metadata(store.join(STARTED)) else {
        return Ok(());
    };
    if !started.modified()?.elapsed().is_ok_and(|age| age > STORE_LIFETIME) {
        return Ok(());
    }
    let primary = shared_target.join(EXPIRED_STORE);
    match fs::rename(&store, &primary) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) if matches!(err.kind(), ErrorKind::AlreadyExists | ErrorKind::DirectoryNotEmpty) => {
            let fallback = shared_target.join(format!("{EXPIRED_STORE}.{:x}", RandomState::new().hash_one(&store)));
            match fs::rename(&store, &fallback) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err.into()),
            }
        }
        Err(err) => Err(err.into()),
    }
}

/// Removes every expired store directory in `shared_target`.
fn remove_expired_stores(shared_target: &Path) -> Result<()> {
    for name in names_in(shared_target)? {
        if name == EXPIRED_STORE || name.starts_with(&format!("{EXPIRED_STORE}.")) {
            remove_if_present(&shared_target.join(name))?;
        }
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

/// Copies a file, a symlink, or a directory with everything below it. Each file gets the time `modified`, or keeps its
/// own without one.
fn copy_tree(from: &Path, to: &Path, modified: Option<SystemTime>) -> io::Result<()> {
    let metadata = fs::symlink_metadata(from)?;
    if metadata.is_symlink() {
        return symlink(fs::read_link(from)?, to);
    }
    if metadata.is_file() {
        fs::copy(from, to)?;
        return File::open(to)?.set_modified(modified.map_or_else(|| metadata.modified(), Ok)?);
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let name = entry?.file_name();
        copy_tree(&from.join(&name), &to.join(&name), modified)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs::{self, File};
    use std::time::{Duration, SystemTime};

    use proptest::prelude::*;

    use super::{
        EXPIRED_STORE, STARTED, STORE, STORE_LIFETIME, expire_store, is_outdated, remove_expired_stores,
        shareable_packages,
    };

    #[test]
    fn relative_rerun_if_changed_paths_do_not_mark_a_cached_build_unit_outdated() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-shared-units-outdated-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        let build = dir.join("build");
        let watched = dir.join("watched.txt");
        fs::create_dir_all(&build).expect("build dir");
        let output = build.join("output");
        fs::write(&watched, "v1").expect("watched");
        // Point a relative path at Cargo.toml (which exists in cwd and is newer than `ancient`) and an absolute path at `watched`.
        fs::write(
            &output,
            format!("cargo:rerun-if-changed=Cargo.toml\ncargo::rerun-if-changed={}\n", watched.display()),
        )
        .expect("output");
        let ancient = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        File::options().write(true).open(&output).expect("open output").set_modified(ancient).expect("set mtime");
        File::options().write(true).open(&watched).expect("open watched").set_modified(ancient).expect("set mtime");

        // Execute
        let before = is_outdated(&build).expect("before");
        fs::write(&watched, "v2").expect("update watched");
        let after = is_outdated(&build).expect("after");

        // Assert
        assert!(!before);
        assert!(after);
        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn expiring_a_store_succeeds_when_an_earlier_expired_store_is_still_present() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-shared-units-expire-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        let store = dir.join(STORE);
        fs::create_dir_all(&store).expect("store");
        fs::create_dir_all(dir.join(EXPIRED_STORE)).expect("prior expired");
        fs::write(dir.join(EXPIRED_STORE).join("leftover"), "old").expect("leftover");
        let marker = store.join(STARTED);
        fs::write(&marker, "").expect("started");
        let old = SystemTime::now() - STORE_LIFETIME - Duration::from_secs(60);
        File::options().write(true).open(&marker).expect("open marker").set_modified(old).expect("age marker");

        // Execute
        expire_store(&dir).expect("expire");
        remove_expired_stores(&dir).expect("remove");

        // Assert
        assert!(!store.exists());
        assert!(!dir.join(EXPIRED_STORE).exists());
        assert_eq!(fs::read_dir(&dir).expect("dir").count(), 0);
        drop(fs::remove_dir_all(&dir));
    }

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

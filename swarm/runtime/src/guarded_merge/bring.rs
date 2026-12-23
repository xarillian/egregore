//! The host step: writes the default branch's guarded files into a worktree from outside its sandbox.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use egregore_contracts::GuardedFiles;
use egregore_contracts::error::{Error, Result};

use super::{Class, Guarded, Merge, Patterns, Version, contains, merge_under_way, worktree_patterns};
use crate::git::{main_checkout_root, run_git};
use crate::sandbox::{Applied, ApprovedChange, GUARDRAILS, Held, NewContent, apply_approved, mounts, paths_named};

/// Writes into `worktree` the version at `tip` of each guarded file that the default branch changed and the worktree's
/// branch did not. The tip's content is read from a private copy of the commit under `state_dir`, which servitors
/// cannot write: they can write the shared object store, and only a fetch recomputes every hash.
///
/// Nothing is written when `HEAD` holds `tip`, when a merge is under way, or when a sandbox running on the worktree
/// does not mount a path that will need guarding.
///
/// # Errors
///
/// Returns [`Error::Git`] when the default branch or `tip` cannot be fetched or compared, and [`Error::Validation`]
/// when a file cannot be written.
pub fn bring_guarded_files(state_dir: &Path, worktree: &Path, default_branch: &str, tip: &str) -> Result<GuardedFiles> {
    let root = main_checkout_root(worktree)?;
    run_git(&root, &["fetch", "--quiet", "origin", default_branch])?;
    if contains(worktree, tip)? || merge_under_way(worktree)? {
        return Ok(GuardedFiles::Brought(Vec::new()));
    }
    let copy = TipCopy::fetch(state_dir, &root, tip)?;
    let merge = Merge::new(worktree, &copy.0, tip)?;
    let bringing: BTreeMap<String, (Version, Held)> = merge
        .guarded()?
        .into_iter()
        .filter_map(|(path, Guarded { class, held })| match class {
            Class::Bring(version) => Some((path, (version, held))),
            Class::Brought | Class::Contested => None,
        })
        .collect();
    if bringing.is_empty() {
        return Ok(GuardedFiles::Brought(Vec::new()));
    }
    let unmounted = unmounted(&merge, &bringing)?;
    if !unmounted.is_empty() {
        return Ok(GuardedFiles::NeedsNewSandbox(unmounted));
    }
    write(&merge, &bringing)?;
    Ok(GuardedFiles::Brought(bringing.into_keys().collect()))
}

/// A bare repository holding one commit, removed when dropped.
struct TipCopy(PathBuf);

impl TipCopy {
    fn fetch(state_dir: &Path, checkout: &Path, tip: &str) -> Result<Self> {
        static COPIES: AtomicU64 = AtomicU64::new(0);
        let name = format!("{}-{}", process::id(), COPIES.fetch_add(1, Ordering::Relaxed));
        let copy = Self(state_dir.join("merge-tips").join(name));
        fs::create_dir_all(&copy.0)?;
        run_git(&copy.0, &["init", "--quiet", "--bare", "--template="])?;
        let source = checkout.to_string_lossy();
        run_git(&copy.0, &["fetch", "--quiet", "--depth=1", "--no-tags", &source, tip])?;
        Ok(copy)
    }
}

impl Drop for TipCopy {
    fn drop(&mut self) {
        // A copy left behind costs disk space and nothing else, and there is no one to tell from here.
        drop(fs::remove_dir_all(&self.0));
    }
}

/// Returns each path that will need guarding once `bringing` is written and that a sandbox running on the worktree
/// does not mount read-only.
fn unmounted(merge: &Merge<'_>, bringing: &BTreeMap<String, (Version, Held)>) -> Result<Vec<String>> {
    let worktree = fs::canonicalize(merge.worktree)?;
    let sandboxes = mounts::of_live_sandboxes(&worktree)?;
    if sandboxes.is_empty() {
        return Ok(Vec::new());
    }
    let needed = needing_guard(merge, &worktree, bringing)?;
    let missing = needed
        .iter()
        .filter(|path| sandboxes.iter().any(|read_only| !path.ancestors().any(|above| read_only.contains(above))));
    Ok(missing.map(|path| path.strip_prefix(&worktree).unwrap_or(path).display().to_string()).collect())
}

/// Returns the paths a sandbox launched after `bringing` is written would mount read-only.
fn needing_guard(
    merge: &Merge<'_>,
    worktree: &Path,
    bringing: &BTreeMap<String, (Version, Held)>,
) -> Result<Vec<PathBuf>> {
    let patterns: Patterns =
        if bringing.contains_key(GUARDRAILS) { merge.tip_patterns()? } else { worktree_patterns(worktree)? };
    let mut needed = paths_named(worktree, &patterns.listed())?;
    for (path, (version, _)) in bringing {
        if version.is_none() {
            needed.retain(|named| *named != worktree.join(path));
        } else if patterns.guard(Path::new(path)) {
            needed.push(worktree.join(path));
        }
    }
    needed.sort();
    needed.dedup();
    Ok(needed)
}

fn write(merge: &Merge<'_>, bringing: &BTreeMap<String, (Version, Held)>) -> Result<()> {
    let contents = bringing
        .values()
        .map(|(version, _)| version.as_ref().map(|entry| merge.blob(entry)).transpose())
        .collect::<Result<Vec<_>>>()?;
    let changes: Vec<ApprovedChange<'_>> = bringing
        .iter()
        .zip(&contents)
        .map(|((path, (version, held)), content)| {
            let before = match held {
                Held::File { content, .. } => Some(content.as_slice()),
                Held::Absent | Held::Other => None,
            };
            let mode = version.as_ref().and_then(super::Entry::file_mode);
            let after = content.as_deref().zip(mode).map(|(bytes, mode)| NewContent { bytes, mode });
            ApprovedChange { path, before, after }
        })
        .collect();
    let failed: Vec<String> = apply_approved(merge.worktree, &changes)?
        .into_iter()
        .filter_map(|applied| match applied {
            Applied::Failed(why) => Some(why),
            Applied::Written | Applied::AlreadyThere => None,
        })
        .collect();
    if failed.is_empty() {
        return Ok(());
    }
    Err(Error::Validation(format!("could not bring the default branch's guarded files: {}", failed.join("; "))))
}

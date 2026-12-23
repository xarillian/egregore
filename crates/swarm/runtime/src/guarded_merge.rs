//! Merges a default branch that changed guarded files into a sandboxed servitor's branch. The sandbox mounts those
//! files read-only, so git cannot replace them inside it. The work is split by who may write what:
//! [`bring_guarded_files`] writes the default branch's version of each file from outside the sandbox, and
//! [`merge_default`] then merges inside it, where both sides of the merge now agree on those files.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use egregore_contracts::error::{Error, Result};
use egregore_contracts::guardrails::listed_patterns;

use crate::git::{git_failure, git_output, run_git, run_git_bytes, run_git_with_input};
use crate::sandbox::{FileMode, GUARDRAILS, Held, mounted_by, read_beneath};

mod bring;
mod merge;
#[cfg(test)]
mod tests;

pub use bring::bring_guarded_files;
pub use merge::{MergeOutcome, merge_default};

/// How the subject of the commit that holds brought files starts. Such a commit changes nothing on the branch's behalf.
const TAKE_SUBJECT: &str = "chore: take guarded files from ";

/// A file as a tree records it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    mode: String,
    oid: String,
}

impl Entry {
    /// Describes a file in a worktree the way a tree would.
    fn of_file(mode: FileMode, oid: &str) -> Self {
        let mode = if mode == FileMode::Executable { "100755" } else { "100644" };
        Self { mode: mode.to_owned(), oid: oid.to_owned() }
    }

    /// Returns how to write the file, or `None` for a symlink or submodule, which the writer cannot make.
    fn file_mode(&self) -> Option<FileMode> {
        match self.mode.as_str() {
            "100644" => Some(FileMode::Regular),
            "100755" => Some(FileMode::Executable),
            _ => None,
        }
    }
}

/// What one side of a merge holds at a path: a file, or nothing.
type Version = Option<Entry>;

/// What the worktree holds at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Found {
    Version(Version),
    /// Something no tree entry for a file describes, such as a directory or a symlink.
    Other,
}

/// What a merge has to do about a guarded file.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Class {
    /// The default branch's version must be written into the worktree first.
    Bring(Version),
    /// The worktree already holds it, and no commit does yet.
    Brought,
    /// Both sides changed the file, or the worktree holds something neither explains. Its content needs an approval.
    Contested,
}

/// One path's versions on each side of a merge.
struct Sides {
    base: Version,
    head: Version,
    tip: Version,
}

/// Returns what to do about a guarded file, or `None` to leave it alone. `earlier` lists the versions the default
/// branch gave the file since the branch left it, which a worktree may still hold from an earlier hand-over.
fn classify(sides: &Sides, found: &Found, earlier: impl FnOnce() -> Result<Vec<Version>>) -> Result<Option<Class>> {
    let Sides { base, head, tip } = sides;
    let holds = |version: &Version| matches!(found, Found::Version(held) if held == version);
    if head == tip && (head != base || holds(head)) {
        return Ok(None);
    }
    let special = [base, head, tip].into_iter().flatten().any(|entry| entry.file_mode().is_none());
    if special && head != tip {
        return Ok(Some(Class::Contested));
    }
    if head != base {
        return Ok((tip != base).then_some(Class::Contested));
    }
    if holds(tip) {
        return Ok(Some(Class::Brought));
    }
    let stale = match found {
        Found::Version(held) => held == head || earlier()?.contains(held),
        Found::Other => false,
    };
    if stale {
        return Ok(Some(Class::Bring(tip.clone())));
    }
    Ok((head != tip).then_some(Class::Contested))
}

/// The guardrail patterns that decide which paths a merge must treat with care.
#[derive(Debug, Clone, Default)]
struct Patterns(Vec<String>);

impl Patterns {
    fn parse(listed: &[u8]) -> Self {
        Self(listed_patterns(&String::from_utf8_lossy(listed)).into_iter().map(str::to_owned).collect())
    }

    /// Returns whether a pattern covers `path` or a directory above it, which the sandbox mounts whole.
    fn guard(&self, path: &Path) -> bool {
        mounted_by(&self.listed(), path)
    }

    fn listed(&self) -> Vec<&str> {
        self.0.iter().map(String::as_str).collect()
    }
}

/// A merge of `tip` into a worktree's `HEAD`.
struct Merge<'a> {
    worktree: &'a Path,
    /// The repository to read the tip's objects from.
    objects: &'a Path,
    tip: &'a str,
    base: String,
    /// The guardrails the tip lists.
    tip_patterns: Patterns,
    /// Those and the ones the worktree lists.
    patterns: Patterns,
}

/// A guarded file a merge has to act on, with what the worktree holds there now.
struct Guarded {
    class: Class,
    held: Held,
}

impl<'a> Merge<'a> {
    fn new(worktree: &'a Path, objects: &'a Path, tip: &'a str) -> Result<Self> {
        let base = run_git(worktree, &["merge-base", "HEAD", tip])?.trim().to_owned();
        let listed = run_git_bytes(objects, &["ls-tree", "-z", tip, "--", GUARDRAILS])?;
        let tip_patterns = match listed.split(|byte| *byte == 0).find(|line| !line.is_empty()) {
            Some(line) => Patterns::parse(&blob(objects, &tree_line(line)?.0)?),
            None => Patterns::default(),
        };
        let mut patterns = tip_patterns.clone();
        patterns.0.extend(worktree_patterns(worktree)?.0);
        Ok(Self { worktree, objects, tip, base, tip_patterns, patterns })
    }

    /// Returns each guarded file the merge has to act on, by its path.
    fn guarded(&self) -> Result<BTreeMap<String, Guarded>> {
        let base = tree(self.worktree, &self.base, &self.patterns)?;
        let head = tree(self.worktree, "HEAD", &self.patterns)?;
        let tip = tree(self.objects, self.tip, &self.patterns)?;
        let mut paths = self.written_since_base()?;
        paths.extend(base.keys().chain(head.keys()).chain(tip.keys()).cloned());
        let mut guarded = BTreeMap::new();
        for path in paths {
            let version = |tree: &BTreeMap<String, Entry>| tree.get(&path).cloned();
            let mut sides = Sides { base: version(&base), head: version(&head), tip: version(&tip) };
            if sides.head != sides.base && self.taken(&path, &sides.head)? {
                sides.base.clone_from(&sides.head);
            }
            let held = read_beneath(self.worktree, &path)?;
            let found = self.found(&path, &held)?;
            if let Some(class) = classify(&sides, &found, || self.earlier(&path))? {
                guarded.insert(path, Guarded { class, held });
            }
        }
        Ok(guarded)
    }

    /// Returns each guarded path a commit since the merge base wrote. One the default branch added and removed again is
    /// in no tree compared here, yet a worktree may still hold it from an earlier hand-over.
    fn written_since_base(&self) -> Result<BTreeSet<String>> {
        let range = format!("{}..{}", self.base, self.tip);
        let args = ["log", "--no-renames", "--name-only", "-z", "-m", "--format=", &range];
        let log = run_git(self.worktree, &args)?;
        let paths = log.split('\0').map(|path| path.trim_start_matches('\n')).filter(|path| !path.is_empty());
        Ok(paths.filter(|path| self.patterns.guard(Path::new(path))).map(str::to_owned).collect())
    }

    /// Returns whether the branch holds `head` only because an earlier merge took it from the default branch and then
    /// stopped or was aborted.
    fn taken(&self, path: &str, head: &Version) -> Result<bool> {
        let range = format!("{}..HEAD", self.base);
        let args = ["--literal-pathspecs", "log", "-1", "--format=%s", &range, "--", path];
        let subject = run_git(self.worktree, &args)?;
        Ok(subject.starts_with(TAKE_SUBJECT) && self.earlier(path)?.contains(head))
    }

    /// Describes what the worktree holds at `path` the way a tree would, through the filters git applies to the path.
    fn found(&self, path: &str, held: &Held) -> Result<Found> {
        Ok(match held {
            Held::Absent => Found::Version(None),
            Held::Other => Found::Other,
            Held::File { content, mode } => {
                let args = ["hash-object", "--stdin", &format!("--path={path}")];
                let oid = run_git_with_input(self.worktree, &args, content)?;
                Found::Version(Some(Entry::of_file(*mode, oid.trim())))
            }
        })
    }

    /// Returns each version a commit since the merge base gave `path`.
    fn earlier(&self, path: &str) -> Result<Vec<Version>> {
        let range = format!("{}..{}", self.base, self.tip);
        let log = run_git(
            self.worktree,
            &[
                "--literal-pathspecs",
                "log",
                "--no-renames",
                "--raw",
                "--no-abbrev",
                "-m",
                "--format=",
                &range,
                "--",
                path,
            ],
        )?;
        Ok(log.lines().filter_map(written_version).collect())
    }
}

fn blob(repo: &Path, entry: &Entry) -> Result<Vec<u8>> {
    run_git_bytes(repo, &["cat-file", "blob", &entry.oid])
}

/// Returns a name no other temporary file or directory of this program has.
fn unique_name() -> String {
    static NAMED: AtomicU64 = AtomicU64::new(0);
    format!("{}-{}", process::id(), NAMED.fetch_add(1, Ordering::Relaxed))
}

/// Reads the new side of a `git log --raw` line, `:<old mode> <new mode> <old oid> <new oid> <status>\t<path>`.
fn written_version(line: &str) -> Option<Version> {
    let mut fields = line.strip_prefix(':')?.split_whitespace().skip(1);
    let (mode, _old, oid) = (fields.next()?, fields.next()?, fields.next()?);
    Some((mode != "000000").then(|| Entry { mode: mode.to_owned(), oid: oid.to_owned() }))
}

fn worktree_patterns(worktree: &Path) -> Result<Patterns> {
    Ok(match read_beneath(worktree, GUARDRAILS)? {
        Held::File { content, .. } => Patterns::parse(&content),
        Held::Absent | Held::Other => Patterns::default(),
    })
}

/// Returns the entries of `commit`'s tree in `repo` that `patterns` guard, by path.
fn tree(repo: &Path, commit: &str, patterns: &Patterns) -> Result<BTreeMap<String, Entry>> {
    let listed = run_git_bytes(repo, &["ls-tree", "-r", "-z", "--full-tree", commit])?;
    let mut entries = BTreeMap::new();
    for line in listed.split(|byte| *byte == 0).filter(|line| !line.is_empty()) {
        let (entry, path) = tree_line(line)?;
        if patterns.guard(&path) {
            let path = path
                .into_os_string()
                .into_string()
                .map_err(|path| Error::Git(format!("a guarded file's name is not UTF-8: {}", path.display())))?;
            entries.insert(path, entry);
        }
    }
    Ok(entries)
}

/// Splits one `git ls-tree -z` line, `<mode> <type> <oid>\t<path>`.
fn tree_line(line: &[u8]) -> Result<(Entry, PathBuf)> {
    let unreadable = || Error::Git(format!("git ls-tree printed `{}`", String::from_utf8_lossy(line)));
    let tab = line.iter().position(|byte| *byte == b'\t').ok_or_else(unreadable)?;
    let (described, path) = line.split_at(tab);
    let described = String::from_utf8_lossy(described);
    let mut fields = described.split(' ');
    let (mode, _kind, oid) = (fields.next(), fields.next(), fields.next());
    let entry = mode.zip(oid).map(|(mode, oid)| Entry { mode: mode.to_owned(), oid: oid.to_owned() });
    let path = path.get(1..).ok_or_else(unreadable)?;
    Ok((entry.ok_or_else(unreadable)?, PathBuf::from(OsString::from_vec(path.to_vec()))))
}

/// Returns whether `HEAD` of `worktree` already holds `commit`.
fn contains(worktree: &Path, commit: &str) -> Result<bool> {
    let args = ["merge-base", "--is-ancestor", commit, "HEAD"];
    let output = git_output(worktree, &args)?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(git_failure(&args, &output)),
    }
}

/// Returns whether a merge in `worktree` is waiting to be committed or aborted.
fn merge_under_way(worktree: &Path) -> Result<bool> {
    Ok(git_output(worktree, &["rev-parse", "--quiet", "--verify", "MERGE_HEAD"])?.status.success())
}

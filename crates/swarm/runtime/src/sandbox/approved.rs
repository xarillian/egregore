//! Writes a change the operator approved, or a guarded file the default branch holds, into a servitor's worktree from
//! outside its sandbox. The servitor controls every directory in its worktree, so each path resolves beneath the
//! worktree and without following a symlink, with `openat2` on Linux and one component at a time elsewhere: a servitor
//! that swaps a directory for a link to `~` gets a refusal, not a write to the operator's files.
//! The write lands in the file's own inode, since the sandbox mounts a guarded file by inode.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use std::path::{Component, Path};

use egregore_contracts::error::{Error, Result};
use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use rustix::io::Errno;

/// One file to change.
#[derive(Debug, Clone, Copy)]
pub struct ApprovedChange<'a> {
    /// The path relative to the worktree.
    pub path: &'a str,
    /// What the file held when the change was decided, or `None` when there was no file.
    pub before: Option<&'a [u8]>,
    /// What the file must hold, or `None` to delete it.
    pub after: Option<NewContent<'a>>,
}

/// The content a change leaves in a file.
#[derive(Debug, Clone, Copy)]
pub struct NewContent<'a> {
    pub bytes: &'a [u8],
    pub mode: FileMode,
}

/// Whether a written file can be run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileMode {
    /// An existing file keeps its mode, and a new one is not executable.
    Keep,
    Regular,
    Executable,
}

impl FileMode {
    /// Returns the permission bits to set, or `None` to leave them.
    fn bits(self) -> Option<Mode> {
        match self {
            Self::Keep => None,
            Self::Regular => Some(Mode::from_raw_mode(0o644)),
            Self::Executable => Some(Mode::from_raw_mode(0o755)),
        }
    }
}

/// What a worktree holds at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Held {
    Absent,
    File {
        content: Vec<u8>,
        mode: FileMode,
    },
    /// A directory, a symlink, a special file, or a path that leads through one of the last two.
    Other,
}

/// The largest file [`read_beneath`] reads. A servitor can create a file of any size at a guarded path nothing mounts
/// yet, and the daemon reads it.
const LARGEST_READ: usize = 16 * 1024 * 1024;

/// Reads what `worktree` holds at `path`, without following a symlink. A file over [`LARGEST_READ`] bytes is
/// [`Held::Other`].
pub(crate) fn read_beneath(worktree: &Path, path: &str) -> Result<Held> {
    let root = open_dir(worktree)?;
    let file = match open_file(&root, &parts(path)?, OFlags::RDONLY) {
        Ok(Some(file)) => file,
        Ok(None) => return Ok(Held::Absent),
        Err(Errno::LOOP | Errno::XDEV | Errno::ISDIR | Errno::NOTDIR | Errno::NXIO) => return Ok(Held::Other),
        Err(errno) => return Err(refusal(path, errno)),
    };
    let content = read_up_to(&file, LARGEST_READ.saturating_add(1))?;
    if content.len() > LARGEST_READ {
        return Ok(Held::Other);
    }
    Ok(Held::File { mode: held_mode(&file)?, content })
}

/// What applying one approved change did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied {
    Written,
    /// The file already held the approved content, as after an earlier run that the daemon did not record.
    AlreadyThere,
    /// The write failed after every change passed its check, as when the servitor changed the file in between. Says
    /// why.
    Failed(String),
}

/// Checks every change against `worktree` and writes none of them if one fails its check. Each file must still hold
/// what it held when the change was decided, or already hold the new content. The writes come after the checks, so a file can still
/// change in between. That write comes back as [`Applied::Failed`], and the changes before and after it are still
/// written.
///
/// # Errors
///
/// Returns [`Error::Validation`] naming the first path that leaves the worktree, enters `.git`, crosses a symlink, is not
/// a regular file, or changed since the request. Nothing is written then.
pub fn apply_approved(worktree: &Path, changes: &[ApprovedChange<'_>]) -> Result<Vec<Applied>> {
    let root = open_dir(worktree)?;
    let plans = changes.iter().map(|change| plan(&root, change)).collect::<Result<Vec<_>>>()?;
    Ok(plans
        .into_iter()
        .zip(changes)
        .map(|(plan, change)| carry_out(&root, plan, change.path).unwrap_or_else(|err| Applied::Failed(reason(&err))))
        .collect())
}

/// What one change needs once every file has been checked.
enum Plan<'a> {
    Overwrite(File, NewContent<'a>),
    Create(NewContent<'a>),
    Delete,
    Nothing,
}

fn plan<'a>(root: &OwnedFd, change: &ApprovedChange<'a>) -> Result<Plan<'a>> {
    let parts = parts(change.path)?;
    let access = if change.after.is_some() { OFlags::RDWR } else { OFlags::RDONLY };
    let existing = open_file(root, &parts, access).map_err(|errno| refusal(change.path, errno))?;
    let Some(file) = existing else {
        return match (change.before, change.after) {
            (_, None) => Ok(Plan::Nothing),
            (None, Some(after)) => Ok(Plan::Create(after)),
            (Some(_), Some(_)) => Err(moved_on(change.path)),
        };
    };
    let after = change.after.map(|after| after.bytes);
    let limit = change.before.map_or(0, <[u8]>::len).max(after.map_or(0, <[u8]>::len)).saturating_add(1);
    let content = read_up_to(&file, limit)?;
    let seen = change.before.is_some_and(|before| content == before);
    match change.after {
        None if seen => Ok(Plan::Delete),
        Some(after) if content == after.bytes && [FileMode::Keep, held_mode(&file)?].contains(&after.mode) => {
            Ok(Plan::Nothing)
        }
        Some(after) if content == after.bytes || seen => Ok(Plan::Overwrite(file, after)),
        None | Some(_) => Err(moved_on(change.path)),
    }
}

fn carry_out(root: &OwnedFd, plan: Plan<'_>, path: &str) -> Result<Applied> {
    let (file, after) = match plan {
        Plan::Nothing => return Ok(Applied::AlreadyThere),
        Plan::Delete => return delete(root, path),
        Plan::Overwrite(file, after) => (file, after),
        Plan::Create(after) => (create(root, path)?, after),
    };
    file.set_len(0)?;
    file.write_all_at(after.bytes, 0)?;
    if let Some(mode) = after.mode.bits() {
        rustix::fs::fchmod(&file, mode).map_err(io::Error::from)?;
    }
    file.sync_all()?;
    Ok(Applied::Written)
}

fn create(root: &OwnedFd, path: &str) -> Result<File> {
    // A file that appeared after the check is a change since the request.
    open_file(root, &parts(path)?, OFlags::RDWR | OFlags::CREATE | OFlags::EXCL)
        .map_err(|errno| if errno == Errno::EXIST { moved_on(path) } else { refusal(path, errno) })?
        .ok_or_else(|| moved_on(path))
}

/// Removes the file and leaves its directory, since removing a mounted directory would drop its mount.
fn delete(root: &OwnedFd, path: &str) -> Result<Applied> {
    let parts = parts(path)?;
    let Some((name, dirs)) = parts.split_last() else { return Err(refusal(path, Errno::ISDIR)) };
    let dir = open_parent(root, dirs, OFlags::empty()).map_err(|errno| refusal(path, errno))?;
    let Some(dir) = dir else { return Ok(Applied::AlreadyThere) };
    match rustix::fs::unlinkat(&dir, *name, AtFlags::empty()) {
        Ok(()) => Ok(Applied::Written),
        Err(Errno::NOENT) => Ok(Applied::AlreadyThere),
        Err(errno) => Err(refusal(path, errno)),
    }
}

fn held_mode(file: &File) -> Result<FileMode> {
    let executable = rustix::fs::fstat(file).map_err(io::Error::from)?.st_mode & 0o111 != 0;
    Ok(if executable { FileMode::Executable } else { FileMode::Regular })
}

/// Returns the components of `path`, refusing one that is empty, leaves the worktree, or enters `.git`.
fn parts(path: &str) -> Result<Vec<&str>> {
    Path::new(path)
        .components()
        .map(|part| match part {
            // The default macOS filesystem ignores case, so `.GIT` also opens `.git`.
            Component::Normal(name) if !name.eq_ignore_ascii_case(".git") => name.to_str(),
            Component::Normal(_)
            | Component::Prefix(_)
            | Component::RootDir
            | Component::CurDir
            | Component::ParentDir => None,
        })
        .collect::<Option<Vec<&str>>>()
        .filter(|parts| !parts.is_empty())
        .ok_or_else(|| Error::Validation(format!("`{path}` is not a file inside the worktree outside `.git`")))
}

/// Opens the directory at `dirs` beneath `root`, or returns `None` when it does not exist. With `OFlags::CREATE`,
/// creates each one that is missing.
fn open_parent(root: &OwnedFd, dirs: &[&str], flags: OFlags) -> std::result::Result<Option<OwnedFd>, Errno> {
    let mut dir = rustix::io::dup(root)?;
    for part in dirs {
        dir = match beneath(&dir, part, OFlags::DIRECTORY | OFlags::RDONLY, Mode::empty()) {
            Err(Errno::NOENT) if flags.contains(OFlags::CREATE) => {
                rustix::fs::mkdirat(&dir, *part, Mode::from_raw_mode(0o755))?;
                beneath(&dir, part, OFlags::DIRECTORY | OFlags::RDONLY, Mode::empty())?
            }
            Err(Errno::NOENT) => return Ok(None),
            opened => opened?,
        };
    }
    Ok(Some(dir))
}

/// Opens the regular file at `parts` beneath `root` with `flags`, or returns `None` when it does not exist.
fn open_file(root: &OwnedFd, parts: &[&str], flags: OFlags) -> std::result::Result<Option<File>, Errno> {
    let Some((name, dirs)) = parts.split_last() else { return Err(Errno::ISDIR) };
    let Some(dir) = open_parent(root, dirs, flags)? else { return Ok(None) };
    // openat2 refuses a mode unless it creates the file.
    let mode = if flags.contains(OFlags::CREATE) { Mode::from_raw_mode(0o644) } else { Mode::empty() };
    let file = match beneath(&dir, name, OFlags::NONBLOCK | flags, mode) {
        Err(Errno::NOENT) => return Ok(None),
        opened => opened?,
    };
    if FileType::from_raw_mode(rustix::fs::fstat(&file)?.st_mode) != FileType::RegularFile {
        return Err(Errno::ISDIR);
    }
    Ok(Some(File::from(file)))
}

/// Opens `name` in `dir` without leaving `dir` or following any symlink. `name` is one component from [`parts`].
#[cfg(target_os = "linux")]
fn beneath(dir: &OwnedFd, name: &str, flags: OFlags, mode: Mode) -> std::result::Result<OwnedFd, Errno> {
    use rustix::fs::ResolveFlags;

    let resolve = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS;
    rustix::fs::openat2(dir, name, flags | OFlags::CLOEXEC | OFlags::NOFOLLOW, mode, resolve)
}

#[cfg(not(target_os = "linux"))]
use open_component as beneath;

/// Does what `beneath` does without `openat2`, which only Linux has. `name` is one component from [`parts`], so
/// `NOFOLLOW` covers the whole path.
#[cfg(any(test, not(target_os = "linux")))]
fn open_component(dir: &OwnedFd, name: &str, flags: OFlags, mode: Mode) -> std::result::Result<OwnedFd, Errno> {
    rustix::fs::openat(dir, name, flags.union(OFlags::CLOEXEC).union(OFlags::NOFOLLOW), mode)
}

fn open_dir(path: &Path) -> Result<OwnedFd> {
    rustix::fs::open(path, OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())
        .map_err(|errno| Error::Validation(format!("cannot open the worktree {}: {errno}", path.display())))
}

fn read_up_to(file: &File, limit: usize) -> Result<Vec<u8>> {
    let mut content = Vec::new();
    file.take(u64::try_from(limit).unwrap_or(u64::MAX)).read_to_end(&mut content)?;
    Ok(content)
}

fn refusal(path: &str, errno: Errno) -> Error {
    let why = match errno {
        Errno::LOOP | Errno::XDEV => "crosses a symlink".to_owned(),
        Errno::ISDIR => "is not a regular file".to_owned(),
        other => io::Error::from(other).to_string(),
    };
    Error::Validation(format!("`{path}` {why}"))
}

/// Returns why a write failed, without the error kind's prefix.
fn reason(err: &Error) -> String {
    if let Error::Validation(why) = err { why.clone() } else { err.to_string() }
}

fn moved_on(path: &str) -> Error {
    Error::Validation(format!("`{path}` changed since the request"))
}

#[cfg(test)]
mod tests;

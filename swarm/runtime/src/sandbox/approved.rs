//! Writes a change the operator approved into a servitor's worktree from outside its sandbox. The servitor controls
//! every directory in its worktree, so each path resolves with `openat2` beneath the worktree and without following a
//! symlink: a servitor that swaps a directory for a link to `~` gets a refusal, not a write to the operator's files.
//! The write lands in the file's own inode, since the sandbox mounts a guarded file by inode.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use std::path::{Component, Path};

use egregore_contracts::error::{Error, Result};
use rustix::fs::{FileType, Mode, OFlags, ResolveFlags};
use rustix::io::Errno;

/// One file an approval changes.
#[derive(Debug, Clone, Copy)]
pub struct ApprovedChange<'a> {
    /// The path relative to the worktree.
    pub path: &'a str,
    /// The file the operator saw, or `None` for a new file.
    pub before: Option<&'a str>,
    pub after: &'a str,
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
/// what the operator saw, or already hold the approved content. The writes come after the checks, so a file can still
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
        .map(|(plan, change)| carry_out(&root, plan, change).unwrap_or_else(|err| Applied::Failed(reason(&err))))
        .collect())
}

/// What one change needs once every file has been checked.
enum Plan {
    Overwrite(File),
    Create,
    Nothing,
}

fn plan(root: &OwnedFd, change: &ApprovedChange<'_>) -> Result<Plan> {
    let parts = parts(change.path)?;
    let existing = open_file(root, &parts, OFlags::empty()).map_err(|errno| refusal(change.path, errno))?;
    let Some(file) = existing else {
        return match change.before {
            None => Ok(Plan::Create),
            Some(_) => Err(moved_on(change.path)),
        };
    };
    let limit = change.before.map_or(0, str::len).max(change.after.len()).saturating_add(1);
    let content = read_up_to(&file, limit)?;
    if content == change.after.as_bytes() {
        Ok(Plan::Nothing)
    } else if change.before.is_some_and(|before| content == before.as_bytes()) {
        Ok(Plan::Overwrite(file))
    } else {
        Err(moved_on(change.path))
    }
}

fn carry_out(root: &OwnedFd, plan: Plan, change: &ApprovedChange<'_>) -> Result<Applied> {
    let file = match plan {
        Plan::Nothing => return Ok(Applied::AlreadyThere),
        Plan::Overwrite(file) => file,
        Plan::Create => {
            let parts = parts(change.path)?;
            // A file that appeared after the check is a change since the request.
            open_file(root, &parts, OFlags::CREATE | OFlags::EXCL)
                .map_err(
                    |errno| if errno == Errno::EXIST { moved_on(change.path) } else { refusal(change.path, errno) },
                )?
                .ok_or_else(|| moved_on(change.path))?
        }
    };
    file.set_len(0)?;
    file.write_all_at(change.after.as_bytes(), 0)?;
    file.sync_all()?;
    Ok(Applied::Written)
}

/// Returns the components of `path`, refusing one that is empty, leaves the worktree, or enters `.git`.
fn parts(path: &str) -> Result<Vec<&str>> {
    Path::new(path)
        .components()
        .map(|part| match part {
            Component::Normal(name) if name != ".git" => name.to_str(),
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

/// Opens the regular file at `parts` beneath `root` for reading and writing, or returns `None` when it does not exist.
/// With `OFlags::CREATE`, creates it and any missing directory above it.
fn open_file(root: &OwnedFd, parts: &[&str], create: OFlags) -> std::result::Result<Option<File>, Errno> {
    let Some((name, dirs)) = parts.split_last() else { return Err(Errno::ISDIR) };
    let mut dir = rustix::io::dup(root)?;
    for part in dirs {
        dir = match beneath(&dir, part, OFlags::DIRECTORY | OFlags::RDONLY, Mode::empty()) {
            Err(Errno::NOENT) if create.contains(OFlags::CREATE) => {
                rustix::fs::mkdirat(&dir, *part, Mode::from_raw_mode(0o755))?;
                beneath(&dir, part, OFlags::DIRECTORY | OFlags::RDONLY, Mode::empty())?
            }
            Err(Errno::NOENT) => return Ok(None),
            opened => opened?,
        };
    }
    // openat2 refuses a mode unless it creates the file.
    let mode = if create.contains(OFlags::CREATE) { Mode::from_raw_mode(0o644) } else { Mode::empty() };
    let file = match beneath(&dir, name, OFlags::RDWR | OFlags::NONBLOCK | create, mode) {
        Err(Errno::NOENT) => return Ok(None),
        opened => opened?,
    };
    if FileType::from_raw_mode(rustix::fs::fstat(&file)?.st_mode) != FileType::RegularFile {
        return Err(Errno::ISDIR);
    }
    Ok(Some(File::from(file)))
}

/// Opens `name` in `dir` without leaving `dir` or following any symlink.
fn beneath(dir: &OwnedFd, name: &str, flags: OFlags, mode: Mode) -> std::result::Result<OwnedFd, Errno> {
    let resolve = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS;
    rustix::fs::openat2(dir, name, flags | OFlags::CLOEXEC | OFlags::NOFOLLOW, mode, resolve)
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

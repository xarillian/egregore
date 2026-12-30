//! Writes files whole, so a reader never sees half of one.

use std::fs::{self, File, Permissions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::Result;

/// Whether [`write_if_changed`] replaced the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Publication {
    /// The file already held the text.
    Unchanged,
    Written,
}

/// Writes `text` to `path`, creating its directory, unless the file already holds it. The text goes to a sibling
/// temporary file first, which takes `permissions` when given and is then renamed over `path`, so a reader sees the
/// old file or the new one and never a partial write.
///
/// # Errors
///
/// Returns the I/O error when the directory, the temporary file, or the rename fails.
pub fn write_if_changed(path: &Path, text: &str, permissions: Option<Permissions>) -> io::Result<Publication> {
    if fs::read(path).ok().as_deref() == Some(text.as_bytes()) {
        return Ok(Publication::Unchanged);
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut staged = path.as_os_str().to_owned();
    staged.push(format!(".{}.part", std::process::id()));
    fs::write(&staged, text)?;
    if let Some(permissions) = permissions {
        fs::set_permissions(&staged, permissions)?;
    }
    fs::rename(&staged, path)?;
    Ok(Publication::Written)
}

/// A file's new text, written beside the file and waiting to replace it in one rename.
#[must_use]
#[derive(Debug)]
pub struct StagedFile {
    staged: PathBuf,
    target: PathBuf,
}

impl StagedFile {
    fn new(target: &Path, text: &str) -> Result<Self> {
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir)?;
        }
        static STAGED: AtomicU64 = AtomicU64::new(0);
        let staged =
            target.with_extension(format!("egregore-tmp-{}-{}", process::id(), STAGED.fetch_add(1, Ordering::Relaxed)));
        let file = Self { staged, target: target.to_path_buf() };
        let mut staged = File::create(&file.staged)?;
        // Set the mode before the text goes in, so that a private file is never readable by others.
        if let Ok(replaced) = fs::metadata(target) {
            fs::set_permissions(&file.staged, replaced.permissions())?;
        }
        staged.write_all(text.as_bytes())?;
        staged.sync_all()?;
        Ok(file)
    }

    /// Renames the staged copy over the file.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Io`] when the rename fails, which leaves the file as it was.
    pub fn replace(self) -> Result<()> {
        fs::rename(&self.staged, &self.target)?;
        Ok(())
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if self.staged.exists() {
            drop(fs::remove_file(&self.staged));
        }
    }
}

/// Writes `text` beside the file at `path`, preserving symlinks when replacing it.
///
/// # Errors
///
/// Returns [`crate::error::Error::Io`] when the directory cannot be created or the staged copy cannot be written.
pub fn stage_through_links(path: &Path, text: &str) -> Result<StagedFile> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    StagedFile::new(&target, text)
}

/// Replaces the file at `path` with `text` in one rename, keeping its permissions and symlinks.
///
/// # Errors
///
/// Returns [`crate::error::Error::Io`] when the directory cannot be created or the file cannot be written or renamed.
pub fn write_through_links(path: &Path, text: &str) -> Result<()> {
    stage_through_links(path, text)?.replace()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::{Publication, stage_through_links, write_if_changed, write_through_links};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("egregore-files-{name}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        dir
    }

    #[test]
    fn a_new_file_is_written_into_a_new_directory_and_leaves_no_temporary_file() {
        let dir = scratch("new");
        let path = dir.join("nested").join("out.txt");

        let published = write_if_changed(&path, "hello", None).expect("write");

        assert_eq!(published, Publication::Written);
        assert_eq!(fs::read_to_string(&path).expect("read"), "hello");
        let names: Vec<_> =
            fs::read_dir(dir.join("nested")).expect("list").map(|entry| entry.expect("entry").file_name()).collect();
        assert_eq!(names, ["out.txt"]);
    }

    #[test]
    fn the_same_text_leaves_the_file_alone_and_new_text_replaces_it() {
        let dir = scratch("again");
        let path = dir.join("out.txt");
        write_if_changed(&path, "first", None).expect("first");

        let same = write_if_changed(&path, "first", None).expect("same");
        let changed = write_if_changed(&path, "second", None).expect("changed");

        assert_eq!((same, changed), (Publication::Unchanged, Publication::Written));
        assert_eq!(fs::read_to_string(&path).expect("read"), "second");
    }

    #[cfg(unix)]
    #[test]
    fn a_write_through_a_symlink_replaces_the_file_it_names_and_keeps_the_link() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = scratch("link");
        fs::create_dir_all(&dir).expect("scratch directory");
        let (file, link) = (dir.join("dotfile.toml"), dir.join("config.toml"));
        fs::write(&file, "old").expect("file");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).expect("permissions");
        std::os::unix::fs::symlink(&file, &link).expect("symlink");

        write_through_links(&link, "new").expect("write");

        assert_eq!(fs::read_to_string(&file).expect("read"), "new");
        assert_eq!(fs::read_link(&link).expect("still a link"), file);
        assert_eq!(fs::metadata(&file).expect("metadata").permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(&dir).expect("list").count(), 2, "no temporary file is left");
    }

    #[test]
    fn a_staged_file_that_is_never_used_leaves_nothing_behind() {
        let dir = scratch("unused");
        let path = dir.join("config.toml");
        write_if_changed(&path, "old", None).expect("file");

        let staged = stage_through_links(&path, "new").expect("stage");
        let while_staged = fs::read_dir(&dir).expect("list").count();
        drop(staged);

        assert_eq!(while_staged, 2);
        assert_eq!(fs::read_dir(&dir).expect("list").count(), 1);
        assert_eq!(fs::read_to_string(&path).expect("read"), "old");
    }

    #[cfg(unix)]
    #[test]
    fn the_written_file_takes_the_permissions_given() {
        use std::os::unix::fs::PermissionsExt as _;

        let path = scratch("mode").join("tool");

        write_if_changed(&path, "#!/bin/sh\n", Some(fs::Permissions::from_mode(0o755))).expect("write");

        assert_eq!(fs::metadata(&path).expect("metadata").permissions().mode() & 0o777, 0o755);
    }
}

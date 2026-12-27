//! Writes generated files whole, so a reader never sees half of one, and names temporary files.

use std::fs::{self, Permissions};
use std::io;
use std::path::Path;
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Returns a name for a temporary file or directory that no other one on this machine has.
#[must_use]
pub fn unique_name() -> String {
    static NAMED: AtomicU64 = AtomicU64::new(0);
    // A process can reuse the id of a killed one whose files are still there. The clock tells them apart.
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_nanos());
    format!("{}-{nanos}-{}", process::id(), NAMED.fetch_add(1, Ordering::Relaxed))
}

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

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::{Publication, write_if_changed};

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
    fn the_written_file_takes_the_permissions_given() {
        use std::os::unix::fs::PermissionsExt as _;

        let path = scratch("mode").join("tool");

        write_if_changed(&path, "#!/bin/sh\n", Some(fs::Permissions::from_mode(0o755))).expect("write");

        assert_eq!(fs::metadata(&path).expect("metadata").permissions().mode() & 0o777, 0o755);
    }
}

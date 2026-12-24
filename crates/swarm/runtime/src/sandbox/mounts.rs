//! Reads what the sandboxes now running on a worktree mount read-only, from outside them.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use egregore_contracts::error::Result;

/// The read-only mount points under a worktree in one sandbox.
pub(crate) type ReadOnly = BTreeSet<PathBuf>;

/// Returns the read-only mounts under `worktree`, a canonical path, of each sandbox running on it, one entry for each
/// distinct set. A process is in such a sandbox when the worktree itself is one of its mount points. None means no
/// sandbox is running.
///
/// # Errors
///
/// Returns [`egregore_contracts::error::Error::Io`] when `/proc` cannot be listed.
pub(crate) fn of_live_sandboxes(worktree: &Path) -> Result<BTreeSet<ReadOnly>> {
    let mut sandboxes = BTreeSet::new();
    for entry in fs::read_dir("/proc")? {
        let process = entry?.path();
        // A process may exit during the scan, and another user's cannot be read. Neither is one of ours.
        let Ok(mountinfo) = fs::read_to_string(process.join("mountinfo")) else { continue };
        sandboxes.extend(read_only_under(&mountinfo, worktree));
    }
    Ok(sandboxes)
}

/// Returns the read-only mount points under `worktree` in one process's `mountinfo`, or `None` when the worktree is
/// not a mount point there. Of two mounts on one point, the later covers the earlier.
fn read_only_under(mountinfo: &str, worktree: &Path) -> Option<ReadOnly> {
    let mounts: BTreeMap<PathBuf, bool> = mountinfo
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(' ').skip(4);
            let point = PathBuf::from(unescape(fields.next()?));
            Some((point, fields.next()?.split(',').any(|option| option == "ro")))
        })
        .collect();
    mounts.contains_key(worktree).then(|| {
        mounts
            .into_iter()
            .filter(|(point, read_only)| *read_only && point != worktree && point.starts_with(worktree))
            .map(|(point, _)| point)
            .collect()
    })
}

/// Decodes the octal escapes the kernel writes for a space, tab, newline, or backslash in a mount point.
fn unescape(field: &str) -> String {
    [(r"\040", " "), (r"\011", "\t"), (r"\012", "\n"), (r"\134", "\\")]
        .iter()
        .fold(field.to_owned(), |text, (escape, plain)| text.replace(escape, plain))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    use super::read_only_under;

    #[test]
    fn a_sandbox_on_the_worktree_reports_each_read_only_mount_below_it() {
        // Setup
        let mountinfo = "\
            20 1 0:1 / / rw - tmpfs tmpfs rw\n\
            21 20 8:1 /repo /repo ro,relatime - ext4 /dev/sda rw\n\
            22 21 8:1 /repo/wt /repo/my\\040wt rw,relatime - ext4 /dev/sda rw\n\
            23 22 8:1 /a /repo/my\\040wt/a ro,nosuid - ext4 /dev/sda rw\n\
            24 22 8:1 /b /repo/my\\040wt/b rw - ext4 /dev/sda rw\n\
            25 22 8:1 /c /repo/my\\040wt/c rw - ext4 /dev/sda rw\n\
            26 25 8:1 /c /repo/my\\040wt/c ro - ext4 /dev/sda rw\n\
            27 20 8:1 /d /repo/my\\040wt-other/d ro - ext4 /dev/sda rw\n";

        // Execute
        let found = read_only_under(mountinfo, Path::new("/repo/my wt"));

        // Assert
        let expected: BTreeSet<PathBuf> = ["/repo/my wt/a", "/repo/my wt/c"].map(PathBuf::from).into();
        assert_eq!(found, Some(expected));
    }

    #[test]
    fn a_process_without_the_worktree_mounted_is_in_no_sandbox_on_it() {
        // Setup
        let mountinfo = "21 20 8:1 /repo /repo ro - ext4 /dev/sda rw\n\
                         22 21 8:1 /other /repo/other/a ro - ext4 /dev/sda rw\n";

        // Execute
        let found = read_only_under(mountinfo, Path::new("/repo/wt"));

        // Assert
        assert_eq!(found, None);
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::unescape;

    /// Encodes a mount point the way the kernel writes it in `mountinfo`.
    fn escape(path: &str) -> String {
        path.chars()
            .map(|ch| match ch {
                ' ' => r"\040".to_owned(),
                '\t' => r"\011".to_owned(),
                '\n' => r"\012".to_owned(),
                '\\' => r"\134".to_owned(),
                other => other.to_string(),
            })
            .collect()
    }

    proptest! {
        #[test]
        fn a_mount_point_reads_back_from_its_kernel_escapes(path in "/([a-z0-9 \\t\\n\\\\]|\\\\0[14][012]){0,20}") {
            // Execute
            let read = unescape(&escape(&path));

            // Assert
            prop_assert_eq!(read, path);
        }
    }
}

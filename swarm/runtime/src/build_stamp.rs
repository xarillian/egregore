//! Which build of egregore a process runs, told apart by its executable's path and modification time. Installing a
//! new build replaces the file, so a process whose stamp no longer matches the file runs an older build.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use egregore_contracts::error::{Error, Result};

/// An executable's path and the modification time it had when stamped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildStamp {
    path: PathBuf,
    modified_secs: u64,
}

impl BuildStamp {
    /// Stamps the executable this process started from.
    ///
    /// # Errors
    ///
    /// Returns an error when the executable's path or modification time cannot be read.
    pub fn current() -> Result<Self> {
        Self::of(&env::current_exe()?)
    }

    /// Stamps the file at `path` as it is now.
    ///
    /// # Errors
    ///
    /// Returns an error when the file's modification time cannot be read.
    pub fn of(path: &Path) -> Result<Self> {
        let modified = fs::metadata(path)?.modified()?;
        let since_epoch = modified
            .duration_since(UNIX_EPOCH)
            .map_err(|err| Error::Config(format!("{} was modified before 1970: {err}", path.display())))?;
        Ok(Self { path: path.to_path_buf(), modified_secs: since_epoch.as_secs() })
    }

    /// Returns the executable's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns whether the file at the stamped path has changed since the stamp was taken.
    ///
    /// # Errors
    ///
    /// Returns an error when the file can no longer be read.
    pub fn is_replaced(&self) -> Result<bool> {
        Ok(Self::of(&self.path)? != *self)
    }

    /// Returns the stamp as one line, `<modified secs> <path>`.
    #[must_use]
    pub fn to_line(&self) -> String {
        format!("{} {}", self.modified_secs, self.path.display())
    }

    /// Reads a stamp written by [`Self::to_line`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when `line` is not a modification time followed by a path.
    pub fn from_line(line: &str) -> Result<Self> {
        let unreadable = || Error::Config(format!("`{line}` is not a build stamp"));
        let (secs, path) = line.split_once(' ').ok_or_else(unreadable)?;
        let modified_secs =
            secs.parse().map_err(|err| Error::Config(format!("`{line}` is not a build stamp: {err}")))?;
        Ok(Self { path: PathBuf::from(path), modified_secs })
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    use super::BuildStamp;
    use crate::secrets::broker::DaemonBuild;

    fn binary(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("egregore-build-stamp-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("scratch dir");
        let path = dir.join("egregore build");
        fs::write(&path, "build").expect("binary");
        set_modified(&path, 1_796_600_000);
        path
    }

    fn set_modified(path: &PathBuf, secs: u64) {
        let file = File::options().write(true).open(path).expect("opens");
        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)).expect("sets mtime");
    }

    #[test]
    fn a_daemon_still_runs_the_binary_it_started_from_until_the_file_changes() {
        // Setup
        let path = binary("unchanged");
        let started = DaemonBuild::Stamped(BuildStamp::of(&path).expect("stamp"));

        // Execute
        let newer = started.newer_binary().expect("reads");

        // Assert
        assert_eq!(newer, None);
    }

    #[test]
    fn a_binary_installed_after_the_daemon_started_is_newer_than_it() {
        // Setup
        let path = binary("replaced");
        let started = DaemonBuild::Stamped(BuildStamp::of(&path).expect("stamp"));
        set_modified(&path, 1_796_600_060);

        // Execute
        let newer = started.newer_binary().expect("reads");

        // Assert
        assert_eq!(newer, Some(path));
    }

    #[test]
    fn a_stamp_survives_its_line_with_a_space_in_the_path() {
        // Setup
        let stamp = BuildStamp::of(&binary("line")).expect("stamp");

        // Execute
        let read = BuildStamp::from_line(&stamp.to_line()).expect("reads");

        // Assert
        assert_eq!(read, stamp);
    }

    #[test]
    fn a_line_without_a_modification_time_is_not_a_stamp() {
        // Execute
        let err = BuildStamp::from_line("/usr/bin/egregore").expect_err("no time").to_string();

        // Assert
        assert!(err.contains("`/usr/bin/egregore` is not a build stamp"), "{err}");
    }
}

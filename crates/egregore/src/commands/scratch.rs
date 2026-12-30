//! A private temporary directory for one command.

use std::env;
use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};

use egregore_factory_rules::error::{Error, Result};

/// A directory in the system's temporary directory, removed on drop.
pub(super) struct Scratch(PathBuf);

impl Scratch {
    /// Creates the directory of the command `label`, private to this user. It fails when the path exists, so that nobody
    /// else can have prepared what the command reads.
    pub(super) fn create(label: &str) -> Result<Self> {
        let path = env::temp_dir().join(format!("egregore-{label}-{}", std::process::id()));
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|err| Error::Validation(format!("cannot create {}: {err}", path.display())))?;
        Ok(Self(path))
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Best effort: the command's outcome is already decided, and the system clears its temp directory.
        drop(fs::remove_dir_all(&self.0));
    }
}

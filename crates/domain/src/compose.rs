//! Docker Compose projects, as egregore reads them to find stacks that removed agent worktrees left running.

use std::path::{Path, PathBuf};

/// A Compose project, read from the labels Compose puts on the containers and networks it creates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposeProject {
    pub name: String,
    /// The directory Compose ran in, from the `com.docker.compose.project.working_dir` label of its containers.
    pub working_dir: PathBuf,
    pub containers: usize,
    pub networks: Vec<String>,
}

impl ComposeProject {
    /// Returns whether Compose ran this project inside `worktrees` and its directory no longer exists.
    #[must_use]
    pub fn outlived_its_worktree(&self, worktrees: &Path) -> bool {
        self.working_dir.starts_with(worktrees) && !self.working_dir.exists()
    }
}

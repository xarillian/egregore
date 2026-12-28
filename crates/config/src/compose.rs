//! Docker Compose projects, as egregore reads them to find stacks that removed agent worktrees left running.

use std::path::{Path, PathBuf};

/// A Compose project, read from the labels Compose puts on the containers and networks it creates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposeProject {
    pub name: String,
    /// The directory Compose ran in, from the `com.docker.compose.project.working_dir` label of its containers. `None`
    /// when no container is left, since networks do not carry the label.
    pub working_dir: Option<PathBuf>,
    pub containers: usize,
    pub networks: Vec<String>,
}

impl ComposeProject {
    /// Returns whether Compose ran this project inside `worktrees` and its directory no longer exists.
    #[must_use]
    pub fn outlived_its_worktree(&self, worktrees: &Path) -> bool {
        self.working_dir.as_deref().is_some_and(|dir| dir.starts_with(worktrees) && !dir.exists())
    }

    /// Returns whether only networks are left of this project. `docker compose down` removes the networks with the
    /// containers, so a network without them outlived a stack that was removed some other way.
    #[must_use]
    pub fn left_only_networks(&self) -> bool {
        self.containers == 0 && !self.networks.is_empty()
    }
}

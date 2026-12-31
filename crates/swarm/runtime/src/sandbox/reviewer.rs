//! Builds the bubblewrap command of a reviewer, which reads a copy of a change and can write nothing of the project.

use std::path::Path;

use super::{Args, HARNESS_STATE, HOME_PROGRAMS, SandboxHost};

/// The most that a reviewer can write to each directory that is not its harness's state, in bytes. The files are in
/// memory, and the memory counts toward the limit that all agents share.
const SCRATCH_BYTES: &str = "268435456";

/// The places one reviewer works in.
#[derive(Debug, Clone, Copy)]
pub struct ReviewerRoom<'a> {
    /// The copy of the reviewed commit.
    pub copy: &'a Path,
    /// The agent's own socket, in a directory that holds only this agent's sockets.
    pub board_socket: Option<&'a Path>,
}

/// Returns the `bwrap` argv for one reviewer. Later mounts cover earlier ones. Only the harness's state, the directory of
/// `memory.db`, and the size-limited scratch directories are writable.
pub(super) fn bwrap_args(host: &SandboxHost, room: &ReviewerRoom<'_>) -> Vec<String> {
    let mut args = Args::default();
    args.isolated_system();
    args.scratch(Path::new("/dev/shm"));
    args.scratch(Path::new("/tmp"));
    args.scratch(&host.home);
    if let Some(runtime_dir) = &host.runtime_dir {
        args.scratch(runtime_dir);
    }
    for relative in HOME_PROGRAMS {
        args.home_mount("--ro-bind-try", &host.home, relative);
    }
    args.mount("--bind-try", &host.memory_dir);
    for relative in HARNESS_STATE {
        args.home_mount("--bind-try", &host.home, relative);
    }
    args.agent_environment(host);
    args.socket_directories([room.board_socket]);
    for path in &host.read_only {
        args.mount("--ro-bind-try", path);
    }
    args.mount("--ro-bind", room.copy);
    args.without_herdr(host);
    // Bubblewrap keeps `/` and `/dev` in file systems of their own without a size limit.
    for unlimited in ["/dev", "/"] {
        args.flags(&["--remount-ro", unlimited]);
    }
    args.at("--chdir", room.copy);
    args.flags(&["--"]);
    args.0
}

impl Args {
    /// Puts an empty, writable directory at `path` that holds at most [`SCRATCH_BYTES`].
    fn scratch(&mut self, path: &Path) {
        self.flags(&["--size", SCRATCH_BYTES]);
        self.at("--tmpfs", path);
    }
}

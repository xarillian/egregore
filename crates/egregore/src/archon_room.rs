//! Builds the one sandbox an archon runs in.

use std::path::PathBuf;

use egregore_contracts::ARCHON_ENV;
use egregore_contracts::xdg::{agent_socket_path, agent_swarm_socket_path};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::persistent::ArchonConfig;
use egregore_factory_rules::ports::ArchonWorktree;
use egregore_factory_rules::project_archons::require_settled_paths;
use egregore_swarm_daemon::spec_from_config;
use egregore_swarm_runtime::agent_slice::{Agent, Shares};
use egregore_swarm_runtime::git::main_checkout_root;
use egregore_swarm_runtime::sandbox::{ArchonFolder, ArchonRoom, Sandbox, SandboxHost};

use crate::archon_session::expand_tilde_path;

/// Keeps Claude Code from showing a suggestion in an empty prompt box, where it looks like a draft of the operator.
const NO_PROMPT_SUGGESTION: (&str, &str) = ("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION", "false");

/// What goes before an archon's harness command.
#[derive(Debug)]
pub(crate) struct ArchonLaunch {
    /// Starts the archon in a systemd scope of its own, or nothing on a host without limits.
    pub(crate) scope: Vec<String>,
    /// Starts the harness in bubblewrap.
    pub(crate) sandbox: Vec<String>,
    pub(crate) folder: ArchonFolder,
}

/// Returns how `archon` starts on `host`, with each of its `worktrees` writable while `archon` may still change the
/// worktree's project.
pub(crate) fn archon_launch(
    config: &DaemonConfig,
    archon: &ArchonConfig,
    host: &SandboxHost,
    worktrees: &[ArchonWorktree],
) -> Result<ArchonLaunch> {
    require_settled_paths(archon)?;
    let host = host.with_machine_config(config);
    let name = &archon.name;
    let mut scope = host.agent_scope(Agent::Archon(name), Shares::of_archon(archon))?;
    let (suggestion, off) = NO_PROMPT_SUGGESTION;
    scope.env.extend([(ARCHON_ENV.to_owned(), name.clone()), (suggestion.to_owned(), off.to_owned())]);
    let read_only_paths: Vec<PathBuf> =
        archon.read_only_paths.iter().map(|path| expand_tilde_path(path, &host.home)).collect();
    let checkouts: Vec<PathBuf> = config
        .projects_changed_by(archon)
        // Leave out a checkout that the operator moved or deleted, so the archon can still work on its other projects.
        .filter(|project| project.path.is_dir())
        .map(|project| main_checkout_root(&project.path))
        .collect::<Result<_>>()?;
    let writable: Vec<PathBuf> = worktrees
        .iter()
        .filter(|worktree| worktree.archon == *name && archon.may_change(&worktree.repo.to_string()))
        // Bubblewrap refuses to start when a path to mount is missing, as after an operator deleted a worktree by hand.
        .filter(|worktree| worktree.path.is_dir())
        .map(|worktree| worktree.path.clone())
        .collect();
    let (board_socket, swarm_socket) = (agent_socket_path(name)?, agent_swarm_socket_path(name)?);
    let room = ArchonRoom {
        agent_name: name,
        network: spec_from_config(archon).network,
        read_only_paths: &read_only_paths,
        checkouts: &checkouts,
        worktrees: &writable,
        board_socket: Some(&board_socket),
        // Bind the archon's own swarm socket even when it has no grants, so it can close its own mailbox items.
        swarm_socket: Some(&swarm_socket),
        env_allowlist: scope.env,
    };
    let folder = ArchonFolder::new(&host.state_dir, name);
    let sandbox = Sandbox::new(host.clone()).wrap_archon(&room)?;
    Ok(ArchonLaunch { scope: scope.command, sandbox, folder })
}

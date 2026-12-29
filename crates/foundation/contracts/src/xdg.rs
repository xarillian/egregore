//! XDG base-directory path resolution shared across Egregore subsystems.

use std::path::PathBuf;

use crate::error::{Error, Result};

/// Resolves `$<env_var>/egregore/<leaf>`, falling back to `$HOME/<fallback_under_home...>/egregore/<leaf>`.
///
/// # Errors
///
/// Returns [`Error::Config`] if neither `env_var` nor `HOME` is set.
pub fn xdg_path(env_var: &str, fallback_under_home: &[&str], leaf: &str, purpose: &str) -> Result<PathBuf> {
    xdg_path_with(|name| std::env::var(name).ok(), env_var, fallback_under_home, leaf, purpose)
}

/// Resolves an XDG path using `lookup` for environment variable queries.
///
/// # Errors
///
/// Returns [`Error::Config`] if neither `env_var` nor `HOME` is set.
pub fn xdg_path_with(
    lookup: impl Fn(&str) -> Option<String>,
    env_var: &str,
    fallback_under_home: &[&str],
    leaf: &str,
    purpose: &str,
) -> Result<PathBuf> {
    if let Some(xdg) = lookup(env_var)
        && !xdg.is_empty()
    {
        return Ok(PathBuf::from(xdg).join("egregore").join(leaf));
    }
    let home =
        lookup("HOME").ok_or_else(|| Error::Config(format!("neither {env_var} nor HOME is set for {purpose}")))?;
    let mut path = PathBuf::from(home);
    for segment in fallback_under_home {
        path.push(segment);
    }
    Ok(path.join("egregore").join(leaf))
}

/// Returns `$XDG_RUNTIME_DIR/egregore/<service>.sock`, falling back to `~/.cache/egregore/<service>.sock`.
///
/// # Errors
///
/// Returns [`Error::Validation`] if `service` is empty or contains characters other than ASCII
/// alphanumerics, `-`, or `_`, or [`Error::Config`] if neither `XDG_RUNTIME_DIR` nor `HOME` is set.
pub fn runtime_socket_path(service: &str) -> Result<PathBuf> {
    runtime_socket_path_with(|name| std::env::var(name).ok(), service)
}

/// The environment variable that hands a launched agent the path of its own `divining` socket.
pub const BOARD_SOCKET_ENV: &str = "EGREGORE_BOARD_SOCKET";

/// The environment variable that hands a sandboxed agent the path of the machine config's `[defaults]`, since its
/// sandbox hides that config.
pub const MANIFEST_DEFAULTS_ENV: &str = "EGREGORE_MANIFEST_DEFAULTS";

/// The environment variable that hands an authorized agent the path of its own attenuated `swarm` socket.
pub const SWARM_SOCKET_ENV: &str = "EGREGORE_SWARM_SOCKET";

/// Resolves the socket the daemon serves for one agent, `$XDG_RUNTIME_DIR/egregore/agents/<agent-id>/board.sock`.
///
/// The directory holds only that agent's sockets, because a sandbox mounts it whole.
///
/// # Errors
///
/// Returns [`Error::Validation`] if `agent_id` is not a socket-safe name, or [`Error::Config`] if neither
/// `XDG_RUNTIME_DIR` nor `HOME` is set.
pub fn agent_socket_path(agent_id: &str) -> Result<PathBuf> {
    agent_socket_path_with(|name| std::env::var(name).ok(), agent_id)
}

/// Resolves one agent's socket path using `lookup` for environment variable queries.
///
/// # Errors
///
/// Returns [`Error::Validation`] if `agent_id` is not a socket-safe name, or [`Error::Config`] if neither
/// `XDG_RUNTIME_DIR` nor `HOME` is set.
pub fn agent_socket_path_with(lookup: impl Fn(&str) -> Option<String>, agent_id: &str) -> Result<PathBuf> {
    // Reuse the service-name check, so an agent id cannot climb out of the agents directory.
    let service = runtime_socket_path_with(&lookup, agent_id)?;
    Ok(service.with_file_name("agents").join(agent_id).join("board.sock"))
}

/// Resolves an agent's attenuated `swarm` socket path, `$XDG_RUNTIME_DIR/egregore/agents/<agent-id>/swarm.sock`.
///
/// # Errors
///
/// Returns [`Error::Validation`] if `agent_id` is not a socket-safe name, or [`Error::Config`] if neither
/// `XDG_RUNTIME_DIR` nor `HOME` is set.
pub fn agent_swarm_socket_path(agent_id: &str) -> Result<PathBuf> {
    agent_swarm_socket_path_with(|name| std::env::var(name).ok(), agent_id)
}

/// Resolves one agent's attenuated `swarm` socket path using `lookup` for environment variable queries.
///
/// # Errors
///
/// Returns [`Error::Validation`] if `agent_id` is not a socket-safe name, or [`Error::Config`] if neither
/// `XDG_RUNTIME_DIR` nor `HOME` is set.
pub fn agent_swarm_socket_path_with(lookup: impl Fn(&str) -> Option<String>, agent_id: &str) -> Result<PathBuf> {
    let base = agent_socket_path_with(lookup, agent_id)?;
    Ok(base.with_file_name("swarm.sock"))
}

/// Resolves the `swarm` socket to connect to: `EGREGORE_SWARM_SOCKET` when set and non-empty,
/// falling back to `$XDG_RUNTIME_DIR/egregore/swarm.sock`.
///
/// # Errors
///
/// Returns [`Error::Config`] if `EGREGORE_SWARM_SOCKET` is unset and neither `XDG_RUNTIME_DIR` nor `HOME` is set.
pub fn resolve_swarm_socket_path() -> Result<PathBuf> {
    resolve_swarm_socket_path_with(|name| std::env::var(name).ok())
}

/// Resolves the `swarm` socket path using `lookup` for environment variable queries.
///
/// # Errors
///
/// Returns [`Error::Config`] if `EGREGORE_SWARM_SOCKET` is unset and neither `XDG_RUNTIME_DIR` nor `HOME` is set.
pub fn resolve_swarm_socket_path_with(lookup: impl Fn(&str) -> Option<String>) -> Result<PathBuf> {
    if let Some(override_path) = lookup(SWARM_SOCKET_ENV).filter(|p| !p.trim().is_empty()) {
        return Ok(PathBuf::from(override_path));
    }
    runtime_socket_path_with(lookup, "swarm")
}

/// Resolves a service Unix socket path using `lookup` for environment variable queries.
///
/// # Errors
///
/// Returns [`Error::Validation`] if `service` is invalid, or [`Error::Config`] if neither
/// `XDG_RUNTIME_DIR` nor `HOME` is set.
pub fn runtime_socket_path_with(lookup: impl Fn(&str) -> Option<String>, service: &str) -> Result<PathBuf> {
    if service.is_empty() || !service.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
        return Err(Error::Validation(format!("invalid runtime socket service name `{service}`")));
    }
    xdg_path_with(lookup, "XDG_RUNTIME_DIR", &[".cache"], &format!("{service}.sock"), "the runtime socket")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{
        SWARM_SOCKET_ENV, agent_socket_path_with, agent_swarm_socket_path_with, resolve_swarm_socket_path_with,
        runtime_socket_path, runtime_socket_path_with, xdg_path, xdg_path_with,
    };
    use crate::error::Error;

    #[test]
    fn xdg_path_prefers_xdg_env_var_when_non_empty() {
        // Setup
        let lookup = |name: &str| match name {
            "XDG_STATE_HOME" => Some("/custom/state".to_owned()),
            "HOME" => Some("/home/user".to_owned()),
            _ => None,
        };

        // Execute
        let resolved =
            xdg_path_with(lookup, "XDG_STATE_HOME", &[".local", "state"], "daemon.log", "test").expect("resolved path");

        // Assert
        assert_eq!(resolved, PathBuf::from("/custom/state/egregore/daemon.log"));
    }

    #[test]
    fn xdg_path_falls_back_to_home_when_xdg_var_is_empty_or_unset() {
        // Setup
        let empty_xdg = |name: &str| match name {
            "XDG_CONFIG_HOME" => Some(String::new()),
            "HOME" => Some("/home/user".to_owned()),
            _ => None,
        };
        let missing_xdg = |name: &str| (name == "HOME").then(|| "/home/user".to_owned());

        // Execute
        let from_empty = xdg_path_with(empty_xdg, "XDG_CONFIG_HOME", &[".config"], "secrets.env", "test")
            .expect("fallback from empty");
        let from_missing = xdg_path_with(missing_xdg, "XDG_CONFIG_HOME", &[".config"], "secrets.env", "test")
            .expect("fallback from missing");

        // Assert
        assert_eq!(from_empty, PathBuf::from("/home/user/.config/egregore/secrets.env"));
        assert_eq!(from_missing, PathBuf::from("/home/user/.config/egregore/secrets.env"));
    }

    #[test]
    fn xdg_path_errors_when_both_xdg_and_home_are_missing() {
        // Setup
        let lookup = |_: &str| None;

        // Execute
        let err = xdg_path_with(lookup, "XDG_CACHE_HOME", &[".cache"], "token.json", "token cache")
            .expect_err("missing env vars must fail");

        // Assert
        assert!(matches!(err, Error::Config(msg) if msg.contains("XDG_CACHE_HOME") && msg.contains("HOME")));
    }

    #[test]
    fn runtime_socket_path_validates_service_name_and_uses_runtime_dir() {
        // Setup
        let lookup = |name: &str| (name == "XDG_RUNTIME_DIR").then(|| "/run/user/1000".to_owned());

        // Execute
        let path = runtime_socket_path_with(lookup, "divining-1").expect("valid socket path");

        // Assert
        assert_eq!(path, PathBuf::from("/run/user/1000/egregore/divining-1.sock"));
        assert!(runtime_socket_path_with(lookup, "").is_err());
        assert!(runtime_socket_path_with(lookup, "../escape").is_err());
        assert!(runtime_socket_path_with(lookup, "a/b").is_err());
    }

    #[test]
    fn an_agents_sockets_live_in_a_directory_of_their_own() {
        // Setup
        let lookup = |name: &str| (name == "XDG_RUNTIME_DIR").then(|| "/run/user/1000".to_owned());

        // Execute
        let path = agent_socket_path_with(lookup, "421-ldthmrgp").expect("agent socket path");
        let swarm_path = agent_swarm_socket_path_with(lookup, "aeon").expect("agent swarm socket path");

        // Assert
        assert_eq!(path, PathBuf::from("/run/user/1000/egregore/agents/421-ldthmrgp/board.sock"));
        assert_eq!(swarm_path, PathBuf::from("/run/user/1000/egregore/agents/aeon/swarm.sock"));
        assert!(agent_socket_path_with(lookup, "../divining").is_err());
        assert!(agent_swarm_socket_path_with(lookup, "../swarm").is_err());
    }

    #[test]
    fn resolve_swarm_socket_path_prefers_agent_override_and_falls_back_to_swarm_sock() {
        // Setup
        let with_override = |name: &str| match name {
            SWARM_SOCKET_ENV => Some("/run/user/1000/egregore/agents/aeon/swarm.sock".to_owned()),
            "XDG_RUNTIME_DIR" => Some("/run/user/1000".to_owned()),
            _ => None,
        };
        let without_override = |name: &str| (name == "XDG_RUNTIME_DIR").then(|| "/run/user/1000".to_owned());

        // Execute
        let overridden = resolve_swarm_socket_path_with(with_override).expect("override");
        let fallback = resolve_swarm_socket_path_with(without_override).expect("fallback");

        // Assert
        assert_eq!(overridden, PathBuf::from("/run/user/1000/egregore/agents/aeon/swarm.sock"));
        assert_eq!(fallback, PathBuf::from("/run/user/1000/egregore/swarm.sock"));
    }

    #[test]
    fn xdg_path_and_runtime_socket_path_delegate_to_process_env() {
        // Setup / Execute
        let state = xdg_path("XDG_STATE_HOME", &[".local", "state"], "probe.log", "test").expect("state path");
        let sock = runtime_socket_path("probe").expect("runtime socket path");

        // Assert
        assert!(state.ends_with("egregore/probe.log"), "got {}", state.display());
        assert!(sock.ends_with("egregore/probe.sock"), "got {}", sock.display());
    }
}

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

/// Resolves the socket the daemon serves for one agent, `$XDG_RUNTIME_DIR/egregore/agents/<agent-id>.sock`.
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
    let name = service.file_name().ok_or_else(|| Error::Validation(format!("invalid agent id `{agent_id}`")))?;
    Ok(service.with_file_name("agents").join(name))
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

    use super::{agent_socket_path_with, runtime_socket_path, runtime_socket_path_with, xdg_path, xdg_path_with};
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
    fn an_agent_socket_lives_in_the_agents_directory_under_its_name() {
        // Setup
        let lookup = |name: &str| (name == "XDG_RUNTIME_DIR").then(|| "/run/user/1000".to_owned());

        // Execute
        let path = agent_socket_path_with(lookup, "421-ldthmrgp").expect("agent socket path");

        // Assert
        assert_eq!(path, PathBuf::from("/run/user/1000/egregore/agents/421-ldthmrgp.sock"));
        assert!(agent_socket_path_with(lookup, "../divining").is_err());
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

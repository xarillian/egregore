//! Reads the Docker Compose projects on this host from the labels Compose puts on containers and networks.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::Command;

use egregore_config::compose::ComposeProject;
use egregore_contracts::error::{Error, Result};

const PROJECT_LABEL: &str = "label=com.docker.compose.project";
const CONTAINER_FORMAT: &str =
    "{{.Label \"com.docker.compose.project\"}}\t{{.Label \"com.docker.compose.project.working_dir\"}}";
const NETWORK_FORMAT: &str = "{{.Label \"com.docker.compose.project\"}}\t{{.Name}}";

/// Lists every Compose project that still has a container, stopped ones included, with its networks. Returns `None`
/// when `docker` is not installed.
///
/// # Errors
///
/// Returns [`Error::Config`] when `docker` fails, such as when its daemon is not running or refuses this user.
pub fn compose_projects() -> Result<Option<Vec<ComposeProject>>> {
    let Some(containers) = docker(&["ps", "--all", "--filter", PROJECT_LABEL, "--format", CONTAINER_FORMAT])? else {
        return Ok(None);
    };
    let networks =
        docker(&["network", "ls", "--filter", PROJECT_LABEL, "--format", NETWORK_FORMAT])?.unwrap_or_default();
    Ok(Some(group_by_project(&containers, &networks)))
}

/// Groups `docker ps` lines (`<project>\t<working dir>`) and `docker network ls` lines (`<project>\t<network>`) by
/// project. A project with networks and no container left has no working directory.
fn group_by_project(containers: &str, networks: &str) -> Vec<ComposeProject> {
    let mut projects: BTreeMap<&str, ComposeProject> = BTreeMap::new();
    for (name, working_dir) in containers.lines().filter_map(|line| line.split_once('\t')) {
        let project = projects.entry(name).or_insert_with(|| empty_project(name));
        project.working_dir = Some(PathBuf::from(working_dir));
        project.containers += 1;
    }
    for (name, network) in networks.lines().filter_map(|line| line.split_once('\t')) {
        projects.entry(name).or_insert_with(|| empty_project(name)).networks.push(network.to_owned());
    }
    projects.into_values().collect()
}

fn empty_project(name: &str) -> ComposeProject {
    ComposeProject { name: name.to_owned(), working_dir: None, containers: 0, networks: Vec::new() }
}

/// Runs `docker` with `args` and returns its stdout, or `None` when `docker` is not installed.
fn docker(args: &[&str]) -> Result<Option<String>> {
    let output = match Command::new("docker").args(args).output() {
        Ok(output) => output,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(Error::Config(format!("cannot run docker: {err}"))),
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Config(format!(
            "docker {} exited with {}: {}",
            args.first().map_or("", |arg| arg),
            output.status,
            stderr.trim()
        )));
    }
    Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use egregore_config::compose::ComposeProject;

    use super::group_by_project;

    #[test]
    fn containers_and_networks_group_under_their_project() {
        // Setup
        let containers = "app-409\t/repo/.agents/worktrees/409-login\napp-409\t/repo/.agents/worktrees/409-login\n";
        let networks = "app-409\tapp-409_default\napp-487\tapp-487_default\n";

        // Execute
        let projects = group_by_project(containers, networks);

        // Assert
        assert_eq!(
            projects,
            [
                ComposeProject {
                    name: "app-409".to_owned(),
                    working_dir: Some(PathBuf::from("/repo/.agents/worktrees/409-login")),
                    containers: 2,
                    networks: vec!["app-409_default".to_owned()],
                },
                ComposeProject {
                    name: "app-487".to_owned(),
                    working_dir: None,
                    containers: 0,
                    networks: vec!["app-487_default".to_owned()],
                },
            ]
        );
    }
}

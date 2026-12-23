//! Builds each project's dependency graph from its tracker and keeps its JSON drawing on disk matching the tracker,
//! for the Herdr pane to draw.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub use egregore_contracts::files::Publication;
use egregore_contracts::files::write_if_changed;
use egregore_factory_graph::{DependencyGraph, GraphRegistry, render_drawing};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::RepoId;

use crate::daemon::ProjectHandle;

/// Returns where `repo`'s drawing lives under `dir`: `<dir>/<owner>/<name>.json`.
#[must_use]
pub fn drawing_path(dir: &Path, repo: &RepoId) -> PathBuf {
    dir.join(format!("{repo}.json"))
}

/// Reads `project`'s issues and blocking relations from its tracker and writes its drawing to `drawing`, leaving a
/// file that already matches untouched.
///
/// # Errors
///
/// Returns the tracker's error when its issues or relations cannot be read, or [`egregore_factory_rules::error::Error::Io`]
/// when the file cannot be written.
pub fn publish_graph(
    project: &ProjectHandle<'_>,
    drawing: &Path,
    registry: Option<&GraphRegistry>,
) -> Result<Publication> {
    let issues = project.tracker.list_blocking_relations(project.config.graph.finished)?;
    let graph = DependencyGraph::from_relations(&project.repo.to_string(), issues);
    if let Some(registry) = registry {
        registry.update(graph.to_snapshot());
    }
    Ok(write_if_changed(drawing, &render_drawing(&graph)?, None)?)
}

/// Rebuilds each project's graph under `dir` and logs each one that changed. A project whose tracker cannot be read is
/// logged and skipped, since the graph is a view of the tracker and must never stop a pass. The registry drops projects
/// not in `projects`, while their drawings stay on disk.
///
/// # Errors
///
/// Returns an error only when the daemon log cannot be written.
pub(crate) fn refresh_graphs(
    projects: &[ProjectHandle<'_>],
    dir: &Path,
    registry: Option<&GraphRegistry>,
    log: &dyn DaemonLog,
) -> Result<()> {
    if let Some(registry) = registry {
        let polled: BTreeSet<String> = projects.iter().map(|project| project.repo.to_string()).collect();
        registry.retain(|project| polled.contains(project));
    }
    for project in projects {
        let drawing = drawing_path(dir, &project.repo);
        match publish_graph(project, &drawing, registry) {
            Ok(Publication::Written) => {
                log.record(&DaemonEvent::DependencyGraphRebuilt { repo: &project.repo, drawing: &drawing })?;
            }
            Ok(Publication::Unchanged) => {}
            Err(error) => log.record(&DaemonEvent::CallFailed {
                repo: Some(&project.repo),
                call: "rebuild the dependency graph",
                error: &error,
            })?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    use egregore_factory_forge::github::GitHubAdapter;
    use egregore_factory_graph::{DependencyGraph, GraphRegistry};
    use egregore_factory_rules::config::ProjectConfig;
    use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
    use egregore_factory_rules::error::Result;
    use egregore_factory_rules::ports::RepoId;

    use super::refresh_graphs;
    use crate::daemon::ProjectHandle;

    #[derive(Default)]
    struct Lines(RefCell<Vec<String>>);

    impl DaemonLog for Lines {
        fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
            self.0.borrow_mut().push(event.describe(&|secs| secs.to_string()));
            Ok(())
        }

        fn local_time(&self, epoch_secs: u64) -> String {
            epoch_secs.to_string()
        }

        fn path(&self) -> Option<&Path> {
            None
        }
    }

    #[test]
    fn a_refresh_drops_departed_projects_and_logs_a_tracker_it_cannot_read() {
        // Setup
        let registry = GraphRegistry::new();
        for project in ["acme/app", "acme/gone"] {
            registry.update(DependencyGraph::from_relations(project, Vec::new()).to_snapshot());
        }
        let repo = RepoId::parse("acme/app").expect("repo");
        let unreachable = GitHubAdapter::with_urls(repo.clone(), "http://127.0.0.1:9", "http://127.0.0.1:9", "tok");
        let project = ProjectHandle {
            repo,
            path: PathBuf::from("/nonexistent"),
            config: ProjectConfig::parse("default_branch = \"main\"\n").expect("manifest"),
            tracker: &unreachable,
            forge: &unreachable,
        };
        let log = Lines::default();

        // Execute
        let refreshed = refresh_graphs(&[project], Path::new("/nonexistent"), Some(&registry), &log);

        // Assert
        assert!(refreshed.is_ok(), "{refreshed:?}");
        assert_eq!(registry.projects(), ["acme/app"]);
        let lines = log.0.borrow();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("rebuild the dependency graph"), "{lines:?}");
    }
}

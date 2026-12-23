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

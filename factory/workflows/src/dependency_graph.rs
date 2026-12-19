//! Builds each project's dependency graph from its tracker and keeps its JSON drawing on disk matching the tracker,
//! for the Herdr pane to draw.

use std::fs;
use std::path::{Path, PathBuf};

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

/// Whether publishing a graph changed its drawing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Publication {
    Written,
    /// The drawing already held this graph.
    Unchanged,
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
    let graph =
        DependencyGraph::from_relations(project.tracker.list_blocking_relations(project.config.graph.finished)?);
    if let Some(registry) = registry {
        registry.update(graph.to_snapshot(&project.repo.to_string()));
    }
    write_if_changed(drawing, &render_drawing(&graph, &project.repo.to_string())?)
}

/// Writes `text` to `path` unless the file already holds it, replacing the file whole so a reader never sees half of
/// it.
fn write_if_changed(path: &Path, text: &str) -> Result<Publication> {
    if fs::read(path).ok().as_deref() == Some(text.as_bytes()) {
        return Ok(Publication::Unchanged);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut draft = path.as_os_str().to_owned();
    draft.push(".part");
    fs::write(&draft, text)?;
    fs::rename(&draft, path)?;
    Ok(Publication::Written)
}

/// Rebuilds each project's graph under `dir` and logs each one that changed. A project whose tracker cannot be read is
/// logged and skipped, since the graph is a view of the tracker and must never stop a pass.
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

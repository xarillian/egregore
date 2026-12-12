//! Builds each project's dependency graph from its tracker and keeps the copies on disk matching the tracker: an
//! HTML page for a browser and a JSON drawing for the Herdr pane.

use std::fs;
use std::path::{Path, PathBuf};

use egregore_domain::daemon_log::DaemonEvent;
use egregore_domain::dependency_graph::{DependencyGraph, render_drawing, render_html};
use egregore_domain::error::Result;
use egregore_domain::ports::{DaemonLog, RepoId};

use crate::daemon::ProjectHandle;

/// Where one project's graph files live: `<dir>/<owner>/<name>.html` and `.json` beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphFiles {
    pub page: PathBuf,
    pub drawing: PathBuf,
}

impl GraphFiles {
    /// Returns the files of `repo`'s graph under `dir`.
    #[must_use]
    pub fn under(dir: &Path, repo: &RepoId) -> Self {
        Self { page: dir.join(format!("{repo}.html")), drawing: dir.join(format!("{repo}.json")) }
    }
}

/// Whether publishing a graph changed its files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Publication {
    Written,
    /// The files already held this graph.
    Unchanged,
}

/// Reads `project`'s issues and blocking relations from its tracker and writes its graph into `files`, leaving a file
/// that already matches untouched.
///
/// # Errors
///
/// Returns the tracker's error when its issues or relations cannot be read, or [`egregore_domain::error::Error::Io`]
/// when a file cannot be written.
pub fn publish_graph(project: &ProjectHandle<'_>, files: &GraphFiles) -> Result<Publication> {
    let graph =
        DependencyGraph::from_relations(project.tracker.list_blocking_relations(project.config.graph.finished)?);
    let name = project.repo.to_string();
    let page = write_if_changed(&files.page, &render_html(&graph, &name))?;
    let drawing = write_if_changed(&files.drawing, &render_drawing(&graph, &name)?)?;
    Ok(if page == Publication::Written || drawing == Publication::Written {
        Publication::Written
    } else {
        Publication::Unchanged
    })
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
pub(crate) fn refresh_graphs(projects: &[ProjectHandle<'_>], dir: &Path, log: &dyn DaemonLog) -> Result<()> {
    for project in projects {
        let files = GraphFiles::under(dir, &project.repo);
        match publish_graph(project, &files) {
            Ok(Publication::Written) => {
                log.record(&DaemonEvent::DependencyGraphRebuilt { repo: &project.repo, page: &files.page })?;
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

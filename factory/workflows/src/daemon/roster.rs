//! The projects a looping daemon polls. A fixed list stays as given. A [`ManifestRoster`] re-reads each project's
//! manifest before every pass, so an edit to `.agents/egregore.toml` takes effect without a restart.

use std::fmt;
use std::path::{Path, PathBuf};

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{CodeForge, IssueTracker, RepoId};

use super::ProjectHandle;

/// The projects each pass of [`super::run_loop_with_context`] runs over.
pub trait ProjectRoster {
    /// Brings the projects up to date before a pass, passing each change to `record`.
    fn reload(&mut self, record: &mut dyn FnMut(&DaemonEvent<'_>));

    /// Returns the projects the next pass runs over.
    fn handles(&self) -> Vec<ProjectHandle<'_>>;
}

impl ProjectRoster for &[ProjectHandle<'_>] {
    fn reload(&mut self, _record: &mut dyn FnMut(&DaemonEvent<'_>)) {}

    fn handles(&self) -> Vec<ProjectHandle<'_>> {
        self.to_vec()
    }
}

/// A project with the tracker and forge its manifest chose.
pub struct OwnedProject {
    pub repo: RepoId,
    pub path: PathBuf,
    pub config: ProjectConfig,
    pub tracker: Box<dyn IssueTracker>,
    pub forge: Box<dyn CodeForge>,
}

impl fmt::Debug for OwnedProject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnedProject").field("repo", &self.repo).field("path", &self.path).finish_non_exhaustive()
    }
}

impl OwnedProject {
    /// Returns the handle a pass reads this project through.
    #[must_use]
    pub fn handle(&self) -> ProjectHandle<'_> {
        ProjectHandle {
            repo: self.repo.clone(),
            path: self.path.clone(),
            config: self.config.clone(),
            tracker: self.tracker.as_ref(),
            forge: self.forge.as_ref(),
        }
    }
}

/// Builds a project's tracker and forge from a changed manifest, or refuses a manifest the daemon cannot run.
pub type ConnectProject<'a> = &'a dyn Fn(&RepoId, &Path, ProjectConfig) -> Result<OwnedProject>;

/// Projects rebuilt from their manifests whenever a manifest changes between passes.
pub struct ManifestRoster<'a> {
    projects: Vec<Watched>,
    connect: ConnectProject<'a>,
}

impl fmt::Debug for ManifestRoster<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let projects: Vec<&OwnedProject> = self.projects.iter().map(|watched| &watched.project).collect();
        f.debug_struct("ManifestRoster").field("projects", &projects).finish_non_exhaustive()
    }
}

impl<'a> ManifestRoster<'a> {
    /// Watches the manifests of `projects`, rebuilding a project through `connect` when its manifest changes.
    #[must_use]
    pub fn new(projects: Vec<OwnedProject>, connect: ConnectProject<'a>) -> Self {
        Self { projects: projects.into_iter().map(|project| Watched { project, refusal: None }).collect(), connect }
    }
}

impl ProjectRoster for ManifestRoster<'_> {
    fn reload(&mut self, record: &mut dyn FnMut(&DaemonEvent<'_>)) {
        for watched in &mut self.projects {
            watched.reload(self.connect, record);
        }
    }

    fn handles(&self) -> Vec<ProjectHandle<'_>> {
        self.projects.iter().map(|watched| watched.project.handle()).collect()
    }
}

/// A project and the last refusal of its manifest, so a manifest that stays invalid is reported once.
struct Watched {
    project: OwnedProject,
    refusal: Option<String>,
}

impl Watched {
    fn reload(&mut self, connect: ConnectProject<'_>, record: &mut dyn FnMut(&DaemonEvent<'_>)) {
        let manifest = ProjectConfig::manifest_path(&self.project.path);
        match self.reread(connect) {
            Ok(None) => self.refusal = None,
            Ok(Some(project)) => {
                self.project = project;
                self.refusal = None;
                record(&DaemonEvent::ManifestReloaded { repo: &self.project.repo, manifest: &manifest });
            }
            Err(error) => {
                let refusal = error.to_string();
                if self.refusal.as_ref() != Some(&refusal) {
                    record(&DaemonEvent::ManifestRefused {
                        repo: &self.project.repo,
                        manifest: &manifest,
                        error: &error,
                    });
                    self.refusal = Some(refusal);
                }
            }
        }
    }

    /// Returns the project rebuilt from its manifest, or `None` while the manifest still reads as the running one.
    fn reread(&self, connect: ConnectProject<'_>) -> Result<Option<OwnedProject>> {
        let config = ProjectConfig::load_from_repo(&self.project.path)?;
        if config == self.project.config {
            return Ok(None);
        }
        connect(&self.project.repo, &self.project.path, config).map(Some)
    }
}

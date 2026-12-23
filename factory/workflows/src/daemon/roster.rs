//! The machine config and projects a looping daemon runs by. A [`FixedRoster`] stays as given. A [`MachineRoster`]
//! re-reads the machine config and each project's manifest before every pass, so an edit to either takes effect without
//! a restart.

use std::fmt;
use std::path::{Path, PathBuf};

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{CodeForge, IssueTracker, RepoId};

use super::ProjectHandle;

/// The machine config and the projects each pass of a [`super::FactoryController`] runs by.
pub trait ProjectRoster {
    /// Brings the config and the projects up to date before a pass, passing each change to `record`.
    fn reload(&mut self, record: &mut dyn FnMut(&DaemonEvent<'_>));

    /// Returns the machine config the next pass runs by.
    fn config(&self) -> &DaemonConfig;

    /// Returns the projects the next pass runs over.
    fn handles(&self) -> Vec<ProjectHandle<'_>>;
}

/// A machine config and projects that never change.
#[derive(Debug, Clone, Copy)]
pub struct FixedRoster<'a> {
    pub config: &'a DaemonConfig,
    pub projects: &'a [ProjectHandle<'a>],
}

impl ProjectRoster for FixedRoster<'_> {
    fn reload(&mut self, _record: &mut dyn FnMut(&DaemonEvent<'_>)) {}

    fn config(&self) -> &DaemonConfig {
        self.config
    }

    fn handles(&self) -> Vec<ProjectHandle<'_>> {
        self.projects.to_vec()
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
    /// Returns whether this is `repo` checked out at `path`.
    #[must_use]
    pub fn is_at(&self, repo: &RepoId, path: &Path) -> bool {
        self.repo == *repo && self.path == path
    }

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
        f.debug_struct("ManifestRoster").field("projects", &self.projects()).finish_non_exhaustive()
    }
}

impl<'a> ManifestRoster<'a> {
    /// Watches the manifests of `projects`, rebuilding a project through `connect` when its manifest changes.
    #[must_use]
    pub fn new(projects: Vec<OwnedProject>, connect: ConnectProject<'a>) -> Self {
        Self { projects: projects.into_iter().map(Watched::new).collect(), connect }
    }
}

impl ManifestRoster<'_> {
    fn reload(&mut self, record: &mut dyn FnMut(&DaemonEvent<'_>)) {
        for watched in &mut self.projects {
            watched.reload(self.connect, record);
        }
    }

    fn handles(&self) -> Vec<ProjectHandle<'_>> {
        self.projects.iter().map(|watched| watched.project.handle()).collect()
    }

    fn projects(&self) -> Vec<&OwnedProject> {
        self.projects.iter().map(|watched| &watched.project).collect()
    }

    /// Watches `projects` instead. One that was already watched at the same path keeps its standing refusal, so a
    /// manifest that stays invalid is not reported again.
    fn replace(&mut self, projects: Vec<OwnedProject>) {
        let mut earlier = std::mem::take(&mut self.projects);
        self.projects = projects
            .into_iter()
            .map(|project| {
                let same = earlier.iter().position(|watched| watched.project.is_at(&project.repo, &project.path));
                let refusal = same.map(|index| earlier.swap_remove(index).refusal).unwrap_or_default();
                Watched { project, refusal }
            })
            .collect();
    }
}

/// Builds what a changed machine config needs and puts it in force, returning its projects, or changes nothing and
/// returns why the config cannot be applied. It receives the config and the projects running now.
pub type ApplyMachine<'a> = &'a dyn Fn(&DaemonConfig, &[&OwnedProject]) -> Result<Vec<OwnedProject>>;

/// The machine config at a path, applied as a whole whenever it changes between passes, and the projects it lists,
/// rebuilt whenever a manifest changes.
pub struct MachineRoster<'a> {
    path: PathBuf,
    config: DaemonConfig,
    projects: ManifestRoster<'a>,
    apply: ApplyMachine<'a>,
    refusal: Refusal,
}

impl fmt::Debug for MachineRoster<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MachineRoster")
            .field("path", &self.path)
            .field("projects", &self.projects)
            .finish_non_exhaustive()
    }
}

impl<'a> MachineRoster<'a> {
    /// Watches the machine config at `path`, which the daemon runs as `config` over `projects`, putting a changed one in
    /// force through `apply`.
    #[must_use]
    pub fn new(path: PathBuf, config: DaemonConfig, projects: ManifestRoster<'a>, apply: ApplyMachine<'a>) -> Self {
        Self { path, config, projects, apply, refusal: Refusal::default() }
    }

    fn reload_machine(&mut self, record: &mut dyn FnMut(&DaemonEvent<'_>)) {
        match self.reread() {
            Ok(None) => self.refusal.clear(),
            Ok(Some((config, projects))) => {
                self.config = config;
                self.projects.replace(projects);
                self.refusal.clear();
                record(&DaemonEvent::MachineConfigReloaded { config: &self.path });
            }
            Err(error) => {
                if self.refusal.is_news(&error) {
                    record(&DaemonEvent::MachineConfigRefused { config: &self.path, error: &error });
                }
            }
        }
    }

    /// Returns a changed config with its projects once it is in force, or `None` while the file still reads as the
    /// running one.
    fn reread(&self) -> Result<Option<(DaemonConfig, Vec<OwnedProject>)>> {
        let config = DaemonConfig::load(&self.path)?;
        if config == self.config {
            return Ok(None);
        }
        let projects = (self.apply)(&config, &self.projects.projects())?;
        Ok(Some((config, projects)))
    }
}

impl ProjectRoster for MachineRoster<'_> {
    fn reload(&mut self, record: &mut dyn FnMut(&DaemonEvent<'_>)) {
        self.reload_machine(record);
        self.projects.reload(record);
    }

    fn config(&self) -> &DaemonConfig {
        &self.config
    }

    fn handles(&self) -> Vec<ProjectHandle<'_>> {
        self.projects.handles()
    }
}

/// The last reason a file was refused, so a file that stays invalid is reported once.
#[derive(Default)]
struct Refusal(Option<String>);

impl Refusal {
    fn clear(&mut self) {
        self.0 = None;
    }

    /// Notes `error` and returns whether it differs from the standing refusal.
    fn is_news(&mut self, error: &Error) -> bool {
        let reason = error.to_string();
        let news = self.0.as_ref() != Some(&reason);
        self.0 = Some(reason);
        news
    }
}

/// A project and the standing refusal of its manifest.
struct Watched {
    project: OwnedProject,
    refusal: Refusal,
}

impl Watched {
    fn new(project: OwnedProject) -> Self {
        Self { project, refusal: Refusal::default() }
    }

    fn reload(&mut self, connect: ConnectProject<'_>, record: &mut dyn FnMut(&DaemonEvent<'_>)) {
        let manifest = ProjectConfig::manifest_path(&self.project.path);
        match self.reread(connect) {
            Ok(None) => self.refusal.clear(),
            Ok(Some(project)) => {
                self.project = project;
                self.refusal.clear();
                record(&DaemonEvent::ManifestReloaded { repo: &self.project.repo, manifest: &manifest });
            }
            Err(error) => {
                if self.refusal.is_news(&error) {
                    record(&DaemonEvent::ManifestRefused {
                        repo: &self.project.repo,
                        manifest: &manifest,
                        error: &error,
                    });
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::path::{Path, PathBuf};

    use egregore_factory_forge::github::GitHubAdapter;
    use egregore_factory_rules::config::ProjectConfig;
    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::error::{Error, Result};
    use egregore_factory_rules::ports::RepoId;
    use egregore_test_support::temp_socket_dir;

    use super::{MachineRoster, ManifestRoster, OwnedProject, ProjectRoster as _};

    const STARTED_WITH: &str = "poll_interval_secs = 60\n";

    /// A machine config and a checkout of `acme/app` in a directory of their own, and what the apply hook does.
    struct Machine {
        dir: PathBuf,
        /// Why the hook refuses every config, or `None` while it accepts them.
        broken: RefCell<Option<&'static str>>,
        /// The interval of each config the hook received, and the projects then running.
        applied: RefCell<Vec<(u64, Vec<String>)>>,
    }

    impl Machine {
        fn new() -> Self {
            let machine =
                Self { dir: temp_socket_dir("roster"), broken: RefCell::default(), applied: RefCell::default() };
            fs::create_dir_all(machine.dir.join(".agents")).expect("scratch");
            machine.write_manifest("default_branch = \"main\"\n");
            machine.write(STARTED_WITH);
            machine
        }

        fn config_path(&self) -> PathBuf {
            self.dir.join("config.toml")
        }

        fn write(&self, config: &str) {
            fs::write(self.config_path(), config).expect("machine config");
        }

        fn write_manifest(&self, manifest: &str) {
            fs::write(self.dir.join(".agents/egregore.toml"), manifest).expect("manifest");
        }

        fn project(&self, repo: &str) -> OwnedProject {
            let repo = RepoId::parse(repo).expect("repo");
            connect(&repo, &self.dir, ProjectConfig::parse("default_branch = \"main\"\n").expect("manifest"))
                .expect("project")
        }

        fn apply(&self, config: &DaemonConfig, running: &[&OwnedProject]) -> Result<Vec<OwnedProject>> {
            let running = running.iter().map(|project| project.repo.to_string()).collect();
            self.applied.borrow_mut().push((config.poll_interval_secs, running));
            match *self.broken.borrow() {
                Some(reason) => Err(Error::Config(reason.to_owned())),
                None => Ok(config.projects.iter().map(|entry| self.project(&entry.repo)).collect()),
            }
        }

        /// Reloads a roster running `acme/app` once after each of `edits`, returning the lines each reload logged and
        /// the interval and projects it ended on.
        fn reloads(&self, edits: &[&dyn Fn()]) -> (Vec<Vec<String>>, u64, Vec<String>) {
            let apply = |config: &DaemonConfig, running: &[&OwnedProject]| self.apply(config, running);
            let started = DaemonConfig::parse(STARTED_WITH).expect("machine config");
            let projects = ManifestRoster::new(vec![self.project("acme/app")], &connect);
            let mut roster = MachineRoster::new(self.config_path(), started, projects, &apply);
            let logged = edits
                .iter()
                .map(|edit| {
                    edit();
                    let mut lines = Vec::new();
                    roster.reload(&mut |event| lines.push(event.describe(&|secs| secs.to_string())));
                    lines
                })
                .collect();
            let repos = roster.handles().iter().map(|project| project.repo.to_string()).collect();
            (logged, roster.config().poll_interval_secs, repos)
        }

        fn reloaded(&self) -> String {
            format!("Reloaded the machine config from {}.", self.config_path().display())
        }

        fn refused(&self) -> String {
            format!("Kept the last valid machine config, because {} cannot be applied: ", self.config_path().display())
        }
    }

    impl Drop for Machine {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.dir));
        }
    }

    fn connect(repo: &RepoId, path: &Path, config: ProjectConfig) -> Result<OwnedProject> {
        let github = || GitHubAdapter::with_urls(repo.clone(), "http://127.0.0.1:9", "http://127.0.0.1:9", "tok");
        Ok(OwnedProject {
            repo: repo.clone(),
            path: path.to_path_buf(),
            config,
            tracker: Box::new(github()),
            forge: Box::new(github()),
        })
    }

    #[test]
    fn a_file_that_still_reads_as_the_running_config_logs_and_applies_nothing() {
        // Setup
        let machine = Machine::new();

        // Execute
        let (logged, interval, repos) =
            machine.reloads(&[&|| {}, &|| machine.write("# a comment\npoll_interval_secs = 60\n")]);

        // Assert
        assert_eq!(logged, [Vec::<String>::new(), Vec::new()]);
        assert_eq!((interval, repos), (60, vec!["acme/app".to_owned()]));
        assert!(machine.applied.borrow().is_empty());
    }

    #[test]
    fn a_changed_file_is_applied_once_with_its_projects_and_logged_once() {
        // Setup
        let machine = Machine::new();
        let config =
            format!("poll_interval_secs = 90\n[projects.\"acme/web\"]\npath = \"{}\"\n", machine.dir.display());

        // Execute
        let (logged, interval, repos) = machine.reloads(&[&|| machine.write(&config), &|| {}]);

        // Assert
        assert_eq!(logged, [vec![machine.reloaded()], Vec::new()]);
        assert_eq!((interval, repos), (90, vec!["acme/web".to_owned()]));
        assert_eq!(*machine.applied.borrow(), [(90, vec!["acme/app".to_owned()])]);
    }

    #[test]
    fn a_broken_file_is_reported_once_until_its_error_changes_or_it_loads_again() {
        // Setup
        let machine = Machine::new();
        let broken = || machine.write("poll_interval_secs = 0\n");
        let missing = || fs::remove_file(machine.config_path()).expect("remove config");
        let restored = || machine.write(STARTED_WITH);

        // Execute
        let (logged, interval, repos) =
            machine.reloads(&[&broken, &|| {}, &|| {}, &missing, &broken, &restored, &broken]);

        // Assert
        let counts: Vec<usize> = logged.iter().map(Vec::len).collect();
        assert_eq!(counts, [1, 0, 0, 1, 1, 0, 1], "{logged:?}");
        assert!(logged.iter().flatten().all(|line| line.starts_with(&machine.refused())), "{logged:?}");
        assert_eq!((interval, repos), (60, vec!["acme/app".to_owned()]));
        assert!(machine.applied.borrow().is_empty());
    }

    #[test]
    fn a_config_that_cannot_be_applied_is_refused_whole_and_tried_again_on_the_next_reload() {
        // Setup
        let machine = Machine::new();
        let unreadable = || {
            machine.write("poll_interval_secs = 90\n");
            *machine.broken.borrow_mut() = Some("the App key cannot be read");
        };
        let readable = || *machine.broken.borrow_mut() = None;

        // Execute
        let (kept, interval, repos) = machine.reloads(&[&unreadable, &|| {}]);
        let (healed, healed_interval, _) = machine.reloads(&[&unreadable, &readable]);

        // Assert
        let refusal = format!("{}Configuration error: the App key cannot be read", machine.refused());
        assert_eq!(kept, [vec![refusal.clone()], Vec::new()]);
        assert_eq!((interval, repos), (60, vec!["acme/app".to_owned()]));
        assert_eq!(healed, [vec![refusal], vec![machine.reloaded()]]);
        assert_eq!(healed_interval, 90);
    }

    #[test]
    fn a_standing_manifest_refusal_is_not_repeated_after_the_machine_config_changes() {
        // Setup
        let machine = Machine::new();
        let config =
            format!("poll_interval_secs = 90\n[projects.\"acme/app\"]\npath = \"{}\"\n", machine.dir.display());

        // Execute
        let (logged, _, _) =
            machine.reloads(&[&|| machine.write_manifest("[pickup\n"), &|| machine.write(&config), &|| {}]);

        // Assert
        assert!(logged[0][0].starts_with("Kept the last valid manifest of acme/app"), "{logged:?}");
        assert_eq!(logged[1..], [vec![machine.reloaded()], Vec::new()]);
    }
}

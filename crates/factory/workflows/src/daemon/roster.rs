//! The machine config and projects a looping daemon runs by. A [`FixedRoster`] stays as given. A [`MachineRoster`]
//! re-reads the machine config and each project's manifest before every pass, so an edit to either takes effect without
//! a restart.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use egregore_factory_rules::config::{ManifestDefaults, ProjectConfig};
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
    fn reload(&mut self, defaults: &ManifestDefaults, record: &mut dyn FnMut(&DaemonEvent<'_>)) {
        for watched in &mut self.projects {
            watched.reload(defaults, self.connect, record);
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
                let same = earlier.iter_mut().find(|watched| watched.project.is_at(&project.repo, &project.path));
                let refusal = same.map(|watched| std::mem::take(&mut watched.refusal)).unwrap_or_default();
                Watched { project, refusal }
            })
            .collect();
    }
}

/// What a machine config that was just put in force runs over.
#[derive(Debug, Default)]
pub struct Applied {
    pub projects: Vec<OwnedProject>,
    /// What the config turns on that cannot work, such as a feature whose secret is missing.
    pub warnings: Vec<String>,
}

/// Builds what a changed machine config needs and puts it in force, or changes nothing and returns why the config cannot
/// be applied. It receives the config and the projects running now.
pub type ApplyMachine<'a> = &'a dyn Fn(&DaemonConfig, &[&OwnedProject]) -> Result<Applied>;

/// How long a changed machine config must stay the same before it counts as saved.
const SETTLE: Duration = Duration::from_millis(100);

/// How often a machine config that keeps changing is read before the daemon leaves it for the next pass.
const SETTLE_READS: usize = 20;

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
        let reread = self.reread();
        let refused = |error: &Error| record(&DaemonEvent::MachineConfigRefused { config: &self.path, error });
        if let Some((config, applied)) = self.refusal.settle(reread, refused) {
            self.config = config;
            self.projects.replace(applied.projects);
            record(&DaemonEvent::MachineConfigReloaded { config: &self.path });
            for warning in &applied.warnings {
                record(&DaemonEvent::MachineConfigWarning { warning });
            }
        }
    }

    /// Returns a changed config with what it runs over once it is in force, or `None` while the file still reads as the
    /// running one.
    fn reread(&self) -> Result<Option<(DaemonConfig, Applied)>> {
        if self.reads_as_running() {
            return Ok(None);
        }
        // An editor may truncate the file before it writes it, and an empty config is valid.
        wait_until_saved(&self.path)?;
        let config = DaemonConfig::load(&self.path)?;
        if config == self.config {
            return Ok(None);
        }
        let applied = (self.apply)(&config, &self.projects.projects())?;
        Ok(Some((config, applied)))
    }

    fn reads_as_running(&self) -> bool {
        DaemonConfig::load(&self.path).is_ok_and(|config| config == self.config)
    }
}

/// Waits until two reads of `path` in a row agree.
fn wait_until_saved(path: &Path) -> Result<()> {
    let unreadable = |err| Error::Config(format!("failed to read {}: {err}", path.display()));
    let mut before = fs::read(path).map_err(unreadable)?;
    for _ in 0..SETTLE_READS {
        thread::sleep(SETTLE);
        let now = fs::read(path).map_err(unreadable)?;
        if now == before {
            return Ok(());
        }
        before = now;
    }
    Err(Error::Config("the file keeps changing while the daemon reads it".to_owned()))
}

impl ProjectRoster for MachineRoster<'_> {
    fn reload(&mut self, record: &mut dyn FnMut(&DaemonEvent<'_>)) {
        self.reload_machine(record);
        self.projects.reload(&self.config.defaults, record);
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
    /// Returns what changed in a file just read, or calls `refused` when its error differs from the standing one. A
    /// file that reads as valid ends the standing refusal.
    fn settle<T>(&mut self, reread: Result<Option<T>>, refused: impl FnOnce(&Error)) -> Option<T> {
        match reread {
            Ok(changed) => {
                self.0 = None;
                changed
            }
            Err(error) => {
                let reason = Some(error.to_string());
                if self.0 != reason {
                    refused(&error);
                }
                self.0 = reason;
                None
            }
        }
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

    fn reload(
        &mut self,
        defaults: &ManifestDefaults,
        connect: ConnectProject<'_>,
        record: &mut dyn FnMut(&DaemonEvent<'_>),
    ) {
        let manifest = ProjectConfig::manifest_path(&self.project.path);
        let reread = self.reread(defaults, connect);
        let repo = &self.project.repo;
        let refused = |error: &Error| record(&DaemonEvent::ManifestRefused { repo, manifest: &manifest, error });
        if let Some(project) = self.refusal.settle(reread, refused) {
            self.project = project;
            record(&DaemonEvent::ManifestReloaded { repo: &self.project.repo, manifest: &manifest });
        }
    }

    /// Returns the project rebuilt from its manifest over `defaults`, or `None` while the two still read as the running
    /// config.
    fn reread(&self, defaults: &ManifestDefaults, connect: ConnectProject<'_>) -> Result<Option<OwnedProject>> {
        let config = ProjectConfig::load_layered(&self.project.path, defaults)?;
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
    use std::thread;
    use std::time::Duration;

    use egregore_factory_forge::github::GitHubAdapter;
    use egregore_factory_rules::config::ProjectConfig;
    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::error::{Error, Result};
    use egregore_factory_rules::ports::RepoId;
    use egregore_test_support::temp_socket_dir;

    use super::{Applied, FixedRoster, MachineRoster, ManifestRoster, OwnedProject, ProjectRoster as _};

    const STARTED_WITH: &str = "poll_interval_secs = 60\n";

    /// A machine config and a checkout of `acme/app` in a directory of their own, and what the apply hook does.
    struct Machine {
        dir: PathBuf,
        /// Why the hook refuses every config, or `None` while it accepts them.
        broken: RefCell<Option<&'static str>>,
        /// The interval of each config the hook received, and the projects then running.
        applied: RefCell<Vec<(u64, Vec<String>)>>,
        /// What the hook warns about in every config it accepts.
        warnings: Vec<String>,
    }

    impl Machine {
        fn new() -> Self {
            let machine = Self {
                dir: temp_socket_dir("roster"),
                broken: RefCell::default(),
                applied: RefCell::default(),
                warnings: Vec::new(),
            };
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

        fn apply(&self, config: &DaemonConfig, running: &[&OwnedProject]) -> Result<Applied> {
            let running = running.iter().map(|project| project.repo.to_string()).collect();
            self.applied.borrow_mut().push((config.poll_interval_secs, running));
            match *self.broken.borrow() {
                Some(reason) => Err(Error::Config(reason.to_owned())),
                None => Ok(Applied {
                    projects: config.projects.iter().map(|entry| self.project(&entry.repo)).collect(),
                    warnings: self.warnings.clone(),
                }),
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
                    roster.reload(&mut |event| lines.push(event.notice(&|secs| secs.to_string()).line));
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
    fn a_file_caught_halfway_through_a_save_is_applied_as_it_ends_up() {
        // Setup
        let machine = Machine::new();
        let path = machine.config_path();
        let truncate_then_write = || {
            machine.write("");
            let path = path.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(40));
                fs::write(path, "poll_interval_secs = 90\n").expect("finish the save");
            });
        };

        // Execute
        let (logged, interval, _) = machine.reloads(&[&truncate_then_write]);

        // Assert
        assert_eq!(logged, [vec![machine.reloaded()]]);
        assert_eq!(interval, 90);
        assert_eq!(machine.applied.borrow().len(), 1);
    }

    #[test]
    fn what_an_applied_config_cannot_do_is_logged_after_its_reload() {
        // Setup
        let mut machine = Machine::new();
        machine.warnings.push("TYPESAFE_API_KEY is not set".to_owned());

        // Execute
        let (logged, _, _) = machine.reloads(&[&|| machine.write("poll_interval_secs = 90\n"), &|| {}]);

        // Assert
        let warning = "The reloaded machine config needs attention: TYPESAFE_API_KEY is not set".to_owned();
        assert_eq!(logged, [vec![machine.reloaded(), warning], Vec::new()]);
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

    #[test]
    fn a_manifest_refusal_is_reported_again_for_another_project_at_the_same_path() {
        // Setup
        let machine = Machine::new();
        let config =
            format!("poll_interval_secs = 90\n[projects.\"acme/web\"]\npath = \"{}\"\n", machine.dir.display());

        // Execute
        let (logged, _, _) = machine.reloads(&[&|| machine.write_manifest("[pickup\n"), &|| machine.write(&config)]);

        // Assert
        assert!(logged[0][0].starts_with("Kept the last valid manifest of acme/app"), "{logged:?}");
        assert_eq!(logged[1].len(), 2, "{logged:?}");
        assert!(logged[1][1].starts_with("Kept the last valid manifest of acme/web"), "{logged:?}");
    }

    #[test]
    fn a_fixed_roster_hands_every_pass_the_projects_it_was_given() {
        // Setup
        let machine = Machine::new();
        let config = DaemonConfig::parse(STARTED_WITH).expect("machine config");
        let owned = [machine.project("acme/app"), machine.project("acme/web")];
        let projects = owned.each_ref().map(OwnedProject::handle);
        let roster = FixedRoster { config: &config, projects: &projects };

        // Execute
        let repos: Vec<String> = roster.handles().iter().map(|project| project.repo.to_string()).collect();

        // Assert
        assert_eq!(repos, ["acme/app", "acme/web"]);
    }
}

//! The machine config and projects a looping daemon runs by. A [`FixedRoster`] stays as given. A [`MachineRoster`]
//! re-reads the machine config, the archon files, and each project's manifest before every pass, so an edit to any of
//! them takes effect without a restart.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use egregore_factory_rules::archon_files::{archon_paths, archons_dir};
use egregore_factory_rules::config::{ManifestDefaults, ProjectConfig};
use egregore_factory_rules::daemon::{ArchonConfig, ArchonSource, DaemonConfig, ProjectEntry};
use egregore_factory_rules::daemon_log::{DaemonEvent, RefusedArchons};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{CodeForge, IssueTracker, RepoId};
use egregore_factory_rules::project_archons::{ProjectArchons, project_archon_paths, project_archons_dir};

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

/// How long changed config files must stay the same before they count as saved.
const SETTLE: Duration = Duration::from_millis(100);

/// How often files that keep changing are read before the daemon leaves them for the next pass.
const SETTLE_READS: usize = 20;

/// Identifies one checkout of one project: its repository and its path.
type Checkout = (String, PathBuf);

/// The machine config at a path and the archon files of the machine and its projects, applied as a whole whenever they
/// change between passes, and the projects the config lists, rebuilt whenever a manifest changes.
pub struct MachineRoster<'a> {
    path: PathBuf,
    /// The machine config and the machine's archons, without those of any project.
    machine: DaemonConfig,
    /// `machine` with the archons of its projects.
    config: DaemonConfig,
    /// The last archon files of each checkout that all loaded, as they are written.
    valid_archons: BTreeMap<Checkout, ProjectArchons>,
    projects: ManifestRoster<'a>,
    apply: ApplyMachine<'a>,
    /// The config files as they last read after a save.
    saved: Option<ConfigFiles>,
    /// Why the machine config was last refused.
    refusal: Refusal,
    /// Why the last config that loaded could not be put in force.
    unapplied: Refusal,
    archon_refusals: BTreeMap<Checkout, (RefusedArchons, String)>,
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
    /// Watches the machine config at `path` and the archon files, which the daemon runs as `config` over `projects`,
    /// putting changed ones in force through `apply`.
    #[must_use]
    pub fn new(path: PathBuf, config: DaemonConfig, projects: ManifestRoster<'a>, apply: ApplyMachine<'a>) -> Self {
        let mut machine = config.clone();
        machine.archons.retain(|archon| !matches!(archon.source, ArchonSource::ProjectFile { .. }));
        // `config` holds the archons settled, so read what the files say again. The first reload reports a file that
        // broke since the start.
        let valid_archons = machine
            .projects
            .iter()
            .filter_map(|project| Some((checkout(project), ProjectArchons::read(project).ok()?)))
            .collect();
        Self {
            path,
            machine,
            config,
            valid_archons,
            projects,
            apply,
            saved: None,
            refusal: Refusal::default(),
            unapplied: Refusal::default(),
            archon_refusals: BTreeMap::new(),
        }
    }

    /// Puts what changed in the config files in force in one step. A file that does not load leaves its own part as it
    /// was, and no other.
    fn reload_config(&mut self, record: &mut dyn FnMut(&DaemonEvent<'_>)) {
        let saved = self.wait_until_saved();
        let is_saved = saved.is_ok();
        let reread = saved.and_then(|()| DaemonConfig::load(&self.path));
        let machine = reread.as_ref().map_or_else(|_| self.machine.clone(), Clone::clone);
        let archons: Vec<_> = machine.projects.iter().map(ProjectArchons::read).collect();
        // Leave a save that began after the wait for the next pass, since the load may have read half of it.
        if is_saved && self.saved.as_ref() != Some(&self.read_files()) {
            return;
        }
        let refused = |error: &Error| record(&DaemonEvent::MachineConfigRefused { config: &self.path, error });
        self.refusal.settle(reread.map(Some), refused);
        // The archon files may also be halfway through a save.
        if !is_saved {
            return;
        }
        let merged = self.merge_project_archons(&machine, archons, record);
        let applied = if merged.config == self.config {
            Ok(None)
        } else {
            (self.apply)(&merged.config, &self.projects.projects()).map(Some)
        };
        let is_in_force = applied.is_ok();
        let refused = |error: &Error| record(&DaemonEvent::MachineConfigRefused { config: &self.path, error });
        if let Some(applied) = self.unapplied.settle(applied, refused) {
            self.projects.replace(applied.projects);
            self.report_reload(&machine, &merged, record);
            for warning in &applied.warnings {
                record(&DaemonEvent::MachineConfigWarning { warning });
            }
        }
        if is_in_force {
            self.machine = machine;
            self.config = merged.config;
            self.valid_archons = merged.valid_archons;
        }
    }

    /// Reports each part of `merged` that differs from what ran before.
    fn report_reload(&self, machine: &DaemonConfig, merged: &Merged, record: &mut dyn FnMut(&DaemonEvent<'_>)) {
        if *machine != self.machine {
            record(&DaemonEvent::MachineConfigReloaded { config: &self.path });
        }
        for project in &machine.projects {
            let is_changed = !archons_of(&merged.config, project).eq(archons_of(&self.config, project));
            // The refusal of the project's files already says what became of its archons.
            if is_changed && !self.archon_refusals.contains_key(&checkout(project)) {
                record(&DaemonEvent::ProjectArchonsReloaded {
                    repo: &project.repo,
                    folder: &project_archons_dir(project),
                });
            }
        }
    }

    /// Returns `machine` with `archons`, what the files of each project it lists hold, in order. A project whose files do not load gets its last
    /// valid archons as far as `machine` still allows them.
    fn merge_project_archons(
        &mut self,
        machine: &DaemonConfig,
        archons: Vec<Result<ProjectArchons>>,
        record: &mut dyn FnMut(&DaemonEvent<'_>),
    ) -> Merged {
        let mut merged = Merged { config: machine.clone(), valid_archons: BTreeMap::new() };
        let mut refusals = BTreeMap::new();
        for (project, read) in machine.projects.iter().zip(archons) {
            let checkout = checkout(project);
            let read = read.and_then(|archons| {
                merged.add(project, &archons, &self.path)?;
                Ok(archons)
            });
            let error = match read {
                Ok(archons) => {
                    merged.valid_archons.insert(checkout, archons);
                    continue;
                }
                Err(error) => error,
            };
            let earlier = self.valid_archons.get(&checkout).cloned().unwrap_or_default();
            let archons = match merged.add(project, &earlier, &self.path) {
                Ok(()) => RefusedArchons::Kept,
                Err(_) => RefusedArchons::Stopped,
            };
            // Keep them for when the machine config allows them again.
            merged.valid_archons.insert(checkout.clone(), earlier);
            let refusal = (archons, error.to_string());
            if self.archon_refusals.get(&checkout) != Some(&refusal) {
                record(&DaemonEvent::ProjectArchonsRefused { repo: &project.repo, error: &error, archons });
            }
            refusals.insert(checkout, refusal);
        }
        self.archon_refusals = refusals;
        merged
    }

    /// Waits until two reads of the config files in a row agree, unless they still read as they did after the last
    /// save. An editor may truncate a file before it writes it, and an empty config is valid.
    fn wait_until_saved(&mut self) -> Result<()> {
        let mut before = self.read_files();
        if self.saved.as_ref() == Some(&before) {
            return Ok(());
        }
        for _ in 0..SETTLE_READS {
            thread::sleep(SETTLE);
            let now = self.read_files();
            if now == before {
                self.saved = Some(now);
                return Ok(());
            }
            before = now;
        }
        Err(Error::Config("the config files keep changing while the daemon reads them".to_owned()))
    }

    /// Reads the machine config, and the archon files of the machine and of each project it lists.
    fn read_files(&self) -> ConfigFiles {
        let listed =
            DaemonConfig::load(&self.path).map_or_else(|_| self.machine.projects.clone(), |read| read.projects);
        let machine_dir = archons_dir(&self.path);
        let folders = listed
            .iter()
            .map(|project| (project_archons_dir(project), project_archon_paths(project)))
            .chain([(machine_dir.clone(), archon_paths(&machine_dir))]);
        let mut files = BTreeMap::from([(self.path.clone(), read_file(&self.path))]);
        for (folder, paths) in folders {
            match paths {
                Ok(paths) => files.extend(paths.into_iter().map(|path| (path.clone(), read_file(&path)))),
                Err(err) => {
                    files.insert(folder, Err(err.to_string()));
                }
            }
        }
        files
    }
}

/// What each config file holds, or why it or its folder cannot be read. A failure is part of what is compared, so that
/// a folder that cannot be read keeps no other file from being applied.
type ConfigFiles = BTreeMap<PathBuf, std::result::Result<Vec<u8>, String>>;

fn read_file(path: &Path) -> std::result::Result<Vec<u8>, String> {
    fs::read(path).map_err(|err| err.to_string())
}

/// A machine config with the archons of its projects, and the archon files behind them.
struct Merged {
    config: DaemonConfig,
    valid_archons: BTreeMap<Checkout, ProjectArchons>,
}

impl Merged {
    /// Adds the archons of `project`, or changes nothing and returns why they cannot run under this config, which the
    /// file at `path` holds.
    fn add(&mut self, project: &ProjectEntry, archons: &ProjectArchons, path: &Path) -> Result<()> {
        self.config = self.config.with_project_archons(archons.settle(project)?, path)?;
        Ok(())
    }
}

fn checkout(project: &ProjectEntry) -> Checkout {
    (project.repo.clone(), project.path.clone())
}

/// Returns the archons in `config` that files of `project` define.
fn archons_of<'a>(config: &'a DaemonConfig, project: &ProjectEntry) -> impl Iterator<Item = &'a ArchonConfig> {
    let is_of =
        |source: &ArchonSource| matches!(source, ArchonSource::ProjectFile { repo, .. } if *repo == project.repo);
    config.archons.iter().filter(move |archon| is_of(&archon.source))
}

impl ProjectRoster for MachineRoster<'_> {
    fn reload(&mut self, record: &mut dyn FnMut(&DaemonEvent<'_>)) {
        self.reload_config(record);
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

    const MACHINE_FOLDER: &str = "archons";
    const PROJECT_FOLDER: &str = ".agents/archons";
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

        fn config_with_project(&self) -> String {
            format!("{STARTED_WITH}[projects.\"acme/app\"]\npath = \"{}\"\n", self.dir.display())
        }

        /// Writes `text` to `docs.toml` in the archon folder at `folder`, or removes the file when there is no text.
        fn write_archon(&self, folder: &str, text: Option<&str>) {
            let path = self.dir.join(folder).join("docs.toml");
            match text {
                Some(text) => {
                    fs::create_dir_all(self.dir.join(folder)).expect("archon folder");
                    fs::write(path, text).expect("archon file");
                }
                None => fs::remove_file(path).expect("remove archon file"),
            }
        }

        /// Reloads a roster that started on the files as they are once after each of `edits`, returning the lines each
        /// reload logged and the archons that then ran, each with its effort.
        fn archon_reloads(&self, edits: &[&dyn Fn()]) -> Vec<(Vec<String>, Vec<String>)> {
            let apply = |config: &DaemonConfig, running: &[&OwnedProject]| self.apply(config, running);
            let started = DaemonConfig::load_with_projects(&self.config_path()).expect("config");
            let projects = ManifestRoster::new(vec![self.project("acme/app")], &connect);
            let mut roster = MachineRoster::new(self.config_path(), started, projects, &apply);
            let reload = |edit: &&dyn Fn()| {
                edit();
                let mut lines = Vec::new();
                roster.reload(&mut |event| lines.push(event.notice(&|secs| secs.to_string()).line));
                let running = roster.config().archons.iter();
                (lines, running.map(|archon| format!("{} {}", archon.name, archon.effort)).collect())
            };
            edits.iter().map(reload).collect()
        }

        fn archons_reloaded(&self) -> String {
            format!("Reloaded the archons of acme/app from {}.", self.dir.join(PROJECT_FOLDER).display())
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
    fn an_added_edited_and_removed_archon_file_applies_once_each() {
        for (folder, name) in [(MACHINE_FOLDER, "docs"), (PROJECT_FOLDER, "acme__app__docs")] {
            // Setup
            let machine = Machine::new();
            machine.write(&machine.config_with_project());
            let write = |text| machine.write_archon(folder, text);
            let expected = if folder == PROJECT_FOLDER { machine.archons_reloaded() } else { machine.reloaded() };

            // Execute
            let reloads = machine.archon_reloads(&[
                &|| write(Some("effort = \"low\"\n")),
                &|| {},
                &|| write(Some("effort = \"high\"\n")),
                &|| write(None),
                &|| {},
            ]);

            // Assert
            let once = |running: Vec<String>| (vec![expected.clone()], running);
            let quiet = |running: Vec<String>| (Vec::new(), running);
            let (low, high) = (vec![format!("{name} low")], vec![format!("{name} high")]);
            assert_eq!(reloads, [once(low.clone()), quiet(low), once(high), once(Vec::new()), quiet(Vec::new())]);
            assert_eq!(machine.applied.borrow().len(), 3);
        }
    }

    #[test]
    fn a_broken_project_archon_keeps_that_projects_last_archons_and_blocks_no_other_change() {
        // Setup
        let machine = Machine::new();
        machine.write(&machine.config_with_project());
        machine.write_archon(PROJECT_FOLDER, Some("effort = \"low\"\n"));

        // Execute
        let reloads = machine.archon_reloads(&[
            &|| machine.write_archon(PROJECT_FOLDER, Some("moddel = \"opus\"\n")),
            &|| machine.write_archon(MACHINE_FOLDER, Some("effort = \"high\"\n")),
            &|| machine.write_archon(PROJECT_FOLDER, Some("effort = \"max\"\n")),
        ]);

        // Assert
        let [(refused, kept), (added, both), (mended, last)] = &reloads[..] else { panic!("{reloads:?}") };
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert!(refused[0].starts_with("Kept the last valid archons of acme/app, because "), "{refused:?}");
        assert!(refused[0].contains(".agents/archons/docs.toml"), "{refused:?}");
        assert_eq!(*kept, ["acme__app__docs low"]);
        assert_eq!((added, both.len()), (&vec![machine.reloaded()], 2), "the refusal stands, so it is not repeated");
        assert_eq!(*mended, [machine.archons_reloaded()]);
        assert_eq!(*last, ["docs high", "acme__app__docs max"]);
    }

    #[test]
    fn two_projects_with_broken_archon_files_each_keep_their_own_archons() {
        // Setup
        let machine = Machine::new();
        let web = machine.dir.join("web");
        let web_file = web.join(PROJECT_FOLDER).join("docs.toml");
        fs::create_dir_all(web.join(PROJECT_FOLDER)).expect("archon folder");
        fs::write(&web_file, "effort = \"high\"\n").expect("archon file");
        machine.write_archon(PROJECT_FOLDER, Some("effort = \"low\"\n"));
        let listed = format!("[projects.\"acme/web\"]\npath = \"{}\"\n", web.display());
        machine.write(&[machine.config_with_project(), listed].concat());
        let break_both = || {
            machine.write_archon(PROJECT_FOLDER, Some("moddel = \"opus\"\n"));
            fs::write(&web_file, "moddel = \"opus\"\n").expect("archon file");
        };

        // Execute
        let reloads = machine.archon_reloads(&[&break_both]);

        // Assert
        let (lines, running) = &reloads[0];
        assert!(lines.len() == 2 && lines.iter().all(|line| line.starts_with("Kept ")), "{lines:?}");
        assert_eq!(*running, ["acme__app__docs low", "acme__web__docs high"]);
    }

    #[test]
    fn a_withdrawn_approval_stops_an_archon_whose_file_is_also_broken() {
        // Setup
        let machine = Machine::new();
        let listed = machine.config_with_project();
        let approval = "[projects.\"acme/app\".archons.docs]\nswarm_grants = [\"observe\"]\n";
        machine.write(&format!("{listed}{approval}"));
        machine.write_archon(PROJECT_FOLDER, Some("swarm_grants = [\"observe\"]\n"));

        // Execute
        let reloads = machine.archon_reloads(&[
            &|| machine.write_archon(PROJECT_FOLDER, Some("moddel = \"opus\"\n")),
            &|| machine.write(&listed),
            &|| machine.write(&format!("{listed}{approval}")),
        ]);

        // Assert
        let counts: Vec<usize> = reloads.iter().map(|(_, running)| running.len()).collect();
        assert_eq!(counts, [1, 0, 1], "{reloads:?}");
        let stopped = &reloads[1].0;
        assert!(stopped[0].starts_with("Stopped the archons of acme/app, because "), "{stopped:?}");
        assert_eq!(stopped[1..], [machine.reloaded()]);
    }

    #[test]
    fn an_archon_file_caught_halfway_through_a_save_is_applied_as_it_ends_up() {
        // Setup
        let machine = Machine::new();
        machine.write(&machine.config_with_project());
        machine.write_archon(PROJECT_FOLDER, Some("effort = \"low\"\n"));
        let path = machine.dir.join(PROJECT_FOLDER).join("docs.toml");
        let truncate_then_write = || {
            machine.write_archon(PROJECT_FOLDER, Some(""));
            let path = path.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(40));
                fs::write(path, "effort = \"high\"\n").expect("finish the save");
            });
        };

        // Execute
        let reloads = machine.archon_reloads(&[&|| {}, &truncate_then_write]);

        // Assert
        assert_eq!(reloads[1], (vec![machine.archons_reloaded()], vec!["acme__app__docs high".to_owned()]));
        assert_eq!(machine.applied.borrow().len(), 1);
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

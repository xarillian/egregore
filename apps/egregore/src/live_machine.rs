//! What a running daemon builds from its machine config, replaced as a whole when the config changes between passes.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::decision::choose_decision_model;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{
    AeonLaunchSpec, AgentLaunchSpec, ClassifierBackend, HarnessLauncher, LaunchOutcome, NamedTab, RepoId, TerminalInfo,
};
use egregore_factory_rules::strata::StrataModel;
use egregore_factory_workflows::daemon::OwnedProject;
use egregore_factory_workflows::digest::DigestDelivery;
use egregore_interface::Update;
use egregore_swarm_runtime::herdr::{AeonPlace, BoardSockets, HerdrAdapter};
use egregore_swarm_runtime::sandbox::{Sandbox, SandboxHost};
use egregore_swarm_runtime::strata::{StrataEntries, StrataLauncher, StrataServer};

use crate::credentials::LocalCredentials;
use crate::interface::mode_choice;
use crate::operator_bridge::OperatorBridge;
use crate::projects::ProjectScope;
use crate::wiring::{
    build_classifier, build_herdr_launcher, connect_projects, digest_delivery, reconnect_project, reload_projects,
};

/// A value several threads read while the daemon may replace it. A reader keeps the value it took.
#[derive(Debug)]
pub(crate) struct Live<T>(Arc<RwLock<Arc<T>>>);

impl<T> Clone for Live<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Live<T> {
    pub(crate) fn new(value: T) -> Self {
        Self(Arc::new(RwLock::new(Arc::new(value))))
    }

    pub(crate) fn current(&self) -> Arc<T> {
        Arc::clone(&self.0.read().unwrap_or_else(PoisonError::into_inner))
    }

    pub(crate) fn replace(&self, value: T) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(value);
    }
}

/// The machine config in force and the Herdr adapter built from it.
#[derive(Debug)]
pub(crate) struct Machine {
    pub(crate) config: DaemonConfig,
    pub(crate) herdr: HerdrAdapter,
}

/// Builds the Herdr adapter for a machine config from what stays the same while the daemon runs.
#[derive(Debug)]
pub(crate) struct MachineBuilder {
    pub(crate) config_path: Option<PathBuf>,
    /// The sandbox host before `[sandbox] read_only` applies.
    pub(crate) sandbox: SandboxHost,
    pub(crate) aeon_place: AeonPlace,
    pub(crate) board_sockets: BoardSockets,
    pub(crate) own_egregore: PathBuf,
}

impl MachineBuilder {
    pub(crate) fn build(&self, config: &DaemonConfig) -> Result<Machine> {
        let sandbox = SandboxHost { locked: config.sandbox.read_only.clone(), ..self.sandbox.clone() };
        let herdr = build_herdr_launcher(config, self.config_path.as_deref())?
            .with_aeon_place(self.aeon_place)
            .with_board_sockets(self.board_sockets.clone())
            .with_sandbox(Sandbox::new(sandbox))
            .with_egregore(&self.own_egregore)?;
        Ok(Machine { config: config.clone(), herdr })
    }
}

/// The Strata servers to tend: those of the machine config in force, and those that left it while running.
#[derive(Debug, Clone)]
pub(crate) struct LiveStrata {
    machine: Live<Machine>,
    server: StrataServer,
    /// Entries that left the config, or moved to another `base_url`, while the server egregore started for them ran.
    outgoing: Arc<Mutex<Vec<StrataModel>>>,
}

impl LiveStrata {
    pub(crate) fn new(machine: Live<Machine>, server: StrataServer) -> Self {
        Self { machine, server, outgoing: Arc::default() }
    }

    /// Returns the outgoing entries whose servers still run, forgetting the rest for good. A model's entries share one
    /// marker file, so an entry kept after its server stopped would later claim the marker of its successor's server.
    fn still_outgoing(&self) -> Result<Vec<StrataModel>> {
        let mut outgoing = self.outgoing.lock().unwrap_or_else(PoisonError::into_inner);
        *outgoing = self.server.started_among(outgoing.clone())?;
        Ok(outgoing.clone())
    }

    /// Returns the entries whose running servers `next` no longer names.
    fn left_out_by(&self, next: &[StrataModel]) -> Result<Vec<StrataModel>> {
        let named =
            |entry: &StrataModel| next.iter().any(|kept| kept.model == entry.model && kept.base_url == entry.base_url);
        self.server.started_among(self.entries()?.into_iter().filter(|entry| !named(entry)).collect())
    }

    fn set_outgoing(&self, entries: Vec<StrataModel>) {
        *self.outgoing.lock().unwrap_or_else(PoisonError::into_inner) = entries;
    }
}

impl StrataEntries for LiveStrata {
    fn entries(&self) -> Result<Vec<StrataModel>> {
        let mut entries = self.still_outgoing()?;
        let machine = self.machine.current();
        let configured = machine.config.strata.iter();
        let successors: Vec<StrataModel> =
            configured.filter(|entry| entries.iter().all(|left| left.model != entry.model)).cloned().collect();
        entries.extend(successors);
        Ok(entries)
    }
}

/// Launches through the machine config in force at each call.
#[derive(Debug)]
pub(crate) struct LiveLauncher {
    strata: LiveStrata,
}

impl LiveLauncher {
    pub(crate) const fn new(strata: LiveStrata) -> Self {
        Self { strata }
    }

    fn launch_with(&self, launch: impl FnOnce(&StrataLauncher<'_>) -> Result<LaunchOutcome>) -> Result<LaunchOutcome> {
        // Forget stopped servers first, because the launch may start one for the same model.
        self.strata.still_outgoing()?;
        let machine = self.strata.machine.current();
        launch(&StrataLauncher::new(&machine.herdr, machine.config.strata.clone(), self.strata.server.clone()))
    }
}

impl HarnessLauncher for LiveLauncher {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        self.strata.machine.current().herdr.list_terminals()
    }

    fn launch(&self, spec: &AgentLaunchSpec) -> Result<LaunchOutcome> {
        self.launch_with(|launcher| launcher.launch(spec))
    }

    fn launch_aeon(&self, spec: &AeonLaunchSpec) -> Result<LaunchOutcome> {
        self.launch_with(|launcher| launcher.launch_aeon(spec))
    }

    fn send(&self, address: &str, text: &str) -> Result<()> {
        self.strata.machine.current().herdr.send(address, text)
    }

    fn kill_and_remove(&self, address: &str) -> Result<()> {
        self.strata.machine.current().herdr.kill_and_remove(address)
    }

    fn name_pending_tabs(&self, terminals: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
        self.strata.machine.current().herdr.name_pending_tabs(terminals)
    }
}

/// Everything the running daemon replaces when its machine config changes.
pub(crate) struct LiveMachine {
    pub(crate) builder: MachineBuilder,
    /// Where the daemon started, already settled so a later change to the checkout cannot widen it.
    pub(crate) scope: ProjectScope,
    pub(crate) ledger_path: Option<PathBuf>,
    pub(crate) machine: Live<Machine>,
    pub(crate) credentials: Live<LocalCredentials>,
    pub(crate) bridge: Live<Option<OperatorBridge>>,
    pub(crate) strata: LiveStrata,
    /// The interface's update channel, when one runs.
    pub(crate) interface: Option<Sender<Update>>,
}

impl LiveMachine {
    /// Builds what `config` needs and then puts all of it in force, returning its projects. A project in `running` keeps
    /// the manifest it runs by, which the roster reloads on its own.
    ///
    /// # Errors
    ///
    /// Returns why the config cannot be applied, having changed nothing.
    pub(crate) fn apply(&self, config: &DaemonConfig, running: &[&OwnedProject]) -> Result<Vec<OwnedProject>> {
        let loaded = reload_projects(config, &self.scope, running)?;
        let projects = connect_projects(loaded, config, self.ledger_path.as_deref())?;
        let credentials = LocalCredentials::for_machine(Some(config))?;
        let machine = self.builder.build(config)?;
        let outgoing = self.strata.left_out_by(&config.strata)?;

        // Replace only from here on, where nothing can fail. Set the outgoing servers before the config that drops
        // them, so the keeper never misses one.
        self.strata.set_outgoing(outgoing);
        self.machine.replace(machine);
        self.credentials.replace(credentials);
        self.bridge.replace(OperatorBridge::from_config(config.notify.as_ref()));
        if let Some(interface) = &self.interface {
            // An interface that already closed has nothing left to redraw.
            drop(interface.send(Update::Mode(mode_choice(config))));
        }
        Ok(projects)
    }

    /// Rebuilds a project whose manifest changed.
    pub(crate) fn reconnect(&self, repo: &RepoId, path: &Path, config: ProjectConfig) -> Result<OwnedProject> {
        reconnect_project(&self.machine.current().config, repo, path, config, self.ledger_path.as_deref())
    }

    /// Builds the decision model that judges a project's triage.
    pub(crate) fn decision_model(&self, project: &ProjectConfig) -> Result<Option<Box<dyn ClassifierBackend>>> {
        let machine = self.machine.current();
        build_classifier(&choose_decision_model(None, &project.classifier, machine.config.decision.as_ref())?)
    }

    pub(crate) fn digest_delivery(&self) -> Option<DigestDelivery> {
        digest_delivery(&self.machine.current().config)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{self, Receiver};
    use std::time::Duration;

    use egregore_factory_rules::config::ProjectConfig;
    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::strata::StrataModel;
    use egregore_interface::{ModeChoice, Update};
    use egregore_swarm_runtime::herdr::{AeonPlace, BoardSockets};
    use egregore_swarm_runtime::sandbox::SandboxHost;
    use egregore_swarm_runtime::strata::{StrataEntries as _, StrataServer};
    use egregore_test_support::temp_socket_dir;

    use super::{Live, LiveMachine, LiveStrata, MachineBuilder};
    use crate::credentials::LocalCredentials;
    use crate::operator_bridge::OperatorBridge;
    use crate::projects::ProjectScope;

    /// A live machine started on a config, whose Strata markers sit in a directory of their own.
    struct Fixture {
        dir: PathBuf,
        live: LiveMachine,
        updates: Receiver<Update>,
    }

    impl Fixture {
        fn started_on(config: &str) -> Self {
            let dir = temp_socket_dir("live");
            fs::create_dir_all(&dir).expect("scratch");
            let config = parsed(config);
            let builder = MachineBuilder {
                config_path: None,
                sandbox: sandbox_host(&dir),
                aeon_place: AeonPlace::OwnTab,
                board_sockets: BoardSockets::new(|_| Ok(PathBuf::from("/nonexistent/board.sock"))),
                own_egregore: dir.join("egregore"),
            };
            let machine = Live::new(builder.build(&config).expect("machine"));
            let server = StrataServer::new(dir.clone(), "pi", dir.clone(), Duration::ZERO, || Ok(0));
            let (interface, updates) = mpsc::channel();
            let live = LiveMachine {
                builder,
                scope: ProjectScope::All,
                ledger_path: None,
                strata: LiveStrata::new(machine.clone(), server),
                machine,
                credentials: Live::new(LocalCredentials::for_machine(Some(&config)).expect("credentials")),
                bridge: Live::new(OperatorBridge::from_config(config.notify.as_ref())),
                interface: Some(interface),
            };
            Self { dir, live, updates }
        }

        /// Records that egregore started a server for `served`, the part of a `local/<served>` model after the slash.
        fn mark_started(&self, served: &str) {
            fs::write(self.marker(served), "").expect("marker");
        }

        fn forget_started(&self, served: &str) {
            fs::remove_file(self.marker(served)).expect("remove marker");
        }

        fn marker(&self, served: &str) -> PathBuf {
            self.dir.join(format!("local%2F{served}.started"))
        }

        fn apply(&self, config: &str) {
            self.live.apply(&parsed(config), &[]).expect("applied");
        }

        fn tended(&self) -> Vec<(String, String)> {
            let entries = self.live.strata.entries().expect("entries");
            entries.into_iter().map(|StrataModel { model, base_url, .. }| (model, base_url)).collect()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.dir));
        }
    }

    fn sandbox_host(dir: &Path) -> SandboxHost {
        SandboxHost {
            bwrap: None,
            home: dir.to_path_buf(),
            runtime_dir: None,
            state_dir: dir.to_path_buf(),
            broker_socket: dir.join("broker.sock"),
            read_only: Vec::new(),
            writable: Vec::new(),
            locked: Vec::new(),
            masked: Vec::new(),
        }
    }

    fn parsed(config: &str) -> DaemonConfig {
        DaemonConfig::parse(config).expect("machine config")
    }

    fn strata(served: &str, port: u16) -> String {
        format!("[strata.\"local/{served}\"]\nserve = [\"true\"]\nbase_url = \"http://127.0.0.1:{port}\"\n")
    }

    fn entry(served: &str, port: u16) -> (String, String) {
        (format!("local/{served}"), format!("http://127.0.0.1:{port}"))
    }

    #[test]
    fn an_applied_config_replaces_every_live_value_and_tells_the_interface_its_mode() {
        // Setup
        let fixture = Fixture::started_on("");
        let changed = "[notify.herdr]\n[aeon]\ninterface_mode = \"night\"\n[sandbox]\nread_only = [\"kept.lock\"]\n";

        // Execute
        fixture.apply(changed);

        // Assert
        let machine = fixture.live.machine.current();
        assert_eq!(machine.config, parsed(changed));
        assert!(format!("{:?}", machine.herdr).contains("kept.lock"), "the sandbox follows [sandbox]");
        assert!(fixture.live.bridge.current().is_some());
        assert_eq!(fixture.updates.try_recv(), Ok(Update::Mode(ModeChoice::Night)));
    }

    #[test]
    fn a_config_that_cannot_be_built_leaves_every_live_value_as_it_was() {
        // Setup
        let fixture = Fixture::started_on(&strata("old", 1));
        fixture.mark_started("old");
        let (machine, credentials) = (fixture.live.machine.current(), fixture.live.credentials.current());
        let unreadable_key = "[notify.herdr]\n[github_app]\napp_id = 1\ninstallation_id = 2\n\
                              private_key_path = \"/nonexistent/app.pem\"\n";

        // Execute
        let refused = fixture.live.apply(&parsed(unreadable_key), &[]);

        // Assert
        assert!(refused.is_err());
        assert!(std::sync::Arc::ptr_eq(&machine, &fixture.live.machine.current()));
        assert!(std::sync::Arc::ptr_eq(&credentials, &fixture.live.credentials.current()));
        assert!(fixture.live.bridge.current().is_none());
        assert_eq!(fixture.tended(), [entry("old", 1)]);
        assert!(fixture.updates.try_recv().is_err());
    }

    #[test]
    fn a_new_project_whose_manifest_lacks_pickup_refuses_the_config() {
        // Setup
        let fixture = Fixture::started_on("");
        fs::create_dir_all(fixture.dir.join(".agents")).expect("project");
        fs::write(ProjectConfig::manifest_path(&fixture.dir), "default_branch = \"main\"\n").expect("manifest");
        let listed = parsed(&format!("[projects.\"acme/web\"]\npath = \"{}\"\n", fixture.dir.display()));

        // Execute
        let refused = fixture.live.apply(&listed, &[]);

        // Assert
        let message = refused.expect_err("no [pickup]").to_string();
        assert!(message.contains("lacks [pickup]"), "{message}");
        assert!(fixture.live.machine.current().config.projects.is_empty());
    }

    #[test]
    fn a_running_server_whose_entry_left_the_config_is_tended_until_it_stops() {
        // Setup
        let fixture = Fixture::started_on(&format!("{}{}", strata("running", 1), strata("stopped", 2)));
        fixture.mark_started("running");

        // Execute
        fixture.apply(&strata("other", 3));
        let while_running = fixture.tended();
        fixture.apply("");
        let after_another_change = fixture.tended();
        fixture.forget_started("running");
        let once_stopped = fixture.tended();

        // Assert
        assert_eq!(while_running, [entry("running", 1), entry("other", 3)]);
        assert_eq!(after_another_change, [entry("running", 1)]);
        assert!(once_stopped.is_empty(), "{once_stopped:?}");
    }

    #[test]
    fn an_entry_that_moved_is_tended_at_its_old_url_until_that_server_stops_and_never_again() {
        // Setup
        let fixture = Fixture::started_on(&strata("qwen", 1));
        fixture.mark_started("qwen");

        // Execute
        fixture.apply(&strata("qwen", 2));
        let old_running = fixture.tended();
        fixture.forget_started("qwen");
        let old_stopped = fixture.tended();
        fixture.mark_started("qwen");
        let new_started = fixture.tended();

        // Assert
        assert_eq!(old_running, [entry("qwen", 1)]);
        assert_eq!(old_stopped, [entry("qwen", 2)]);
        assert_eq!(new_started, [entry("qwen", 2)], "the marker belongs to the new server");
    }

    #[test]
    fn an_entry_that_moves_back_before_its_server_stops_is_tended_where_it_runs() {
        // Setup
        let fixture = Fixture::started_on(&strata("qwen", 1));
        fixture.mark_started("qwen");

        // Execute
        fixture.apply(&strata("qwen", 2));
        fixture.apply(&strata("qwen", 1));

        // Assert
        assert_eq!(fixture.tended(), [entry("qwen", 1)]);
    }
}

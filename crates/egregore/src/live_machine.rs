//! What a running daemon builds from its machine config, replaced as a whole when the config changes between passes.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};

use egregore_contracts::window::window_socket;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::decision::choose_decision_model;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    AeonLaunchSpec, AgentLaunchSpec, AgentSession, ClassifierBackend, HarnessLauncher, LaunchOutcome, NamedTab, RepoId,
    TerminalInfo,
};
use egregore_factory_rules::strata::{StrataModel, strata_model_for};
use egregore_factory_workflows::daemon::{Applied, PolledProject};
use egregore_interface::Update;
use egregore_swarm_runtime::agent_limits::agent_limits_context;
use egregore_swarm_runtime::agent_slice::{AGENTS_SLICE, Shares, limit_archon_scopes, limit_unit};
use egregore_swarm_runtime::herdr::{AeonPlace, BoardSockets, HerdrAdapter};
use egregore_swarm_runtime::sandbox::{Sandbox, SandboxHost, manifest_defaults_file};
use egregore_swarm_runtime::strata::{StrataEntries, StrataLauncher, StrataServer, Tended, Tending};
use tokio::sync::watch;

use crate::credentials::{LocalCredentials, secret};
use crate::held_secrets::HeldSecrets;
use crate::interface::mode_choice;
use crate::needed_secrets::{SecretNeed, needed_secrets, project_needs, unset_optional_secrets};
use crate::operator_bridge::OperatorBridge;
use crate::projects::ProjectScope;
use crate::wiring::{
    LoadedProject, build_classifier, build_herdr_launcher, connect_polled, reconnect_project, reload_projects,
};

/// A value several threads read while the daemon may replace it. A reader keeps the value it took.
#[derive(Debug)]
pub(crate) struct Live<T>(watch::Sender<Arc<T>>);

impl<T> Clone for Live<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Live<T> {
    pub(crate) fn new(value: T) -> Self {
        Self(watch::Sender::new(Arc::new(value)))
    }

    pub(crate) fn current(&self) -> Arc<T> {
        Arc::clone(&self.0.borrow())
    }

    pub(crate) fn replace(&self, value: T) {
        self.0.send_replace(Arc::new(value));
    }

    /// Returns a receiver that is told of every later [`Self::replace`].
    pub(crate) fn changes(&self) -> watch::Receiver<Arc<T>> {
        self.0.subscribe()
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
        let sandbox = self.sandbox.with_machine_config(config);
        let limits = agent_limits_context(&sandbox, None)?;
        let herdr = build_herdr_launcher(config, self.config_path.as_deref(), limits)?
            .with_aeon_place(self.aeon_place)
            .with_board_sockets(self.board_sockets.clone())
            .with_sandbox(Sandbox::new(sandbox))
            .with_window(window_socket())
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

    /// Stops the outgoing servers that `next` cannot start beside: the one of the same model, which shares its marker,
    /// and the one at the same `base_url`.
    ///
    /// # Errors
    ///
    /// Returns which server stands in the way when it cannot be stopped, as while agents use it.
    fn make_way_for(&self, next: &StrataModel, launcher: &dyn HarnessLauncher) -> Result<()> {
        for old in self.still_outgoing()? {
            if old.model != next.model && old.base_url != next.base_url {
                continue;
            }
            let standing = match self.server.tend(&old, &launcher.list_terminals()?, Tending::Now)? {
                Tended::Stopped | Tended::LeftAlone => continue,
                Tended::InUse(users) => format!("still serves {}", users.join(", ")),
                Tended::NoStopCommand => "has no stop command, so stop it by hand".to_owned(),
            };
            return Err(Error::Config(format!(
                "strata {}: the server for {} at {}, which left the machine config, {standing}",
                next.model, old.model, old.base_url
            )));
        }
        // Forget the stopped servers before a launch starts one that shares their marker.
        self.still_outgoing().map(drop)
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

    fn launch_with(
        &self,
        harness: &str,
        model: &str,
        launch: impl FnOnce(&StrataLauncher<'_>) -> Result<LaunchOutcome>,
    ) -> Result<LaunchOutcome> {
        let machine = self.strata.machine.current();
        let entries = &machine.config.strata;
        if let Some(entry) = strata_model_for(entries, harness, model) {
            self.strata.make_way_for(entry, &machine.herdr)?;
        }
        launch(&StrataLauncher::new(&machine.herdr, entries.clone(), self.strata.server.clone()))
    }
}

impl HarnessLauncher for LiveLauncher {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        self.strata.machine.current().herdr.list_terminals()
    }

    fn launch(&self, spec: &AgentLaunchSpec) -> Result<LaunchOutcome> {
        self.launch_with(&spec.harness, &spec.model, |launcher| launcher.launch(spec))
    }

    fn launch_aeon(&self, spec: &AeonLaunchSpec) -> Result<LaunchOutcome> {
        self.launch_with(&spec.harness, &spec.model, |launcher| launcher.launch_aeon(spec))
    }

    fn send(&self, address: &str, text: &str) -> Result<()> {
        self.strata.machine.current().herdr.send(address, text)
    }

    fn kill_and_remove(&self, address: &str) -> Result<()> {
        self.strata.machine.current().herdr.kill_and_remove(address)
    }

    fn finished_at(&self, address: &str) -> Result<Option<u64>> {
        self.strata.machine.current().herdr.finished_at(address)
    }

    fn last_message(&self, session: &AgentSession) -> Result<Option<String>> {
        self.strata.machine.current().herdr.last_message(session)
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
    pub(crate) credentials: Live<LocalCredentials>,
    pub(crate) secrets: Arc<HeldSecrets>,
    /// What the polled projects and the enabled features need from `secrets`.
    pub(crate) needs: Live<Vec<SecretNeed>>,
    /// The config servitors' issue commands act by. It is apart from `strata`'s machine, whose launcher needs the board
    /// sockets that serve those commands.
    pub(crate) issue_config: Live<DaemonConfig>,
    pub(crate) bridge: Live<Option<OperatorBridge>>,
    /// The config whose slots tell the interface when an agent can next start.
    pub(crate) slots: Live<DaemonConfig>,
    pub(crate) strata: LiveStrata,
    /// The interface's update channel, when one runs.
    pub(crate) interface: Option<Sender<Update>>,
}

impl LiveMachine {
    /// Builds what `config` needs and then puts all of it in force. A project in `polled` keeps the manifest it runs by,
    /// which the roster reloads on its own. A project whose key is missing waits.
    ///
    /// # Errors
    ///
    /// Returns why the config cannot be applied, having changed nothing.
    pub(crate) fn apply(&self, config: &DaemonConfig, polled: &[&PolledProject]) -> Result<Applied> {
        let loaded = reload_projects(config, &self.scope, polled)?;
        let needs = needed_secrets(config, &loaded);
        self.secrets.reread(&needs)?;
        let mut warnings = unset_optional_secrets(&needs, secret);
        let projects = connect_polled(loaded, config, self.ledger_path.as_deref())?;
        let credentials = LocalCredentials::for_machine(Some(config))?;
        let machine = self.builder.build(config)?;
        let outgoing = self.strata.left_out_by(&config.strata)?;
        config.defaults.write(&manifest_defaults_file(&self.builder.sandbox.state_dir))?;

        // Replace only from here on, where nothing can fail. Set the outgoing servers before the config that drops
        // them, so the keeper never misses one.
        self.strata.set_outgoing(outgoing);
        self.strata.machine.replace(machine);
        self.credentials.replace(credentials);
        self.needs.replace(needs);
        self.issue_config.replace(config.clone());
        self.bridge.replace(OperatorBridge::from_config(config.notify.as_ref()));
        self.slots.replace(config.clone());
        if let Some(interface) = &self.interface {
            // An interface that already closed has nothing left to redraw.
            drop(interface.send(Update::Mode(mode_choice(config))));
        }
        if self.builder.sandbox.systemd_run.is_some() {
            warnings.extend(relimit(config));
        }
        Ok(Applied { projects, warnings })
    }

    /// Rebuilds a project whose manifest changed or whose key may have arrived, and returns a warning for each optional
    /// secret that it needs but lacks, once it connects. The keys that `config` needs count as needed even while the project waits for them.
    pub(crate) fn reconnect(
        &self,
        repo: &RepoId,
        path: &Path,
        config: ProjectConfig,
    ) -> Result<(PolledProject, Vec<String>)> {
        let machine = self.strata.machine.current();
        let loaded = LoadedProject { repo: repo.clone(), path: path.to_path_buf(), config };
        let own = project_needs(&machine.config, &loaded);
        self.need(repo, &own)?;
        let project = reconnect_project(&machine.config, loaded, self.ledger_path.as_deref())?;
        // A project that waits is rebuilt before every pass, so warn once it connects.
        let warnings = if project.connected().is_some() { unset_optional_secrets(&own, secret) } else { Vec::new() };
        Ok((project, warnings))
    }

    /// Makes `own` the needs of `repo`, and reads what they name from the password managers that ask nobody.
    fn need(&self, repo: &RepoId, own: &[SecretNeed]) -> Result<()> {
        let before = self.needs.current();
        let is_own = |need: &&SecretNeed| need.project == *repo;
        if before.iter().filter(is_own).eq(own) {
            return Ok(());
        }
        let needs: Vec<SecretNeed> = before.iter().filter(|need| !is_own(need)).chain(own).cloned().collect();
        self.secrets.reread(&needs)?;
        self.needs.replace(needs);
        Ok(())
    }

    /// Builds the decision model that judges a project's triage.
    pub(crate) fn decision_model(&self, project: &ProjectConfig) -> Result<Option<Box<dyn ClassifierBackend>>> {
        let machine = self.strata.machine.current();
        build_classifier(&choose_decision_model(None, &project.classifier, machine.config.decision.as_ref())?)
    }
}

/// Puts the CPU and memory limits of `config` on the agents that already run, returning a warning for each that could
/// not be. Sets every limit, so that one that failed before is tried again.
fn relimit(config: &DaemonConfig) -> Vec<String> {
    let mut warnings = Vec::new();
    if let Err(err) = limit_unit(AGENTS_SLICE, Shares::of_machine(config)) {
        warnings.push(format!("the limits of {AGENTS_SLICE} did not change: {err}"));
    }
    warnings.extend(relimit_archons(config));
    warnings
}

/// Puts the limits of `config` on each archon that already runs, returning a warning for each that could not be.
pub(crate) fn relimit_archons(config: &DaemonConfig) -> Vec<String> {
    let archons = config.archons.iter();
    archons
        .filter_map(|archon| {
            let err = limit_archon_scopes(&archon.name, Shares::of_archon(archon)).err()?;
            Some(format!("the limits of archon {} did not change: {err}", archon.name))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::slice;
    use std::sync::Arc;
    use std::sync::mpsc::{self, Receiver};
    use std::time::Duration;

    use egregore_factory_rules::config::ProjectConfig;
    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::daemon::world::MODEL_LABEL;
    use egregore_factory_rules::error::{Error, Result};
    use egregore_factory_rules::ports::{
        AeonLaunchSpec, AgentLaunchSpec, HarnessLauncher, LaunchOutcome, NamedTab, RepoId, TerminalActivity,
        TerminalInfo,
    };
    use egregore_factory_rules::secrets::Secret;
    use egregore_factory_rules::strata::StrataModel;
    use egregore_interface::{ModeChoice, Update};
    use egregore_swarm_runtime::herdr::{AeonPlace, BoardSockets, HerdrAdapter};
    use egregore_swarm_runtime::sandbox::SandboxHost;
    use egregore_swarm_runtime::secrets::{Keyring, SecretTools};
    use egregore_swarm_runtime::strata::{StrataEntries as _, StrataServer};
    use egregore_test_support::http::{MockHttpServer, MockResponse};
    use egregore_test_support::{temp_socket_dir, write_executable};

    use super::{Live, LiveLauncher, LiveMachine, LiveStrata, Machine, MachineBuilder};
    use crate::credentials::LocalCredentials;
    use crate::held_secrets::HeldSecrets;
    use crate::needed_secrets::{SecretNeed, Without};
    use crate::operator_bridge::OperatorBridge;
    use crate::projects::ProjectScope;

    /// A Claude Code transcript in which the agent wrote `on it`.
    const SAID_ON_IT: &str = concat!(
        r#"{"type":"assistant","uuid":"u1","sessionId":"s1","timestamp":"2026-12-07T00:00:00.000Z","#,
        r#""message":{"role":"assistant","content":[{"type":"text","text":"on it"}]}}"#,
        "\n"
    );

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
                strata: LiveStrata::new(machine, server),
                credentials: Live::new(LocalCredentials::for_machine(Some(&config)).expect("credentials")),
                issue_config: Live::new(config.clone()),
                bridge: Live::new(OperatorBridge::from_config(config.notify.as_ref())),
                slots: Live::new(config),
                secrets: Arc::new(no_secrets(&dir)),
                needs: Live::new(Vec::new()),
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

    fn no_secrets(dir: &Path) -> HeldSecrets {
        let tools = SecretTools { keyring: Keyring::Absent, ..SecretTools::default() };
        HeldSecrets::open(dir.join("secrets.env"), tools, Box::new(|_| None)).expect("no secrets file")
    }

    fn sandbox_host(dir: &Path) -> SandboxHost {
        SandboxHost {
            bwrap: None,
            systemd_run: None,
            slice_shares: Default::default(),
            home: dir.to_path_buf(),
            runtime_dir: None,
            state_dir: dir.to_path_buf(),
            memory_dir: dir.join(".local/state/oneironautics"),
            broker_socket: dir.join("broker/broker.sock"),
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
        strata_at(served, &format!("http://127.0.0.1:{port}"))
    }

    fn strata_at(served: &str, base_url: &str) -> String {
        format!("[strata.\"local/{served}\"]\nserve = [\"true\"]\nbase_url = \"{base_url}\"\n")
    }

    fn entry(served: &str, port: u16) -> (String, String) {
        (format!("local/{served}"), format!("http://127.0.0.1:{port}"))
    }

    #[test]
    fn a_changed_manifest_replaces_what_its_own_project_needs_and_nothing_else() {
        // Setup
        let fixture = Fixture::started_on("");
        let need = |repo: &RepoId, secret| SecretNeed {
            secret,
            project: repo.clone(),
            reason: repo.to_string(),
            without: Without::NoAgents,
        };
        let [billing, web] = ["acme/billing", "acme/web"].map(|repo| RepoId::parse(repo).expect("repo"));
        let other = need(&web, Secret::GitLabToken);
        fixture.live.needs.replace(vec![need(&billing, Secret::ForgejoToken), other.clone()]);

        // Execute
        let moved = need(&billing, Secret::LinearApiKey);
        fixture.live.need(&billing, slice::from_ref(&moved)).expect("needed");

        // Assert
        assert!(*fixture.live.needs.current() == [other, moved]);
    }

    #[test]
    fn an_applied_config_replaces_every_live_value_and_tells_the_interface_its_mode() {
        // Setup
        let fixture = Fixture::started_on("");
        let changed = "cpu_share = 0.05\n[notify.herdr]\n[interface]\ninterface_mode = \"night\"\n\
                       [sandbox]\nread_only = [\"kept.lock\"]\n";

        // Execute
        fixture.apply(changed);

        // Assert
        let machine = fixture.live.strata.machine.current();
        assert_eq!(machine.config, parsed(changed));
        assert_eq!(*fixture.live.slots.current(), parsed(changed));
        assert_eq!(*fixture.live.issue_config.current(), parsed(changed));
        assert!(format!("{:?}", machine.herdr).contains("kept.lock"), "the sandbox follows [sandbox]");
        assert!(format!("{:?}", machine.herdr).contains("CpuShare(0.05)"), "new launches follow cpu_share");
        assert!(fixture.live.bridge.current().is_some());
        assert_eq!(fixture.updates.try_recv(), Ok(Update::Mode(ModeChoice::Night)));
    }

    #[test]
    fn a_config_that_cannot_be_built_leaves_every_live_value_as_it_was() {
        // Setup
        let fixture = Fixture::started_on(&strata("old", 1));
        fixture.mark_started("old");
        let (machine, credentials) = (fixture.live.strata.machine.current(), fixture.live.credentials.current());
        let unreadable_key = "[notify.herdr]\n[github_app]\napp_id = 1\ninstallation_id = 2\n\
                              private_key_path = \"/nonexistent/app.pem\"\n";

        // Execute
        let refused = fixture.live.apply(&parsed(unreadable_key), &[]);

        // Assert
        assert!(refused.is_err());
        assert!(std::sync::Arc::ptr_eq(&machine, &fixture.live.strata.machine.current()));
        assert!(std::sync::Arc::ptr_eq(&credentials, &fixture.live.credentials.current()));
        assert!(fixture.live.bridge.current().is_none());
        assert_eq!(*fixture.live.slots.current(), parsed(&strata("old", 1)));
        assert_eq!(*fixture.live.issue_config.current(), parsed(&strata("old", 1)));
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
        assert!(fixture.live.strata.machine.current().config.projects.is_empty());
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

    #[test]
    fn a_running_server_whose_entry_stayed_keeps_its_place_among_the_configured_entries() {
        // Setup
        let fixture = Fixture::started_on(&format!("{}{}", strata("first", 1), strata("running", 2)));
        fixture.mark_started("running");

        // Execute
        fixture.apply(&format!("{}{}{}", strata("first", 1), strata("running", 2), strata("new", 3)));

        // Assert
        assert_eq!(fixture.tended(), [entry("first", 1), entry("running", 2), entry("new", 3)]);
    }

    /// Lists one terminal whose agent runs on `model`.
    #[derive(Debug)]
    struct OneAgentOn(&'static str);

    impl HarnessLauncher for OneAgentOn {
        fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
            Ok(vec![TerminalInfo {
                address: "t7".to_owned(),
                name: None,
                cwd: PathBuf::from("/tmp"),
                status_state: "working".to_owned(),
                labels: BTreeMap::from([(MODEL_LABEL.to_owned(), self.0.to_owned())]),
                activity: TerminalActivity::default(),
            }])
        }

        fn launch(&self, _: &AgentLaunchSpec) -> Result<LaunchOutcome> {
            Err(Error::Config("not launched here".to_owned()))
        }

        fn launch_aeon(&self, _: &AeonLaunchSpec) -> Result<LaunchOutcome> {
            Err(Error::Config("not launched here".to_owned()))
        }

        fn send(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }

        fn kill_and_remove(&self, _: &str) -> Result<()> {
            Ok(())
        }

        fn finished_at(&self, _: &str) -> Result<Option<u64>> {
            Ok(None)
        }

        fn last_message(&self, _: &egregore_factory_rules::ports::AgentSession) -> Result<Option<String>> {
            Ok(None)
        }

        fn name_pending_tabs(&self, _: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
            Ok(Vec::new())
        }
    }

    /// A fixture whose `local/old` server runs at the returned URL after its entry left the config, stopped by `stop`.
    fn left_running(stop: &str) -> (Fixture, MockHttpServer) {
        let server =
            MockHttpServer::with_handler(|_| MockResponse::json(200, r#"{"data":[{"id":"old"}]}"#)).expect("server");
        let fixture = Fixture::started_on(&format!("{}{stop}\n", strata_at("old", &server.base_url())));
        fixture.mark_started("old");
        fixture.apply("");
        (fixture, server)
    }

    fn configured(config: &str) -> StrataModel {
        parsed(config).strata.into_iter().next().expect("one entry")
    }

    #[test]
    fn a_launch_stops_the_idle_server_that_holds_its_model_or_its_url() {
        // Setup
        let moved = left_running("stop = [\"true\"]");
        let replaced = left_running("stop = [\"true\"]");
        let successors = [configured(&strata("old", 1)), configured(&strata_at("new", &replaced.1.base_url()))];

        // Execute
        let cleared = [(&moved.0, &successors[0]), (&replaced.0, &successors[1])]
            .map(|(fixture, next)| fixture.live.strata.make_way_for(next, &OneAgentOn("local/other")));

        // Assert
        assert!(cleared.iter().all(Result::is_ok), "{cleared:?}");
        assert!(moved.0.tended().is_empty() && replaced.0.tended().is_empty());
        assert!(!moved.0.marker("old").exists() && !replaced.0.marker("old").exists());
    }

    #[test]
    fn a_launch_is_refused_while_the_server_in_its_way_cannot_be_stopped() {
        // Setup
        let used = left_running("stop = [\"true\"]");
        let unstoppable = left_running("");
        let moved = configured(&strata("old", 1));

        // Execute
        let while_used = used.0.live.strata.make_way_for(&moved, &OneAgentOn("local/old"));
        let without_stop = unstoppable.0.live.strata.make_way_for(&moved, &OneAgentOn("local/other"));

        // Assert
        let reasons = [while_used, without_stop].map(|refused| refused.expect_err("in the way").to_string());
        assert!(reasons[0].contains("still serves t7"), "{reasons:?}");
        assert!(reasons[1].contains("stop it by hand"), "{reasons:?}");
        assert!(used.0.marker("old").exists() && unstoppable.0.marker("old").exists());
    }

    #[test]
    fn a_launch_leaves_an_outgoing_server_that_is_not_in_its_way() {
        // Setup
        let (fixture, server) = left_running("stop = [\"true\"]");

        // Execute
        let cleared = fixture.live.strata.make_way_for(&configured(&strata("new", 1)), &OneAgentOn("local/other"));

        // Assert
        assert!(cleared.is_ok(), "{cleared:?}");
        assert_eq!(fixture.tended(), [("local/old".to_owned(), server.base_url())]);
    }

    #[test]
    fn the_last_message_of_a_session_is_read_from_its_transcript() {
        // Setup
        let fixture = Fixture::started_on("");
        let launcher = LiveLauncher::new(fixture.live.strata.clone());
        let transcript = fixture.dir.join("s1.jsonl");
        fs::write(&transcript, SAID_ON_IT).expect("transcript");
        let session = |harness: &str| egregore_factory_rules::ports::AgentSession {
            harness: harness.to_owned(),
            session_id: "s1".to_owned(),
            transcript: transcript.clone(),
        };

        // Execute
        let written = launcher.last_message(&session("claude"));
        let unknown = launcher.last_message(&session("abacus"));

        // Assert
        assert_eq!(written.expect("last_message").as_deref(), Some("on it"));
        assert!(unknown.is_err_and(|refused| refused.to_string().contains("`abacus` is no harness")));
    }

    #[test]
    fn a_message_a_kill_and_a_finish_time_go_through_the_herdr_adapter_in_force() {
        // Setup
        let fixture = Fixture::started_on("");
        let launcher = LiveLauncher::new(fixture.live.strata.clone());
        let (hc, calls) = (fixture.dir.join("hc"), fixture.dir.join("hc.calls"));
        let script = format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\nif [ \"$1\" = get ]; then echo '{{\"address\":\"t7\",\"finished_ms\":9000}}'; fi\n",
            calls.display()
        );
        write_executable(&hc, &script).expect("fake hc");
        let herdr = HerdrAdapter::with_bin(hc.display().to_string(), Duration::ZERO, Duration::ZERO);
        fixture.live.strata.machine.replace(Machine { config: parsed(""), herdr });

        // Execute
        let sent = launcher.send("t7", "hello");
        let finished_at = launcher.finished_at("t7");
        let killed = launcher.kill_and_remove("t7");

        // Assert
        assert!(sent.is_ok() && killed.is_ok(), "{sent:?} {killed:?}");
        assert_eq!(finished_at.expect("finished_at"), Some(9));
        assert_eq!(fs::read_to_string(&calls).expect("calls"), "send t7 hello\nget --json t7\nkill t7\nrm t7\n");
    }

    #[test]
    fn a_project_is_judged_by_the_backend_its_manifest_names() {
        // Setup
        let fixture = Fixture::started_on("");
        let judged = ["harness", "none"].map(|backend| {
            ProjectConfig::parse(&format!("default_branch = \"main\"\n[classifier]\nbackend = \"{backend}\"\n"))
                .expect("manifest")
        });

        // Execute
        let models = judged.map(|project| fixture.live.decision_model(&project).expect("decision model").is_some());

        // Assert
        assert_eq!(models, [true, false]);
    }
}

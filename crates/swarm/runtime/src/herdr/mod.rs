//! Herdr (`hc`) terminal launcher adapter implementing [`HarnessLauncher`].

use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::iter;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde::de::DeserializeOwned;

use egregore_contracts::error::{Error, Result};
use egregore_contracts::window::{WINDOW_ENV, desktop_program};
use egregore_contracts::xdg::BOARD_SOCKET_ENV;
use egregore_contracts::{
    AEON_HARNESS_LABEL, AEON_ROLE_LABEL, AEON_ROLE_VALUE, AeonLaunchSpec, AgentLaunchSpec, AgentSession, HARNESS_LABEL,
    HarnessCommandBuilder, HarnessLauncher, ISSUE_ENV, LaunchOutcome, LaunchRoom, NamedTab, NotResumedCause,
    PaneManager, SHARED_TARGET_ENV, TabNaming, TerminalActivity, TerminalInfo, UsageLimit, WORKTREE_LABEL, archon_in,
    is_aeon_terminal, is_blocked_status, is_busy_status,
};

use app::{AppTab, HerdrApp};

use crate::agent_slice::{Agent, Shares};
use crate::git::main_checkout_root;
use crate::sandbox::{AgentRoom, ReviewerRoom, Sandbox};

mod app;
mod archon;
mod child;

pub use archon::{ArchonStart, ArchonTerminal, Sent};
pub use child::{ChildSpec, DaemonLabel};

const DEFAULT_START_TIMEOUT: Duration = Duration::from_secs(120);
const POLL_INTERVAL: Duration = Duration::from_secs(5);
const SPACE_LABEL: &str = "herdr.space";
const TAB_LABEL: &str = "herdr.tab";
/// Bounds the walk up a terminal's parents, so a cycle in Herdr's answers cannot hang a launch.
const MAX_PARENT_DEPTH: usize = 16;

/// Orchestrates agent terminals via the `hc` CLI, and names their tabs via `egregore-ui`, or `herdr-app` on a
/// machine without it.
#[derive(Debug, Clone)]
pub struct HerdrAdapter {
    hc_bin: String,
    app: HerdrApp,
    own_terminal: Option<String>,
    start_timeout: Duration,
    poll_interval: Duration,
    command_builder: Option<Arc<dyn HarnessCommandBuilder>>,
    aeon_place: AeonPlace,
    board_sockets: Option<BoardSockets>,
    sandbox: Option<Sandbox>,
    /// The `PATH=...` assignment each launched agent starts with.
    agent_path: Option<OsString>,
    /// The socket of egregore's window, when the daemon runs in it.
    window: Option<PathBuf>,
}

/// Binds the socket for an agent name and returns where it listens.
type MintSocket = dyn Fn(&str) -> Result<PathBuf> + Send + Sync;

/// Mints the `divining` socket a launched agent posts through and returns its path.
#[derive(Clone)]
pub struct BoardSockets(Arc<MintSocket>);

impl BoardSockets {
    /// Wraps `mint`, which binds the socket for an agent name and returns where it listens.
    pub fn new(mint: impl Fn(&str) -> Result<PathBuf> + Send + Sync + 'static) -> Self {
        Self(Arc::new(mint))
    }
}

impl fmt::Debug for BoardSockets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BoardSockets")
    }
}

/// Where an aeon the adapter launches appears in the Herdr window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AeonPlace {
    /// A tab of its own in the space of the terminal the daemon runs in.
    #[default]
    OwnTab,
    /// A pane beside the terminal the daemon runs in, in the same tab.
    BesideDaemon,
}

impl Default for HerdrAdapter {
    fn default() -> Self {
        Self::with_bin("hc", DEFAULT_START_TIMEOUT, POLL_INTERVAL)
    }
}

impl HerdrAdapter {
    /// Creates an adapter invoking a custom `hc` executable and polling timings (for integration tests).
    #[must_use]
    pub fn with_bin(hc_bin: impl Into<String>, start_timeout: Duration, poll_interval: Duration) -> Self {
        Self {
            hc_bin: hc_bin.into(),
            app: HerdrApp::new(desktop_program()),
            own_terminal: env::var("HC_TERMINAL_ID").ok().filter(|id| !id.is_empty()),
            start_timeout,
            poll_interval,
            command_builder: None,
            aeon_place: AeonPlace::OwnTab,
            board_sockets: None,
            sandbox: None,
            agent_path: None,
            window: None,
        }
    }

    /// Attaches the harness command builder used when launching terminals and checking usage limits.
    #[must_use]
    pub fn with_command_builder(mut self, builder: Arc<dyn HarnessCommandBuilder>) -> Self {
        self.command_builder = Some(builder);
        self
    }

    /// Puts an aeon the adapter launches at `place`.
    #[must_use]
    pub const fn with_aeon_place(mut self, place: AeonPlace) -> Self {
        self.aeon_place = place;
        self
    }

    /// Gives each agent the adapter launches its own `divining` socket, named in `EGREGORE_BOARD_SOCKET`.
    #[must_use]
    pub fn with_board_sockets(mut self, sockets: BoardSockets) -> Self {
        self.board_sockets = Some(sockets);
        self
    }

    /// Puts the directory of `bin`, the daemon's own `egregore`, first on the `PATH` of each agent the adapter
    /// launches, so the `egregore` an agent runs is the daemon's build and not whichever one the shell finds first.
    ///
    /// # Errors
    ///
    /// Returns a configuration error when `bin` has no directory or that directory cannot go on a `PATH`.
    pub fn with_egregore(mut self, bin: &Path) -> Result<Self> {
        let dir = bin.parent().ok_or_else(|| Error::Config(format!("{} has no directory", bin.display())))?;
        let inherited = env::var_os("PATH");
        let dirs = iter::once(dir.to_path_buf()).chain(inherited.iter().flat_map(env::split_paths));
        let path = env::join_paths(dirs)
            .map_err(|err| Error::Config(format!("{} cannot go on PATH: {err}", dir.display())))?;
        let mut assignment = OsString::from("PATH=");
        assignment.push(path);
        self.agent_path = Some(assignment);
        Ok(self)
    }

    /// Tells the aeon the adapter launches that it runs in the window at `socket`, because `hc run` does not pass the
    /// daemon's environment on.
    #[must_use]
    pub fn with_window(mut self, socket: Option<PathBuf>) -> Self {
        self.window = socket;
        self
    }

    fn in_window(&self, mut agent_cmd: Vec<String>) -> Vec<String> {
        if let Some(window) = &self.window {
            agent_cmd.splice(0..0, ["env".to_owned(), format!("{WINDOW_ENV}={}", window.display())]);
        }
        agent_cmd
    }

    /// Runs each servitor the adapter launches inside `sandbox`. The aeon runs outside it.
    #[must_use]
    pub fn with_sandbox(mut self, sandbox: Sandbox) -> Self {
        self.sandbox = Some(sandbox);
        self
    }

    /// Starts the terminal for `spec` running `agent_cmd` and waits for it to start working.
    fn start_agent(&self, spec: &AgentLaunchSpec, agent_cmd: &[String]) -> Result<LaunchOutcome> {
        let builder = self.command_builder()?;
        let place = self.resolve_herdr_space().map(|space| HerdrPlace::new(space, &spec.name)).transpose()?;
        let mut cmd = self.hc_run(&spec.name, &spec.worktree);
        cmd.args([
            "--label",
            &format!("egregore.repo={}", spec.repo),
            "--label",
            &format!("egregore.harness={}", spec.harness),
            "--label",
            &format!("egregore.title={}", spec.title),
            "--label",
            &format!("{WORKTREE_LABEL}={}", spec.worktree.display()),
        ]);
        for (key, value) in spec.work_labels() {
            cmd.args(["--label", &format!("{key}={value}")]);
        }
        label_model_and_place(&mut cmd, &spec.model, place.as_ref());
        self.push_agent_command(&mut cmd, &spec.name, Some(spec), agent_cmd)?;
        if let Some(refused) = start_terminal(&mut cmd, &spec.name, builder)? {
            return Ok(refused);
        }

        let outcome = self.await_working(spec, place.as_ref())?;
        if spec.resume.is_some() && !matches!(outcome, LaunchOutcome::Launched { .. }) {
            // A later pass repeats the resume, and a terminal left here would pass for the agent until then.
            self.close_unresumed(&spec.name)?;
        }
        Ok(outcome)
    }

    /// Closes the terminal `name` of a resume that failed. A terminal that is already gone needs no closing.
    fn close_unresumed(&self, name: &str) -> Result<()> {
        let closed = self.kill_and_remove(name);
        match (closed, self.read_terminal_detail(name)) {
            (Ok(()), _) | (Err(_), Err(Error::TerminalGone(_))) => Ok(()),
            (Err(failure), Ok(_) | Err(_)) => Err(failure),
        }
    }

    /// Waits for the terminal of `spec` to start working. A reviewer that waits for a person has started too: each copy that
    /// it reads is a new folder to its harness, which can ask whether to trust it. A resumed session that ends first, or that does not start in
    /// time, was not resumed.
    fn await_working(&self, spec: &AgentLaunchSpec, place: Option<&HerdrPlace>) -> Result<LaunchOutcome> {
        let builder = self.command_builder()?;
        let start = Instant::now();
        let mut last_seen = "unreadable".to_owned();
        while start.elapsed() < self.start_timeout {
            if let Some(detail) = self.get_terminal_detail(&spec.name) {
                let state = detail.state();
                let msg = detail.msg().unwrap_or("");
                let awaits_person = spec.room == LaunchRoom::Reviewer && is_blocked_status(state);
                if state == "working" || awaits_person {
                    let tab = self.name_tab(place, &spec.name);
                    return Ok(LaunchOutcome::Launched { terminal_address: detail.address, tab });
                }
                if state == "error" && builder.looks_rate_limited(msg) {
                    return Ok(usage_limited(msg));
                }
                if spec.resume.is_some() && detail.finished_ms.is_some() {
                    return Ok(self.not_resumed(&spec.name, NotResumedCause::SessionLost, "the harness ended at once"));
                }
                if state == "error" && spec.resume.is_none() {
                    drop(self.kill_and_remove(&detail.address));
                    return Err(Error::Config(format!("terminal {} failed to start: {msg}", spec.name)));
                }
                last_seen = format!("{state} {msg}").trim().to_owned();
            }
            thread::sleep(self.poll_interval);
        }
        let timeout = self.start_timeout;
        if spec.resume.is_some() {
            let why = format!("the session did not start working within {timeout:?}");
            return Ok(self.not_resumed(&spec.name, NotResumedCause::StartTimeout, &why));
        }
        drop(self.kill_and_remove(&spec.name));
        let reason =
            format!("terminal {} did not enter `working` within {timeout:?}, and was last `{last_seen}`", spec.name);
        Ok(LaunchOutcome::NotStarted { reason })
    }

    /// Returns that the session in terminal `name` was not resumed because of `why`, with the last line that it shows.
    fn not_resumed(&self, name: &str, cause: NotResumedCause, why: &str) -> LaunchOutcome {
        let shown = self.last_line(name).map(|line| format!(", and its terminal shows: {line}"));
        LaunchOutcome::NotResumed { reason: format!("{why}{}", shown.unwrap_or_default()), cause }
    }

    /// Appends the agent's command after `--`. On a host that can limit agents, the command starts in a scope of its
    /// own, and `servitor` in its room of the sandbox. The command runs through `env` with
    /// `EGREGORE_BOARD_SOCKET` set when the adapter mints board sockets, with `PATH` set when it knows the daemon's own
    /// `egregore`, with `BASH_ENV` set when it has a sandbox host, with `CARGO_BUILD_JOBS` set when that host limits
    /// agents, and with the [`session_env`] of `servitor`, because `hc run` has no environment flag.
    fn push_agent_command(
        &self,
        cmd: &mut Command,
        name: &str,
        servitor: Option<&AgentLaunchSpec>,
        agent_cmd: &[String],
    ) -> Result<()> {
        cmd.arg("--");
        let socket = self.board_sockets.as_ref().map(|BoardSockets(mint)| mint(name)).transpose()?;
        let mut scope_env = Vec::new();
        if let Some(sandbox) = &self.sandbox {
            let scope = sandbox.host().agent_scope(Agent::Terminal(name), Shares::default())?;
            scope_env.extend(scope.env.into_iter().map(|(key, value)| OsString::from(format!("{key}={value}"))));
            cmd.args(scope.command);
            if let Some(spec) = servitor {
                cmd.args(wrap_in_room(sandbox, spec, socket.as_deref())?);
            }
        }
        let board = socket.map(|socket| OsString::from(format!("{BOARD_SOCKET_ENV}={}", socket.display())));
        // Incremental caches grow without bound in each agent's target directory and filled the operator's disk.
        let not_incremental = OsString::from("CARGO_INCREMENTAL=0");
        let assignments = board.iter().chain(&self.agent_path).chain(&scope_env).chain([&not_incremental]);
        cmd.arg("env").args(assignments).args(servitor.map(session_env).unwrap_or_default());
        cmd.args(agent_cmd);
        Ok(())
    }

    /// Returns an `hc run` command that starts terminal `name` in `cwd` with no parent and no pane.
    fn hc_run(&self, name: &str, cwd: &Path) -> Command {
        let mut cmd = Command::new(&self.hc_bin);
        cmd.args(["run", "--bg", "--no-parent", "--name", name]).arg("--cwd").arg(cwd);
        cmd
    }

    fn command_builder(&self) -> Result<&dyn HarnessCommandBuilder> {
        self.command_builder
            .as_deref()
            .ok_or_else(|| Error::Config("HerdrAdapter has no harness command builder configured".to_owned()))
    }

    /// Replaces the executable that names tabs (for integration tests).
    #[must_use]
    pub fn with_app_bin(mut self, app_bin: impl Into<PathBuf>) -> Self {
        self.app = HerdrApp::new(app_bin);
        self
    }

    /// Sets the terminal the daemon runs in, whose Herdr space new agents join, in place of `HC_TERMINAL_ID` (for
    /// integration tests).
    #[must_use]
    pub fn inside_terminal(mut self, address: impl Into<String>) -> Self {
        self.own_terminal = Some(address.into());
        self
    }

    /// Returns the usage-limit notice on a resting agent's screen. Only servitors and the aeon are read, and
    /// only at rest, which keeps the cost to one `hc read` per resting agent per listing. An agent with no rest time is not read
    /// either: its reset time cannot be resolved, and the current time would move a passed reset to the next day.
    fn usage_limit_shown(&self, terminal: &TerminalInfo) -> Option<UsageLimit> {
        // The limit of an archon is read once its turn ends, with `archon_usage_limit`.
        if !runs_an_agent(terminal) || archon_in(terminal).is_some() || is_busy_status(&terminal.status_state) {
            return None;
        }
        self.usage_limit_since(&terminal.address, terminal.activity.status_since_epoch_secs?)
    }

    /// Returns the usage-limit notice on the screen of terminal `address`, whose agent rests since `rested_at`.
    fn usage_limit_since(&self, address: &str, rested_at: u64) -> Option<UsageLimit> {
        let builder = self.command_builder.as_deref()?;
        builder.usage_limit_on_screen(&self.last_screen(address)?, rested_at)
    }

    /// Returns the last line on the screen of terminal `id` that is not blank.
    #[must_use]
    pub fn last_line(&self, id: &str) -> Option<String> {
        let screen = self.last_screen(id)?;
        screen.lines().map(str::trim).rfind(|line| !line.is_empty()).map(str::to_owned)
    }

    /// Returns the terminal that egregore itself runs in, or `None` outside Herdr.
    #[must_use]
    pub fn own_terminal(&self) -> Option<&str> {
        self.own_terminal.as_deref()
    }

    /// Returns the terminals that `hc ls` lists with the arguments `filter`.
    fn list(&self, filter: &[&str]) -> Result<Vec<HcTerminalEntry>> {
        let output = Command::new(&self.hc_bin).args(["ls", "--json"]).args(filter).output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Config(format!("`hc ls --json` failed: {}", stderr.trim())));
        }
        let listed: HcListResponse = serde_json::from_slice(&output.stdout)
            .map_err(|err| Error::Config(format!("invalid `hc ls --json` output: {err}")))?;
        Ok(listed.terminals)
    }

    /// Returns what terminal `id` last showed, finished terminals included, or `None` when `hc` cannot read it.
    #[must_use]
    pub fn last_screen(&self, id: &str) -> Option<String> {
        self.hc_json::<HcScreen>(&["read", "--json", id]).map(|screen| screen.text)
    }

    fn get_terminal_detail(&self, id: &str) -> Option<HcTerminalDetail> {
        self.read_terminal_detail(id).ok()
    }

    /// Reads what `hc get` reports of terminal `id`, failing with [`Error::TerminalGone`] when `hc` does not know it.
    fn read_terminal_detail(&self, id: &str) -> Result<HcTerminalDetail> {
        let output = Command::new(&self.hc_bin).args(["get", "--json", id]).output()?;
        if !output.status.success() {
            return Err(classify_failure("get", id, output.status.code(), &output.stderr));
        }
        serde_json::from_slice(&output.stdout)
            .map_err(|err| Error::Config(format!("invalid `hc get --json` output: {err}")))
    }

    /// Runs `hc` with `args` and reads its JSON answer, or returns `None` when `hc` fails or prints something
    /// unreadable.
    fn hc_json<T: DeserializeOwned>(&self, args: &[&str]) -> Option<T> {
        let output = Command::new(&self.hc_bin).args(args).output().ok()?;
        if !output.status.success() {
            return None;
        }
        serde_json::from_slice(&output.stdout).ok()
    }

    /// Returns the Herdr space of the terminal the daemon runs in, or of its nearest ancestor that has one.
    fn resolve_herdr_space(&self) -> Option<String> {
        let mut terminal = self.own_terminal.clone()?;
        for _ in 0..MAX_PARENT_DEPTH {
            let info = self.get_terminal_detail(&terminal)?;
            if let Some(space) = info.labels.get(SPACE_LABEL).filter(|s| !s.is_empty()) {
                return Some(space.clone());
            }
            terminal = info.parent.filter(|s| !s.is_empty())?;
        }
        None
    }

    /// Reads one `hc ls` entry as a [`TerminalInfo`], filling in what only `hc get` and the screen report. Returns
    /// `None` when the terminal closed after `hc ls` listed it.
    ///
    /// # Errors
    ///
    /// Returns an error when `hc get` fails, because an agent without its labels reads as no agent.
    fn terminal_info(&self, entry: HcTerminalEntry) -> Result<Option<TerminalInfo>> {
        let detail = match self.read_terminal_detail(&entry.address) {
            Ok(detail) => detail,
            Err(Error::TerminalGone(_)) => return Ok(None),
            Err(failure) => return Err(failure),
        };
        let mut status_state = entry.state().to_owned();
        let mut labels = entry.labels;
        // `hc ls --json` omits labels and timings, which only `hc get --json` reports.
        if status_state.is_empty() {
            detail.state().clone_into(&mut status_state);
        }
        let activity = TerminalActivity {
            started_at_epoch_secs: detail.created_ms.map(|ms| ms / 1000),
            status_since_epoch_secs: detail.status_ms.map(|ms| ms / 1000),
            status_message: detail.msg().map(str::to_owned),
            foreground: detail.foreground.as_ref().and_then(HcForeground::command),
            usage_limit: None,
        };
        if labels.is_empty() {
            labels = detail.labels;
        }
        let mut terminal = TerminalInfo {
            address: entry.address,
            name: entry.name,
            cwd: PathBuf::from(entry.cwd),
            status_state,
            labels,
            activity,
        };
        terminal.activity.usage_limit = self.usage_limit_shown(&terminal);
        Ok(Some(terminal))
    }

    /// Names the agent's tab with its servitor sigil. Only a terminal placed in a Herdr space has a tab.
    fn name_tab(&self, place: Option<&HerdrPlace>, name: &str) -> TabNaming {
        match place {
            Some(place) => self.app.rename_tab(&place.tab, name),
            None => TabNaming::Pending { reason: "the daemon runs outside a Herdr space".to_owned() },
        }
    }
}

/// Herdr space and tab that an agent terminal joins through its `herdr.space` and `herdr.tab` labels.
struct HerdrPlace {
    space: String,
    tab: String,
}

impl HerdrPlace {
    /// Places agent `name` in a new tab of `space`. The time in the id keeps a reused sigil out of an old tab.
    fn new(space: String, name: &str) -> Result<Self> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|err| Error::Config(format!("the system clock is set before 1970: {err}")))?;
        Ok(Self { space, tab: format!("tb-egregore-{name}-{}", now.as_millis()) })
    }
}

/// Returns whether `terminal` runs an agent that the daemon started, an archon, or the aeon.
fn runs_an_agent(terminal: &TerminalInfo) -> bool {
    terminal.labels.contains_key(HARNESS_LABEL) || archon_in(terminal).is_some() || is_aeon_terminal(terminal)
}

/// Returns the tab id and name of an agent's terminal whose tab still has Herdr's positional name.
fn unnamed_agent_tab<'a>(terminal: &'a TerminalInfo, tabs: &[AppTab]) -> Option<(&'a str, &'a str)> {
    if !runs_an_agent(terminal) {
        return None;
    }
    let tab_id = terminal.labels.get(TAB_LABEL)?;
    let name = archon_in(terminal).or(terminal.name.as_deref())?;
    tabs.iter().find(|tab| &tab.id == tab_id).filter(|tab| tab.has_positional_name()).map(|_| (tab_id.as_str(), name))
}

impl HarnessLauncher for HerdrAdapter {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        self.list(&[])?.into_iter().filter_map(|entry| self.terminal_info(entry).transpose()).collect()
    }

    fn launch(&self, spec: &AgentLaunchSpec) -> Result<LaunchOutcome> {
        let builder = self.command_builder()?;
        builder.preflight()?;
        if let Some(AgentSession { transcript, .. }) =
            spec.resume.as_ref().filter(|session| !session.transcript.is_file())
        {
            let reason = format!("no transcript is at {}", transcript.display());
            return Ok(LaunchOutcome::NotResumed { reason, cause: NotResumedCause::SessionLost });
        }
        let agent_cmd = builder.build_agent_command(spec)?;
        self.start_agent(spec, &agent_cmd)
    }

    fn launch_aeon(&self, spec: &AeonLaunchSpec) -> Result<LaunchOutcome> {
        let builder = self.command_builder()?;
        builder.preflight()?;
        let agent_cmd = self.in_window(builder.build_aeon_command(spec)?);
        let beside = self.own_terminal.clone().filter(|_| self.aeon_place == AeonPlace::BesideDaemon);
        let place = match beside {
            Some(_) => None,
            None => self.resolve_herdr_space().map(|space| HerdrPlace::new(space, &spec.name)).transpose()?,
        };
        let mut cmd = self.hc_run(&spec.name, &spec.cwd);
        cmd.args([
            "--label",
            &format!("{AEON_ROLE_LABEL}={AEON_ROLE_VALUE}"),
            "--label",
            &format!("{AEON_HARNESS_LABEL}={}", spec.harness),
            "--label",
            &format!("egregore.title={}", spec.name),
        ]);
        label_model_and_place(&mut cmd, &spec.model, place.as_ref());
        self.push_agent_command(&mut cmd, &spec.name, None, &agent_cmd)?;
        if let Some(refused) = start_terminal(&mut cmd, &spec.name, builder)? {
            return Ok(refused);
        }
        // Show it at once, so a prompt it opens with, such as a folder trust question, has a pane to answer in.
        let shown = beside.as_ref().map(|anchor| {
            self.get_terminal_detail(&spec.name)
                .ok_or_else(|| Error::Config(format!("no terminal {}", spec.name)))
                .and_then(|detail| self.show_beside(&detail.address, anchor))
        });

        let start = Instant::now();
        while start.elapsed() < self.start_timeout {
            if let Some(detail) = self.get_terminal_detail(&spec.name) {
                let state = detail.state();
                let msg = detail.msg().unwrap_or("");
                if matches!(state, "working" | "idle") {
                    let tab = match &shown {
                        Some(Ok(())) => TabNaming::Named,
                        Some(Err(err)) => TabNaming::Pending { reason: format!("not shown beside the daemon: {err}") },
                        None => self.name_tab(place.as_ref(), &spec.name),
                    };
                    return Ok(LaunchOutcome::Launched { terminal_address: detail.address, tab });
                }
                if state == "error" {
                    drop(self.kill_and_remove(&detail.address));
                    if builder.looks_rate_limited(msg) {
                        return Ok(usage_limited(msg));
                    }
                    return Err(Error::Config(format!("aeon terminal {} failed to start: {msg}", spec.name)));
                }
            }
            thread::sleep(self.poll_interval);
        }

        drop(self.kill_and_remove(&spec.name));
        Err(Error::Config(format!("terminal {} did not start within {:?}", spec.name, self.start_timeout)))
    }

    fn send(&self, address: &str, text: &str) -> Result<()> {
        let output = Command::new(&self.hc_bin).args(["send", address, text]).output()?;
        if !output.status.success() {
            return Err(classify_failure("send", address, output.status.code(), &output.stderr));
        }
        Ok(())
    }

    fn kill_and_remove(&self, address: &str) -> Result<()> {
        let _kill = Command::new(&self.hc_bin).args(["kill", address]).output()?;
        let rm_out = Command::new(&self.hc_bin).args(["rm", address]).output()?;
        if !rm_out.status.success() {
            let stderr = String::from_utf8_lossy(&rm_out.stderr);
            return Err(Error::Config(format!("`hc rm {address}` failed: {}", stderr.trim())));
        }
        Ok(())
    }

    fn finished_at(&self, address: &str) -> Result<Option<u64>> {
        match self.read_terminal_detail(address) {
            Ok(detail) => Ok(detail.finished_ms.map(|ms| ms / 1000)),
            Err(Error::TerminalGone(_)) => Ok(None),
            Err(failure) => Err(failure),
        }
    }

    fn last_message(&self, session: &AgentSession) -> Result<Option<String>> {
        self.command_builder()?.last_message(session)
    }

    fn name_pending_tabs(&self, terminals: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
        if !terminals.iter().any(|terminal| terminal.labels.contains_key(TAB_LABEL)) {
            return Ok(Vec::new());
        }
        let Some(tabs) = self.app.tabs()? else {
            return Ok(Vec::new());
        };
        let mut named = Vec::new();
        for terminal in terminals {
            if let Some((tab_id, name)) = unnamed_agent_tab(terminal, &tabs)
                && self.app.rename_tab(tab_id, name) == TabNaming::Named
            {
                named.push(NamedTab { address: terminal.address.clone(), name: name.to_owned() });
            }
        }
        Ok(named)
    }
}

impl PaneManager for HerdrAdapter {
    fn focus_terminal(&self, terminal_address: &str) -> Result<()> {
        self.app.focus_terminal(terminal_address)
    }
}

/// Returns the command that runs the agent of `spec` in its room of `sandbox`.
fn wrap_in_room(sandbox: &Sandbox, spec: &AgentLaunchSpec, board_socket: Option<&Path>) -> Result<Vec<String>> {
    match spec.room {
        LaunchRoom::Servitor => sandbox.wrap(&AgentRoom {
            worktree: &spec.worktree,
            checkout: &main_checkout_root(&spec.worktree)?,
            shared_target: spec.shared_target_dir.as_deref(),
            board_socket,
        }),
        LaunchRoom::Reviewer => sandbox.wrap_reviewer(&ReviewerRoom { copy: &spec.worktree, board_socket }),
    }
}

/// Returns the assignments that tell the hooks of the agent in `spec` its issue and where it shares compiled dependencies.
fn session_env(spec: &AgentLaunchSpec) -> Vec<OsString> {
    let issue = spec.issue.as_ref().map(|issue| assignment(ISSUE_ENV, issue));
    let shared_target = spec.shared_target_dir.as_ref().map(|shared| assignment(SHARED_TARGET_ENV, shared));
    issue.into_iter().chain(shared_target).collect()
}

/// Returns `key=value`, as `env` takes it.
fn assignment(key: &str, value: impl AsRef<OsStr>) -> OsString {
    let mut assignment = OsString::from(key);
    assignment.push("=");
    assignment.push(value);
    assignment
}

/// Labels `cmd` with the agent's model, when it names one, and with the Herdr space and tab it joins.
fn label_model_and_place(cmd: &mut Command, model: &str, place: Option<&HerdrPlace>) {
    if !model.trim().is_empty() {
        cmd.args(["--label", &format!("egregore.model={model}")]);
    }
    if let Some(place) = place {
        cmd.args(["--label", &format!("{SPACE_LABEL}={}", place.space)]);
        cmd.args(["--label", &format!("{TAB_LABEL}={}", place.tab)]);
    }
}

/// Runs `cmd`, an `hc run` for terminal `name`. Returns [`LaunchOutcome::RateLimited`] when `hc` refuses with what
/// reads as the harness's rate limit, and `None` once the terminal starts.
fn start_terminal(cmd: &mut Command, name: &str, builder: &dyn HarnessCommandBuilder) -> Result<Option<LaunchOutcome>> {
    let output = cmd.output()?;
    if output.status.success() {
        return Ok(None);
    }
    let combined = combined_output(&output);
    if builder.looks_rate_limited(&combined) {
        return Ok(Some(usage_limited(combined.trim())));
    }
    Err(hc_run_failed(name, &combined))
}

/// Returns the refusal of a launch that the harness answers with its usage or rate limit.
fn usage_limited(reason: &str) -> LaunchOutcome {
    LaunchOutcome::RateLimited { reason: reason.to_owned() }
}

/// Returns what a command wrote to stdout and then stderr.
fn combined_output(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

fn hc_run_failed(name: &str, combined: &str) -> Error {
    Error::Config(format!("`hc run` failed for {name}: {}", combined.trim()))
}

/// Maps a failure of `hc <verb>` to [`Error::TerminalGone`] when `hc` reports `not_found` (3) or `finished` (11).
fn classify_failure(verb: &str, address: &str, exit_code: Option<i32>, stderr_bytes: &[u8]) -> Error {
    let stderr = String::from_utf8_lossy(stderr_bytes);
    let trimmed = stderr.trim();
    let json_gone = serde_json::from_slice::<HcErrorEnvelope>(stderr_bytes)
        .ok()
        .is_some_and(|env| matches!(env.error.kind.as_str(), "not_found" | "finished"));
    if matches!(exit_code, Some(3 | 11)) || json_gone {
        return Error::TerminalGone(format!("terminal {address} is gone: {trimmed}"));
    }
    Error::Config(format!("`hc {verb} {address}` failed: {trimmed}"))
}

#[derive(Debug, Deserialize)]
struct HcErrorEnvelope {
    error: HcErrorBody,
}

#[derive(Debug, Deserialize)]
struct HcErrorBody {
    kind: String,
}

#[derive(Debug, Deserialize)]
struct HcListResponse {
    #[serde(default)]
    terminals: Vec<HcTerminalEntry>,
}

#[derive(Debug, Deserialize)]
struct HcTerminalEntry {
    address: String,
    #[serde(default)]
    name: Option<String>,
    cwd: String,
    #[serde(default)]
    status: Option<HcStatusField>,
    /// `live` or `finished`.
    #[serde(default, rename = "state")]
    life: String,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

impl HcTerminalEntry {
    fn is_live(&self) -> bool {
        self.life == "live"
    }

    fn state(&self) -> &str {
        self.status.as_ref().map_or("", HcStatusField::state)
    }
}

/// What `hc read --json` prints.
#[derive(Debug, Deserialize)]
struct HcScreen {
    text: String,
}

#[derive(Debug, Deserialize)]
struct HcTerminalDetail {
    address: String,
    #[serde(default)]
    cols: Option<u16>,
    #[serde(default)]
    rows: Option<u16>,
    parent: Option<String>,
    created_ms: Option<u64>,
    status_ms: Option<u64>,
    finished_ms: Option<u64>,
    #[serde(default)]
    turn: u64,
    #[serde(default)]
    status: Option<HcStatusField>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    #[serde(default)]
    foreground: Option<HcForeground>,
}

impl HcTerminalDetail {
    fn state(&self) -> &str {
        self.status.as_ref().map_or("", HcStatusField::state)
    }

    fn msg(&self) -> Option<&str> {
        self.status.as_ref().and_then(HcStatusField::msg)
    }
}

/// Process in a terminal's foreground. `hc` sometimes reports its name without its `argv`.
#[derive(Debug, Deserialize)]
struct HcForeground {
    #[serde(default)]
    argv: Vec<String>,
    name: Option<String>,
}

impl HcForeground {
    fn command(&self) -> Option<String> {
        if self.argv.is_empty() { self.name.clone() } else { Some(self.argv.join(" ")) }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum HcStatusField {
    Object(HcStatus),
    State(String),
}

impl HcStatusField {
    fn state(&self) -> &str {
        match self {
            Self::Object(s) => &s.state,
            Self::State(s) => s,
        }
    }

    fn msg(&self) -> Option<&str> {
        match self {
            Self::Object(s) => s.msg.as_deref(),
            Self::State(_) => None,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct HcStatus {
    #[serde(default)]
    state: String,
    msg: Option<String>,
}

#[cfg(test)]
mod launch_tests;
#[cfg(test)]
mod listing_tests;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use egregore_contracts::error::Error;
    use egregore_contracts::{HarnessLauncher as _, TerminalActivity, TerminalInfo};

    use super::app::AppTab;
    use super::{HcForeground, HcListResponse, HcStatusField, HcTerminalDetail, classify_failure, unnamed_agent_tab};

    fn terminal(labels: &[(&str, &str)], name: Option<&str>) -> TerminalInfo {
        TerminalInfo {
            address: "t42".to_owned(),
            name: name.map(str::to_owned),
            cwd: PathBuf::from("/wt"),
            status_state: "working".to_owned(),
            labels: labels
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect::<BTreeMap<_, _>>(),
            activity: TerminalActivity::default(),
        }
    }

    fn tab(id: &str, name: &str) -> AppTab {
        serde_json::from_value(serde_json::json!({ "id": id, "name": name })).expect("tab")
    }

    #[test]
    fn an_agent_command_runs_through_env_with_incremental_builds_off() {
        // Setup
        let adapter = super::HerdrAdapter::with_bin("hc", std::time::Duration::ZERO, std::time::Duration::ZERO)
            .with_board_sockets(super::BoardSockets::new(|name| Ok(PathBuf::from(format!("/run/{name}.sock")))));
        let mut cmd = std::process::Command::new("hc");

        // Execute
        adapter.push_agent_command(&mut cmd, "fxbg", None, &["claude".to_owned()]).expect("command");

        // Assert
        let args: Vec<String> = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert_eq!(args, ["--", "env", "EGREGORE_BOARD_SOCKET=/run/fxbg.sock", "CARGO_INCREMENTAL=0", "claude"]);
    }

    #[test]
    fn an_aeon_is_told_which_window_it_runs_in() {
        // Setup
        let adapter = |socket| super::HerdrAdapter::default().with_window(socket);
        let aeon = vec!["claude".to_owned()];

        // Execute
        let inside = adapter(Some(PathBuf::from("/run/window.sock"))).in_window(aeon.clone());
        let outside = adapter(None).in_window(aeon);

        // Assert
        assert_eq!(inside, ["env", "EGREGORE_WINDOW=/run/window.sock", "claude"]);
        assert_eq!(outside, ["claude"]);
    }

    #[test]
    fn only_an_agent_whose_listed_tab_has_a_positional_name_is_pending() {
        // Setup
        let tabs = [tab("tb-a", "3")];
        let named = [tab("tb-a", "fix login")];
        let agent = [("egregore.harness", "claude"), ("herdr.tab", "tb-a")];

        // Execute / Assert
        assert_eq!(unnamed_agent_tab(&terminal(&agent, Some("fxbg")), &tabs), Some(("tb-a", "fxbg")));
        assert_eq!(unnamed_agent_tab(&terminal(&[("herdr.tab", "tb-a")], Some("fxbg")), &tabs), None);
        assert_eq!(unnamed_agent_tab(&terminal(&agent, None), &tabs), None);
        let archon = [("egregore.archon", "billing-herald"), ("herdr.tab", "tb-a")];
        assert_eq!(unnamed_agent_tab(&terminal(&archon, Some("herald-1")), &tabs), Some(("tb-a", "billing-herald")));
        assert_eq!(
            unnamed_agent_tab(&terminal(&[("egregore.harness", "claude"), ("herdr.tab", "tb-b")], Some("x")), &tabs),
            None
        );
        assert_eq!(unnamed_agent_tab(&terminal(&agent, Some("fxbg")), &named), None);
    }

    #[test]
    fn parses_live_hc_ls_and_get_json_schemas() {
        // Setup
        let ls_json = r#"{"hidden_finished":1,"terminals":[{"address":"t4m","agent":"bash","cwd":"/tmp/a","state":"live"},{"address":"t61","agent":"antigravity","cwd":"/tmp/b","state":"live","status":"working"}]}"#;
        let get_null_json = r#"{"address":"t4m","parent":null,"status":null,"labels":{"where":"~ / 1"}}"#;
        let get_obj_json = r#"{"address":"t61","parent":"t1","status":{"app":"antigravity","state":"working"},"labels":{"egregore.repo":"xarillian/egregore"}}"#;

        // Execute
        let list: HcListResponse = serde_json::from_str(ls_json).expect("hc ls schema");
        let shell_detail: HcTerminalDetail = serde_json::from_str(get_null_json).expect("hc get null status");
        let agent_detail: HcTerminalDetail = serde_json::from_str(get_obj_json).expect("hc get object status");

        // Assert
        assert_eq!(list.terminals.len(), 2);
        assert!(list.terminals[0].status.is_none());
        assert_eq!(list.terminals[1].status.as_ref().map(HcStatusField::state), Some("working"));
        assert!(shell_detail.status.is_none());
        assert_eq!(shell_detail.labels.get("where").map(String::as_str), Some("~ / 1"));
        assert_eq!(agent_detail.status.as_ref().map(HcStatusField::state), Some("working"));
        assert_eq!(agent_detail.parent.as_deref(), Some("t1"));
    }

    #[test]
    fn the_foreground_command_is_its_argv_or_else_its_name() {
        // Setup
        let with_argv = r#"{"address":"t62","parent":null,"foreground":{"argv":["cargo","test","--workspace"],"name":"cargo","pid":7,"cwd":"/w"}}"#;
        let name_only = r#"{"address":"t63","parent":null,"foreground":{"name":"2.1.339","pid":8}}"#;
        let absent = r#"{"address":"t64","parent":null}"#;

        let command = |json: &str| {
            let detail: HcTerminalDetail = serde_json::from_str(json).expect("hc get schema");
            detail.foreground.as_ref().and_then(HcForeground::command)
        };

        // Execute / Assert
        assert_eq!(command(with_argv).as_deref(), Some("cargo test --workspace"));
        assert_eq!(command(name_only).as_deref(), Some("2.1.339"));
        assert_eq!(command(absent), None);
    }

    #[test]
    fn classify_failure_marks_not_found_and_finished_as_terminal_gone() {
        // Execute / Assert
        assert!(matches!(classify_failure("send", "t11", Some(3), b"not found"), Error::TerminalGone(_)));
        assert!(matches!(classify_failure("send", "t11", Some(11), b"finished"), Error::TerminalGone(_)));
        assert!(matches!(
            classify_failure("send", "t11", Some(1), br#"{"error":{"kind":"not_found","message":"no such"}}"#),
            Error::TerminalGone(_)
        ));
        assert!(matches!(
            classify_failure("send", "t11", Some(1), br#"{"error":{"kind":"finished","message":"done"}}"#),
            Error::TerminalGone(_)
        ));
        assert!(matches!(classify_failure("send", "t11", Some(9), b"blocked"), Error::Config(_)));
    }

    #[test]
    fn a_terminal_has_a_finish_time_only_once_hc_reports_one() {
        // Setup
        let dir = std::env::temp_dir().join(format!("eg-herdr-finished-{}", std::process::id()));
        let hc = dir.join("hc");
        let script = r#"#!/bin/sh
case "$3" in
    done) echo '{"address":"done","finished_ms":1797969600999}' ;;
    live) echo '{"address":"live"}' ;;
    gone) echo 'no such terminal' >&2; exit 3 ;;
    *) echo 'daemon down' >&2; exit 1 ;;
esac
"#;
        egregore_test_support::write_executable(&hc, script).expect("fake hc");
        let adapter = super::HerdrAdapter::with_bin(
            hc.to_string_lossy().into_owned(),
            std::time::Duration::ZERO,
            std::time::Duration::ZERO,
        );

        // Execute
        let [finished, live, gone, down] = ["done", "live", "gone", "down"].map(|id| adapter.finished_at(id));

        // Assert
        assert_eq!(finished.expect("finished"), Some(1_797_969_600));
        assert_eq!(live.expect("live"), None);
        assert_eq!(gone.expect("gone"), None);
        assert!(down.expect_err("down").to_string().contains("daemon down"));
        drop(std::fs::remove_dir_all(&dir));
    }
}

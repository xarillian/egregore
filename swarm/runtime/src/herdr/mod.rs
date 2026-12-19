//! Herdr (`hc`) terminal launcher adapter implementing [`HarnessLauncher`].

use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use egregore_contracts::error::{Error, Result};
use egregore_contracts::xdg::BOARD_SOCKET_ENV;
use egregore_contracts::{
    AEON_ROLE_LABEL, AEON_ROLE_VALUE, AeonLaunchSpec, AgentLaunchSpec, HARNESS_LABEL, HarnessCommandBuilder,
    HarnessLauncher, LaunchOutcome, NamedTab, PaneManager, TabNaming, TerminalActivity, TerminalInfo, UsageLimit,
    is_aeon_terminal, is_busy_status,
};

use app::{AppTab, HerdrApp};

use crate::git::main_checkout_root;
use crate::sandbox::{AgentRoom, Sandbox};

mod app;
mod child;

pub use child::{ChildSpec, DaemonLabel};

const DEFAULT_START_TIMEOUT: Duration = Duration::from_secs(120);
const POLL_INTERVAL: Duration = Duration::from_secs(5);
const SPACE_LABEL: &str = "herdr.space";
const TAB_LABEL: &str = "herdr.tab";

/// Orchestrates agent terminals via the `hc` CLI, and names their Herdr tabs via `herdr-app`.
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
    launches: Launches,
}

/// The specs servitors were launched with, by name, so one can be restarted in its latest session. They live only as
/// long as the daemon, so an agent launched by an earlier daemon cannot be restarted.
#[derive(Debug, Clone, Default)]
struct Launches(Arc<Mutex<BTreeMap<String, AgentLaunchSpec>>>);

impl Launches {
    fn remember(&self, spec: &AgentLaunchSpec) -> Result<()> {
        self.0.lock().map_err(|err| Error::Config(err.to_string()))?.insert(spec.name.clone(), spec.clone());
        Ok(())
    }

    fn find(&self, name: &str) -> Result<AgentLaunchSpec> {
        let launches = self.0.lock().map_err(|err| Error::Config(err.to_string()))?;
        launches.get(name).cloned().ok_or_else(|| Error::Config(format!("{name} was not launched by this daemon")))
    }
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
            app: HerdrApp::new("herdr-app"),
            own_terminal: env::var("HC_TERMINAL_ID").ok().filter(|id| !id.is_empty()),
            start_timeout,
            poll_interval,
            command_builder: None,
            aeon_place: AeonPlace::OwnTab,
            board_sockets: None,
            sandbox: None,
            launches: Launches::default(),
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

    /// Runs each servitor the adapter launches inside `sandbox`. The aeon runs outside it.
    #[must_use]
    pub fn with_sandbox(mut self, sandbox: Sandbox) -> Self {
        self.sandbox = Some(sandbox);
        self
    }

    /// Restarts servitor `name` in its latest session, opening with `message`. The new sandbox reads the grants again,
    /// so a file the operator approved since the last launch is writable.
    ///
    /// # Errors
    ///
    /// Returns an error if this daemon did not launch `name`, or building, stopping, or starting its terminal fails.
    pub fn restart(&self, name: &str, message: &str) -> Result<LaunchOutcome> {
        let spec = self.launches.find(name)?;
        let agent_cmd = self.command_builder()?.build_resumed_agent_command(&spec, message)?;
        self.kill_and_remove(name)?;
        self.start_agent(&spec, &agent_cmd)
    }

    /// Starts the terminal for `spec` running `agent_cmd` and waits for it to start working.
    fn start_agent(&self, spec: &AgentLaunchSpec, agent_cmd: &[String]) -> Result<LaunchOutcome> {
        let builder = self.command_builder()?;
        let place = self.resolve_herdr_space().map(|space| HerdrPlace::new(space, &spec.name)).transpose()?;
        let mut cmd = Command::new(&self.hc_bin);
        cmd.args([
            "run",
            "--bg",
            "--no-parent",
            "--name",
            &spec.name,
            "--cwd",
            &spec.worktree.display().to_string(),
            "--label",
            &format!("egregore.repo={}", spec.repo),
            "--label",
            &format!("egregore.harness={}", spec.harness),
            "--label",
            &format!("egregore.title={}", spec.title),
        ]);
        for (key, value) in spec.work_labels() {
            cmd.args(["--label", &format!("{key}={value}")]);
        }
        if !spec.model.trim().is_empty() {
            cmd.args(["--label", &format!("egregore.model={}", spec.model)]);
        }
        if let Some(place) = &place {
            cmd.args(["--label", &format!("{SPACE_LABEL}={}", place.space)]);
            cmd.args(["--label", &format!("{TAB_LABEL}={}", place.tab)]);
        }
        if let Some(target_dir) = &spec.cargo_target_dir {
            cmd.env("CARGO_TARGET_DIR", target_dir);
        }
        let checkout = self.sandbox.as_ref().map(|_| main_checkout_root(&spec.worktree)).transpose()?;
        let room = checkout.as_deref().map(|checkout| AgentRoom {
            worktree: &spec.worktree,
            checkout,
            cargo_target: spec.cargo_target_dir.as_deref(),
            board_socket: None,
        });
        self.push_agent_command(&mut cmd, &spec.name, room, agent_cmd)?;

        let output = cmd.output()?;
        if !output.status.success() {
            let combined =
                format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            if builder.looks_rate_limited(&combined) {
                return Ok(LaunchOutcome::RateLimited { reason: combined.trim().to_owned() });
            }
            return Err(Error::Config(format!("`hc run` failed for {}: {}", spec.name, combined.trim())));
        }

        let start = Instant::now();
        while start.elapsed() < self.start_timeout {
            if let Some(detail) = self.get_terminal_detail(&spec.name) {
                let state = detail.status.as_ref().map_or("", HcStatusField::state);
                let msg = detail.status.as_ref().and_then(HcStatusField::msg).unwrap_or("");
                if state == "working" {
                    let tab = self.name_tab(place.as_ref(), &spec.name);
                    return Ok(LaunchOutcome::Launched { terminal_address: detail.address, tab });
                }
                if state == "error" && builder.looks_rate_limited(msg) {
                    return Ok(LaunchOutcome::RateLimited { reason: msg.to_owned() });
                }
            }
            thread::sleep(self.poll_interval);
        }

        Ok(LaunchOutcome::RateLimited {
            reason: format!("terminal {} did not enter `working` within {:?}", spec.name, self.start_timeout),
        })
    }

    /// Appends the agent's command after `--`. A servitor with a `room` runs inside the sandbox. When the adapter
    /// mints board sockets, the command runs through `env` with `EGREGORE_BOARD_SOCKET` set, because `hc run` has no
    /// environment flag.
    fn push_agent_command(
        &self,
        cmd: &mut Command,
        name: &str,
        room: Option<AgentRoom<'_>>,
        agent_cmd: &[String],
    ) -> Result<()> {
        cmd.arg("--");
        let socket = self.board_sockets.as_ref().map(|BoardSockets(mint)| mint(name)).transpose()?;
        if let (Some(sandbox), Some(room)) = (&self.sandbox, room) {
            cmd.args(sandbox.wrap(name, &AgentRoom { board_socket: socket.as_deref(), ..room })?);
        }
        if let Some(socket) = &socket {
            cmd.arg("env").arg(format!("{BOARD_SOCKET_ENV}={}", socket.display()));
        }
        cmd.args(agent_cmd);
        Ok(())
    }

    fn command_builder(&self) -> Result<&dyn HarnessCommandBuilder> {
        self.command_builder
            .as_deref()
            .ok_or_else(|| Error::Config("HerdrAdapter has no harness command builder configured".to_owned()))
    }

    /// Replaces the `herdr-app` executable that names tabs (for integration tests).
    #[must_use]
    pub fn with_app_bin(mut self, app_bin: impl Into<String>) -> Self {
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

    /// Returns the usage-limit notice on a resting agent's screen. Working agents and the aeon are not read,
    /// which keeps the cost to one `hc read` per resting agent per listing. An agent with no rest time is not read
    /// either: its reset time cannot be resolved, and the current time would move a passed reset to the next day.
    fn usage_limit_shown(&self, terminal: &TerminalInfo) -> Option<UsageLimit> {
        let builder = self.command_builder.as_deref()?;
        if !terminal.labels.contains_key(HARNESS_LABEL) || is_busy_status(&terminal.status_state) {
            return None;
        }
        let rested_at = terminal.activity.status_since_epoch_secs?;
        let screen = self.read_screen(&terminal.address)?;
        builder.usage_limit_on_screen(&screen, rested_at)
    }

    /// Returns what terminal `id` last showed, finished terminals included, or `None` when `hc` cannot read it.
    #[must_use]
    pub fn last_screen(&self, id: &str) -> Option<String> {
        self.read_screen(id)
    }

    /// Returns the terminal's screen, or `None` when `hc read` fails or prints something unreadable.
    fn read_screen(&self, id: &str) -> Option<String> {
        let output = Command::new(&self.hc_bin).args(["read", "--json", id]).output().ok()?;
        if !output.status.success() {
            return None;
        }
        serde_json::from_slice::<HcScreen>(&output.stdout).ok().map(|screen| screen.text)
    }

    fn get_terminal_detail(&self, id: &str) -> Option<HcTerminalDetail> {
        let output = Command::new(&self.hc_bin).args(["get", "--json", id]).output().ok()?;
        if !output.status.success() {
            return None;
        }
        serde_json::from_slice::<HcTerminalDetail>(&output.stdout).ok()
    }

    fn resolve_herdr_space(&self) -> Option<String> {
        let mut terminal = self.own_terminal.clone();
        let mut depth = 0usize;
        while let Some(id) = terminal.take() {
            if depth >= 16 {
                break;
            }
            let Some(info) = self.get_terminal_detail(&id) else {
                break;
            };
            if let Some(space) = info.labels.get(SPACE_LABEL).filter(|s| !s.is_empty()) {
                return Some(space.clone());
            }
            terminal = info.parent.filter(|s| !s.is_empty());
            depth += 1;
        }
        None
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

/// Returns the tab id and sigil of an agent or aeon terminal whose tab still has Herdr's positional name.
fn unnamed_agent_tab<'a>(terminal: &'a TerminalInfo, tabs: &[AppTab]) -> Option<(&'a str, &'a str)> {
    if !terminal.labels.contains_key(HARNESS_LABEL) && !is_aeon_terminal(terminal) {
        return None;
    }
    let tab_id = terminal.labels.get(TAB_LABEL)?;
    let name = terminal.name.as_deref()?;
    tabs.iter().find(|tab| &tab.id == tab_id).filter(|tab| tab.has_positional_name()).map(|_| (tab_id.as_str(), name))
}

impl HarnessLauncher for HerdrAdapter {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        let output = Command::new(&self.hc_bin).args(["ls", "--json"]).output().map_err(Error::Io)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Config(format!("`hc ls --json` failed: {}", stderr.trim())));
        }
        let parsed: HcListResponse = serde_json::from_slice(&output.stdout)
            .map_err(|err| Error::Config(format!("invalid `hc ls --json` output: {err}")))?;
        Ok(parsed
            .terminals
            .into_iter()
            .map(|t| {
                let mut status_state = t.status.as_ref().map(|s| s.state().to_owned()).unwrap_or_default();
                let mut labels = t.labels;
                let mut activity = TerminalActivity::default();
                // `hc ls --json` omits labels and timings, which only `hc get --json` reports.
                if let Some(detail) = self.get_terminal_detail(&t.address) {
                    if labels.is_empty() {
                        labels = detail.labels;
                    }
                    if status_state.is_empty() {
                        status_state = detail.status.as_ref().map(|s| s.state().to_owned()).unwrap_or_default();
                    }
                    activity = TerminalActivity {
                        started_at_epoch_secs: detail.created_ms.map(|ms| ms / 1000),
                        status_since_epoch_secs: detail.status_ms.map(|ms| ms / 1000),
                        status_message: detail.status.as_ref().and_then(HcStatusField::msg).map(str::to_owned),
                        foreground: detail.foreground.as_ref().and_then(HcForeground::command),
                        usage_limit: None,
                    };
                }
                let mut terminal = TerminalInfo {
                    address: t.address,
                    name: t.name,
                    cwd: PathBuf::from(t.cwd),
                    status_state,
                    labels,
                    activity,
                };
                terminal.activity.usage_limit = self.usage_limit_shown(&terminal);
                terminal
            })
            .collect())
    }

    fn launch(&self, spec: &AgentLaunchSpec) -> Result<LaunchOutcome> {
        let builder = self.command_builder()?;
        builder.preflight()?;
        let agent_cmd = builder.build_agent_command(spec)?;
        let outcome = self.start_agent(spec, &agent_cmd)?;
        if matches!(outcome, LaunchOutcome::Launched { .. }) {
            self.launches.remember(spec)?;
        }
        Ok(outcome)
    }

    fn launch_aeon(&self, spec: &AeonLaunchSpec) -> Result<LaunchOutcome> {
        let builder = self.command_builder()?;
        builder.preflight()?;
        let agent_cmd = builder.build_aeon_command(spec)?;
        let beside = self.own_terminal.clone().filter(|_| self.aeon_place == AeonPlace::BesideDaemon);
        let place = match beside {
            Some(_) => None,
            None => self.resolve_herdr_space().map(|space| HerdrPlace::new(space, &spec.name)).transpose()?,
        };
        let mut cmd = Command::new(&self.hc_bin);
        cmd.args([
            "run",
            "--bg",
            "--no-parent",
            "--name",
            &spec.name,
            "--cwd",
            &spec.cwd.display().to_string(),
            "--label",
            &format!("{AEON_ROLE_LABEL}={AEON_ROLE_VALUE}"),
            "--label",
            &format!("egregore.title={}", spec.name),
        ]);
        if !spec.model.trim().is_empty() {
            cmd.args(["--label", &format!("egregore.model={}", spec.model)]);
        }
        if let Some(place) = &place {
            cmd.args(["--label", &format!("{SPACE_LABEL}={}", place.space)]);
            cmd.args(["--label", &format!("{TAB_LABEL}={}", place.tab)]);
        }
        self.push_agent_command(&mut cmd, &spec.name, None, &agent_cmd)?;

        let output = cmd.output()?;
        if !output.status.success() {
            let combined =
                format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            if builder.looks_rate_limited(&combined) {
                return Ok(LaunchOutcome::RateLimited { reason: combined.trim().to_owned() });
            }
            return Err(Error::Config(format!("`hc run` failed for {}: {}", spec.name, combined.trim())));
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
                let state = detail.status.as_ref().map_or("", HcStatusField::state);
                let msg = detail.status.as_ref().and_then(HcStatusField::msg).unwrap_or("");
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
                        return Ok(LaunchOutcome::RateLimited { reason: msg.to_owned() });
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
            return Err(classify_send_failure(address, output.status.code(), &output.stderr));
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

/// Maps an `hc send` failure to [`Error::TerminalGone`] when `hc` reports `not_found` (3) or `finished` (11).
fn classify_send_failure(address: &str, exit_code: Option<i32>, stderr_bytes: &[u8]) -> Error {
    let stderr = String::from_utf8_lossy(stderr_bytes);
    let trimmed = stderr.trim();
    let json_gone = serde_json::from_slice::<HcErrorEnvelope>(stderr_bytes)
        .ok()
        .is_some_and(|env| matches!(env.error.kind.as_str(), "not_found" | "finished"));
    if matches!(exit_code, Some(3 | 11)) || json_gone {
        return Error::TerminalGone(format!("terminal {address} is gone: {trimmed}"));
    }
    Error::Config(format!("`hc send {address}` failed: {trimmed}"))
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
    #[serde(default)]
    labels: BTreeMap<String, String>,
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
    #[serde(default)]
    status: Option<HcStatusField>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    #[serde(default)]
    foreground: Option<HcForeground>,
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
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use egregore_contracts::{TerminalActivity, TerminalInfo};

    use super::app::AppTab;
    use super::{HcForeground, HcListResponse, HcStatusField, HcTerminalDetail, unnamed_agent_tab};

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
    fn only_an_agent_whose_listed_tab_has_a_positional_name_is_pending() {
        let tabs = [tab("tb-a", "3")];
        let agent = [("egregore.harness", "claude"), ("herdr.tab", "tb-a")];

        assert_eq!(unnamed_agent_tab(&terminal(&agent, Some("fxbg")), &tabs), Some(("tb-a", "fxbg")));
        assert_eq!(unnamed_agent_tab(&terminal(&[("herdr.tab", "tb-a")], Some("fxbg")), &tabs), None);
        assert_eq!(unnamed_agent_tab(&terminal(&agent, None), &tabs), None);
        assert_eq!(
            unnamed_agent_tab(&terminal(&[("egregore.harness", "claude"), ("herdr.tab", "tb-b")], Some("x")), &tabs),
            None
        );
        let named = [tab("tb-a", "fix login")];
        assert_eq!(unnamed_agent_tab(&terminal(&agent, Some("fxbg")), &named), None);
    }

    #[test]
    fn parses_live_hc_ls_and_get_json_schemas() {
        let ls_json = r#"{"hidden_finished":1,"terminals":[{"address":"t4m","agent":"bash","cwd":"/tmp/a","state":"live"},{"address":"t61","agent":"antigravity","cwd":"/tmp/b","state":"live","status":"working"}]}"#;
        let list: HcListResponse = serde_json::from_str(ls_json).expect("hc ls schema");
        assert_eq!(list.terminals.len(), 2);
        assert!(list.terminals[0].status.is_none());
        assert_eq!(list.terminals[1].status.as_ref().map(HcStatusField::state), Some("working"));

        let get_null_json = r#"{"address":"t4m","parent":null,"status":null,"labels":{"where":"~ / 1"}}"#;
        let shell_detail: HcTerminalDetail = serde_json::from_str(get_null_json).expect("hc get null status");
        assert!(shell_detail.status.is_none());
        assert_eq!(shell_detail.labels.get("where").map(String::as_str), Some("~ / 1"));

        let get_obj_json = r#"{"address":"t61","parent":"t1","status":{"app":"antigravity","state":"working"},"labels":{"egregore.repo":"xarillian/egregore"}}"#;
        let agent_detail: HcTerminalDetail = serde_json::from_str(get_obj_json).expect("hc get object status");
        assert_eq!(agent_detail.status.as_ref().map(HcStatusField::state), Some("working"));
        assert_eq!(agent_detail.parent.as_deref(), Some("t1"));
    }

    #[test]
    fn the_foreground_command_is_its_argv_or_else_its_name() {
        let with_argv = r#"{"address":"t62","parent":null,"foreground":{"argv":["cargo","test","--workspace"],"name":"cargo","pid":7,"cwd":"/w"}}"#;
        let name_only = r#"{"address":"t63","parent":null,"foreground":{"name":"2.1.339","pid":8}}"#;
        let absent = r#"{"address":"t64","parent":null}"#;

        let command = |json: &str| {
            let detail: HcTerminalDetail = serde_json::from_str(json).expect("hc get schema");
            detail.foreground.as_ref().and_then(HcForeground::command)
        };

        assert_eq!(command(with_argv).as_deref(), Some("cargo test --workspace"));
        assert_eq!(command(name_only).as_deref(), Some("2.1.339"));
        assert_eq!(command(absent), None);
    }

    #[test]
    fn classify_send_failure_marks_not_found_and_finished_as_terminal_gone() {
        use egregore_contracts::error::Error;

        use super::classify_send_failure;

        assert!(matches!(classify_send_failure("t11", Some(3), b"not found"), Error::TerminalGone(_)));
        assert!(matches!(classify_send_failure("t11", Some(11), b"finished"), Error::TerminalGone(_)));
        assert!(matches!(
            classify_send_failure("t11", Some(1), br#"{"error":{"kind":"not_found","message":"no such"}}"#),
            Error::TerminalGone(_)
        ));
        assert!(matches!(
            classify_send_failure("t11", Some(1), br#"{"error":{"kind":"finished","message":"done"}}"#),
            Error::TerminalGone(_)
        ));
        assert!(matches!(classify_send_failure("t11", Some(9), b"blocked"), Error::Config(_)));
    }
}

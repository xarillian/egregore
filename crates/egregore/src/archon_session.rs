//! The session of one archon in its Herdr terminal: the command that starts it, whether it can take a wake now, and how the
//! turn of a wake went.

use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use egregore_contracts::{Error, HarnessLauncher as _, Result};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::environment::AgentEnvironment;
use egregore_factory_rules::persistent::ArchonConfig;
use egregore_factory_rules::ports::{ArchonActivity, ArchonWorktree};
use egregore_factory_rules::roles::ArchonModelCandidate;
use egregore_harness_adapters::launch::build_command;
use egregore_harness_adapters::prompt_box::draft_on_screen;
use egregore_harness_core::HarnessKind;
use egregore_harness_core::environment::CompactAt;
use egregore_harness_core::launch::{LaunchSpec, StartupNetwork};
use egregore_harness_env::environment::Machine;
use egregore_harness_env::identity::AgentIdentityConfig;
use egregore_swarm_core::launch::to_environment_spec;
use egregore_swarm_core::{NetworkPolicy, WakeStart};
use egregore_swarm_daemon::spec_from_config;
use egregore_swarm_runtime::agent_limits::{ArchonLimits, agent_limits_context};
use egregore_swarm_runtime::agent_slice::Shares;
use egregore_swarm_runtime::herdr::{ArchonStart, ArchonTerminal, HerdrAdapter};
use egregore_swarm_runtime::pi_catalog::require_model_window;
use egregore_swarm_runtime::sandbox::{ArchonFolder, SandboxHost, launch_hash};
use egregore_swarm_store::SwarmStore;

use crate::archon_room::{ArchonLaunch, archon_launch};
use crate::wiring::agent_identity;

/// The most bytes of a wake that go on a command line. Linux takes at most 128 KiB in one argument.
const MAX_WAKE_ARGUMENT: usize = 100 * 1024;

/// The program that lists pi's models.
const PI: &str = "pi";

/// How long a harness has to rest before its turn counts as over. A harness can rest for a moment between two steps.
const REST_SECS: u64 = 3;

/// What an archon's command is built from beside the archon.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LaunchSite<'a> {
    pub(crate) config: &'a DaemonConfig,
    pub(crate) config_path: Option<&'a Path>,
    pub(crate) host: &'a SandboxHost,
    pub(crate) machine_env: &'a Machine,
    /// The worktrees of every archon.
    pub(crate) worktrees: &'a [ArchonWorktree],
}

/// How the session of one archon starts, on one harness and model.
#[derive(Debug)]
pub(crate) struct SessionLaunch<'a> {
    site: LaunchSite<'a>,
    candidate: &'a ArchonModelCandidate,
    identity: AgentIdentityConfig,
    room: ArchonLaunch,
    /// The start without a wake and without a session to resume.
    spec: LaunchSpec,
    /// See [`ArchonStart::launch`].
    pub(crate) hash: String,
}

impl<'a> SessionLaunch<'a> {
    pub(crate) fn new(
        site: LaunchSite<'a>,
        archon: &ArchonConfig,
        candidate: &'a ArchonModelCandidate,
    ) -> Result<Self> {
        let archon_spec = spec_from_config(archon);
        let LaunchSite { config, config_path, host, machine_env, worktrees } = site;
        let harness = HarnessKind::named(&candidate.harness)
            .ok_or_else(|| Error::Config(format!("unsupported harness `{}`", candidate.harness)))?;
        let identity = agent_identity(config, config_path)?;
        if !archon.implement_in.is_empty() {
            identity.preflight()?;
        }
        let room = archon_launch(config, archon, host, worktrees)?;
        let instructions = archon
            .prompt_file
            .as_ref()
            .map(|path| fs::read_to_string(expand_tilde_path(path, &host.home)))
            .transpose()?;
        let context_limit = candidate.context_limit.tokens();
        let bundle = AgentEnvironment::for_archon(&archon.name, &config.agents).to_environment_bundle();
        let mut environment = to_environment_spec(&bundle, CompactAt(context_limit));
        let limits = ArchonLimits {
            shares: Shares::of_archon(archon),
            spec: &archon_spec,
            context_limit,
            projects: &archon.implement_in,
            open_pull_requests: archon.open_pull_requests,
        };
        environment.limits = agent_limits_context(&host.with_machine_config(config), Some(limits))?;
        let spec = LaunchSpec {
            harness,
            model: candidate.model.clone(),
            effort: candidate.effort.clone(),
            mode: candidate.mode.clone(),
            heading: archon.name.clone(),
            cwd: room.folder.workspace(),
            system_context: instructions,
            first_message: None,
            resume_session_id: None,
            session_dir: Some(room.folder.sessions()),
            startup_network: match archon_spec.network {
                NetworkPolicy::None => StartupNetwork::Offline,
                NetworkPolicy::Host => StartupNetwork::Standard,
            },
            environment,
        };
        let hash = launch_hash(&room.sandbox, &build_command(&spec, &identity, machine_env)?);
        Ok(Self { site, candidate, identity, room, spec, hash })
    }

    pub(crate) const fn candidate(&self) -> &ArchonModelCandidate {
        self.candidate
    }

    pub(crate) const fn folder(&self) -> &ArchonFolder {
        &self.room.folder
    }

    /// Returns the command that starts the session: a new one, or `resumed`. The session begins with `wake`, or waits when
    /// there is none.
    fn command(&self, wake: Option<&str>, resumed: Option<&str>) -> Result<Vec<String>> {
        let spec = LaunchSpec {
            first_message: wake.map(str::to_owned),
            resume_session_id: resumed.map(str::to_owned),
            ..self.spec.clone()
        };
        let harness = build_command(&spec, &self.identity, self.site.machine_env)?;
        Ok([self.room.scope.as_slice(), &self.room.sandbox, &harness].concat())
    }

    /// Starts the archon's terminal and returns its address. See [`Self::command`] for `wake` and `resumed`.
    ///
    /// # Errors
    ///
    /// Returns an error when the model does not accept the context limit, or the terminal does not start.
    pub(crate) fn start(&self, herdr: &HerdrAdapter, wake: Option<&str>, resumed: Option<&str>) -> Result<String> {
        if self.spec.harness == HarnessKind::Pi {
            require_model_window(PI, &self.candidate.context_limit, &self.candidate.model)?;
        }
        self.folder().record_claude_answers(&self.site.host.home)?;
        herdr.start_archon(&ArchonStart {
            archon: &self.spec.heading,
            harness: &self.candidate.harness,
            model: &self.candidate.model,
            cwd: &self.spec.cwd,
            launch: &self.hash,
            command: &self.command(wake, resumed)?,
        })
    }
}

/// Returns what brings `envelope` to an archon: the envelope, or for one that is too long for a command line, where the
/// archon reads it.
pub(crate) fn wake_text<'a>(folder: &ArchonFolder, envelope: &'a str) -> Result<Cow<'a, str>> {
    if envelope.len() <= MAX_WAKE_ARGUMENT {
        return Ok(Cow::Borrowed(envelope));
    }
    let path = folder.write_long_wake(envelope)?;
    let path = path.display();
    Ok(Cow::Owned(format!(
        "[egregore-wake] This wake is too long to type here. Read all of it in {path}, then act on it."
    )))
}

/// Returns whether `terminal` takes a wake now: its harness rests, and the operator has no draft in its prompt box. A
/// screen without a prompt box takes none, since the text could answer a question there.
pub(crate) fn takes_a_wake(herdr: &HerdrAdapter, terminal: &ArchonTerminal) -> bool {
    terminal.is_at_rest() && draft_in(herdr, terminal).is_some_and(|draft| draft.is_empty())
}

/// Keeps the thread of the archons from claiming a wake while a daemon pass closes the terminal that would take it.
#[derive(Debug, Clone, Default)]
pub(crate) struct WakeClaims(Arc<Mutex<()>>);

impl WakeClaims {
    /// Waits until no other thread claims a wake or closes a terminal, and holds both off until the returned guard drops.
    pub(crate) fn hold(&self) -> Result<MutexGuard<'_, ()>> {
        self.0.lock().map_err(|err| Error::Ipc(format!("wake claims poisoned: {err}")))
    }
}

/// Closes the terminal of `archon` unless the archon is in a turn or the operator types there. Returns
/// [`ArchonActivity::Occupied`] when it left the terminal open.
pub(crate) fn close_terminal_at_rest(store: &SwarmStore, herdr: &HerdrAdapter, archon: &str) -> Result<ArchonActivity> {
    let terminal = herdr.live_archon_terminal(archon)?;
    let activity = activity_in(store, herdr, archon, terminal.as_ref())?;
    if activity == ArchonActivity::Resting
        && let Some(terminal) = terminal
    {
        herdr.kill_and_remove(&terminal.address)?;
    }
    Ok(activity)
}

/// Returns whether `archon`, whose open terminal is `terminal`, is in a turn or the operator types there.
pub(crate) fn activity_in(
    store: &SwarmStore,
    herdr: &HerdrAdapter,
    archon: &str,
    terminal: Option<&ArchonTerminal>,
) -> Result<ArchonActivity> {
    // A wake is claimed in the store before it reaches the terminal.
    let is_claimed = store.get_agent(archon)?.is_some_and(|agent| agent.state.is_busy());
    let is_resting = !is_claimed && terminal.is_none_or(|terminal| takes_a_wake(herdr, terminal));
    Ok(if is_resting { ArchonActivity::Resting } else { ArchonActivity::Occupied })
}

/// Returns what stands in the prompt box of `terminal`, or `None` when its screen shows no prompt box.
pub(crate) fn draft_in(herdr: &HerdrAdapter, terminal: &ArchonTerminal) -> Option<String> {
    let harness = terminal.harness().and_then(HarnessKind::named)?;
    draft_on_screen(harness, &herdr.last_screen(&terminal.address)?)
}

/// What the daemon knows about the turn of a wake that reached its terminal.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WatchedTurn<'a> {
    pub(crate) terminal: Option<&'a ArchonTerminal>,
    pub(crate) fired_at: u64,
    pub(crate) start: WakeStart,
    /// When the archon's transcript last got an entry that this daemon read.
    pub(crate) last_entry: Option<u64>,
    /// When this daemon first looked at the archons. It does not know what happened in the terminal before.
    pub(crate) watched_since: u64,
    /// How long the archon may do nothing before its turn counts as stalled.
    pub(crate) stall_secs: u64,
}

/// How the turn of a wake stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TurnProgress {
    Running,
    Ended,
    Failed {
        why: String,
    },
    /// Nothing happened in the terminal for the archon's whole stall time.
    Stalled {
        why: String,
    },
}

impl WatchedTurn<'_> {
    pub(crate) fn progress(&self, now_secs: u64) -> TurnProgress {
        let Some(terminal) = self.terminal else {
            return TurnProgress::Failed { why: "its terminal was closed before the turn ended".to_owned() };
        };
        if !terminal.is_live() {
            return TurnProgress::Failed { why: "the harness ended before the turn did".to_owned() };
        }
        let state_since = terminal.state_since.unwrap_or(self.fired_at);
        if terminal.is_at_rest() && state_since >= self.fired_at && now_secs >= state_since.saturating_add(REST_SECS) {
            if terminal.state == "error" {
                let why = terminal.message.clone().unwrap_or_else(|| "the harness reported an error".to_owned());
                return TurnProgress::Failed { why };
            }
            if terminal.turns > self.start.turns {
                return TurnProgress::Ended;
            }
        }
        let acted_at = state_since.max(self.fired_at).max(self.last_entry.unwrap_or(0)).max(self.watched_since);
        if terminal.state == "blocked" || now_secs < acted_at.saturating_add(self.stall_secs) {
            return TurnProgress::Running;
        }
        let quiet = now_secs.saturating_sub(acted_at);
        TurnProgress::Stalled { why: format!("turn stalled: nothing happened in its terminal for {quiet}s") }
    }

    /// Returns whether the session in the terminal works, so that a later wake can resume it. A resumed session that ended
    /// before it did anything would fail again.
    pub(crate) fn session_works(&self) -> bool {
        self.start.turns > 0
            || self.terminal.is_some_and(|terminal| terminal.turns > 0)
            || self.last_entry.is_some_and(|at| at >= self.fired_at)
    }
}

/// Expands a leading `~/` against `home`, leaving absolute and other paths unchanged.
pub(crate) fn expand_tilde_path(path: &Path, home: &Path) -> PathBuf {
    if let Some(rest) = path.to_str().and_then(|s| s.strip_prefix("~/")) { home.join(rest) } else { path.to_path_buf() }
}

#[cfg(test)]
mod tests;

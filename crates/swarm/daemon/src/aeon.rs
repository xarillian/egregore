//! Generic `aeon` persistent-agent lifecycle, prompt composition, and watch scheduling owned by `swarm/`.

use std::path::Path;

use egregore_config::DaemonConfig;
use egregore_config::aeon::{AEON_TERMINAL_NAME, due_watch, is_aeon_terminal};
use egregore_config::environment::AgentEnvironment;
use egregore_config::roles::Role;
use egregore_contracts::{
    AEON_HARNESS_LABEL, AeonLaunchSpec, DaemonPollingState, Error, HarnessLauncher, LaunchOutcome, MODEL_LABEL,
    PromptSection, RepoId, Result, SwarmRuntimeState, TabNaming, TerminalInfo,
};
use egregore_swarm_core::{AgentLifecycle, AgentScheduleState, ArchonState, compose_standing_prompt};
use egregore_swarm_store::{SessionBinding, SwarmStore};

/// Generic orchestrator base prompt for `aeon`, independent of any domain controller.
pub const AEON_BASE_PROMPT: &str = include_str!("prompts/aeon_base.md");

/// Error-handling policy when launching `aeon` fails for non-rate-limit reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AeonLaunchPolicy {
    /// Propagates launch errors to the caller (used by `egregore` startup workspace).
    Strict,
    /// Reports the failure through the event callback and lets the daemon continue.
    BestEffort,
}

/// Site inputs supplied when launching `aeon`.
#[derive(Debug, Clone, Copy)]
pub struct AeonSite<'a> {
    pub cwd: &'a Path,
    pub environment: &'a AgentEnvironment,
    pub sections: &'a [PromptSection],
    pub cli_help: &'a str,
}

/// Swarm services used when supervising `aeon`.
pub struct AeonServices<'a> {
    pub store: &'a SwarmStore,
    pub runtime_state: &'a dyn SwarmRuntimeState,
    pub launcher: &'a dyn HarnessLauncher,
}

impl std::fmt::Debug for AeonServices<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AeonServices").finish_non_exhaustive()
    }
}

/// Lifecycle observations emitted by [`ensure_aeon_running`] and [`prompt_aeon_watch`].
#[derive(Debug)]
pub enum AeonEvent<'a> {
    RoleWithoutContext { repo: Option<&'a RepoId>, role: &'a Role },
    Launched { address: &'a str, harness: &'a str, model: &'a str, effort: &'a str },
    TabNamingPending { reason: &'a str },
    ModelRateLimited { harness: &'a str, model: &'a str, cooldown_ends_at: u64, reason: &'a str },
    Unavailable { reason: &'a str },
    LaunchFailed { error: &'a Error },
    WatchPrompted { address: &'a str, watch: u64 },
    WatchSendFailed { error: &'a Error },
}

/// Result returned when [`ensure_aeon_running`] launches a new `aeon` terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AeonLaunched {
    pub spec: AeonLaunchSpec,
    pub terminal_address: String,
}

/// Composes `aeon`'s standing prompt from `AEON_BASE_PROMPT`, registered controller sections, CLI help, and the operator's
/// `[aeon] instructions`.
#[must_use]
pub fn render_aeon_standing_prompt(sections: &[PromptSection], cli_help: &str, instructions: &str) -> String {
    compose_standing_prompt(AEON_BASE_PROMPT, sections, Some(cli_help.trim_end()), instructions)
}

/// Ensures a live `aeon` terminal exists when `[aeon]` is configured, persisting state in `store`.
///
/// # Errors
///
/// Returns an error if store or cooldown queries fail, or if launching fails fatally under [`AeonLaunchPolicy::Strict`].
pub fn ensure_aeon_running(
    config: &DaemonConfig,
    services: &AeonServices<'_>,
    terminals: &[TerminalInfo],
    site: AeonSite<'_>,
    clock: (u8, u64),
    policy: AeonLaunchPolicy,
    on_event: &mut dyn FnMut(&AeonEvent<'_>) -> Result<()>,
) -> Result<Option<AeonLaunched>> {
    let (current_hour, now_epoch_secs) = clock;
    let Some(aeon) = &config.aeon else {
        return Ok(None);
    };
    if let Some(existing) = terminals.iter().find(|terminal| is_aeon_terminal(terminal)) {
        let _row = services.store.ensure_agent(AEON_TERMINAL_NAME, AgentLifecycle::Resident, now_epoch_secs)?;
        services.store.update_session(
            AEON_TERMINAL_NAME,
            &SessionBinding {
                terminal_address: Some(existing.address.clone()),
                session_id: None,
                harness: existing.labels.get(AEON_HARNESS_LABEL).cloned(),
                model: existing.labels.get(MODEL_LABEL).cloned(),
                updated_at: now_epoch_secs,
            },
        )?;
        return Ok(None);
    }
    if services.runtime_state.memory_limit_since()?.is_some() {
        // The daemon log says when the limit starts and ends, and every supervision tick gets here in between.
        return Ok(None);
    }

    let candidates = config.aeon_candidates(current_hour);
    if candidates.is_empty() {
        on_event(&AeonEvent::Unavailable { reason: "no aeon role slot is open at this hour" })?;
        return Ok(None);
    }
    let prompt = render_aeon_standing_prompt(site.sections, site.cli_help, &aeon.instructions);
    if site.environment.declared.is_unconfigured() {
        on_event(&AeonEvent::RoleWithoutContext {
            repo: site.environment.repo.as_ref(),
            role: &site.environment.role,
        })?;
    }
    let mut cooling_count = 0usize;

    for candidate in &candidates {
        let harness_cooling = services.runtime_state.is_harness_in_cooldown(&candidate.harness, now_epoch_secs)?;
        let model_cooling =
            services.runtime_state.is_model_in_cooldown(&candidate.harness, &candidate.model, now_epoch_secs)?;
        if harness_cooling || model_cooling {
            cooling_count += 1;
            continue;
        }
        let spec = AeonLaunchSpec {
            name: AEON_TERMINAL_NAME.to_owned(),
            heading: AEON_TERMINAL_NAME.to_owned(),
            harness: candidate.harness.clone(),
            model: candidate.model.clone(),
            mode: candidate.mode.clone(),
            effort: aeon.effort.clone(),
            context_limit: candidate.context_limit.clone(),
            cwd: site.cwd.to_path_buf(),
            prompt: prompt.clone(),
            environment: site.environment.to_environment_bundle(),
        };

        match services.launcher.launch_aeon(&spec) {
            Ok(LaunchOutcome::Launched { terminal_address, tab }) => {
                on_event(&AeonEvent::Launched {
                    address: &terminal_address,
                    harness: &spec.harness,
                    model: &spec.model,
                    effort: &spec.effort,
                })?;
                if let TabNaming::Pending { reason } = tab {
                    on_event(&AeonEvent::TabNamingPending { reason: &reason })?;
                }
                record_aeon_launch(services.store, &spec, &terminal_address, aeon.watch_minutes, now_epoch_secs)?;
                return Ok(Some(AeonLaunched { spec, terminal_address }));
            }
            Ok(LaunchOutcome::RateLimited { reason, .. }) => {
                let cooldown_ends_at = config.default_cooldown_end(now_epoch_secs);
                services.runtime_state.set_model_cooldown(&spec.harness, &spec.model, cooldown_ends_at)?;
                on_event(&AeonEvent::ModelRateLimited {
                    harness: &spec.harness,
                    model: &spec.model,
                    cooldown_ends_at,
                    reason: &reason,
                })?;
            }
            Ok(LaunchOutcome::NotStarted { reason }) => return launch_failed(Error::Config(reason), policy, on_event),
            // An aeon's launch names no session to continue.
            Ok(LaunchOutcome::NotResumed { reason, .. }) => {
                return launch_failed(Error::Validation(reason), policy, on_event);
            }
            Err(err) => return launch_failed(err, policy, on_event),
        }
    }

    let reason = if cooling_count == candidates.len() {
        "all configured aeon models are cooling down"
    } else {
        "no aeon model could start"
    };
    on_event(&AeonEvent::Unavailable { reason })?;
    Ok(None)
}

/// Reports `error` and returns what `policy` makes of it.
fn launch_failed(
    error: Error,
    policy: AeonLaunchPolicy,
    on_event: &mut dyn FnMut(&AeonEvent<'_>) -> Result<()>,
) -> Result<Option<AeonLaunched>> {
    on_event(&AeonEvent::LaunchFailed { error: &error })?;
    match policy {
        AeonLaunchPolicy::Strict => Err(error),
        AeonLaunchPolicy::BestEffort => Ok(None),
    }
}

/// Sends the live `aeon` a scheduled watch prompt once each `[aeon].watch_minutes` boundary passes,
/// persisting schedule watermarks in `services.store`'s `archon_schedules` table.
///
/// Returns `Ok(Some(address))` when a watch prompt was delivered. A daemon that stands by sends none, and one prompt covers
/// the watches that fell due until it polls again.
///
/// # Errors
///
/// Returns an error if reading or updating `store`, or recording an event, fails.
pub fn prompt_aeon_watch(
    config: &DaemonConfig,
    services: &AeonServices<'_>,
    aeon: Option<&TerminalInfo>,
    polling: DaemonPollingState,
    now_epoch_secs: u64,
    watch_prompt: &str,
    on_event: &mut dyn FnMut(&AeonEvent<'_>) -> Result<()>,
) -> Result<Option<String>> {
    let (Some(settings), Some(terminal)) = (&config.aeon, aeon) else {
        return Ok(None);
    };
    let address = terminal.address.as_str();
    let Some(mut schedule) = load_or_seed_schedule(services.store, address, settings.watch_minutes, now_epoch_secs)?
    else {
        return Ok(None);
    };
    let Some(watch) = due_watch(schedule.launched_at, now_epoch_secs, settings.watch_minutes) else {
        return Ok(None);
    };
    if polling.stands_by() || watch <= schedule.last_boundary {
        return Ok(None);
    }
    if let Err(err) = services.launcher.send(address, watch_prompt) {
        on_event(&AeonEvent::WatchSendFailed { error: &err })?;
        return Ok(None);
    }
    let next_due = schedule
        .launched_at
        .saturating_add(watch.saturating_add(1).saturating_mul(settings.watch_minutes.saturating_mul(60)));
    schedule.last_fired_at = Some(now_epoch_secs);
    schedule.last_boundary = watch;
    schedule.next_due_at = Some(next_due);
    services.store.upsert_schedule(&schedule)?;
    services.store.set_agent_state(AEON_TERMINAL_NAME, ArchonState::Working, Some(now_epoch_secs), now_epoch_secs)?;
    on_event(&AeonEvent::WatchPrompted { address, watch })?;
    Ok(Some(address.to_owned()))
}

fn record_aeon_launch(
    store: &SwarmStore,
    spec: &AeonLaunchSpec,
    terminal_address: &str,
    watch_minutes: u64,
    launched_at: u64,
) -> Result<()> {
    let _row = store.ensure_agent(AEON_TERMINAL_NAME, AgentLifecycle::Resident, launched_at)?;
    store.update_session(
        AEON_TERMINAL_NAME,
        &SessionBinding {
            terminal_address: Some(terminal_address.to_owned()),
            session_id: None,
            harness: Some(spec.harness.clone()),
            model: Some(spec.model.clone()),
            updated_at: launched_at,
        },
    )?;
    store.set_agent_state(AEON_TERMINAL_NAME, ArchonState::Sleeping, Some(launched_at), launched_at)?;
    let next_due = (watch_minutes > 0).then(|| launched_at.saturating_add(watch_minutes.saturating_mul(60)));
    store.upsert_schedule(&AgentScheduleState {
        agent_name: AEON_TERMINAL_NAME.to_owned(),
        launched_at,
        last_fired_at: None,
        last_boundary: 0,
        next_due_at: next_due,
    })
}

fn load_or_seed_schedule(
    store: &SwarmStore,
    address: &str,
    watch_minutes: u64,
    now_epoch_secs: u64,
) -> Result<Option<AgentScheduleState>> {
    let existing_agent = store.get_agent(AEON_TERMINAL_NAME)?;
    let same_terminal = existing_agent
        .as_ref()
        .and_then(|row| row.terminal_address.as_deref())
        .is_some_and(|recorded| recorded == address);
    if same_terminal && let Some(schedule) = store.get_schedule(AEON_TERMINAL_NAME)? {
        return Ok(Some(schedule));
    }
    let _row = store.ensure_agent(AEON_TERMINAL_NAME, AgentLifecycle::Resident, now_epoch_secs)?;
    store.update_session(
        AEON_TERMINAL_NAME,
        &SessionBinding {
            terminal_address: Some(address.to_owned()),
            session_id: None,
            harness: None,
            model: None,
            updated_at: now_epoch_secs,
        },
    )?;
    let next_due = (watch_minutes > 0).then(|| now_epoch_secs.saturating_add(watch_minutes.saturating_mul(60)));
    store.upsert_schedule(&AgentScheduleState {
        agent_name: AEON_TERMINAL_NAME.to_owned(),
        launched_at: now_epoch_secs,
        last_fired_at: None,
        last_boundary: 0,
        next_due_at: next_due,
    })?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use egregore_config::DaemonConfig;
    use egregore_contracts::{
        AEON_ROLE_LABEL, AEON_ROLE_VALUE, AeonLaunchSpec, AgentLaunchSpec, AgentSession, DaemonPollingState, Error,
        HarnessLauncher, LaunchOutcome, NamedTab, Result, TerminalActivity, TerminalInfo,
    };
    use egregore_swarm_core::InMemorySwarmState;
    use egregore_swarm_store::SwarmStore;

    use super::{AeonServices, prompt_aeon_watch};

    struct RecordingLauncher {
        sent: Mutex<Vec<(String, String)>>,
    }

    impl HarnessLauncher for RecordingLauncher {
        fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
            Ok(Vec::new())
        }
        fn launch(&self, _: &AgentLaunchSpec) -> Result<LaunchOutcome> {
            Err(Error::Config("unused".to_owned()))
        }
        fn launch_aeon(&self, _: &AeonLaunchSpec) -> Result<LaunchOutcome> {
            Ok(LaunchOutcome::Launched {
                terminal_address: "t-aeon-new".to_owned(),
                tab: egregore_contracts::TabNaming::Named,
            })
        }
        fn send(&self, address: &str, text: &str) -> Result<()> {
            self.sent.lock().map_err(|err| Error::Config(err.to_string()))?.push((address.to_owned(), text.to_owned()));
            Ok(())
        }
        fn kill_and_remove(&self, _: &str) -> Result<()> {
            Ok(())
        }
        fn finished_at(&self, _: &str) -> Result<Option<u64>> {
            Ok(None)
        }
        fn last_message(&self, _: &AgentSession) -> Result<Option<String>> {
            Ok(None)
        }

        fn name_pending_tabs(&self, _: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn prompt_aeon_watch_fires_once_per_boundary_and_persists_watermarks_in_swarm_store() {
        // Setup
        let cfg = DaemonConfig::parse("[aeon]\nwatch_minutes = 15\n").expect("cfg");
        let store = SwarmStore::open_in_memory().expect("store");
        let runtime_state = InMemorySwarmState::new();
        let launcher = RecordingLauncher { sent: Mutex::new(Vec::new()) };
        let services = AeonServices { store: &store, runtime_state: &runtime_state, launcher: &launcher };
        let aeon = TerminalInfo {
            address: "t-aeon".to_owned(),
            name: Some("aeon".to_owned()),
            cwd: PathBuf::from("/"),
            status_state: "idle".to_owned(),
            labels: BTreeMap::from([(AEON_ROLE_LABEL.to_owned(), AEON_ROLE_VALUE.to_owned())]),
            activity: TerminalActivity::default(),
        };
        let mut ignore = |_: &super::AeonEvent<'_>| Ok(());

        // Execute
        let seeded =
            prompt_aeon_watch(&cfg, &services, Some(&aeon), DaemonPollingState::Polling, 1_000, "watch", &mut ignore)
                .expect("seed");
        let early =
            prompt_aeon_watch(&cfg, &services, Some(&aeon), DaemonPollingState::Polling, 1_899, "watch", &mut ignore)
                .expect("early");
        let due =
            prompt_aeon_watch(&cfg, &services, Some(&aeon), DaemonPollingState::Polling, 1_900, "watch", &mut ignore)
                .expect("due");
        let dup =
            prompt_aeon_watch(&cfg, &services, Some(&aeon), DaemonPollingState::Polling, 1_960, "watch", &mut ignore)
                .expect("dup");
        let schedule = store.get_schedule("aeon").expect("schedule").expect("present");

        // Assert
        assert_eq!(seeded, None);
        assert_eq!(early, None);
        assert_eq!(due.as_deref(), Some("t-aeon"));
        assert_eq!(dup, None);
        assert_eq!(launcher.sent.lock().expect("lock").len(), 1);
        assert_eq!(schedule.last_boundary, 1);
        assert_eq!(schedule.last_fired_at, Some(1_900));
        assert_eq!(schedule.next_due_at, Some(2_800));
    }

    #[test]
    fn a_paused_daemon_sends_no_watch_prompt_and_one_prompt_covers_the_pause_after_the_resume() {
        // Setup
        let cfg = DaemonConfig::parse("[aeon]\nwatch_minutes = 15\n").expect("cfg");
        let store = SwarmStore::open_in_memory().expect("store");
        let runtime_state = InMemorySwarmState::new();
        let launcher = RecordingLauncher { sent: Mutex::new(Vec::new()) };
        let services = AeonServices { store: &store, runtime_state: &runtime_state, launcher: &launcher };
        let aeon = TerminalInfo {
            address: "t-aeon".to_owned(),
            name: Some("aeon".to_owned()),
            cwd: PathBuf::from("/"),
            status_state: "idle".to_owned(),
            labels: BTreeMap::from([(AEON_ROLE_LABEL.to_owned(), AEON_ROLE_VALUE.to_owned())]),
            activity: TerminalActivity::default(),
        };
        let checks = [
            (DaemonPollingState::Polling, 1_000),
            (DaemonPollingState::Paused, 1_900),
            (DaemonPollingState::Paused, 2_800),
            (DaemonPollingState::Polling, 2_830),
            (DaemonPollingState::Polling, 2_860),
        ];

        // Execute
        let sent = checks.map(|(polling, now)| {
            prompt_aeon_watch(&cfg, &services, Some(&aeon), polling, now, "watch", &mut |_| Ok(()))
                .expect("watch")
                .is_some()
        });

        // Assert
        assert_eq!(sent, [false, false, false, true, false]);
    }

    #[test]
    fn render_aeon_standing_prompt_and_zero_watch_and_all_cooling_paths() {
        // Setup
        let cfg = DaemonConfig::parse(
            r#"
[harnesses.claude]
daytime_slots = 1
nighttime_slots = 1
[aeon]
watch_minutes = 15
[[role_slots]]
role = "aeon"
harness = "claude"
model = "opus"
daytime_slots = 1
nighttime_slots = 1
"#,
        )
        .expect("cfg");
        let store = SwarmStore::open_in_memory().expect("store");
        let runtime_state = InMemorySwarmState::new();
        egregore_contracts::SwarmRuntimeState::set_model_cooldown(&runtime_state, "claude", "opus", 9_999)
            .expect("cooldown");
        let launcher = RecordingLauncher { sent: Mutex::new(Vec::new()) };
        let services = AeonServices { store: &store, runtime_state: &runtime_state, launcher: &launcher };
        let env =
            egregore_config::environment::AgentEnvironment::for_aeon(std::path::Path::new("/tmp"), &cfg.agents, []);
        let section = egregore_contracts::PromptSection {
            id: "factory".to_owned(),
            order: 10,
            body: "## Factory duties".to_owned(),
        };
        let site = super::AeonSite {
            cwd: std::path::Path::new("/tmp"),
            environment: &env,
            sections: &[section],
            cli_help: "egregore --help",
        };
        let mut unavailable_reason = String::new();
        let mut on_event = |ev: &super::AeonEvent<'_>| {
            if let super::AeonEvent::Unavailable { reason } = ev {
                unavailable_reason = (*reason).to_owned();
            }
            Ok(())
        };

        // Execute
        let rendered = super::render_aeon_standing_prompt(site.sections, site.cli_help, "");
        let launched = super::ensure_aeon_running(
            &cfg,
            &services,
            &[],
            site,
            (12, 1_000),
            super::AeonLaunchPolicy::BestEffort,
            &mut on_event,
        )
        .expect("ensure");
        let aeon_term = TerminalInfo {
            address: "t-aeon".to_owned(),
            name: Some("aeon".to_owned()),
            cwd: PathBuf::from("/"),
            status_state: "idle".to_owned(),
            labels: BTreeMap::from([(AEON_ROLE_LABEL.to_owned(), AEON_ROLE_VALUE.to_owned())]),
            activity: TerminalActivity::default(),
        };
        let mut noop = |_: &super::AeonEvent<'_>| Ok(());
        drop(
            prompt_aeon_watch(&cfg, &services, Some(&aeon_term), DaemonPollingState::Polling, 1_000, "w", &mut noop)
                .expect("seed zero"),
        );
        let zero_sched = store.get_schedule("aeon").expect("sched").expect("present");

        // Assert
        assert!(rendered.contains("Factory duties") && rendered.contains("egregore --help"), "{rendered}");
        assert!(launched.is_none());
        assert_eq!(unavailable_reason, "all configured aeon models are cooling down");
        assert_eq!(zero_sched.next_due_at, Some(1_900));
    }

    #[test]
    fn at_the_memory_limit_no_aeon_launches_or_is_logged_and_a_live_one_is_still_recorded() {
        // Setup
        let cfg =
            DaemonConfig::parse("[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n[aeon]\n").expect("cfg");
        let store = SwarmStore::open_in_memory().expect("store");
        let runtime_state = InMemorySwarmState::new();
        runtime_state.set_memory_limit_since(Some(900)).expect("limit");
        let launcher = RecordingLauncher { sent: Mutex::new(Vec::new()) };
        let services = AeonServices { store: &store, runtime_state: &runtime_state, launcher: &launcher };
        let root = std::path::Path::new("/tmp");
        let environment = egregore_config::environment::AgentEnvironment::for_aeon(root, &cfg.agents, []);
        let site = super::AeonSite { cwd: root, environment: &environment, sections: &[], cli_help: "" };
        let live = TerminalInfo {
            address: "t-aeon".to_owned(),
            name: Some("aeon".to_owned()),
            cwd: PathBuf::from("/"),
            status_state: "idle".to_owned(),
            labels: BTreeMap::from([(AEON_ROLE_LABEL.to_owned(), AEON_ROLE_VALUE.to_owned())]),
            activity: TerminalActivity::default(),
        };
        let mut events = 0;
        let mut ensure = |terminals: &[TerminalInfo]| {
            let mut on_event = |_: &super::AeonEvent<'_>| {
                events += 1;
                Ok(())
            };
            let policy = super::AeonLaunchPolicy::Strict;
            super::ensure_aeon_running(&cfg, &services, terminals, site, (12, 1_000), policy, &mut on_event)
                .expect("ensure")
        };

        // Execute
        let without = ensure(&[]);
        let recorded_without = store.get_agent("aeon").expect("agent");
        let with = ensure(&[live]);

        // Assert
        assert_eq!((without, recorded_without, with), (None, None, None));
        assert_eq!(events, 0);
        let recorded = store.get_agent("aeon").expect("agent").expect("present");
        assert_eq!(recorded.terminal_address.as_deref(), Some("t-aeon"));
    }

    #[test]
    fn ensure_aeon_running_records_session_and_handles_zero_and_positive_watch_minutes() {
        // Setup
        let cfg_with_watch = DaemonConfig::parse(
            r#"
[harnesses.claude]
daytime_slots = 1
nighttime_slots = 1
[aeon]
watch_minutes = 15
[[role_slots]]
role = "aeon"
harness = "claude"
model = "opus"
daytime_slots = 1
nighttime_slots = 1
"#,
        )
        .expect("cfg watch");
        let mut cfg_zero_watch = cfg_with_watch.clone();
        cfg_zero_watch.aeon.as_mut().expect("aeon").watch_minutes = 0;
        let store_watch = SwarmStore::open_in_memory().expect("store watch");
        let store_zero = SwarmStore::open_in_memory().expect("store zero");
        let runtime_state = InMemorySwarmState::new();
        let launcher = RecordingLauncher { sent: Mutex::new(Vec::new()) };
        let env = egregore_config::environment::AgentEnvironment::for_aeon(
            std::path::Path::new("/tmp"),
            &cfg_with_watch.agents,
            [],
        );
        let site = super::AeonSite {
            cwd: std::path::Path::new("/tmp"),
            environment: &env,
            sections: &[],
            cli_help: "egregore --help",
        };
        let mut noop = |_: &super::AeonEvent<'_>| Ok(());

        // Execute
        let services_watch = AeonServices { store: &store_watch, runtime_state: &runtime_state, launcher: &launcher };
        let addr_watch = super::ensure_aeon_running(
            &cfg_with_watch,
            &services_watch,
            &[],
            site,
            (12, 1_000),
            super::AeonLaunchPolicy::BestEffort,
            &mut noop,
        )
        .expect("launch watch");
        let services_zero = AeonServices { store: &store_zero, runtime_state: &runtime_state, launcher: &launcher };
        let addr_zero = super::ensure_aeon_running(
            &cfg_zero_watch,
            &services_zero,
            &[],
            site,
            (12, 2_000),
            super::AeonLaunchPolicy::BestEffort,
            &mut noop,
        )
        .expect("launch zero");

        let agent_watch = store_watch.get_agent("aeon").expect("agent").expect("present");
        let sched_watch = store_watch.get_schedule("aeon").expect("sched").expect("present");
        let sched_zero = store_zero.get_schedule("aeon").expect("sched zero").expect("present");

        // Assert
        assert_eq!(addr_watch.as_ref().map(|l| l.terminal_address.as_str()), Some("t-aeon-new"));
        assert_eq!(addr_zero.as_ref().map(|l| l.terminal_address.as_str()), Some("t-aeon-new"));
        assert_eq!(agent_watch.state, egregore_swarm_core::ArchonState::Sleeping);
        assert_eq!(agent_watch.terminal_address.as_deref(), Some("t-aeon-new"));
        assert_eq!(agent_watch.session_harness.as_deref(), Some("claude"));
        assert_eq!(agent_watch.session_model.as_deref(), Some("opus"));
        assert_eq!(sched_watch.next_due_at, Some(1_900));
        assert_eq!(sched_zero.next_due_at, None, "watch_minutes = 0 disables scheduled watches");
    }

    #[test]
    fn ensure_aeon_running_skips_candidates_whose_harness_is_in_cooldown() {
        // Setup
        let cfg = DaemonConfig::parse(
            r#"
[harnesses.claude]
daytime_slots = 1
nighttime_slots = 1
[harnesses.pi]
daytime_slots = 1
nighttime_slots = 1
[aeon]
watch_minutes = 15
[[role_slots]]
role = "aeon"
harness = "claude"
model = "opus"
daytime_slots = 1
nighttime_slots = 1
[[role_slots]]
role = "aeon"
harness = "pi"
model = "qwen"
daytime_slots = 1
nighttime_slots = 1
"#,
        )
        .expect("cfg");
        let store = SwarmStore::open_in_memory().expect("store");
        let runtime_state = InMemorySwarmState::new();
        egregore_contracts::SwarmRuntimeState::set_harness_cooldown(&runtime_state, "claude", 9_999)
            .expect("harness cooldown");
        let launcher = RecordingLauncher { sent: Mutex::new(Vec::new()) };
        let services = AeonServices { store: &store, runtime_state: &runtime_state, launcher: &launcher };
        let env =
            egregore_config::environment::AgentEnvironment::for_aeon(std::path::Path::new("/tmp"), &cfg.agents, []);
        let site =
            super::AeonSite { cwd: std::path::Path::new("/tmp"), environment: &env, sections: &[], cli_help: "" };
        let mut noop = |_: &super::AeonEvent<'_>| Ok(());

        // Execute
        let launched = super::ensure_aeon_running(
            &cfg,
            &services,
            &[],
            site,
            (12, 1_000),
            super::AeonLaunchPolicy::Strict,
            &mut noop,
        )
        .expect("ensure")
        .expect("fallback launched");

        // Assert
        assert_eq!((launched.spec.harness.as_str(), launched.spec.model.as_str()), ("pi", "qwen"));
    }
}

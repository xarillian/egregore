//! The factory as a controller the swarm supervision loop hosts. A tick is one best-effort pass over the projects. A
//! rest waits for the next pass and wakes early when a slot frees or a harness cooldown ends. While no harness can start
//! an agent, a rest holds off every pass until one can. While polling is paused, the controller only observes, and
//! while it is stopped, it also asks working agents to stop.

use std::collections::BTreeSet;
use std::fmt;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use egregore_contracts::{Controller, Rested, Slept};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::stall::advance_activity;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog, LedgerLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{DaemonPollingState, KeepAwake, SleepInhibitor, TerminalInfo};

use super::mirror::LIST_TERMINALS;
use super::observations::clear_faults;
use super::{
    DaemonDeps, PassContext, ProjectRoster, ReadPolicy, UnknownAgentState, WaitOptions, WakeReason, count_active_runs,
    launch_stop, next_step, pass_closing, poll_terminals, regina_hour, run_observation, run_recorded_pass,
    update_sleep_inhibitor, wait_for_next_pass,
};
use crate::stop::{ask_agents_of_paused_issues, ask_agents_to_stop};

/// Timing, clock, and stderr hooks for [`FactoryController`].
pub struct ControllerOptions<N, W> {
    /// Time between passes in place of the machine config's `poll_interval_secs`.
    pub interval_override: Option<Duration>,
    pub poll_step: Duration,
    pub now_epoch_secs: N,
    /// Receives the failures the daemon log itself cannot record.
    pub stderr: W,
}

impl<N, W> ControllerOptions<N, W> {
    fn interval(&self, config: &DaemonConfig) -> Duration {
        self.interval_override.unwrap_or_else(|| Duration::from_secs(config.poll_interval_secs))
    }
}

/// Runs best-effort factory passes over `projects`, bringing them and their machine config up to date before each
/// pass. A failed pass, observation, sleep inhibitor, or log write is logged, falling back to `stderr` when the
/// log fails, and the next pass runs on schedule.
pub struct FactoryController<'a, N, W> {
    projects: &'a mut dyn ProjectRoster,
    deps: &'a DaemonDeps<'a>,
    context: &'a PassContext<'a>,
    options: ControllerOptions<N, W>,
    /// Agent runs active after the last pass. A rest wakes early when one of them ends.
    active_runs: usize,
    /// Start of the last pass. A fault not seen since then has cleared, which leaves out neither the failures of a rest
    /// nor those of the pass itself.
    last_pass_at: u64,
    /// Unknown Herdr states already logged, so each terminal's warning appears once rather than every pass.
    warned_states: BTreeSet<UnknownAgentState>,
    /// When polling starts again, while no harness can start an agent.
    held_until: Option<u64>,
    /// When a paused or stopped controller observes again, one interval after the last pass or observation.
    next_observation_at: u64,
    /// When a stopped controller next asks working agents to stop. Repeated sweeps reach an agent that a pass launched
    /// or messaged as the stop landed, one whose terminal refused the message, and one that woke by itself.
    next_stop_sweep_at: u64,
    /// When a paused or stopped controller next asks the agents of paused issues to stop.
    next_pause_sweep_at: u64,
}

impl<N, W> fmt::Debug for ControllerOptions<N, W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ControllerOptions")
            .field("interval_override", &self.interval_override)
            .field("poll_step", &self.poll_step)
            .finish_non_exhaustive()
    }
}

impl<N, W> fmt::Debug for FactoryController<'_, N, W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FactoryController")
            .field("options", &self.options)
            .field("active_runs", &self.active_runs)
            .field("held_until", &self.held_until)
            .finish_non_exhaustive()
    }
}

impl<'a, N, W> FactoryController<'a, N, W> {
    /// Builds a controller for `projects` that has not run a pass yet.
    pub fn new(
        projects: &'a mut dyn ProjectRoster,
        deps: &'a DaemonDeps<'a>,
        context: &'a PassContext<'a>,
        options: ControllerOptions<N, W>,
    ) -> Self {
        Self {
            projects,
            deps,
            context,
            options,
            active_runs: 0,
            last_pass_at: 0,
            warned_states: BTreeSet::new(),
            held_until: None,
            next_observation_at: 0,
            next_stop_sweep_at: 0,
            next_pause_sweep_at: 0,
        }
    }
}

impl<N, W> FactoryController<'_, N, W>
where
    N: FnMut() -> u64,
    W: Write,
{
    /// Ends the last polling stop, so the pass about to run decides anew whether agents can start.
    fn end_stop(&mut self) {
        self.record_stop(None);
        if self.held_until.take().is_some() {
            record_or_stderr(self.deps.log, &mut self.options.stderr, &DaemonEvent::PollingRestarted);
        }
    }

    /// Returns when an agent can next start if none can at `now`, and records that time for the interface. A failed
    /// read is logged and counts as agents being able to start.
    fn find_stop(&mut self, now: u64) -> Option<u64> {
        let stop = launch_stop(self.projects.config(), self.deps.runtime_state, now).unwrap_or_else(|err| {
            self.log_failure("check harness cooldowns", &err);
            None
        });
        if stop.is_some() {
            self.record_stop(stop);
        }
        stop
    }

    fn record_stop(&mut self, until: Option<u64>) {
        if let Err(err) = self.deps.runtime_state.set_launch_stop(until) {
            self.log_failure("record polling stop", &err);
        }
    }

    /// Records a failure outside a pass as a fault, so one that repeats at each step of a stop gets one line.
    fn log_failure(&mut self, call: &str, error: &Error) {
        let Self { deps, options, .. } = self;
        let log = LedgerLog::new(deps.ledger, deps.log, (options.now_epoch_secs)());
        log_loop_failure(&log, &mut options.stderr, call, error);
    }

    /// Holds off passes until `until`, unless the operator has paused or stopped polling, which already does.
    fn hold(&mut self, until: u64) {
        match self.deps.ledger.daemon_polling_state() {
            Ok(DaemonPollingState::Paused | DaemonPollingState::Stopped) => return,
            Ok(DaemonPollingState::Polling) => {}
            Err(err) => self.log_failure("read daemon polling state", &err),
        }
        self.held_until = Some(until);
        record_or_stderr(self.deps.log, &mut self.options.stderr, &DaemonEvent::PollingStopped { until });
    }

    /// Asks working agents to stop, when polling is stopped and a sweep is due. Sweeps are a poll step apart, since
    /// each one lists the terminals.
    fn ask_to_stop_when_due(&mut self) {
        match self.deps.ledger.daemon_polling_state() {
            Ok(DaemonPollingState::Stopped) => {}
            Ok(DaemonPollingState::Polling | DaemonPollingState::Paused) => return,
            Err(err) => return self.log_failure("read daemon polling state", &err),
        }
        let now = (self.options.now_epoch_secs)();
        if now < self.next_stop_sweep_at {
            return;
        }
        if let Err(err) = ask_agents_to_stop(self.deps.launcher, self.deps.ledger, self.deps.log, now) {
            self.log_failure("ask agents to stop", &err);
        }
        self.next_stop_sweep_at = now.saturating_add(self.options.poll_step.as_secs());
    }

    /// Asks the working agents of paused issues to stop, when a sweep is due. Sweeps are a poll step apart, since each one
    /// lists the terminals.
    fn ask_paused_issues_when_due(&mut self, now: u64) {
        if now >= self.next_pause_sweep_at {
            self.ask_paused_issues(now);
            self.next_pause_sweep_at = now.saturating_add(self.options.poll_step.as_secs());
        }
    }

    fn ask_paused_issues(&mut self, now: u64) {
        let DaemonDeps { launcher, ledger, log, .. } = *self.deps;
        if let Err(err) = ask_agents_of_paused_issues(launcher, ledger, log, self.context.work_registry, now) {
            self.log_failure("ask agents of paused issues to stop", &err);
        }
    }

    /// Observes the projects when an observation is due.
    fn observe_when_due(&mut self, now: u64) {
        if now < self.next_observation_at {
            return;
        }
        self.observe(now);
        // Wait a full interval after a failed read too.
        let interval = self.options.interval(self.projects.config());
        self.next_observation_at = (self.options.now_epoch_secs)().saturating_add(interval.as_secs());
    }

    /// Observes the projects as of `now`. It leaves the machine config and manifests as the last pass read them, since
    /// reloading them changes running agents.
    fn observe(&mut self, now: u64) {
        let Self { projects, deps, context, options, .. } = self;
        let log = LedgerLog::new(deps.ledger, deps.log, now);
        let pass_log = PassLog::new(&log);
        let deps = DaemonDeps { log: &pass_log, ..**deps };
        let handles = projects.handles();
        if let Err(err) = run_observation(projects.config(), &handles, &deps, regina_hour(now), now, context) {
            pass_log.report_failure(&mut options.stderr, "observe projects", &err);
        }
    }

    /// Sleeps one step of a polling stop that ends at `until`. It compares the wall clock at each step, since a single
    /// long sleep would not count the time the machine was suspended. A slot that frees does not end the stop.
    ///
    /// Agents can resume by themselves meanwhile, so each step updates the sleep inhibitor and the activity marks that
    /// the next pass measures quiet time from.
    fn rest_held(
        &mut self,
        until: u64,
        inhibitor: &mut dyn SleepInhibitor,
        sleep: &mut dyn FnMut(Duration) -> Slept,
    ) -> Rested {
        let Self { projects, deps, options, .. } = self;
        let remaining = Duration::from_secs(until.saturating_sub((options.now_epoch_secs)()));
        if remaining.is_zero() || sleep(next_step(remaining, options.poll_step)) == Slept::Interrupted {
            return Rested::Due;
        }
        let now = (options.now_epoch_secs)();
        let log = LedgerLog::new(deps.ledger, deps.log, now);
        let stderr = &mut options.stderr;
        let keep_awake = projects.config().keep_awake;
        let polled = poll_terminals(deps.launcher, inhibitor, keep_awake, &mut |call, err| {
            log_loop_failure(&log, stderr, call, err);
        });
        if let Some(Err(err)) = polled.map(|terminals| sample_activity(deps, &terminals, now)) {
            log_loop_failure(&log, stderr, "sample agent activity", &err);
        }
        if now < until { Rested::Held } else { Rested::Due }
    }
}

/// Advances the saved activity marks to what `terminals` and the agents' readings show at `now`.
fn sample_activity(deps: &DaemonDeps<'_>, terminals: &[TerminalInfo], now: u64) -> Result<()> {
    let stored = deps.runtime_state.load_agent_activity()?;
    let readings = deps.runtime_state.agent_readings()?;
    deps.runtime_state.save_agent_activity(&advance_activity(&stored, terminals, &readings, now))
}

impl<N, W> Controller for FactoryController<'_, N, W>
where
    N: FnMut() -> u64,
    W: Write,
{
    fn tick(&mut self, inhibitor: &mut dyn SleepInhibitor) {
        self.end_stop();
        let Self { projects, deps, context, options, warned_states, last_pass_at, .. } = self;
        let started_at = (options.now_epoch_secs)();
        let log = LedgerLog::new(deps.ledger, deps.log, started_at);
        let deps = &DaemonDeps { log: &log, ..**deps };
        projects.reload(&mut |event| record_or_stderr(deps.log, &mut options.stderr, event));
        let config = projects.config();
        let handles = projects.handles();
        let hour = regina_hour(started_at);
        let pass_log = PassLog::new(deps.log);
        let pass_deps = DaemonDeps { log: &pass_log, ..*deps };
        let pass_context = PassContext { policy: ReadPolicy::BestEffort, ..**context };
        let outcome = run_recorded_pass(config, &handles, &pass_deps, hour, started_at, &pass_context);
        let active_runs = match &outcome {
            Ok(summary) => {
                for unknown in &summary.unknown_states {
                    if warned_states.insert(unknown.clone()) {
                        record_or_stderr(deps.log, &mut options.stderr, &unknown.event());
                    }
                }
                if let Err(err) = update_sleep_inhibitor(inhibitor, config.keep_awake, summary.active_runs) {
                    log_loop_failure(deps.log, &mut options.stderr, "hold sleep inhibitor", &err);
                }
                if let Err(err) = clear_faults(deps, *last_pass_at, started_at) {
                    log_loop_failure(deps.log, &mut options.stderr, "clear faults", &err);
                }
                *last_pass_at = started_at;
                summary.active_runs
            }
            Err(pass_err) => {
                pass_log.report_failure(&mut options.stderr, "run pass", pass_err);
                if pass_log.list_terminals_failed.load(Ordering::Relaxed) {
                    0
                } else {
                    reconcile_inhibitor_after_failure(deps, inhibitor, config.keep_awake, &mut options.stderr)
                }
            }
        };
        let finished_at = (options.now_epoch_secs)();
        let interval = options.interval(config);
        self.next_observation_at = finished_at.saturating_add(interval.as_secs());
        self.active_runs = active_runs;
        self.ask_paused_issues(finished_at);
        let stop = self.find_stop(finished_at);
        let next_pass_at = stop.unwrap_or_else(|| finished_at.saturating_add(interval.as_secs()));
        let closing = pass_closing(&outcome, finished_at.saturating_sub(started_at), Some(next_pass_at));
        record_or_stderr(self.deps.log, &mut self.options.stderr, &closing);
        if let Some(until) = stop {
            self.hold(until);
        }
    }

    fn rest(&mut self, inhibitor: &mut dyn SleepInhibitor, sleep: &mut dyn FnMut(Duration) -> Slept) -> Rested {
        if let Some(until) = self.held_until {
            return self.rest_held(until, inhibitor, sleep);
        }
        let Self { projects, deps, options, active_runs, .. } = self;
        let config = projects.config();
        let interval = options.interval(config);
        let ControllerOptions { poll_step, now_epoch_secs, stderr, .. } = options;
        let log = LedgerLog::new(deps.ledger, deps.log, now_epoch_secs());
        let woken = wait_for_next_pass(
            config,
            deps.launcher,
            deps.runtime_state,
            inhibitor,
            WaitOptions {
                initial_active_runs: *active_runs,
                interval,
                poll_step: *poll_step,
                now_epoch_secs,
                sleep_fn: sleep,
                on_step_failure: |call, err: &Error| log_loop_failure(&log, stderr, call, err),
            },
        );
        if woken == WakeReason::Interrupted {
            return Rested::Due;
        }
        // The schedule window can close on the last harness that could start an agent while the daemon waits.
        let now = (self.options.now_epoch_secs)();
        let Some(until) = self.find_stop(now) else {
            return Rested::Due;
        };
        self.hold(until);
        if self.held_until.is_some() { Rested::Held } else { Rested::Due }
    }

    fn polling_changed(&mut self, state: DaemonPollingState, inhibitor: &mut dyn SleepInhibitor) {
        // The operator's pause or stop now decides when polling starts, and the resume line marks it.
        self.held_until = None;
        let Self { deps, options, .. } = self;
        let event = match state {
            DaemonPollingState::Paused => DaemonEvent::DaemonPaused,
            DaemonPollingState::Stopped => DaemonEvent::DaemonSetToStop,
            DaemonPollingState::Polling => DaemonEvent::DaemonResumed,
        };
        if state.stands_by()
            && let Err(err) = inhibitor.release()
        {
            log_loop_failure(deps.log, &mut options.stderr, "release sleep inhibitor", &err);
        }
        record_or_stderr(deps.log, &mut options.stderr, &event);
        if state == DaemonPollingState::Stopped {
            self.next_stop_sweep_at = 0;
        }
    }

    fn observe_next(&mut self) {
        self.next_observation_at = 0;
    }

    fn stand_by(&mut self) {
        self.ask_to_stop_when_due();
        let now = (self.options.now_epoch_secs)();
        self.ask_paused_issues_when_due(now);
        self.observe_when_due(now);
    }
}

/// Wraps the daemon log for one tick or observation, noting what it logged, so a failure is not logged twice and a
/// failed tick does not list the terminals again after that listing failed.
struct PassLog<'a> {
    inner: &'a dyn DaemonLog,
    call_failed_logged: AtomicBool,
    list_terminals_failed: AtomicBool,
    write_failed: AtomicBool,
}

impl<'a> PassLog<'a> {
    fn new(inner: &'a dyn DaemonLog) -> Self {
        Self {
            inner,
            call_failed_logged: AtomicBool::new(false),
            list_terminals_failed: AtomicBool::new(false),
            write_failed: AtomicBool::new(false),
        }
    }

    /// Logs the failure of `call`, unless a line already names it, writing it to `stderr` when the log itself failed.
    fn report_failure(&self, stderr: &mut dyn Write, call: &str, error: &Error) {
        if self.write_failed.load(Ordering::Relaxed) {
            // The daemon log itself failed, so stderr is the only remaining channel.
            drop(writeln!(stderr, "Daemon log write failed: {error}"));
        } else if !self.call_failed_logged.load(Ordering::Relaxed) {
            log_loop_failure(self.inner, stderr, call, error);
        }
    }
}

impl DaemonLog for PassLog<'_> {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        if let DaemonEvent::CallFailed { repo: None, call: LIST_TERMINALS, .. } = event {
            self.list_terminals_failed.store(true, Ordering::Relaxed);
        }
        if matches!(event, DaemonEvent::CallFailed { .. }) {
            self.call_failed_logged.store(true, Ordering::Relaxed);
        }
        let result = self.inner.record(event);
        if result.is_err() {
            self.write_failed.store(true, Ordering::Relaxed);
        }
        result
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        self.inner.local_time(epoch_secs)
    }
}

fn reconcile_inhibitor_after_failure(
    deps: &DaemonDeps<'_>,
    inhibitor: &mut dyn SleepInhibitor,
    keep_awake: KeepAwake,
    stderr: &mut dyn Write,
) -> usize {
    match deps.launcher.list_terminals() {
        Ok(terminals) => {
            let active = count_active_runs(&terminals);
            if let Err(err) = update_sleep_inhibitor(inhibitor, keep_awake, active) {
                log_loop_failure(deps.log, stderr, "hold sleep inhibitor", &err);
            }
            active
        }
        Err(err) => {
            log_loop_failure(deps.log, stderr, LIST_TERMINALS, &err);
            0
        }
    }
}

fn log_loop_failure(log: &dyn DaemonLog, stderr: &mut dyn Write, call: &str, error: &Error) {
    record_or_stderr(log, stderr, &DaemonEvent::CallFailed { repo: None, call, error });
}

fn record_or_stderr(log: &dyn DaemonLog, stderr: &mut dyn Write, event: &DaemonEvent<'_>) {
    if let Err(err) = log.record(event) {
        drop(writeln!(stderr, "Daemon log write failed: {err}"));
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, VecDeque};
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use egregore_contracts::{Controller, Rested, Slept};
    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::daemon::world::HARNESS_LABEL;
    use egregore_factory_rules::ports::{
        DaemonPollingState, LedgerStore as _, SwarmRuntimeState as _, TerminalActivity, TerminalInfo,
    };

    use super::super::fakes::{Fakes, NoopInhibitor, locked, options};
    use super::super::{FixedRoster, PassContext};
    use super::{ControllerOptions, FactoryController};

    /// 08:00 on 2026-12-07 in America/Regina, when the default daytime window opens.
    const EIGHT: u64 = 1_796_652_000;
    const UNTIL: u64 = EIGHT + 1_000;
    const CLAUDE_BY_DAY: &str = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 0\n";
    const RESTARTED: &str = "Polling started again after a usage limit.";

    /// Ports whose `claude` harness cools down until [`UNTIL`].
    fn cooling() -> Fakes {
        let fakes = Fakes::default();
        fakes.swarm.set_harness_cooldown("claude", UNTIL).expect("cooldown");
        fakes
    }

    fn working_agent() -> TerminalInfo {
        TerminalInfo {
            address: "t-1".to_owned(),
            name: None,
            cwd: PathBuf::from("/tmp"),
            status_state: "working".to_owned(),
            labels: BTreeMap::from([(HARNESS_LABEL.to_owned(), "claude".to_owned())]),
            activity: TerminalActivity::default(),
        }
    }

    /// Runs a pass at `start` and then rests until one is due, on a clock that each sleep advances and `on_sleep` sees.
    /// Returns every sleep in seconds.
    fn pass_and_rest(fakes: &Fakes, config: &str, start: u64, on_sleep: impl Fn(usize) -> Slept) -> Vec<u64> {
        let config = DaemonConfig::parse(config).expect("config");
        let deps = fakes.deps();
        let mut projects = FixedRoster { config: &config, projects: &[] };
        let context = PassContext::default();
        let clock = Cell::new(start);
        let mut factory = FactoryController::new(&mut projects, &deps, &context, options(|| clock.get()));
        let sleeps = RefCell::new(Vec::new());
        let mut sleep = |nap: Duration| {
            clock.set(clock.get() + nap.as_secs());
            sleeps.borrow_mut().push(nap.as_secs());
            on_sleep(sleeps.borrow().len())
        };
        factory.tick(&mut NoopInhibitor);
        while factory.rest(&mut NoopInhibitor, &mut sleep) == Rested::Held {}
        factory.tick(&mut NoopInhibitor);
        sleeps.into_inner()
    }

    /// Returns the logged lines about polling stops and the number of passes logged as started.
    fn stop_lines(fakes: &Fakes) -> (Vec<String>, usize) {
        let lines = fakes.log.lines.borrow();
        let stops = lines.iter().filter(|line| line.starts_with("Polling ")).cloned().collect();
        (stops, lines.iter().filter(|line| line.starts_with("Pass started")).count())
    }

    fn stopped_until(until: u64) -> String {
        format!(
            "Polling stopped, because every harness with slots is at its usage limit. No agents can start until {until}."
        )
    }

    #[test]
    fn a_stop_rests_in_steps_until_a_harness_can_start_an_agent() {
        // Setup
        let fakes = cooling();

        // Execute
        let sleeps = pass_and_rest(&fakes, CLAUDE_BY_DAY, EIGHT, |_| Slept::Through);

        // Assert
        assert_eq!((sleeps.len(), sleeps.iter().sum::<u64>(), sleeps.last()), (34, 1_000, Some(&10)));
        assert_eq!(stop_lines(&fakes), (vec![stopped_until(UNTIL), RESTARTED.to_owned()], 2));
        assert_eq!(*locked(&fakes.swarm.stop), None);
    }

    #[test]
    fn an_interrupted_stop_is_due_at_once_and_the_next_pass_stops_again() {
        // Setup
        let fakes = cooling();

        // Execute
        let sleeps = pass_and_rest(&fakes, CLAUDE_BY_DAY, EIGHT, |_| Slept::Interrupted);

        // Assert
        assert_eq!(sleeps, [30]);
        let stopped = stopped_until(UNTIL);
        assert_eq!(stop_lines(&fakes), (vec![stopped.clone(), RESTARTED.to_owned(), stopped], 2));
        assert_eq!(*locked(&fakes.swarm.stop), Some(UNTIL));
    }

    #[test]
    fn a_stop_keeps_sampling_an_agent_that_resumes_during_it() {
        // Setup
        let fakes = cooling();
        let resting = TerminalInfo { status_state: "done".to_owned(), ..working_agent() };
        let mut listings = VecDeque::from([vec![resting.clone()], vec![resting]]);
        listings.extend(std::iter::repeat_n(vec![working_agent()], 33));
        *locked(&fakes.launcher.terminals) = listings;

        // Execute
        let sleeps = pass_and_rest(&fakes, CLAUDE_BY_DAY, EIGHT, |_| Slept::Through);

        // Assert
        assert_eq!(sleeps.len(), 34);
        assert_eq!(fakes.launcher.list_calls.load(Ordering::Relaxed), 36, "two passes and every step list terminals");
        let resumed = locked(&fakes.swarm.sampled).iter().find(|mark| mark.state == "working").map(|mark| mark.since);
        assert_eq!(resumed, Some(EIGHT + 60), "its quiet time runs from the step that first saw it work");
    }

    #[test]
    fn a_window_that_closes_during_an_ordinary_wait_starts_a_stop() {
        // Setup
        let ten_at_night = EIGHT + 14 * 3_600;
        let fakes = Fakes::default();
        fakes.swarm.set_harness_cooldown("claude", ten_at_night + 600).expect("cooldown");
        let config = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\
                      [harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 0\n";

        // Execute
        let sleeps = pass_and_rest(&fakes, config, ten_at_night - 60, |_| Slept::Through);

        // Assert
        assert_eq!(sleeps.iter().sum::<u64>(), 660);
        let stopped = stopped_until(ten_at_night + 600);
        assert_eq!(stop_lines(&fakes), (vec![stopped, RESTARTED.to_owned()], 2));
    }

    #[test]
    fn an_interrupted_ordinary_wait_is_due_without_looking_for_a_stop() {
        // Setup
        let fakes = Fakes::default();

        // Execute
        let sleeps = pass_and_rest(&fakes, CLAUDE_BY_DAY, EIGHT, |_| {
            *locked(&fakes.swarm.stop) = Some(UNTIL);
            Slept::Interrupted
        });

        // Assert
        assert_eq!(sleeps.len(), 1);
        assert_eq!(stop_lines(&fakes), (Vec::new(), 2));
    }

    #[test]
    fn a_pause_records_the_stop_for_the_interface_without_logging_or_holding_it() {
        // Setup
        let fakes = cooling();
        fakes.ledger.set_daemon_polling_state(DaemonPollingState::Paused, EIGHT).expect("pause");

        // Execute
        let sleeps = pass_and_rest(&fakes, CLAUDE_BY_DAY, EIGHT, |_| Slept::Interrupted);

        // Assert
        assert_eq!(sleeps.len(), 1);
        assert_eq!(stop_lines(&fakes).0, Vec::<String>::new());
        assert_eq!(*locked(&fakes.swarm.stop), Some(UNTIL));
    }

    #[test]
    fn the_interval_follows_the_config_unless_the_flag_overrides_it() {
        // Setup
        let configs = ["poll_interval_secs = 60", "poll_interval_secs = 90"]
            .map(|toml| DaemonConfig::parse(toml).expect("machine config"));
        let options = |interval_override| ControllerOptions {
            interval_override,
            poll_step: Duration::ZERO,
            now_epoch_secs: (),
            stderr: (),
        };

        // Execute
        let followed = configs.each_ref().map(|config| options(None).interval(config).as_secs());
        let overridden =
            configs.each_ref().map(|config| options(Some(Duration::from_secs(5))).interval(config).as_secs());

        // Assert
        assert_eq!(followed, [60, 90]);
        assert_eq!(overridden, [5, 5]);
    }
}

//! The factory as a controller the swarm supervision loop hosts. A tick is one best-effort pass over the projects. A
//! rest waits for the next pass and wakes early when a slot frees or a harness cooldown ends.

use std::collections::BTreeSet;
use std::fmt;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use egregore_contracts::{Controller, Slept};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog, LedgerLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{DaemonPollingState, SleepInhibitor};

use super::mirror::LIST_TERMINALS;
use super::observations::clear_faults;
use super::{
    DaemonDeps, PassContext, ProjectRoster, ReadPolicy, UnknownAgentState, WaitOptions, count_active_runs,
    pass_closing, regina_hour, run_recorded_pass, update_sleep_inhibitor, wait_for_next_pass,
};
use crate::digest::{DigestDelivery, send_due_digest};

/// Timing, clock, digest, and stderr hooks for [`FactoryController`].
pub struct ControllerOptions<N, D, W> {
    /// Time between passes in place of the machine config's `poll_interval_secs`.
    pub interval_override: Option<Duration>,
    pub poll_step: Duration,
    pub now_epoch_secs: N,
    pub connect_digest: D,
    /// Receives the failures the daemon log itself cannot record.
    pub stderr: W,
}

impl<N, D, W> ControllerOptions<N, D, W> {
    fn interval(&self, config: &DaemonConfig) -> Duration {
        self.interval_override.unwrap_or_else(|| Duration::from_secs(config.poll_interval_secs))
    }
}

/// Runs best-effort factory passes over `projects`, bringing them and their machine config up to date before each
/// pass. A failed pass, sleep inhibitor, digest, or log write is logged, falling back to `stderr` when the log fails,
/// and the next pass runs on schedule.
pub struct FactoryController<'a, N, D, W> {
    projects: &'a mut dyn ProjectRoster,
    deps: &'a DaemonDeps<'a>,
    context: &'a PassContext<'a>,
    options: ControllerOptions<N, D, W>,
    /// Agent runs active after the last pass. A rest wakes early when one of them ends.
    active_runs: usize,
    /// Start of the last pass. A fault not seen since then has cleared, which leaves out neither the failures of a rest
    /// nor those of the pass itself.
    last_pass_at: u64,
    /// Unknown Herdr states already logged, so each terminal's warning appears once rather than every pass.
    warned_states: BTreeSet<UnknownAgentState>,
}

impl<N, D, W> fmt::Debug for ControllerOptions<N, D, W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ControllerOptions")
            .field("interval_override", &self.interval_override)
            .field("poll_step", &self.poll_step)
            .finish_non_exhaustive()
    }
}

impl<N, D, W> fmt::Debug for FactoryController<'_, N, D, W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FactoryController")
            .field("options", &self.options)
            .field("active_runs", &self.active_runs)
            .finish_non_exhaustive()
    }
}

impl<'a, N, D, W> FactoryController<'a, N, D, W> {
    /// Builds a controller for `projects` that has not run a pass yet.
    pub fn new(
        projects: &'a mut dyn ProjectRoster,
        deps: &'a DaemonDeps<'a>,
        context: &'a PassContext<'a>,
        options: ControllerOptions<N, D, W>,
    ) -> Self {
        Self { projects, deps, context, options, active_runs: 0, last_pass_at: 0, warned_states: BTreeSet::new() }
    }
}

impl<N, D, W> Controller for FactoryController<'_, N, D, W>
where
    N: FnMut() -> u64,
    D: FnMut() -> Option<DigestDelivery>,
    W: Write,
{
    fn tick(&mut self, inhibitor: &mut dyn SleepInhibitor) {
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
                if let Err(err) = update_sleep_inhibitor(inhibitor, summary.active_runs) {
                    log_loop_failure(deps.log, &mut options.stderr, "hold sleep inhibitor", &err);
                }
                if let Err(err) = send_due_digest(config, deps.ledger, hour, started_at, &mut options.connect_digest) {
                    log_loop_failure(deps.log, &mut options.stderr, "send digest", &err);
                }
                if let Err(err) = clear_faults(deps, *last_pass_at, started_at) {
                    log_loop_failure(deps.log, &mut options.stderr, "clear faults", &err);
                }
                *last_pass_at = started_at;
                summary.active_runs
            }
            Err(pass_err) => {
                if pass_log.write_failed.load(Ordering::Relaxed) {
                    // The daemon log itself failed, so stderr is the only remaining channel.
                    drop(writeln!(options.stderr, "Daemon log write failed: {pass_err}"));
                } else if !pass_log.call_failed_logged.load(Ordering::Relaxed) {
                    log_loop_failure(deps.log, &mut options.stderr, "run pass", pass_err);
                }
                if pass_log.list_terminals_failed.load(Ordering::Relaxed) {
                    0
                } else {
                    reconcile_inhibitor_after_failure(deps, inhibitor, &mut options.stderr)
                }
            }
        };
        let finished_at = (options.now_epoch_secs)();
        let next_pass_at = Some(finished_at.saturating_add(options.interval(config).as_secs()));
        let closing = pass_closing(&outcome, finished_at.saturating_sub(started_at), next_pass_at);
        record_or_stderr(deps.log, &mut options.stderr, &closing);
        self.active_runs = active_runs;
    }

    fn rest(&mut self, inhibitor: &mut dyn SleepInhibitor, sleep: &mut dyn FnMut(Duration) -> Slept) {
        let Self { projects, deps, options, active_runs, .. } = self;
        let config = projects.config();
        let interval = options.interval(config);
        let ControllerOptions { poll_step, now_epoch_secs, stderr, .. } = options;
        let log = LedgerLog::new(deps.ledger, deps.log, now_epoch_secs());
        wait_for_next_pass(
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
    }

    fn polling_changed(&mut self, state: DaemonPollingState, inhibitor: &mut dyn SleepInhibitor) {
        let Self { deps, options, .. } = self;
        match state {
            DaemonPollingState::Paused => {
                if let Err(err) = update_sleep_inhibitor(inhibitor, 0) {
                    log_loop_failure(deps.log, &mut options.stderr, "release sleep inhibitor", &err);
                }
                record_or_stderr(deps.log, &mut options.stderr, &DaemonEvent::DaemonPaused);
            }
            DaemonPollingState::Polling => {
                record_or_stderr(deps.log, &mut options.stderr, &DaemonEvent::DaemonResumed);
            }
        }
    }
}

/// Wraps the daemon log for one tick, noting what the pass logged, so a failed tick neither logs its failure twice nor
/// lists the terminals again after that listing failed.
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
    stderr: &mut dyn Write,
) -> usize {
    match deps.launcher.list_terminals() {
        Ok(terminals) => {
            let active = count_active_runs(&terminals);
            if let Err(err) = update_sleep_inhibitor(inhibitor, active) {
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
    use std::time::Duration;

    use egregore_factory_rules::daemon::DaemonConfig;

    use super::ControllerOptions;

    #[test]
    fn the_interval_follows_the_config_unless_the_flag_overrides_it() {
        // Setup
        let configs = ["poll_interval_secs = 60", "poll_interval_secs = 90"]
            .map(|toml| DaemonConfig::parse(toml).expect("machine config"));
        let options = |interval_override| ControllerOptions {
            interval_override,
            poll_step: Duration::ZERO,
            now_epoch_secs: (),
            connect_digest: (),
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

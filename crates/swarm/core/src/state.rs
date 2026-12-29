//! Pure-RAM runtime state for `swarm` (zero SQLite tables).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use egregore_contracts::usage::AllowanceLimit;
use egregore_contracts::{
    ActivityMark, Cooldown, DaemonPollingState, Error, HeldMessage, RepoId, Result, SwarmRuntimeState,
};

use crate::mailbox::Mailbox;

/// The polling state and how often polling was resumed, so a resume while already polling still reads as a change.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PollingMark {
    pub state: DaemonPollingState,
    pub resumes: u64,
}

/// The aeon's usage limit as a pass last saw it.
#[derive(Debug)]
struct AeonLimit {
    terminal: String,
    until: u64,
}

#[derive(Debug, Default)]
struct Inner {
    polling: PollingMark,
    /// Whether something asked for a pass that has not started yet.
    pass_requested: bool,
    activity: Vec<ActivityMark>,
    mailbox: Mailbox,
    /// When each harness leaves cooldown, in epoch seconds.
    harness_cooldowns: BTreeMap<String, u64>,
    /// When each `(harness, model)` leaves cooldown, in epoch seconds.
    model_cooldowns: BTreeMap<(String, String), u64>,
    /// The limits that each harness last reported.
    allowances: BTreeMap<String, Vec<AllowanceLimit>>,
    aeon_limit: Option<AeonLimit>,
    /// When polling starts again after every harness reached its usage limit, in epoch seconds.
    launch_stop: Option<u64>,
}

/// Thread-safe in-memory store holding ephemeral swarm state served over Cap'n Proto RPC.
#[derive(Debug, Clone, Default)]
pub struct InMemorySwarmState {
    inner: Arc<Mutex<Inner>>,
}

impl InMemorySwarmState {
    /// Creates an empty in-memory state defaulting to [`DaemonPollingState::Polling`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Inner>> {
        self.inner.lock().map_err(|err| Error::Ipc(format!("swarm state lock poisoned: {err}")))
    }

    /// Returns the current polling state.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn polling_state(&self) -> Result<DaemonPollingState> {
        Ok(self.polling_mark()?.state)
    }

    /// Returns the current polling state with the count of resumes so far.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn polling_mark(&self) -> Result<PollingMark> {
        Ok(self.lock()?.polling)
    }

    /// Updates the current polling state, counting each resume.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn set_polling_state(&self, state: DaemonPollingState) -> Result<()> {
        let mut inner = self.lock()?;
        inner.polling.state = state;
        if state == DaemonPollingState::Polling {
            inner.polling.resumes += 1;
        }
        Ok(())
    }

    /// Returns when the usage limit of the aeon in `terminal` ends, or `None` when it shows none at `now_epoch_secs`.
    /// A limit recorded for another terminal belongs to an aeon that is gone.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn aeon_limit(&self, terminal: &str, now_epoch_secs: u64) -> Result<Option<u64>> {
        let inner = self.lock()?;
        let limit = inner.aeon_limit.as_ref().filter(|limit| limit.terminal == terminal);
        Ok(limit.map(|limit| limit.until).filter(|until| *until > now_epoch_secs))
    }

    /// Keeps `reported` as the current limits of `harness`. A limit that the report leaves out stays, because a Claude
    /// archon reports fewer limits than a terminal. A reading older than the stored one is dropped, because an idle
    /// session sends its last one again whenever its status line is drawn.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn set_allowance(&self, harness: &str, reported: Vec<AllowanceLimit>) -> Result<()> {
        let mut inner = self.lock()?;
        let limits = inner.allowances.entry(harness.to_owned()).or_default();
        for limit in reported {
            match limits.iter_mut().find(|stored| (stored.window, &stored.group) == (limit.window, &limit.group)) {
                Some(stored) if limit.is_older_than(stored) => {}
                Some(stored) => *stored = limit,
                None => limits.push(limit),
            }
        }
        Ok(())
    }

    /// Returns the limits that `harness` last reported, without the ones that have reset by `now_epoch_secs`. No
    /// dispatch decision may read them, because any agent can report limits.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn allowance(&self, harness: &str, now_epoch_secs: u64) -> Result<Vec<AllowanceLimit>> {
        let inner = self.lock()?;
        let limits = inner.allowances.get(harness).into_iter().flatten();
        Ok(limits.filter(|limit| !limit.has_reset(now_epoch_secs)).cloned().collect())
    }

    /// Asks for a pass as soon as the loop can start one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn request_pass(&self) -> Result<()> {
        self.lock()?.pass_requested = true;
        Ok(())
    }

    /// Returns whether a requested pass has yet to start.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn pass_requested(&self) -> Result<bool> {
        Ok(self.lock()?.pass_requested)
    }

    /// Marks the requested pass, if any, as started.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn start_requested_pass(&self) -> Result<()> {
        self.lock()?.pass_requested = false;
        Ok(())
    }
}

impl SwarmRuntimeState for InMemorySwarmState {
    fn load_agent_activity(&self) -> Result<Vec<ActivityMark>> {
        let mut marks = self.lock()?.activity.clone();
        marks.sort_by(|a, b| a.terminal.cmp(&b.terminal));
        Ok(marks)
    }

    fn save_agent_activity(&self, marks: &[ActivityMark]) -> Result<()> {
        self.lock()?.activity = marks.to_vec();
        Ok(())
    }

    fn replace_held_messages(&self, repo: &RepoId, held: &[HeldMessage], at_epoch_secs: u64) -> Result<()> {
        self.lock()?.mailbox.replace(repo, held, at_epoch_secs);
        Ok(())
    }

    fn held_messages(&self, repo: &RepoId) -> Result<Vec<(HeldMessage, u64)>> {
        Ok(self.lock()?.mailbox.for_repo(repo))
    }

    fn is_harness_in_cooldown(&self, harness: &str, now_epoch_secs: u64) -> Result<bool> {
        Ok(self.lock()?.harness_cooldowns.get(harness).is_some_and(|until| *until > now_epoch_secs))
    }

    fn set_harness_cooldown(&self, harness: &str, until_epoch_secs: u64) -> Result<()> {
        let mut inner = self.lock()?;
        let end = inner.harness_cooldowns.entry(harness.to_owned()).or_default();
        *end = until_epoch_secs.max(*end);
        Ok(())
    }

    fn is_model_in_cooldown(&self, harness: &str, model: &str, now_epoch_secs: u64) -> Result<bool> {
        Ok(self
            .lock()?
            .model_cooldowns
            .get(&(harness.to_owned(), model.to_owned()))
            .is_some_and(|until| *until > now_epoch_secs))
    }

    fn set_model_cooldown(&self, harness: &str, model: &str, until_epoch_secs: u64) -> Result<()> {
        self.lock()?.model_cooldowns.insert((harness.to_owned(), model.to_owned()), until_epoch_secs);
        Ok(())
    }

    fn cooldowns(&self, now_epoch_secs: u64) -> Result<Vec<Cooldown>> {
        let inner = self.lock()?;
        let harnesses = inner.harness_cooldowns.iter().map(|(harness, until)| Cooldown {
            harness: harness.clone(),
            model: None,
            until: *until,
        });
        let models = inner.model_cooldowns.iter().map(|((harness, model), until)| Cooldown {
            harness: harness.clone(),
            model: Some(model.clone()),
            until: *until,
        });
        Ok(harnesses.chain(models).filter(|cooldown| cooldown.until > now_epoch_secs).collect())
    }

    fn set_aeon_limit(&self, terminal: &str, until_epoch_secs: u64) -> Result<()> {
        self.lock()?.aeon_limit = Some(AeonLimit { terminal: terminal.to_owned(), until: until_epoch_secs });
        Ok(())
    }

    fn launch_stop(&self, now_epoch_secs: u64) -> Result<Option<u64>> {
        Ok(self.lock()?.launch_stop.filter(|until| *until > now_epoch_secs))
    }

    fn set_launch_stop(&self, until_epoch_secs: Option<u64>) -> Result<()> {
        self.lock()?.launch_stop = until_epoch_secs;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use egregore_contracts::usage::{AllowanceLimit, LimitWindow};
    use egregore_contracts::{ActivityMark, Cooldown, DaemonPollingState, HeldMessage, RepoId, SwarmRuntimeState};

    use super::{InMemorySwarmState, PollingMark};

    #[test]
    fn running_cooldowns_list_harnesses_before_models_and_leave_out_ended_ones() {
        // Setup
        let state = InMemorySwarmState::new();
        state.set_harness_cooldown("pi", 300).expect("pi");
        state.set_harness_cooldown("claude", 200).expect("claude");
        state.set_model_cooldown("claude", "fable", 250).expect("fable");
        let cooldown = |harness: &str, model: Option<&str>, until| Cooldown {
            harness: harness.to_owned(),
            model: model.map(str::to_owned),
            until,
        };

        // Execute
        let before = state.cooldowns(199).expect("before");
        let at_the_end = state.cooldowns(200).expect("at the end");

        // Assert
        let (pi, fable) = (cooldown("pi", None, 300), cooldown("claude", Some("fable"), 250));
        assert_eq!(before, [cooldown("claude", None, 200), pi.clone(), fable.clone()]);
        assert_eq!(at_the_end, [pi, fable]);
    }

    #[test]
    fn an_allowance_leaves_out_a_limit_that_has_reset_and_keeps_one_without_a_reset_time() {
        // Setup
        let state = InMemorySwarmState::new();
        let limit = |window, resets_at| AllowanceLimit { window, group: None, used_percent: 40, resets_at };
        let (hours, week) = (limit(LimitWindow::FiveHour, Some(200)), limit(LimitWindow::Week, None));
        state.set_allowance("claude", vec![hours.clone(), week.clone()]).expect("set");

        // Execute
        let [before, at_the_reset] = [199, 200].map(|now| state.allowance("claude", now).expect("read"));
        let other = state.allowance("pi", 199).expect("read");

        // Assert
        assert_eq!(before, [hours, week.clone()]);
        assert_eq!(at_the_reset, [week]);
        assert_eq!(other, []);
    }

    #[test]
    fn a_report_replaces_only_older_readings_of_the_limits_it_has() {
        // Setup
        let limit = |window, used_percent, resets_at| AllowanceLimit { window, group: None, used_percent, resets_at };
        let hours = |used_percent, resets_at| limit(LimitWindow::FiveHour, used_percent, Some(resets_at));
        let spend = limit(LimitWindow::Spend, 95, None);
        let after = |report: AllowanceLimit| {
            let state = InMemorySwarmState::new();
            state.set_allowance("claude", vec![hours(50, 200), spend.clone()]).expect("set");
            state.set_allowance("claude", vec![report]).expect("set");
            state.allowance("claude", 0).expect("read")
        };

        // Execute
        let [used_more, idle, next_period, last_period] =
            [hours(85, 200), hours(20, 200), hours(3, 300), hours(90, 100)].map(after);

        // Assert
        assert_eq!(used_more, [hours(85, 200), spend.clone()]);
        assert_eq!(idle, [hours(50, 200), spend.clone()]);
        assert_eq!(next_period, [hours(3, 300), spend.clone()]);
        assert_eq!(last_period, [hours(50, 200), spend]);
    }

    #[test]
    fn a_harness_cooldown_keeps_its_later_end() {
        // Setup
        let state = InMemorySwarmState::new();

        // Execute
        let ends = [200, 100, 300].map(|until| {
            state.set_harness_cooldown("claude", until).expect("set");
            state.cooldowns(0).expect("read")[0].until
        });

        // Assert
        assert_eq!(ends, [200, 200, 300]);
    }

    #[test]
    fn the_aeons_limit_holds_for_its_own_terminal_until_it_ends() {
        // Setup
        let state = InMemorySwarmState::new();
        state.set_aeon_limit("t-aeon", 200).expect("limit");

        // Execute
        let limits = [("t-aeon", 199), ("t-aeon", 200), ("t-other", 199)]
            .map(|(terminal, now)| state.aeon_limit(terminal, now).expect("read"));

        // Assert
        assert_eq!(limits, [Some(200), None, None]);
    }

    #[test]
    fn a_recorded_launch_stop_reads_as_none_once_it_ends_or_is_cleared() {
        // Setup
        let state = InMemorySwarmState::new();
        state.set_launch_stop(Some(200)).expect("record");

        // Execute
        let (running, ended) = (state.launch_stop(199).expect("running"), state.launch_stop(200).expect("ended"));
        state.set_launch_stop(None).expect("clear");
        let cleared = state.launch_stop(199).expect("cleared");

        // Assert
        assert_eq!((running, ended, cleared), (Some(200), None, None));
    }

    #[test]
    fn a_resume_while_already_polling_changes_the_polling_mark() {
        // Setup
        let state = InMemorySwarmState::new();

        // Execute
        let marks = [DaemonPollingState::Polling, DaemonPollingState::Paused].map(|set| {
            state.set_polling_state(set).expect("set");
            state.polling_mark().expect("mark")
        });

        // Assert
        assert_eq!(marks[0], PollingMark { state: DaemonPollingState::Polling, resumes: 1 });
        assert_eq!(marks[1], PollingMark { state: DaemonPollingState::Paused, resumes: 1 });
    }

    #[test]
    fn tracks_activity_cooldowns_polling_and_held_messages_in_memory() {
        // Setup
        let state = InMemorySwarmState::new();
        let mark = ActivityMark {
            terminal: "t1".to_owned(),
            state: "working".to_owned(),
            status_message: Some("Running".to_owned()),
            foreground: None,
            since: 10,
        };
        let held = HeldMessage { terminal: "t2".to_owned(), about: "CI".to_owned(), reason: "full".to_owned() };
        let repo = RepoId::parse("acme/app").expect("repo");

        // Execute
        state.save_agent_activity(std::slice::from_ref(&mark)).expect("save activity");
        state.set_harness_cooldown("claude", 200).expect("harness cooldown");
        state.set_model_cooldown("pi", "local", 300).expect("model cooldown");
        state.replace_held_messages(&repo, std::slice::from_ref(&held), 50).expect("hold");
        state.set_polling_state(DaemonPollingState::Paused).expect("pause");

        // Assert
        assert_eq!(state.load_agent_activity().expect("load"), [mark]);
        assert!(state.is_harness_in_cooldown("claude", 150).expect("cooling"));
        assert!(!state.is_harness_in_cooldown("claude", 250).expect("expired"));
        assert!(state.is_model_in_cooldown("pi", "local", 250).expect("cooling"));
        assert_eq!(state.held_messages(&repo).expect("held"), [(held, 50)]);
        assert_eq!(state.polling_state().expect("polling"), DaemonPollingState::Paused);
    }
}

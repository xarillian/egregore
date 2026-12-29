use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use egregore_contracts::{
    AeonLaunchSpec, AgentLaunchSpec, HarnessLauncher, LaunchOutcome, LogRecord, NamedTab, StructuredLog,
    TerminalActivity, TerminalInfo,
};
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{DaemonPollingState, LedgerStore as _};
use egregore_swarm_runtime::agent_slice::{Agent, StoppedProcesses};
use egregore_test_support::temp_socket_dir;

use super::MemoryStopWatcher;
use crate::live_machine::Live;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A launcher whose terminals a test sets, and which keeps each message it was asked to send.
#[derive(Default)]
struct FakeTerminals {
    terminals: Vec<TerminalInfo>,
    sent: Mutex<Vec<(String, String)>>,
    /// The address whose terminal takes no message.
    refused: Mutex<Option<String>>,
}

impl FakeTerminals {
    fn holding(terminals: &[(&str, &str)]) -> Self {
        let terminals = terminals
            .iter()
            .map(|(name, state)| TerminalInfo {
                address: format!("address of {name}"),
                name: Some((*name).to_owned()),
                cwd: PathBuf::new(),
                status_state: (*state).to_owned(),
                labels: BTreeMap::new(),
                activity: TerminalActivity::default(),
            })
            .collect();
        Self { terminals, ..Self::default() }
    }

    /// Returns the address of each message sent, and forgets the messages.
    fn heard(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *locked(&self.sent))
    }
}

impl HarnessLauncher for FakeTerminals {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        Ok(self.terminals.clone())
    }

    fn launch(&self, _: &AgentLaunchSpec) -> Result<LaunchOutcome> {
        Err(Error::Config("this fake launches nothing".to_owned()))
    }

    fn launch_aeon(&self, _: &AeonLaunchSpec) -> Result<LaunchOutcome> {
        Err(Error::Config("this fake launches nothing".to_owned()))
    }

    fn send(&self, address: &str, text: &str) -> Result<()> {
        if locked(&self.refused).as_deref() == Some(address) {
            return Err(Error::Config(format!("{address} holds an unsent draft")));
        }
        locked(&self.sent).push((address.to_owned(), text.to_owned()));
        Ok(())
    }

    fn kill_and_remove(&self, _: &str) -> Result<()> {
        Ok(())
    }

    fn finished_at(&self, _: &str) -> Result<Option<u64>> {
        Ok(None)
    }

    fn name_pending_tabs(&self, _: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
        Ok(Vec::new())
    }
}

#[derive(Default)]
struct Lines(RefCell<Vec<String>>);

impl StructuredLog for Lines {
    fn emit(&self, record: &LogRecord) -> egregore_contracts::Result<()> {
        self.0.borrow_mut().push(format!("{} {}", record.verb, record.text));
        Ok(())
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        epoch_secs.to_string()
    }

    fn path(&self) -> Option<&Path> {
        None
    }
}

/// A database of its own and a machine with one archon, `smith`.
struct Daemon {
    dir: PathBuf,
    config: Live<DaemonConfig>,
    log: Lines,
}

impl Daemon {
    fn new() -> Self {
        let dir = temp_socket_dir("memory-stops");
        fs::create_dir_all(&dir).expect("scratch");
        let config = Live::new(DaemonConfig::parse("[archons.smith]\n").expect("machine config"));
        Self { dir, config, log: Lines::default() }
    }

    fn watcher<'a>(&'a self, launcher: &'a FakeTerminals) -> MemoryStopWatcher<'a, FakeTerminals, Lines> {
        MemoryStopWatcher::open(&self.dir.join("egregore.db"), launcher, &self.config, &self.log).expect("watcher")
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.dir));
    }
}

fn stopped(agent: Agent<'_>, count: u64) -> StoppedProcesses {
    StoppedProcesses { unit: format!("{}1a.scope", agent.unit_prefix()), count }
}

/// Returns how many processes each message names, with the address it went to.
fn told(launcher: &FakeTerminals) -> Vec<(String, String)> {
    launcher
        .heard()
        .into_iter()
        .map(|(address, message)| {
            let count = message.split_whitespace().nth(3).unwrap_or_default().to_owned();
            (address, count)
        })
        .collect()
}

fn message(name: &str, count: &str) -> (String, String) {
    (format!("address of {name}"), count.to_owned())
}

#[test]
fn a_working_servitor_is_told_each_stopped_process_once_even_after_a_restart() {
    // Setup
    let daemon = Daemon::new();
    let launcher = FakeTerminals::holding(&[("ldthmrgp", "working"), ("other", "working")]);
    let scope = |count| [stopped(Agent::Terminal("ldthmrgp"), count)];

    // Execute
    let watcher = daemon.watcher(&launcher);
    watcher.round(&scope(2), 1).expect("round");
    watcher.round(&scope(2), 2).expect("round");
    let first = told(&launcher);
    daemon.watcher(&launcher).round(&scope(2), 3).expect("round");
    let restarted = told(&launcher);
    daemon.watcher(&launcher).round(&scope(5), 4).expect("round");
    let risen = told(&launcher);

    // Assert
    assert_eq!(first, [message("ldthmrgp", "2")]);
    assert_eq!(restarted, []);
    assert_eq!(risen, [message("ldthmrgp", "3")]);
    let logged = daemon.log.0.borrow();
    assert_eq!(logged.len(), 2, "{logged:?}");
    assert!(logged[0].starts_with("memory-stop Told ldthmrgp that the system stopped 2 "), "{logged:?}");
}

#[test]
fn an_idle_servitor_hears_once_it_works_again_and_the_aeon_hears_while_idle() {
    // Setup
    let daemon = Daemon::new();
    let resting = FakeTerminals::holding(&[("ldthmrgp", "idle"), ("aeon", "idle")]);
    let working = FakeTerminals::holding(&[("ldthmrgp", "working")]);
    let scopes = [stopped(Agent::Terminal("ldthmrgp"), 1), stopped(Agent::Terminal("aeon"), 1)];

    // Execute
    daemon.watcher(&resting).round(&scopes, 1).expect("round");
    let while_resting = told(&resting);
    daemon.watcher(&working).round(&scopes[..1], 2).expect("round");

    // Assert
    assert_eq!(while_resting, [message("aeon", "1")]);
    assert_eq!(told(&working), [message("ldthmrgp", "1")]);
}

#[test]
fn a_message_that_was_not_delivered_is_sent_again_and_keeps_no_other_agent_waiting() {
    // Setup
    let daemon = Daemon::new();
    let launcher = FakeTerminals::holding(&[("first", "working"), ("second", "working")]);
    *locked(&launcher.refused) = Some("address of first".to_owned());
    let scopes = [stopped(Agent::Terminal("first"), 1), stopped(Agent::Terminal("second"), 1)];
    let watcher = daemon.watcher(&launcher);

    // Execute
    let refused = watcher.round(&scopes, 1);
    let while_refused = told(&launcher);
    *locked(&launcher.refused) = None;
    watcher.round(&scopes, 2).expect("round");

    // Assert
    assert!(refused.is_err());
    assert_eq!(while_refused, [message("second", "1")]);
    assert_eq!(told(&launcher), [message("first", "1")]);
}

#[test]
fn an_archon_gets_one_waking_mailbox_item_for_a_stop() {
    // Setup
    let daemon = Daemon::new();
    let launcher = FakeTerminals::default();
    let watcher = daemon.watcher(&launcher);
    let scopes = [stopped(Agent::Archon("smith"), 1)];

    // Execute
    watcher.round(&scopes, 1).expect("round");
    watcher.round(&scopes, 2).expect("round");

    // Assert
    let items = watcher.store.list_pending_items("smith").expect("mailbox");
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].priority, egregore_swarm_core::MailboxPriority::Waking);
    assert!(items[0].body.contains("because memory ran out"), "{}", items[0].body);
    assert_eq!(told(&launcher), []);
}

#[test]
fn a_paused_daemon_tells_no_one_until_polling_resumes() {
    // Setup
    let daemon = Daemon::new();
    let launcher = FakeTerminals::holding(&[("ldthmrgp", "working"), ("aeon", "idle")]);
    let watcher = daemon.watcher(&launcher);
    let scopes = [
        stopped(Agent::Terminal("ldthmrgp"), 1),
        stopped(Agent::Terminal("aeon"), 1),
        stopped(Agent::Archon("smith"), 1),
    ];
    watcher.ledger.set_daemon_polling_state(DaemonPollingState::Paused, 1).expect("pause");

    // Execute
    watcher.round(&scopes, 2).expect("round");
    let while_paused = (told(&launcher), watcher.store.list_pending_items("smith").expect("mailbox").len());
    watcher.ledger.set_daemon_polling_state(DaemonPollingState::Polling, 3).expect("resume");
    watcher.round(&scopes, 4).expect("round");

    // Assert
    assert_eq!(while_paused, (Vec::new(), 0));
    assert_eq!(told(&launcher), [message("ldthmrgp", "1"), message("aeon", "1")]);
    assert_eq!(watcher.store.list_pending_items("smith").expect("mailbox").len(), 1);
}

#[test]
fn a_round_that_keeps_failing_is_logged_once() {
    // Setup
    let daemon = Daemon::new();
    let launcher = FakeTerminals::default();
    let rounds = Cell::new(0);

    // Execute
    daemon.watcher(&launcher).watch(
        || Err(Error::Config("systemctl failed".to_owned())),
        |_| rounds.set(rounds.get() + 1),
        || rounds.get() < 4,
        || 1,
    );

    // Assert
    assert_eq!(
        *daemon.log.0.borrow(),
        ["fault tell agents about stopped processes fault: Configuration error: systemctl failed"]
    );
}

#[test]
fn no_servitor_hears_of_stopped_processes_while_polling_is_paused_or_stopped() {
    // Setup
    let daemon = Daemon::new();
    let launcher = FakeTerminals::holding(&[("ldthmrgp", "working")]);
    let ledger = SqliteLedger::open(&daemon.dir.join("egregore.db")).expect("ledger");
    let watcher = daemon.watcher(&launcher);

    // Execute
    let heard = [DaemonPollingState::Paused, DaemonPollingState::Stopped].map(|state| {
        ledger.set_daemon_polling_state(state, 1).expect("state");
        watcher.round(&[stopped(Agent::Terminal("ldthmrgp"), 2)], 2).expect("round");
        told(&launcher)
    });

    // Assert
    assert_eq!(heard, [Vec::new(), Vec::new()]);
}

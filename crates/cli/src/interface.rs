//! Connects the daemon to its interface: the log that feeds it, the feed that snapshots what waits, and the operator
//! that carries out what the maintainer asks for.
//!
//! The interface reads and answers through the same `egregore` commands the Herdr panes used, so it shows exactly
//! what the ledger holds and records answers the way `egregore decision answer` and `egregore spec review` do.

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::sync::mpsc::Sender;
use std::time::Duration;

use egregore_domain::daemon::DaemonConfig;
use egregore_domain::daemon_log::DaemonEvent;
use egregore_domain::demiurge::InterfaceMode;
use egregore_domain::demiurge::is_demiurge_terminal;
use egregore_domain::error::Result;
use egregore_domain::ports::{DaemonLog, HarnessLauncher as _, LedgerStore as _, PaneManager as _};
use egregore_interface::{
    Agents, Awaiting, Command, Interface, LogLine, ModeChoice, Operator, Queue, QueuedCount, Settings, Snapshot,
    Update, Verdict,
};
use egregore_ledger::SqliteLedger;
use egregore_runtime::daemon_log::DaemonLogWriter;
use egregore_runtime::herdr::HerdrAdapter;
use egregore_runtime::shutdown::ShutdownSignal;

use crate::credentials::hold_secrets;
use crate::wiring::{now_epoch_secs, open_ledger};

/// How often the feed snapshots what waits on the maintainer.
const FEED_EVERY: Duration = Duration::from_secs(2);

/// Where the daemon shows its startup and its log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Face {
    /// Plain lines in the terminal, as `egregore daemon run` prints them.
    Console,
    /// The full-screen interface, with the demiurge beside it.
    Interface,
}

/// Reports each startup step: in the interface and `daemon.log`, or only its warnings on the console.
#[derive(Debug)]
pub(crate) enum Steps<'a> {
    Console,
    Interface(Box<Interface>, &'a InterfaceLog),
}

impl<'a> Steps<'a> {
    /// Takes over the terminal for the interface, or leaves the console as it is.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the interface cannot take the terminal.
    pub(crate) fn open(log: &'a FaceLog, daemon_cfg: &DaemonConfig) -> Result<Self> {
        let FaceLog::Interface(log) = log else {
            return Ok(Self::Console);
        };
        let mode = match daemon_cfg.demiurge.as_ref().map(|demiurge| demiurge.interface_mode).unwrap_or_default() {
            InterfaceMode::Auto => ModeChoice::Auto,
            InterfaceMode::Day => ModeChoice::Day,
            InterfaceMode::Night => ModeChoice::Night,
        };
        Ok(Self::Interface(Box::new(Interface::enter(&Settings { mode })?), log))
    }

    pub(crate) fn begin(&mut self, label: &str, doing: &str) -> Result<()> {
        match self {
            Self::Console => Ok(()),
            Self::Interface(ui, _) => Ok(ui.begin_step(label, doing)?),
        }
    }

    /// Shows startup step `label` as finished, and records it in `daemon.log`.
    pub(crate) fn finish(&mut self, label: &str, text: &str) -> Result<()> {
        match self {
            Self::Console => Ok(()),
            Self::Interface(ui, log) => {
                log.write_down(&DaemonEvent::StartupStep { step: label, outcome: text })?;
                Ok(ui.finish_step(label, text)?)
            }
        }
    }

    /// Shows a startup warning: on its own line in the interface and in `daemon.log`, or on stderr.
    pub(crate) fn warn(&mut self, text: &str) -> Result<()> {
        match self {
            Self::Console => Ok(writeln!(io::stderr().lock(), "warning: {text}")?),
            Self::Interface(ui, log) => {
                log.write_down(&DaemonEvent::StartupWarning { warning: text })?;
                Ok(ui.warn("warning", text)?)
            }
        }
    }

    pub(crate) fn name_demiurge(&mut self, terminal: &str) {
        if let Self::Interface(ui, _) = self {
            ui.name_demiurge(terminal);
        }
    }

    /// Reads the secrets. The interface hands the terminal back meanwhile, since a password manager may ask on it.
    pub(crate) fn read_secrets(&mut self) -> Result<Vec<String>> {
        match self {
            Self::Console => hold_secrets(),
            Self::Interface(ui, _) => ui.suspended(
                "egregore is reading its secrets. If a password manager asks, answer it here.",
                hold_secrets,
            )?,
        }
    }

    /// Returns the interface once startup is over, for the thread that runs it.
    pub(crate) fn into_interface(self) -> Option<Box<Interface>> {
        match self {
            Self::Console => None,
            Self::Interface(ui, _) => Some(ui),
        }
    }
}

/// The daemon log on the console, or in the interface.
#[derive(Debug)]
pub(crate) enum FaceLog {
    Console(DaemonLogWriter<io::Stdout>),
    Interface(InterfaceLog),
}

impl FaceLog {
    /// Opens `daemon.log` for `face`. The interface's lines go through `lines`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the log's directory cannot be created.
    pub(crate) fn open(face: Face, lines: Sender<Update>) -> Result<Self> {
        let path = egregore_runtime::daemon_log::default_path()?;
        Ok(match face {
            Face::Console => Self::Console(DaemonLogWriter::stdout(path)?),
            Face::Interface => Self::Interface(InterfaceLog::new(path, lines)?),
        })
    }

    /// Returns the log the daemon loop and the operator record to.
    pub(crate) fn inner(&self) -> &dyn DaemonLog {
        match self {
            Self::Console(log) => log,
            Self::Interface(log) => log,
        }
    }
}

impl DaemonLog for FaceLog {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        self.inner().record(event)
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        self.inner().local_time(epoch_secs)
    }

    fn path(&self) -> Option<&Path> {
        self.inner().path()
    }
}

/// The daemon loop's error stream: stderr on the console, or warnings in the interface's log.
#[derive(Debug)]
pub(crate) enum LoopErrors {
    Console(io::Stderr),
    Interface(Box<InterfaceErrors>),
}

impl Write for LoopErrors {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Self::Console(out) => out.write(bytes),
            Self::Interface(out) => out.write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Console(out) => out.flush(),
            Self::Interface(out) => out.flush(),
        }
    }
}

/// The daemon log while the interface runs: each event goes to `daemon.log` and, as a line, to the interface.
#[derive(Debug)]
pub(crate) struct InterfaceLog {
    file: DaemonLogWriter<io::Sink>,
    lines: Sender<Update>,
    queued: QueuedCount,
}

impl InterfaceLog {
    /// Opens `daemon.log` at `path` and sends each event's line through `lines`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the log's directory cannot be created.
    pub(crate) fn new(path: PathBuf, lines: Sender<Update>) -> Result<Self> {
        Ok(Self { file: DaemonLogWriter::new(io::sink(), path)?, lines, queued: QueuedCount::default() })
    }

    /// Writes `event` to `daemon.log` alone, for a line the interface already shows another way.
    fn write_down(&self, event: &DaemonEvent<'_>) -> Result<()> {
        self.file.record(event)
    }

    fn send(&self, update: Update) {
        // The interface has stopped when nothing receives, and the line is in daemon.log either way.
        drop(self.lines.send(update));
    }
}

impl DaemonLog for InterfaceLog {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        self.file.record(event)?;
        let sentences = event.sentences(&|secs| self.file.local_time(secs));
        let time = self.file.local_time(now_epoch_secs());
        self.send(Update::Log(LogLine::of_event(event, &sentences, &time)));
        if let DaemonEvent::PassFinished { next_pass_at, .. } | DaemonEvent::PassFailed { next_pass_at, .. } = event {
            self.send(Update::NextPass(next_pass_at.map(|secs| self.file.local_time(secs))));
        }
        if let Some(queued) = self.queued.observe(event) {
            self.send(queued);
        }
        Ok(())
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        self.file.local_time(epoch_secs)
    }

    fn path(&self) -> Option<&Path> {
        self.file.path()
    }
}

/// The daemon loop's error stream while the interface runs: each line it writes becomes a warning in the log.
#[derive(Debug)]
pub(crate) struct InterfaceErrors {
    lines: Sender<Update>,
    clock: DaemonLogWriter<io::Sink>,
    pending: Vec<u8>,
}

impl InterfaceErrors {
    pub(crate) fn new(lines: Sender<Update>) -> Self {
        Self { lines, clock: DaemonLogWriter::console_only(io::sink()), pending: Vec::new() }
    }
}

impl Write for InterfaceErrors {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(bytes);
        while let Some(end) = self.pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=end).collect();
            let text = String::from_utf8_lossy(&line).trim().to_owned();
            if !text.is_empty() {
                let time = self.clock.local_time(now_epoch_secs());
                drop(self.lines.send(Update::Log(LogLine::warning("daemon", &text, &time))));
            }
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Where the feed and the operator find the `egregore` commands and the files those commands read.
#[derive(Debug, Clone)]
pub(crate) struct Paths {
    pub(crate) egregore: PathBuf,
    pub(crate) config: Option<PathBuf>,
    pub(crate) ledger: Option<PathBuf>,
}

impl Paths {
    /// Runs `egregore` with `args`, plus `--ledger` when the daemon was given one, and returns what it printed.
    fn run(&self, args: &[&str], config: Takes) -> std::result::Result<String, String> {
        // Flags go before a `--`, after which every word is the answer's text.
        let split = args.iter().position(|arg| *arg == "--").unwrap_or(args.len());
        let (command, text) = args.split_at(split);
        let mut process = Process::new(&self.egregore);
        process.args(command).stdin(Stdio::null());
        if config == Takes::Config
            && let Some(path) = &self.config
        {
            process.arg("--config").arg(path);
        }
        if let Some(path) = &self.ledger {
            process.arg("--ledger").arg(path);
        }
        process.args(text);
        let output = process.output().map_err(|err| format!("egregore {} did not start: {err}", args.join(" ")))?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        let said = String::from_utf8_lossy(&output.stderr);
        Err(said.trim().lines().last().unwrap_or("egregore failed without a message").to_owned())
    }
}

/// Whether an `egregore` command takes `--config`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Takes {
    Config,
    LedgerOnly,
}

/// Sends a snapshot of what waits, the agents, and the polling state every two seconds until a stop is requested.
pub(crate) fn feed(paths: &Paths, updates: &Sender<Update>, shutdown: &ShutdownSignal) {
    let clock = DaemonLogWriter::console_only(io::sink());
    let herdr = HerdrAdapter::default();
    let mut last_failure = None;
    while !shutdown.requested() {
        match snapshot(paths, &herdr, &clock) {
            Ok(snapshot) => {
                last_failure = None;
                drop(updates.send(Update::Snapshot(snapshot)));
            }
            Err(failure) if last_failure.as_ref() != Some(&failure) => {
                let time = clock.local_time(now_epoch_secs());
                drop(updates.send(Update::Log(LogLine::warning("feed", &failure, &time))));
                last_failure = Some(failure);
            }
            Err(_) => {}
        }
        shutdown.sleep(FEED_EVERY);
    }
}

fn snapshot(
    paths: &Paths,
    herdr: &HerdrAdapter,
    clock: &DaemonLogWriter<io::Sink>,
) -> std::result::Result<Snapshot, String> {
    let decisions = paths.run(&["decision", "list", "--format", "json"], Takes::LedgerOnly)?;
    let specs = paths.run(&["spec", "pending", "--format", "json"], Takes::Config)?;
    let queue = Queue::from_json(&decisions, &specs)?;
    let terminals = herdr.list_terminals().map_err(|err| err.to_string())?;
    let ledger = open_ledger(paths.ledger.as_deref()).map_err(|err| err.to_string())?;
    let polling = ledger.daemon_polling_state().map_err(|err| err.to_string())?;
    let now = now_epoch_secs();
    Ok(Snapshot { queue, agents: Agents::count(&terminals), polling, now, time: clock.local_time(now) })
}

/// Carries out the maintainer's commands from the interface.
pub(crate) struct CliOperator<'a> {
    paths: Paths,
    /// Where an item that begins waiting is recorded.
    log: &'a dyn DaemonLog,
    ledger: SqliteLedger,
    herdr: HerdrAdapter,
    /// Each project's repository and checkout, where `egregore spec review` runs.
    projects: Vec<(String, PathBuf)>,
}

impl<'a> CliOperator<'a> {
    /// Opens the operator's own ledger connection, since the daemon loop's stays on its thread.
    ///
    /// # Errors
    ///
    /// Returns ledger errors.
    pub(crate) fn new(paths: Paths, daemon_cfg: &DaemonConfig, log: &'a dyn DaemonLog) -> Result<Self> {
        let ledger = open_ledger(paths.ledger.as_deref())?;
        let projects = daemon_cfg.projects.iter().map(|project| (project.repo.clone(), project.path.clone())).collect();
        Ok(Self { paths, log, ledger, herdr: HerdrAdapter::default(), projects })
    }

    fn checkout(&self, repo: &str) -> std::result::Result<&Path, String> {
        self.projects
            .iter()
            .find(|(slug, _)| slug == repo)
            .map(|(_, path)| path.as_path())
            .ok_or_else(|| format!("{repo} is not among the configured projects"))
    }

    fn focus_demiurge(&self) -> std::result::Result<(), String> {
        let terminals = self.herdr.list_terminals().map_err(|err| err.to_string())?;
        let demiurge =
            terminals.iter().find(|terminal| is_demiurge_terminal(terminal)).ok_or("no demiurge is running")?;
        self.herdr.focus_terminal(&demiurge.address).map_err(|err| err.to_string())
    }

    fn approve_spec(&self, repo: &str, issue: &str) -> std::result::Result<(), String> {
        let checkout = self.checkout(repo)?.display().to_string();
        self.paths.run(&["spec", "review", issue, "--approve", "--repo-path", &checkout], Takes::LedgerOnly).map(drop)
    }

    /// Copies the spec, opens the copy in `$EDITOR`, and approves the saved copy as the revision.
    fn revise_spec(&self, repo: &str, issue: &str, spec_file: Option<&str>) -> std::result::Result<(), String> {
        let spec_file =
            spec_file.ok_or("this spec is in the issue's description: revise it there, or approve it with y")?;
        let checkout = self.checkout(repo)?;
        let original = checkout.join(spec_file);
        let draft = env::temp_dir().join(format!("egregore-spec-{}.md", issue.trim_start_matches('#')));
        fs::copy(&original, &draft).map_err(|err| format!("could not copy {}: {err}", original.display()))?;
        let editor = env::var("EDITOR").ok().filter(|editor| !editor.is_empty()).unwrap_or_else(|| "vi".to_owned());
        let edited =
            Process::new(&editor).arg(&draft).status().map_err(|err| format!("{editor} did not start: {err}"))?;
        if !edited.success() {
            return Err(format!("{editor} exited without saving, so the spec still waits"));
        }
        let (draft, checkout) = (draft.display().to_string(), checkout.display().to_string());
        self.paths
            .run(&["spec", "review", issue, "--revise", &draft, "--repo-path", &checkout], Takes::LedgerOnly)
            .map(drop)
    }
}

impl Operator for CliOperator<'_> {
    fn awaiting(&self, item: &Awaiting) -> std::result::Result<(), String> {
        let event =
            DaemonEvent::AwaitingMaintainer { ask: item.ask, repo: &item.repo, issue: &item.issue, title: &item.title };
        self.log.record(&event).map_err(|err| format!("daemon.log did not take a line: {err}"))
    }

    fn perform(&self, command: &Command) -> std::result::Result<(), String> {
        match command {
            Command::SetPolling(state) => {
                self.ledger.set_daemon_polling_state(*state, now_epoch_secs()).map_err(|err| err.to_string())
            }
            Command::FocusDemiurge => self.focus_demiurge(),
            Command::Answer { id, text } => {
                self.paths.run(&["decision", "answer", &id.to_string(), "--", text], Takes::LedgerOnly).map(drop)
            }
            Command::Judge { id, verdict } => {
                let verdict = match verdict {
                    Verdict::Approve => "approve",
                    Verdict::Refuse => "refuse",
                };
                self.paths
                    .run(&["decision", "answer", &id.to_string(), "--verdict", verdict], Takes::LedgerOnly)
                    .map(drop)
            }
            Command::ApproveSpec { repo, issue } => self.approve_spec(repo, issue),
            Command::ReviseSpec { repo, issue, spec_file } => self.revise_spec(repo, issue, spec_file.as_deref()),
            Command::Stop => Ok(()),
        }
    }
}

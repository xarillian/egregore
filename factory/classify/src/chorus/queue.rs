//! Machine-wide line for local decision models, so one model process runs at a time across every egregore process.
//!
//! Each caller takes a numbered ticket file in one directory and holds an exclusive lock on it until it is done. A
//! caller waits on the lock of the ticket just ahead of its own, so callers run in the order they asked. The operating
//! system drops the lock of a caller that dies, so a dead caller's ticket never holds up the line.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use egregore_contracts::xdg_path;
use egregore_factory_rules::error::{Error, Result};

/// Guards numbering, so two callers never take the same ticket.
const NUMBERING_LOCK: &str = ".numbering";
/// Holds a new ticket while its owner locks it, so no caller sees a ticket its owner does not hold yet.
const UNLOCKED_TICKET: &str = ".unlocked";
const TICKET_EXTENSION: &str = "ticket";

/// Directory of tickets shared by every caller of a local decision model on this machine.
#[derive(Debug, Clone)]
pub struct DecisionQueue {
    dir: PathBuf,
}

/// A caller's turn at the front of the line. Dropping it lets the next caller run.
#[derive(Debug)]
pub(crate) struct Turn {
    ticket: PathBuf,
    _lock: File,
}

impl DecisionQueue {
    /// Returns the queue whose tickets live in `dir`, created on first use.
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Returns this machine's queue in `$XDG_STATE_HOME/egregore/decision-queue`, or
    /// `~/.local/state/egregore/decision-queue` when `XDG_STATE_HOME` is unset.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `XDG_STATE_HOME` and `HOME` are both unset.
    pub fn for_machine() -> Result<Self> {
        xdg_path("XDG_STATE_HOME", &[".local", "state"], "decision-queue", "the decision model queue").map(Self::at)
    }

    /// Waits until every caller that asked before this one is done, then returns this caller's turn.
    pub(crate) fn wait_turn(&self) -> Result<Turn> {
        self.line_up().map_err(|err| {
            Error::Classifier(format!("could not wait for the local decision model in {}: {err}", self.dir.display()))
        })
    }

    fn line_up(&self) -> io::Result<Turn> {
        let (number, turn) = self.take_ticket()?;
        while let Some((_, ahead)) = self.tickets()?.into_iter().rfind(|(other, _)| *other < number) {
            wait_out(&ahead)?;
        }
        Ok(turn)
    }

    fn take_ticket(&self) -> io::Result<(u64, Turn)> {
        fs::create_dir_all(&self.dir)?;
        let numbering =
            OpenOptions::new().create(true).truncate(false).write(true).open(self.dir.join(NUMBERING_LOCK))?;
        numbering.lock()?;
        let number = self.tickets()?.last().map_or(0, |(last, _)| last + 1);
        let unlocked = self.dir.join(UNLOCKED_TICKET);
        let lock = File::create(&unlocked)?;
        lock.lock()?;
        let ticket = self.dir.join(format!("{number:020}.{TICKET_EXTENSION}"));
        fs::rename(&unlocked, &ticket)?;
        Ok((number, Turn { ticket, _lock: lock }))
    }

    /// Lists the tickets in the line, lowest number first.
    fn tickets(&self) -> io::Result<Vec<(u64, PathBuf)>> {
        let mut tickets = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|extension| extension == TICKET_EXTENSION)
                && let Some(number) = path.file_stem().and_then(|stem| stem.to_str()?.parse().ok())
            {
                tickets.push((number, path));
            }
        }
        tickets.sort_unstable();
        Ok(tickets)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        // A ticket left behind is harmless because its lock drops with this turn, so the next caller clears it.
        drop(fs::remove_file(&self.ticket));
    }
}

/// Blocks until the caller holding `ticket` is done, and clears the ticket when that caller died without clearing it.
fn wait_out(ticket: &Path) -> io::Result<()> {
    let held = match File::open(ticket) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    held.lock()?;
    match fs::remove_file(ticket) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        Ok(()) | Err(_) => Ok(()),
    }
}

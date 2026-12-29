//! Asks the operator, on the daemon's terminal, whether egregore may start a password manager.

use std::io::{self, IsTerminal as _, Write as _};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use egregore_config::secrets::PasswordManager;
use egregore_contracts::error::{Error, Result};

use crate::shutdown::ShutdownSignal;

/// How often a wait for the operator's answer checks whether egregore was asked to stop.
const STOP_CHECK: Duration = Duration::from_millis(100);

/// Where to ask the operator before a password manager starts.
#[derive(Debug, Clone)]
pub enum Terminal {
    /// The process's stdin, until the signal asks for a stop. Counts as [`Terminal::Absent`] unless both stdin and
    /// stderr, which shows the question, are terminals.
    Stdin(ShutdownSignal),
    /// No terminal, so nobody can answer.
    Absent,
    /// The line the operator types, for tests. Empty for end of input.
    #[cfg(test)]
    Scripted(&'static str),
}

/// What the operator answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Answer {
    Unlock,
    Skip,
}

impl Answer {
    fn from_line(line: &str) -> Self {
        if line.trim().eq_ignore_ascii_case("y") { Self::Unlock } else { Self::Skip }
    }
}

impl Terminal {
    /// Prints `question` about `manager` to stderr and waits for one line. A requested stop counts as a skip. Returns an
    /// error when there is no terminal.
    pub(super) fn ask(&self, manager: PasswordManager, question: &str) -> Result<Answer> {
        match self {
            Self::Stdin(shutdown) if io::stdin().is_terminal() && io::stderr().is_terminal() => {
                ask_on_stdin(question, shutdown)
            }
            Self::Stdin(_) | Self::Absent => {
                Err(Error::Config(format!("there is no terminal to ask on whether to unlock {manager}")))
            }
            #[cfg(test)]
            Self::Scripted(line) => Ok(Answer::from_line(line)),
        }
    }
}

fn ask_on_stdin(question: &str, shutdown: &ShutdownSignal) -> Result<Answer> {
    if shutdown.requested() {
        return Ok(Answer::Skip);
    }
    let mut out = io::stderr();
    write!(out, "{question} ")?;
    out.flush()?;
    let (sender, typed) = mpsc::channel();
    // `ShutdownSignal` catches SIGINT, so Ctrl-C does not end a read of stdin. Read on a thread that a stop can leave
    // behind, blocked, until the process exits.
    thread::Builder::new().name("egregore-answer".to_owned()).spawn(move || {
        let mut line = String::new();
        let read = io::stdin().read_line(&mut line);
        drop(sender.send(read.map(|_bytes| line)));
    })?;
    loop {
        match typed.recv_timeout(STOP_CHECK) {
            Ok(line) => return Ok(Answer::from_line(&line?)),
            Err(RecvTimeoutError::Timeout) if !shutdown.requested() => {}
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                writeln!(out)?;
                return Ok(Answer::Skip);
            }
        }
    }
}

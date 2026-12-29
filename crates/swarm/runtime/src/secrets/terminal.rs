//! Asks the operator, on the daemon's terminal, whether egregore may start a password manager.

use std::io::{self, IsTerminal as _, Write as _};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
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
    match typed_line(&typed, shutdown)? {
        Some(line) => Ok(Answer::from_line(&line)),
        None => {
            writeln!(out)?;
            Ok(Answer::Skip)
        }
    }
}

/// Waits for the line that `typed` carries. Returns `None` once `shutdown` asks for a stop.
fn typed_line(typed: &Receiver<io::Result<String>>, shutdown: &ShutdownSignal) -> io::Result<Option<String>> {
    loop {
        match typed.recv_timeout(STOP_CHECK) {
            Ok(line) => return line.map(Some),
            Err(RecvTimeoutError::Timeout) if !shutdown.requested() => {}
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, IsTerminal as _};
    use std::sync::mpsc;
    use std::thread;

    use egregore_config::secrets::PasswordManager;

    use super::{STOP_CHECK, Terminal, typed_line};
    use crate::shutdown::ShutdownSignal;

    #[test]
    fn a_stop_ends_the_wait_for_an_answer_that_nobody_types() {
        // Setup
        let (_sender, typed) = mpsc::channel();
        let shutdown = ShutdownSignal::detached();
        let stopper = shutdown.clone();
        let stop = thread::spawn(move || {
            thread::sleep(STOP_CHECK);
            stopper.request();
        });

        // Execute
        let line = typed_line(&typed, &shutdown).expect("waits");

        // Assert
        stop.join().expect("stopper");
        assert_eq!(line, None);
    }

    #[test]
    fn an_answer_typed_after_several_stop_checks_is_still_read() {
        // Setup
        let (sender, typed) = mpsc::channel();
        let operator = thread::spawn(move || {
            thread::sleep(STOP_CHECK * 3);
            sender.send(Ok("y\n".to_owned()))
        });

        // Execute
        let line = typed_line(&typed, &ShutdownSignal::detached()).expect("waits");

        // Assert
        operator.join().expect("operator").expect("the wait still listens");
        assert_eq!(line.as_deref(), Some("y\n"));
    }

    #[test]
    fn stdin_is_asked_only_when_the_operator_can_see_the_question_and_answer_it() {
        // Setup
        let shutdown = ShutdownSignal::detached();
        // Stop first, so that a test run from a terminal does not wait for an answer.
        shutdown.request();

        // Execute
        let answer = Terminal::Stdin(shutdown).ask(PasswordManager::Bitwarden, "Unlock Bitwarden?");

        // Assert
        assert_eq!(answer.is_ok(), io::stdin().is_terminal() && io::stderr().is_terminal(), "{answer:?}");
    }
}

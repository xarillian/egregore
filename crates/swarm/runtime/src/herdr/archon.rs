//! Keeps each archon's session in a Herdr terminal of its own: finds the terminal by its label, starts it, and sends text
//! to it without taking the operator's unfinished draft along.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use egregore_contracts::error::{Error, Result};
use egregore_contracts::fingerprint::fnv1a_64;
use egregore_contracts::{
    ARCHON_HARNESS_LABEL, ARCHON_LABEL, ARCHON_LAUNCH_LABEL, MODEL_LABEL, UsageLimit, is_busy_status,
};

use super::{
    BoardSockets, HcTerminalDetail, HerdrAdapter, HerdrPlace, classify_failure, combined_output, hc_run_failed,
    label_model_and_place,
};

/// Most characters in a name that Herdr takes.
const MAX_TERMINAL_NAME: usize = 32;

/// How often [`HerdrAdapter::send_while`] looks whether Herdr has typed the text.
const SEND_CHECK: Duration = Duration::from_millis(100);

/// The terminal that an archon's session runs in, or ran in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchonTerminal {
    pub address: String,
    /// The state that the harness last reported, or empty before it reports one.
    pub state: String,
    pub message: Option<String>,
    /// Since when the terminal is in `state` (Unix epoch seconds).
    pub state_since: Option<u64>,
    /// The turns that have ended in the terminal.
    pub turns: u64,
    /// When the program in the terminal ended (Unix epoch seconds), or `None` while it runs.
    pub finished_at: Option<u64>,
    labels: BTreeMap<String, String>,
}

impl ArchonTerminal {
    fn from_detail(detail: HcTerminalDetail) -> Self {
        Self {
            state: detail.state().to_owned(),
            message: detail.msg().map(str::to_owned),
            state_since: detail.status_ms.or(detail.created_ms).map(|ms| ms / 1000),
            turns: detail.turn,
            finished_at: detail.finished_ms.map(|ms| ms / 1000),
            address: detail.address,
            labels: detail.labels,
        }
    }

    #[must_use]
    pub const fn is_live(&self) -> bool {
        self.finished_at.is_none()
    }

    /// Returns whether the harness runs a turn or waits for an answer.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        is_busy_status(&self.state)
    }

    /// Returns whether the harness reported that it is ready for a message, which it has not yet while it starts.
    #[must_use]
    pub fn is_at_rest(&self) -> bool {
        !self.is_busy() && !self.state.is_empty()
    }

    /// Returns the harness in the terminal, or `None` when the terminal does not say.
    #[must_use]
    pub fn harness(&self) -> Option<&str> {
        self.labels.get(ARCHON_HARNESS_LABEL).map(String::as_str)
    }

    /// Returns the model the harness started with, or `None` for the harness's own default.
    #[must_use]
    pub fn model(&self) -> Option<&str> {
        self.labels.get(MODEL_LABEL).map(String::as_str)
    }

    /// Returns whether the terminal was started as [`ArchonStart::launch`] says.
    #[must_use]
    pub fn was_started_as(&self, launch: &str) -> bool {
        self.labels.get(ARCHON_LAUNCH_LABEL).is_some_and(|started| started == launch)
    }
}

/// How to start an archon's terminal.
#[derive(Debug, Clone, Copy)]
pub struct ArchonStart<'a> {
    pub archon: &'a str,
    pub harness: &'a str,
    pub model: &'a str,
    pub cwd: &'a Path,
    /// Names everything about the start that stays the same from one wake to the next. A terminal with another value has to
    /// be started again before it takes a wake.
    pub launch: &'a str,
    pub command: &'a [String],
}

/// What became of a text that [`HerdrAdapter::send_while`] sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sent {
    Delivered,
    /// Herdr was still waiting for the operator to finish a draft, and typed nothing.
    StillWaiting,
}

impl HerdrAdapter {
    /// Returns the terminal of `archon`: the live one, or else the last one that finished and is not removed yet.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when `hc` fails, or [`Error::Io`] when it cannot start.
    pub fn archon_terminal(&self, archon: &str) -> Result<Option<ArchonTerminal>> {
        let listed = self.list(&["--all", "--label", &format!("{ARCHON_LABEL}={archon}")])?;
        let live = listed.iter().find(|terminal| terminal.is_live());
        let Some(terminal) = live.or_else(|| listed.last()) else {
            return Ok(None);
        };
        match self.read_terminal_detail(&terminal.address) {
            Ok(detail) => Ok(Some(ArchonTerminal::from_detail(detail))),
            Err(Error::TerminalGone(_)) => Ok(None),
            Err(failure) => Err(failure),
        }
    }

    /// Returns the terminal that `archon` has open.
    ///
    /// # Errors
    ///
    /// Fails as [`Self::archon_terminal`] does.
    pub fn live_archon_terminal(&self, archon: &str) -> Result<Option<ArchonTerminal>> {
        Ok(self.archon_terminal(archon)?.filter(ArchonTerminal::is_live))
    }

    /// Returns the usage limit that the harness in `terminal` shows while it rests.
    #[must_use]
    pub fn archon_usage_limit(&self, terminal: &ArchonTerminal) -> Option<UsageLimit> {
        let rested_at = terminal.state_since.filter(|_| terminal.is_live() && terminal.is_at_rest())?;
        self.usage_limit_since(&terminal.address, rested_at)
    }

    /// Starts an archon's terminal in the Herdr space of the daemon, and returns its address. The archon's `divining` socket
    /// is bound first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the socket cannot be bound or `hc run` fails, or [`Error::Io`] when `hc` cannot start.
    pub fn start_archon(&self, start: &ArchonStart<'_>) -> Result<String> {
        if let Some(BoardSockets(mint)) = &self.board_sockets {
            drop(mint(start.archon)?);
        }
        let name = terminal_name(start.archon);
        let place = self.resolve_herdr_space().map(|space| HerdrPlace::new(space, &name)).transpose()?;
        let mut cmd = self.hc_run(&name, start.cwd);
        for (key, value) in [
            (ARCHON_LABEL, start.archon),
            (ARCHON_HARNESS_LABEL, start.harness),
            (ARCHON_LAUNCH_LABEL, start.launch),
            ("egregore.title", start.archon),
        ] {
            cmd.args(["--label", &format!("{key}={value}")]);
        }
        label_model_and_place(&mut cmd, start.model, place.as_ref());
        let output = cmd.arg("--").args(start.command).output()?;
        if !output.status.success() {
            return Err(hc_run_failed(start.archon, &combined_output(&output)));
        }
        let address = self.read_terminal_detail(&name)?.address;
        // A later pass names a tab that the window does not list yet.
        drop(self.name_tab(place.as_ref(), start.archon));
        Ok(address)
    }

    /// Types `text` into terminal `address` and presses Enter. Herdr first waits while the operator writes a draft there, for
    /// as long as `keep_waiting` returns true.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TerminalGone`] when the terminal has finished, [`Error::Config`] when `hc` refuses, or [`Error::Io`]
    /// when it cannot start.
    pub fn send_while(&self, address: &str, text: &str, keep_waiting: impl Fn() -> bool) -> Result<Sent> {
        let mut sending = Command::new(&self.hc_bin)
            .args(["send", address, text])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        while sending.try_wait()?.is_none() {
            if !keep_waiting() {
                // Herdr types nothing once its client is gone. A client that ended just before still counts below.
                sending.kill()?;
                return Ok(if sending.wait()?.success() { Sent::Delivered } else { Sent::StillWaiting });
            }
            thread::sleep(SEND_CHECK);
        }
        let output = sending.wait_with_output()?;
        if output.status.success() {
            return Ok(Sent::Delivered);
        }
        Err(classify_failure("send", address, output.status.code(), &output.stderr))
    }
}

/// Returns the name that Herdr shows for the terminal of `archon`. A name that is too long for Herdr keeps its end, which
/// tells the archons of one project apart, and gets a hash of the whole name.
fn terminal_name(archon: &str) -> String {
    if archon.len() <= MAX_TERMINAL_NAME {
        return archon.to_owned();
    }
    let suffix = format!("{:06x}", fnv1a_64(archon.as_bytes()) & 0xff_ffff);
    let kept: Vec<char> = archon.chars().rev().take(MAX_TERMINAL_NAME - suffix.len() - 1).collect();
    format!("{}-{suffix}", kept.into_iter().rev().collect::<String>())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use egregore_contracts::error::Error;

    use super::{ArchonStart, Sent, terminal_name};
    use crate::herdr::{BoardSockets, HerdrAdapter};

    /// Returns an adapter whose `hc` is `script`, in a new directory called `test`.
    fn adapter(test: &str, script: &str) -> (HerdrAdapter, PathBuf) {
        let dir = std::env::temp_dir().join(format!("eg-herdr-archon-{test}-{}", std::process::id()));
        let hc = dir.join("hc");
        egregore_test_support::write_executable(&hc, &format!("#!/bin/sh\ncd '{}'\n{script}\n", dir.display()))
            .expect("fake hc");
        (HerdrAdapter::with_bin(hc.display().to_string(), Duration::ZERO, Duration::ZERO), dir)
    }

    #[test]
    fn the_live_terminal_with_the_archons_label_is_the_archons_and_without_one_the_last_that_finished() {
        // Setup
        let script = r#"
case "$1 $5" in
    "ls egregore.archon=herald") echo '{"terminals":[{"address":"t1","cwd":"/","state":"finished"},{"address":"t2","cwd":"/","state":"live"},{"address":"t3","cwd":"/","state":"finished"}]}' ;;
    "ls egregore.archon=scribe") echo '{"terminals":[{"address":"t1","cwd":"/","state":"finished"},{"address":"t3","cwd":"/","state":"finished"}]}' ;;
    "ls egregore.archon=smith") echo '{"terminals":[{"address":"t4","cwd":"/","state":"live"}]}' ;;
    "ls "*) echo '{"terminals":[]}' ;;
    *) case "$3" in
        t2) echo '{"address":"t2","status_ms":7999,"turn":4,"status":{"state":"done"},"labels":{"egregore.archon-harness":"pi","egregore.archon-launch":"a1"}}' ;;
        t4) echo '{"address":"t4","status":{"state":"working"}}' ;;
        *) echo "{\"address\":\"$3\",\"finished_ms\":9000}" ;;
    esac ;;
esac"#;
        let (hc, dir) = adapter("find", script);

        // Execute
        let [live, finished, working, none] =
            ["herald", "scribe", "smith", "nobody"].map(|name| hc.archon_terminal(name).expect("terminal"));

        // Assert
        let live = live.expect("live");
        assert_eq!((live.address.as_str(), live.turns, live.state_since), ("t2", 4, Some(7)));
        assert!(live.is_live() && live.is_at_rest() && live.was_started_as("a1") && !live.was_started_as("b2"));
        assert_eq!((live.harness(), live.model()), (Some("pi"), None));
        assert_eq!(finished.map(|gone| (gone.address, gone.finished_at)), Some(("t3".to_owned(), Some(9))));
        assert!(working.is_some_and(|terminal| terminal.is_busy() && !terminal.is_at_rest()));
        assert_eq!(none, None);
        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn an_archon_starts_outside_the_daemon_with_its_labels_once_its_socket_is_bound() {
        // Setup
        let (hc, dir) = adapter(
            "start",
            r#"[ "$1" = get ] && { echo '{"address":"t9"}'; exit; }
[ -e bound ] && printf '%s\n' "$@" > started"#,
        );
        let bound = dir.join("bound");
        let hc = hc.with_board_sockets(BoardSockets::new(move |archon| {
            fs::write(&bound, archon)?;
            Ok(bound.clone())
        }));
        let command = ["bwrap".to_owned(), "claude".to_owned(), "a wake\nof two lines".to_owned()];

        // Execute
        let address = hc
            .start_archon(&ArchonStart {
                archon: "herald",
                harness: "claude",
                model: "opus",
                cwd: Path::new("/work"),
                launch: "a1",
                command: &command,
            })
            .expect("start");

        // Assert
        let started = fs::read_to_string(dir.join("started")).expect("arguments");
        assert_eq!(address, "t9");
        assert!(started.starts_with("run\n--bg\n--no-parent\n--name\nherald\n--cwd\n/work\n"), "{started}");
        for label in ["archon=herald", "archon-harness=claude", "archon-launch=a1", "title=herald", "model=opus"] {
            assert!(started.contains(&format!("--label\negregore.{label}\n")), "{label}: {started}");
        }
        assert!(started.ends_with("--\nbwrap\nclaude\na wake\nof two lines\n"), "{started}");
        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn a_text_behind_a_draft_is_given_up_when_the_caller_stops_waiting() {
        // Setup
        let script = r#"case "$2" in ready) ;; gone) echo finished >&2; exit 11 ;; *) exec sleep 60 ;; esac"#;
        let (hc, dir) = adapter("send", script);
        let started = Instant::now();
        let briefly = || started.elapsed() < Duration::from_millis(300);

        // Execute
        let ready = hc.send_while("ready", "wake", || true);
        let gone = hc.send_while("gone", "wake", || true);
        let drafted = hc.send_while("drafted", "wake", briefly);

        // Assert
        assert_eq!(ready.expect("ready"), Sent::Delivered);
        assert!(matches!(gone, Err(Error::TerminalGone(_))), "{gone:?}");
        assert_eq!(drafted.expect("drafted"), Sent::StillWaiting);
        assert!(started.elapsed() < Duration::from_secs(30));
        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn archons_whose_long_names_end_alike_get_terminal_names_of_their_own_that_herdr_takes() {
        // Setup
        let end = "keeps_the_release_notes_of_every_project";
        let names = [format!("billing-{end}"), format!("website-{end}"), "herald".to_owned(), "a".repeat(32)];

        // Execute
        let [billing, website, herald, longest] = names.map(|name| terminal_name(&name));

        // Assert
        assert_ne!(billing, website);
        assert_eq!((billing.len(), website.len()), (32, 32));
        assert!(billing.starts_with("se_notes_of_every_project-"), "{billing}");
        assert_eq!((herald.as_str(), longest), ("herald", "a".repeat(32)));
    }
}

//! egregore's window: opens it, starts the daemon in it, and ties the daemon to its lifetime.

use std::io::{self, BufRead as _, BufReader, ErrorKind, Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use egregore_contracts::window::{WINDOW_ENV, window_program, window_socket};
use egregore_factory_rules::error::{Error, Result};
use egregore_swarm_runtime::shutdown::ShutdownSignal;
use serde::Deserialize;

/// How long a window may take to open and answer. A first start on macOS also copies the app bundle.
const OPENING: Duration = Duration::from_secs(60);
const OPENING_STEP: Duration = Duration::from_millis(200);
/// How long an open window may take to accept a daemon's connection.
const ACCEPTING: Duration = Duration::from_secs(5);

/// What Herdr and egregore's window set in a terminal, which a window started from that terminal must not inherit.
const TERMINAL_ENV: [&str; 4] = ["HC_TERMINAL_ID", "HC_TERMINAL_SOCKET", "HC_SCOPE", WINDOW_ENV];

/// The daemon's connection to the window that started it, which stays open as long as that window.
pub(crate) struct WindowLink {
    stream: BufReader<UnixStream>,
}

impl WindowLink {
    /// Connects to the window that started this process.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] outside egregore's window and when that window has closed, because the daemon never
    /// runs without one, and an I/O error when the window does not accept the connection.
    pub(crate) fn open() -> Result<Self> {
        let link = window_socket().map_or(Ok(None), |socket| Self::connect(&socket))?;
        link.ok_or_else(|| {
            Error::Config("the daemon runs only with egregore's window. Run `egregore` to open it".to_owned())
        })
    }

    fn connect(socket: &Path) -> Result<Option<Self>> {
        let mut stream = match UnixStream::connect(socket) {
            Ok(stream) => stream,
            Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        stream.write_all(b"{\"daemon\":true}\n")?;
        stream.set_read_timeout(Some(ACCEPTING))?;
        let mut reader = BufReader::new(stream);
        if reader.read_line(&mut String::new())? == 0 {
            return Ok(None);
        }
        reader.get_ref().set_read_timeout(None)?;
        Ok(Some(Self { stream: reader }))
    }

    /// Requests a stop through `shutdown` when the window closes, however it ends.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the watching thread cannot start.
    pub(crate) fn stop_with_window(mut self, shutdown: ShutdownSignal) -> io::Result<()> {
        thread::Builder::new().name("egregore-window".to_owned()).spawn(move || {
            while self.stream.read(&mut [0]).is_ok_and(|read| read > 0) {}
            shutdown.request();
        })?;
        Ok(())
    }
}

/// Checks whether this process can open a window: not over SSH, and on Linux only with a display.
pub(crate) fn has_desktop(lookup: impl Fn(&str) -> Option<String>) -> bool {
    let set = |name: &&str| lookup(name).is_some_and(|value| !value.is_empty());
    let over_ssh = ["SSH_CONNECTION", "SSH_TTY"].iter().any(set);
    let display = !cfg!(target_os = "linux") || ["DISPLAY", "WAYLAND_DISPLAY"].iter().any(set);
    display && !over_ssh
}

/// The installed `egregore-ui`, which opens the window and sends it commands.
pub(crate) struct Window {
    program: PathBuf,
}

impl Window {
    pub(crate) fn installed() -> Option<Self> {
        window_program().map(|program| Self { program })
    }

    /// Opens the window, or brings the open one to the front. The window outlives this process and its terminal.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when `egregore-ui` cannot start.
    fn raise(&self) -> Result<Child> {
        let mut command = Command::new(&self.program);
        for name in TERMINAL_ENV {
            command.env_remove(name);
        }
        Ok(command.process_group(0).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?)
    }

    /// Opens the window on its Home page, or raises the open one, and waits until it answers.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the window does not open within [`OPENING`].
    pub(crate) fn open(&self) -> Result<()> {
        let mut opening = self.raise()?;
        self.wait_for(&["status"], Some(&mut opening)).map(drop)
    }

    /// Has the open window run `argv`, the daemon, in a terminal in `folder` that no pane shows. Returns the address
    /// of that terminal.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the window refuses until [`OPENING`] passes.
    pub(crate) fn start_daemon(&self, argv: &[String], folder: &Path) -> Result<String> {
        let args = serde_json::json!({ "argv": argv, "folder": folder }).to_string();
        // The window refuses terminals until herdr-core has sent it the spaces.
        let output = self.wait_for(&["do", "daemon.start", &args], None)?;
        let started: Started = serde_json::from_slice(&output.stdout)
            .map_err(|err| Error::Config(format!("egregore's window did not name the daemon's terminal: {err}")))?;
        Ok(started.terminal)
    }

    /// Runs a window command against the window that is open now.
    fn run(&self, args: &[&str]) -> io::Result<Output> {
        Command::new(&self.program).args(args).env_remove(WINDOW_ENV).output()
    }

    /// Repeats a window command until the window carries it out, [`OPENING`] passes, or `opening` fails.
    fn wait_for(&self, args: &[&str], mut opening: Option<&mut Child>) -> Result<Output> {
        let deadline = Instant::now() + OPENING;
        loop {
            let output = self.run(args)?;
            if output.status.success() {
                return Ok(output);
            }
            let ended = opening.as_mut().map_or(Ok(None), |opening| opening.try_wait())?;
            if let Some(status) = ended.filter(|status| !status.success()) {
                return Err(Error::Config(format!("{} exited with {status}", self.program.display())));
            }
            if Instant::now() >= deadline {
                return Err(Error::Config(format!("egregore's window did not answer: {}", said(&output))));
            }
            thread::sleep(OPENING_STEP);
        }
    }
}

/// How the window answers `daemon.start`.
#[derive(Deserialize)]
struct Started {
    terminal: String,
}

fn said(output: &Output) -> String {
    let text = if output.stderr.is_empty() { &output.stdout } else { &output.stderr };
    String::from_utf8_lossy(text).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::*;

    fn socket(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("eg-link-{name}-{}.sock", std::process::id()))
    }

    /// Accepts one daemon as the window does, and returns the held connection.
    fn accept(listener: &UnixListener) -> UnixStream {
        let (stream, _) = listener.accept().expect("a daemon connects");
        let mut asked = String::new();
        BufReader::new(&stream).read_line(&mut asked).expect("a request");
        assert_eq!(asked, "{\"daemon\":true}\n");
        (&stream).write_all(b"{\"ok\":true}\n").expect("answer");
        stream
    }

    #[test]
    fn a_daemon_is_asked_to_stop_when_its_window_ends_and_not_before() {
        // Setup
        let path = socket("held");
        let listener = UnixListener::bind(&path).expect("bind");
        let window = thread::spawn(move || accept(&listener));
        let shutdown = ShutdownSignal::install().expect("signals");
        let link = WindowLink::connect(&path).expect("connect").expect("the window is open");
        let mut held = window.join().expect("the window accepts");

        // Execute
        held.write_all(b"\n").expect("the window can write");
        link.stop_with_window(shutdown.clone()).expect("watch");
        shutdown.sleep(Duration::from_millis(100));
        let while_open = shutdown.requested();
        drop(held);
        shutdown.sleep(Duration::from_secs(10));

        // Assert
        assert!(!while_open);
        assert!(shutdown.requested());
        drop(std::fs::remove_file(&path));
    }

    #[test]
    fn a_terminal_that_outlived_its_window_has_no_link() {
        // Setup
        let closed = socket("closed");
        drop(UnixListener::bind(&closed).expect("bind"));

        // Execute
        let refused = WindowLink::connect(&closed).expect("a closed window is no error");
        drop(std::fs::remove_file(&closed));
        let missing = WindowLink::connect(&closed).expect("a missing window is no error");

        // Assert
        assert!(refused.is_none() && missing.is_none());
    }

    #[test]
    fn an_ssh_session_has_no_desktop_even_with_a_display() {
        // Setup
        let local = |name: &str| (name == "DISPLAY").then(|| ":0".to_owned());
        let remote = |name: &str| ["DISPLAY", "SSH_CONNECTION"].contains(&name).then(|| "set".to_owned());

        // Execute / Assert
        assert!(has_desktop(local));
        assert!(!has_desktop(remote));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_without_a_display_has_no_desktop() {
        // Setup
        let wayland = |name: &str| (name == "WAYLAND_DISPLAY").then(|| "wayland-0".to_owned());

        // Execute / Assert
        assert!(has_desktop(wayland));
        assert!(!has_desktop(|_| None));
        assert!(!has_desktop(|_| Some(String::new())));
    }
}

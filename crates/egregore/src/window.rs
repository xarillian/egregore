//! egregore's window: opens it for a bare `egregore`, and ties a daemon that runs inside it to its lifetime.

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

/// A connection to the window this terminal runs in, which stays open as long as that window.
pub(crate) struct WindowLink {
    stream: BufReader<UnixStream>,
    can_unlock: bool,
}

/// How the window answers a daemon that connects.
#[derive(Deserialize)]
struct Accepted {
    /// Whether the window asks the operator to unlock a password manager. An earlier version does not.
    #[serde(default)]
    unlocks: bool,
}

impl WindowLink {
    /// Connects to the window that started this terminal. Returns `None` outside egregore's window, and in a terminal
    /// that outlived it.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the window is open but does not accept the connection.
    pub(crate) fn open() -> Result<Option<Self>> {
        window_socket().map_or(Ok(None), |socket| Self::connect(&socket))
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
        let mut answer = String::new();
        if reader.read_line(&mut answer)? == 0 {
            return Ok(None);
        }
        reader.get_ref().set_read_timeout(None)?;
        let can_unlock = serde_json::from_str::<Accepted>(&answer).is_ok_and(|accepted| accepted.unlocks);
        Ok(Some(Self { stream: reader, can_unlock }))
    }

    /// Returns whether the window can ask the operator to unlock a password manager.
    pub(crate) const fn can_unlock(&self) -> bool {
        self.can_unlock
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
    pub(crate) fn raise(&self) -> Result<Child> {
        let mut command = Command::new(&self.program);
        for name in TERMINAL_ENV {
            command.env_remove(name);
        }
        Ok(command.process_group(0).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?)
    }

    /// Opens or raises the window and runs `argv`, the daemon's interface, beside the running `aeon`, or in the
    /// window's space for `folder` when no pane shows one. A window that this call opens stays on its Home page.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the window does not open, or refuses the interface until [`OPENING`] passes.
    pub(crate) fn run_interface(&self, argv: &[String], folder: &Path, aeon: Option<&str>) -> Result<()> {
        let mut args = serde_json::json!({ "argv": argv, "folder": folder, "beside": aeon });
        if !self.run(&["status"])?.status.success() {
            args["focus"] = false.into();
        }
        let args = args.to_string();
        let mut opening = self.raise()?;
        let deadline = Instant::now() + OPENING;
        self.wait_for(&["status"], &mut opening, deadline)?;
        // The window refuses terminals until herdr-core has sent it the spaces.
        self.wait_for(&["do", "interface.start", &args], &mut opening, deadline)
    }

    /// Runs a window command against the window that is open now.
    fn run(&self, args: &[&str]) -> io::Result<Output> {
        Command::new(&self.program).args(args).env_remove(WINDOW_ENV).output()
    }

    /// Repeats a window command until the window carries it out, `deadline` passes, or `opening` fails.
    fn wait_for(&self, args: &[&str], opening: &mut Child, deadline: Instant) -> Result<()> {
        loop {
            let output = self.run(args)?;
            if output.status.success() {
                return Ok(());
            }
            if let Some(status) = opening.try_wait()?.filter(|status| !status.success()) {
                return Err(Error::Config(format!("{} exited with {status}", self.program.display())));
            }
            if Instant::now() >= deadline {
                return Err(Error::Config(format!("egregore's window did not answer: {}", said(&output))));
            }
            thread::sleep(OPENING_STEP);
        }
    }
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
    fn accept(listener: &UnixListener, answer: &str) -> UnixStream {
        let (stream, _) = listener.accept().expect("a daemon connects");
        let mut asked = String::new();
        BufReader::new(&stream).read_line(&mut asked).expect("a request");
        assert_eq!(asked, "{\"daemon\":true}\n");
        (&stream).write_all(answer.as_bytes()).expect("answer");
        stream
    }

    #[test]
    fn a_daemon_is_asked_to_stop_when_its_window_ends_and_not_before() {
        // Setup
        let path = socket("held");
        let listener = UnixListener::bind(&path).expect("bind");
        let window = thread::spawn(move || accept(&listener, "{\"ok\":true}\n"));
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
    fn only_a_window_that_says_so_can_unlock_a_password_manager() {
        for (answer, expected) in [("{\"ok\":true,\"unlocks\":true}\n", true), ("{\"ok\":true}\n", false)] {
            // Setup
            let path = socket("unlocks");
            let listener = UnixListener::bind(&path).expect("bind");
            let window = thread::spawn(move || accept(&listener, answer));

            // Execute
            let link = WindowLink::connect(&path).expect("connect").expect("the window is open");

            // Assert
            assert_eq!(link.can_unlock(), expected, "{answer}");
            drop(window.join().expect("the window accepts"));
            drop(std::fs::remove_file(&path));
        }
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

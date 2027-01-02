//! Starts, watches, and signals what the tests of a running daemon need around it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::ports::{DaemonPollingState, LedgerStore as _};
use egregore_test_support::http::{MockHttpServer, MockResponse};
use egregore_test_support::{temp_socket_dir, write_executable};

use crate::isolated;

/// How long a test waits for the daemon to do what it expects.
pub(crate) const PATIENCE: Duration = Duration::from_secs(20);

/// A daemon polling every second in a home of its own, with a fake `hc` that lists no terminals and counts how often it
/// was asked. Dropping it kills the daemon and removes the home.
pub(crate) struct Daemon {
    pub(crate) home: PathBuf,
    process: Option<Child>,
}

impl Daemon {
    pub(crate) fn new(name: &str) -> io::Result<Self> {
        let home = temp_socket_dir(name);
        fs::create_dir_all(home.join(".run"))?;
        let listed = home.join("ls.calls");
        let hc = format!(
            "#!/bin/sh\nif [ \"$1\" = ls ]; then echo ls >> '{}'; echo '{{\"terminals\":[]}}'; fi\n",
            listed.display()
        );
        write_executable(&home.join("bin/hc"), &hc)?;
        Ok(Self { home, process: None })
    }

    pub(crate) fn write(&self, config: &str) -> io::Result<()> {
        // Rename into place, so the daemon never reads half a file.
        let next = self.home.join("next.toml");
        fs::write(&next, config)?;
        fs::rename(next, self.config())
    }

    fn config(&self) -> PathBuf {
        self.home.join("config.toml")
    }

    /// Starts the daemon on `config` and waits until it lists terminals, which it does once its sockets answer.
    pub(crate) fn start(&mut self, config: &str) -> io::Result<()> {
        // An earlier start of this daemon left its own listings behind.
        let listed = self.listings();
        self.begin(config, &[])?;
        self.wait_for_listings(listed + 1)
    }

    /// Starts the daemon on `config` with `env` also set, and does not wait for it.
    pub(crate) fn begin(&mut self, config: &str, env: &[(&str, &Path)]) -> io::Result<()> {
        self.write(config)?;
        let process = isolated::daemon(&self.home)?
            .args(["--interval-secs", "1", "--config"])
            .arg(self.config())
            .arg("--ledger")
            .arg(self.database())
            .env("PATH", format!("{}:/usr/bin:/bin", self.home.join("bin").display()))
            .env("GITLAB_TOKEN", "dummy")
            .env("LINEAR_API_KEY", "lin_operator")
            .env_remove("LINEAR_CLIENT_ID")
            .env_remove("TYPESAFE_API_KEY")
            .env_remove("LINEAR_CLIENT_SECRET")
            .env_remove("FORGEJO_TOKEN")
            .env_remove("BW_SESSION")
            .envs(env.iter().copied())
            .current_dir(&self.home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        self.process = Some(process);
        Ok(())
    }

    /// Returns whether the daemon exited cleanly on its own.
    pub(crate) fn wait(&mut self) -> io::Result<bool> {
        let mut process = self.process.take().ok_or_else(|| io::Error::other("no daemon runs"))?;
        Ok(wait_for_exit(&mut process, PATIENCE)?.is_some_and(|status| status.success()))
    }

    /// Returns the path of the daemon's `divining.sock`.
    pub(crate) fn divining_socket(&self) -> PathBuf {
        self.home.join(".run/egregore/divining.sock")
    }

    /// Returns the path of the database the daemon opens.
    pub(crate) fn database(&self) -> PathBuf {
        self.home.join("ledger.db")
    }

    /// Returns how often the daemon listed terminals, which every pass does.
    pub(crate) fn listings(&self) -> usize {
        fs::read_to_string(self.home.join("ls.calls")).map_or(0, |calls| calls.lines().count())
    }

    pub(crate) fn wait_for_listings(&self, count: usize) -> io::Result<()> {
        let listed = wait_until(PATIENCE, || self.listings() >= count);
        listed.then_some(()).ok_or_else(|| io::Error::other(format!("the daemon listed no terminals {count} times")))
    }

    pub(crate) fn lines(&self, text: &str) -> usize {
        fs::read_to_string(self.home.join(".local/state/egregore/daemon.log"))
            .map_or(0, |log| log.lines().filter(|line| line.contains(text)).count())
    }

    pub(crate) fn wait_for_lines(&self, text: &str, count: usize) -> io::Result<()> {
        let appeared = wait_until(PATIENCE, || self.lines(text) >= count);
        appeared.then_some(()).ok_or_else(|| io::Error::other(format!("daemon.log has no {count} lines with `{text}`")))
    }

    /// Ends the daemon as `kill -9` does, with no chance to finish anything.
    pub(crate) fn kill(&mut self) -> io::Result<()> {
        let mut process = self.process.take().ok_or_else(|| io::Error::other("no daemon runs"))?;
        process.kill()?;
        process.wait()?;
        Ok(())
    }

    /// Asks the daemon to stop and returns whether it exited cleanly.
    pub(crate) fn terminate(&mut self) -> io::Result<bool> {
        let process = self.process.take().ok_or_else(|| io::Error::other("no daemon runs"))?;
        signal(&process, "TERM")?;
        self.process = Some(process);
        self.wait()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(mut process) = self.process.take() {
            drop(process.kill());
            drop(process.wait());
        }
        drop(fs::remove_dir_all(&self.home));
    }
}

/// Answers every request with a `/v1/models` listing that serves `qwen`, as a running Strata server does.
pub(crate) fn serving_strata() -> io::Result<MockHttpServer> {
    MockHttpServer::with_handler(|_| MockResponse::json(200, r#"{"data":[{"id":"qwen"}]}"#))
}

/// Polls `done` until it holds or `deadline` passes, and returns whether it holds.
pub(crate) fn wait_until(deadline: Duration, done: impl Fn() -> bool) -> bool {
    let until = Instant::now() + deadline;
    while !done() && Instant::now() < until {
        thread::sleep(Duration::from_millis(50));
    }
    done()
}

/// Returns how `child` exited, or kills it and returns `None` once `deadline` passes.
pub(crate) fn wait_for_exit(child: &mut Child, deadline: Duration) -> io::Result<Option<ExitStatus>> {
    let until = Instant::now() + deadline;
    while Instant::now() < until {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        thread::sleep(Duration::from_millis(50));
    }
    child.kill()?;
    child.wait()?;
    Ok(None)
}

/// Sends `daemon` the signal called `name`, such as `TERM`.
pub(crate) fn signal(daemon: &Child, name: &str) -> io::Result<()> {
    let sent = Command::new("kill").arg(format!("-{name}")).arg(daemon.id().to_string()).status()?;
    sent.success().then_some(()).ok_or_else(|| io::Error::other(format!("kill -{name} failed")))
}

/// Returns a command with the home `root`, a GitLab token, and the fake `hc` in `root/bin`.
pub(crate) fn with_gitlab(root: &Path) -> Command {
    let mut command = isolated::egregore(root);
    give_gitlab(&mut command, root);
    command
}

fn give_gitlab(command: &mut Command, root: &Path) {
    command
        .env("PATH", format!("{}:/usr/bin:/bin", root.join("bin").display()))
        .env("GITLAB_TOKEN", "token")
        .current_dir(root);
}

/// Starts a paused daemon on `root/config.toml` that keeps its records in `root/daemon.db`.
pub(crate) fn start_paused(root: &Path) -> io::Result<Child> {
    SqliteLedger::open(&root.join("daemon.db"))
        .and_then(|ledger| ledger.set_daemon_polling_state(DaemonPollingState::Paused, 0))
        .map_err(io::Error::other)?;
    let mut daemon = isolated::daemon(root)?;
    give_gitlab(&mut daemon, root);
    daemon
        .arg("--config")
        .arg(root.join("config.toml"))
        .arg("--ledger")
        .arg(root.join("daemon.db"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(root.join("daemon.err"))?)
        .spawn()
}

/// Waits until the daemon that [`start_paused`] started in `root` serves `socket`.
pub(crate) fn wait_for_socket(root: &Path, socket: &Path) -> io::Result<()> {
    let until = Instant::now() + Duration::from_secs(30);
    while !socket.exists() {
        if Instant::now() > until {
            let said = fs::read_to_string(root.join("daemon.err"))?;
            return Err(io::Error::other(format!("the daemon served no agent socket: {said}")));
        }
        thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

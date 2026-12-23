//! A running `egregore daemon run` applies edits to its machine config between passes, through everything the daemon
//! built from the config at startup.

mod isolated;

use std::fs;
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use egregore_test_support::{temp_socket_dir, write_executable};

const PATIENCE: Duration = Duration::from_secs(20);

/// A daemon polling every second in a home of its own, with a fake `hc` that lists no terminals. Dropping it kills the
/// daemon and removes the home.
struct Daemon {
    home: PathBuf,
    process: Option<Child>,
}

impl Daemon {
    fn new() -> io::Result<Self> {
        let home = temp_socket_dir("reload");
        fs::create_dir_all(home.join(".run"))?;
        write_executable(&home.join("bin/hc"), "#!/bin/sh\nif [ \"$1\" = ls ]; then echo '{\"terminals\":[]}'; fi\n")?;
        Ok(Self { home, process: None })
    }

    fn write(&self, config: &str) -> io::Result<()> {
        // Rename into place, so the daemon never reads half a file.
        let next = self.home.join("next.toml");
        fs::write(&next, config)?;
        fs::rename(next, self.config())
    }

    fn config(&self) -> PathBuf {
        self.home.join("config.toml")
    }

    /// Starts the daemon on `config` and waits for its first pass to end.
    fn start(&mut self, config: &str) -> io::Result<()> {
        self.write(config)?;
        let process = isolated::egregore(&self.home)
            .args(["daemon", "run", "--foreground", "--interval-secs", "1", "--config"])
            .arg(self.config())
            .arg("--ledger")
            .arg(self.home.join("ledger.db"))
            .env("PATH", format!("{}:/usr/bin:/bin", self.home.join("bin").display()))
            .env("GITLAB_TOKEN", "dummy")
            .env("LINEAR_API_KEY", "lin_operator")
            .env_remove("LINEAR_CLIENT_ID")
            .env_remove("LINEAR_CLIENT_SECRET")
            .current_dir(&self.home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        self.process = Some(process);
        self.wait_for_lines("Pass complete", 1)
    }

    fn lines(&self, text: &str) -> usize {
        fs::read_to_string(self.home.join(".local/state/egregore/daemon.log"))
            .map_or(0, |log| log.lines().filter(|line| line.contains(text)).count())
    }

    fn wait_for_lines(&self, text: &str, count: usize) -> io::Result<()> {
        let appeared = wait_until(|| self.lines(text) >= count);
        appeared.then_some(()).ok_or_else(|| io::Error::other(format!("daemon.log has no {count} lines with `{text}`")))
    }

    /// Asks the credential socket for `credential` and returns its one-line answer.
    fn ask(&self, credential: &str) -> io::Result<String> {
        let mut stream = UnixStream::connect(self.home.join(".run/egregore/broker.sock"))?;
        writeln!(stream, "{credential}")?;
        let mut answer = String::new();
        BufReader::new(stream).read_line(&mut answer)?;
        Ok(answer.trim_end().to_owned())
    }

    /// Asks the daemon to stop and returns whether it exited cleanly.
    fn terminate(&mut self) -> io::Result<bool> {
        let mut process = self.process.take().ok_or_else(|| io::Error::other("no daemon runs"))?;
        Command::new("kill").arg("-TERM").arg(process.id().to_string()).status()?;
        let until = Instant::now() + PATIENCE;
        while Instant::now() < until {
            if let Some(status) = process.try_wait()? {
                return Ok(status.success());
            }
            thread::sleep(Duration::from_millis(50));
        }
        process.kill()?;
        process.wait()?;
        Ok(false)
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

fn wait_until(done: impl Fn() -> bool) -> bool {
    let until = Instant::now() + PATIENCE;
    while !done() && Instant::now() < until {
        thread::sleep(Duration::from_millis(50));
    }
    done()
}

/// Answers every request with a `/v1/models` listing that serves `qwen`, as a running Strata server does.
fn serving_strata() -> io::Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let base_url = format!("http://{}", listener.local_addr()?);
    thread::spawn(move || {
        for mut stream in listener.incoming().filter_map(Result::ok) {
            let mut request = [0_u8; 4096];
            drop(stream.read(&mut request));
            let body = r#"{"data":[{"id":"qwen"}]}"#;
            drop(write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ));
        }
    });
    Ok(base_url)
}

fn write_gitlab_project(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path.join(".agents"))?;
    fs::write(
        path.join(".agents/egregore.toml"),
        "default_branch = \"main\"\n\n[forge]\nkind = \"gitlab\"\nhost = \"http://127.0.0.1:9\"\n\n\
         [tracker]\nkind = \"gitlab\"\n\n[pickup]\nunfiltered = true\n",
    )
}

#[test]
fn a_running_daemon_applies_an_edited_config_and_refuses_a_broken_one_once() -> io::Result<()> {
    // Setup
    let mut daemon = Daemon::new()?;
    let billing = daemon.home.join("billing");
    write_gitlab_project(&billing)?;
    daemon.start("")?;

    // Execute
    daemon.write(&format!("[projects.\"acme/billing\"]\npath = \"{}\"\n", billing.display()))?;
    daemon.wait_for_lines("Reloaded the machine config from ", 1)?;
    daemon.wait_for_lines("Pass started, polling acme/billing", 1)?;
    daemon.write("[projects\n")?;
    daemon.wait_for_lines("Kept the last valid machine config, because ", 1)?;
    let refused_after = daemon.lines("Pass started, polling acme/billing");
    daemon.wait_for_lines("Pass started, polling acme/billing", refused_after + 3)?;

    // Assert
    assert_eq!(daemon.lines("Reloaded the machine config from "), 1);
    assert_eq!(daemon.lines("Kept the last valid machine config, because "), 1);
    assert!(daemon.terminate()?, "SIGTERM ends the daemon cleanly");
    Ok(())
}

#[test]
fn the_credential_socket_answers_for_an_edited_identity() -> io::Result<()> {
    // Setup
    let mut daemon = Daemon::new()?;
    daemon.start("identity = \"operator\"\n")?;
    let as_operator = daemon.ask("linear")?;

    // Execute
    daemon.write("identity = \"servitor\"\n")?;
    daemon.wait_for_lines("Reloaded the machine config from ", 1)?;
    let as_servitor = daemon.ask("linear")?;

    // Assert
    assert_eq!(as_operator, "ok lin_operator");
    assert!(as_servitor.starts_with("err ") && as_servitor.contains("LINEAR_CLIENT_ID"), "{as_servitor}");
    Ok(())
}

#[test]
fn a_strata_server_whose_entry_left_the_config_is_stopped_as_the_daemon_stops() -> io::Result<()> {
    // Setup
    let mut daemon = Daemon::new()?;
    let stopped = daemon.home.join("stop.calls");
    let stop = daemon.home.join("bin/stop.sh");
    write_executable(&stop, &format!("#!/bin/sh\necho stop >> '{}'\n", stopped.display()))?;
    let marker = daemon.home.join(".local/state/egregore/strata/local%2Fqwen.started");
    fs::create_dir_all(marker.parent().ok_or_else(|| io::Error::other("no parent"))?)?;
    fs::write(&marker, "")?;
    daemon.start(&format!(
        "[strata.\"local/qwen\"]\nserve = [\"true\"]\nstop = [\"{}\"]\nbase_url = \"{}\"\n",
        stop.display(),
        serving_strata()?
    ))?;

    // Execute
    daemon.write("")?;
    daemon.wait_for_lines("Reloaded the machine config from ", 1)?;
    let ran_before_exit = stopped.exists();
    let exited = daemon.terminate()?;

    // Assert
    assert!(!ran_before_exit, "a server used moments ago keeps running");
    assert!(exited, "SIGTERM ends the daemon cleanly");
    assert_eq!(fs::read_to_string(&stopped)?, "stop\n");
    assert!(!marker.exists());
    Ok(())
}

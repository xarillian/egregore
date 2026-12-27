//! A running `egregore daemon run` applies edits to its machine config between passes, through everything the daemon
//! built from the config at startup.

use crate::isolated;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::Duration;

use crate::processes::{serving_strata, signal, wait_for_exit, wait_until};
use egregore_factory_rules::secrets::Credential;
use egregore_swarm_runtime::secrets::broker;
use egregore_test_support::{temp_socket_dir, write_executable};

const PATIENCE: Duration = Duration::from_secs(20);

/// A daemon polling every second in a home of its own, with a fake `hc` that lists no terminals and counts how often it
/// was asked. Dropping it kills the daemon and removes the home.
struct Daemon {
    home: PathBuf,
    process: Option<Child>,
}

impl Daemon {
    fn new() -> io::Result<Self> {
        let home = temp_socket_dir("reload");
        fs::create_dir_all(home.join(".run"))?;
        let listed = home.join("ls.calls");
        let hc = format!(
            "#!/bin/sh\nif [ \"$1\" = ls ]; then echo ls >> '{}'; echo '{{\"terminals\":[]}}'; fi\n",
            listed.display()
        );
        write_executable(&home.join("bin/hc"), &hc)?;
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

    /// Starts the daemon on `config` and waits until it lists terminals, which it does once its sockets answer.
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
        self.wait_for_listings(1)
    }

    /// Returns how often the daemon listed terminals, which every pass does.
    fn listings(&self) -> usize {
        fs::read_to_string(self.home.join("ls.calls")).map_or(0, |calls| calls.lines().count())
    }

    fn wait_for_listings(&self, count: usize) -> io::Result<()> {
        let listed = wait_until(PATIENCE, || self.listings() >= count);
        listed.then_some(()).ok_or_else(|| io::Error::other(format!("the daemon listed no terminals {count} times")))
    }

    fn lines(&self, text: &str) -> usize {
        fs::read_to_string(self.home.join(".local/state/egregore/daemon.log"))
            .map_or(0, |log| log.lines().filter(|line| line.contains(text)).count())
    }

    fn wait_for_lines(&self, text: &str, count: usize) -> io::Result<()> {
        let appeared = wait_until(PATIENCE, || self.lines(text) >= count);
        appeared.then_some(()).ok_or_else(|| io::Error::other(format!("daemon.log has no {count} lines with `{text}`")))
    }

    /// Asks the daemon to stop and returns whether it exited cleanly.
    fn terminate(&mut self) -> io::Result<bool> {
        let mut process = self.process.take().ok_or_else(|| io::Error::other("no daemon runs"))?;
        signal(&process, "TERM")?;
        Ok(wait_for_exit(&mut process, PATIENCE)?.is_some_and(|status| status.success()))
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
    daemon.wait_for_lines("[billing]", 1)?;
    daemon.write("[projects\n")?;
    daemon.wait_for_lines("Kept the last valid machine config, because ", 1)?;
    daemon.wait_for_listings(daemon.listings() + 3)?;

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
    let socket = daemon.home.join(".run/egregore/broker/broker.sock");
    daemon.start("identity = \"operator\"\n")?;
    let as_operator = broker::request(&socket, Credential::Linear);

    // Execute
    daemon.write("identity = \"servitor\"\n")?;
    daemon.wait_for_lines("Reloaded the machine config from ", 1)?;
    let as_servitor = broker::request(&socket, Credential::Linear);

    // Assert
    assert!(matches!(as_operator, Ok(Some(ref key)) if key == "lin_operator"), "{as_operator:?}");
    assert!(as_servitor.is_err_and(|err| err.to_string().contains("LINEAR_CLIENT_ID")));
    Ok(())
}

#[test]
fn a_strata_server_whose_entry_left_the_config_is_stopped_as_the_daemon_stops() -> io::Result<()> {
    // Setup
    let mut daemon = Daemon::new()?;
    let strata = serving_strata()?;
    let stopped = daemon.home.join("stop.calls");
    let stop = daemon.home.join("bin/stop.sh");
    write_executable(&stop, &format!("#!/bin/sh\necho stop >> '{}'\n", stopped.display()))?;
    let marker = daemon.home.join(".local/state/egregore/strata/local%2Fqwen.started");
    fs::create_dir_all(marker.parent().ok_or_else(|| io::Error::other("no parent"))?)?;
    fs::write(&marker, "")?;
    daemon.start(&format!(
        "[strata.\"local/qwen\"]\nserve = [\"true\"]\nstop = [\"{}\"]\nbase_url = \"{}\"\n",
        stop.display(),
        strata.base_url()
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

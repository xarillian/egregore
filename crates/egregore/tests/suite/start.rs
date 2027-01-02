//! Runs `egregore` and `egregore daemon run` against a fake `hc` and a stand-in window that starts the real daemon.

use crate::isolated;
use crate::support::window::{accept, open_window};
use std::fs;
use std::io;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use egregore_client::rpc_work;
use egregore_contracts::factory_capnp as fc;
use egregore_contracts::window::WINDOW_ENV;
use egregore_contracts::work::WorkIssue;
use egregore_ipc::rpc::connect_uds;
use egregore_test_support::{temp_socket_dir, write_executable};
use tokio::task::LocalSet;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// Fake `hc`: remembers each terminal `run` names and lists them as live and working, and records `run` and `attach`.
const FAKE_HC: &str = r#"#!/bin/sh
dir=$(dirname "$0")
cmd=$1
shift
case "$cmd" in
  ls)
    printf '{"terminals":['
    sep=
    for name in $(cat "$dir/names" 2>/dev/null); do
      printf '%s{"address":"t-%s","name":"%s","cwd":"/tmp","state":"live","status":"working"}' "$sep" "$name" "$name"
      sep=,
    done
    echo ']}' ;;
  get)
    ended=
    [ -f "$dir/daemon_ends" ] && ended='"finished_ms":1,'
    printf '{"address":"%s",%s"status":{"state":"working"},"labels":{}}\n' "$2" "$ended" ;;
  read) echo '{"text":"Error: the ledger is newer than this egregore\\n"}' ;;
  run)
    printf '%s\n' "$@" end-of-run >> "$dir/hc_runs"
    while [ $# -gt 0 ]; do
      [ "$1" = --name ] && echo "$2" >> "$dir/names"
      shift
    done ;;
esac
"#;

/// Fake `egregore-ui`: records each call. Without arguments it opens the window, and commands fail until it is open.
/// `daemon.start` runs the command it is given behind the socket that `EGREGORE_TEST_WINDOW` names, unless
/// `daemon_ends` exists.
const FAKE_WINDOW: &str = r#"#!/bin/sh
dir=$(dirname "$0")
echo "${HC_TERMINAL_ID:-outside} $*" >> "$dir/window_calls"
[ $# -eq 0 ] && { touch "$dir/window_open"; exit 0; }
[ -f "$dir/window_open" ] || { echo "egregore-ui: no egregore window" >&2; exit 2; }
if [ "$2" = daemon.start ]; then
  if [ ! -f "$dir/daemon_ends" ]; then
    argv=$(echo "$3" | sed 's/.*"argv":\[\([^]]*\)\].*/\1/; s/[",]/ /g')
    EGREGORE_WINDOW=$EGREGORE_TEST_WINDOW HC_TERMINAL_ID=t-egregore $argv > /dev/null 2>&1 &
    echo $! > "$dir/daemon_pid"
    echo egregore >> "$dir/names"
  fi
  echo '{"terminal":"t-egregore"}'
  exit 0
fi
echo '{"ok":true}'
"#;

/// An aeon on Claude's fable.
const CLAUDE_AEON: &str = "[aeon]\n\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\n[[role_slots]]\nrole = \"aeon\"\nharness = \"claude\"\nmodel = \"fable\"\ndaytime_slots = 1\nnighttime_slots = 1\n";

struct Setup(PathBuf);

impl Setup {
    fn new() -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "egregore-cli-start-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("bin"))?;
        write_executable(&path.join("bin/hc"), FAKE_HC)?;
        fs::write(path.join("bin/hc_runs"), "")?;
        fs::write(path.join("bin/window_calls"), "")?;
        fs::write(path.join("config.toml"), CLAUDE_AEON)?;
        Ok(Self(path))
    }

    /// Installs a fake `egregore-ui` on this setup's `PATH`.
    fn with_window(self) -> io::Result<Self> {
        write_executable(&self.0.join("bin/egregore-ui"), FAKE_WINDOW)?;
        open_window(&self.0)?;
        Ok(self)
    }

    /// Returns each call of the fake `egregore-ui`, led by the Herdr terminal it saw.
    fn window_calls(&self) -> io::Result<Vec<String>> {
        Ok(fs::read_to_string(self.0.join("bin/window_calls"))?.lines().map(str::to_owned).collect())
    }

    /// Returns the calls that had the window start a daemon.
    fn daemon_starts(&self) -> io::Result<Vec<String>> {
        Ok(self.window_calls()?.into_iter().filter(|call| call.contains("do daemon.start ")).collect())
    }

    /// Runs bare `egregore` outside Herdr.
    fn start(&self) -> io::Result<Output> {
        self.start_in(None)
    }

    /// Runs bare `egregore` in Herdr terminal `terminal`, or outside Herdr for `None`.
    fn start_in(&self, terminal: Option<&str>) -> io::Result<Output> {
        self.start_command(terminal).output()
    }

    fn start_command(&self, terminal: Option<&str>) -> Command {
        let mut command = isolated::egregore(&self.0);
        command
            .args(["--config"])
            .arg(self.0.join("config.toml"))
            .args(["--ledger"])
            .arg(self.0.join("egregore.db"))
            .env("PATH", format!("{}:/usr/bin:/bin", self.0.join("bin").display()))
            .env("DISPLAY", ":0")
            .env("EGREGORE_TEST_WINDOW", self.0.join("open-window.sock"))
            .env_remove("SSH_CONNECTION")
            .env_remove("SSH_TTY")
            .env_remove("HC_TERMINAL_ID")
            .current_dir(&self.0)
            .stdin(Stdio::null());
        if let Some(terminal) = terminal {
            command.env("HC_TERMINAL_ID", terminal);
        }
        command
    }

    /// Returns a command that runs the daemon on this setup's config and ledger, with `args`, behind an open window.
    fn serve(&self, args: &[&str]) -> io::Result<Command> {
        let mut command = self.cli_command(&["daemon", "serve", "--config"]);
        command.arg(self.0.join("config.toml")).arg("--ledger").arg(self.0.join("egregore.db")).args(args);
        command.env(WINDOW_ENV, open_window(&self.0)?);
        Ok(command)
    }

    fn run_cli(&self, args: &[&str]) -> io::Result<Output> {
        self.cli_command(args).output()
    }

    fn cli_command(&self, args: &[&str]) -> Command {
        let mut command = isolated::egregore(&self.0);
        command
            .args(args)
            .env("PATH", format!("{}:/usr/bin:/bin", self.0.join("bin").display()))
            .env("DISPLAY", ":0")
            .env("EGREGORE_TEST_WINDOW", self.0.join("open-window.sock"))
            .env_remove("SSH_CONNECTION")
            .env_remove("SSH_TTY")
            .env_remove("HC_TERMINAL_ID")
            .current_dir(&self.0)
            .stdin(Stdio::null());
        command
    }

    /// Returns what `daemon log` prints, or `None` while no daemon serves it.
    fn daemon_log(&self) -> Option<String> {
        let output = self.run_cli(&["daemon", "log"]).ok()?;
        output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Returns each recorded `hc run` as its arguments.
    fn hc_runs(&self) -> io::Result<Vec<Vec<String>>> {
        let recorded = fs::read_to_string(self.0.join("bin/hc_runs"))?;
        Ok(recorded
            .split("end-of-run")
            .map(|run| run.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect::<Vec<_>>())
            .filter(|run| !run.is_empty())
            .collect())
    }

    fn status(&self) -> io::Result<String> {
        let cfg = self.0.join("config.toml").display().to_string();
        let ledger = self.0.join("egregore.db").display().to_string();
        let output = self.run_cli(&["status", "--config", &cfg, "--ledger", &ledger])?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        if let Ok(pid) = fs::read_to_string(self.0.join("bin/daemon_pid")) {
            drop(Command::new("kill").args(["-9", pid.trim()]).status());
        }
        drop(fs::remove_dir_all(&self.0));
    }
}

fn has_pair(run: &[String], flag: &str, value: &str) -> bool {
    run.windows(2).any(|pair| pair[0] == flag && pair[1] == value)
}

#[test]
fn egregore_opens_the_window_and_starts_the_paused_daemon_and_its_aeon_there() -> io::Result<()> {
    for terminal in [None, Some("t-shell")] {
        // Setup
        let setup = Setup::new()?.with_window()?;

        // Execute
        let output = setup.start_in(terminal)?;
        let status = setup.status()?;
        let aeon = wait_for(|| setup.hc_runs().ok()?.into_iter().find(|run| has_pair(run, "--name", "aeon")));

        // Assert
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert!(status.contains("Daemon: paused"), "{status}");
        assert!(aeon.is_some(), "{:?}", setup.hc_runs()?);
        let calls = setup.window_calls()?;
        assert!(calls.contains(&"outside ".to_owned()), "opens a window that knows no Herdr terminal: {calls:?}");
        let started = setup.daemon_starts()?;
        let [(_, args)] =
            &started.iter().filter_map(|call| call.split_once("do daemon.start ")).collect::<Vec<_>>()[..]
        else {
            panic!("starts one daemon: {calls:?}")
        };
        let args: serde_json::Value = serde_json::from_str(args)?;
        let folder = args["folder"].as_str().expect("folder");
        assert_eq!(fs::canonicalize(folder)?, fs::canonicalize(&setup.0)?);
    }
    Ok(())
}

#[test]
fn neither_the_window_nor_the_daemon_starts_when_the_window_cannot_open() -> io::Result<()> {
    // Setup
    let over_ssh = Setup::new()?.with_window()?;
    let no_display = Setup::new()?.with_window()?;
    let not_installed = Setup::new()?;
    let config = not_installed.0.join("config.toml").display().to_string();

    // Execute
    let started = [
        (&over_ssh, over_ssh.start_command(None).env("SSH_CONNECTION", "10.0.0.1 1 10.0.0.2 22").output()?, "desktop"),
        #[cfg(target_os = "linux")]
        (
            &no_display,
            no_display.start_command(None).env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY").output()?,
            "desktop",
        ),
        (&not_installed, not_installed.start()?, "egregore update"),
        (&not_installed, not_installed.run_cli(&["daemon", "run", "--config", &config])?, "egregore update"),
    ];

    // Assert
    for (setup, output, reason) in started {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        assert!(stderr.contains(reason), "{stderr}");
        assert!(setup.window_calls()?.is_empty() && setup.hc_runs()?.is_empty(), "{stderr}");
    }
    drop(no_display);
    Ok(())
}

#[test]
fn the_daemon_refuses_to_run_outside_the_window() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;

    // Execute
    let output = setup.run_cli(&["daemon", "serve"])?;

    // Assert
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("the daemon runs only with egregore's window"), "{stderr}");
    assert!(setup.hc_runs()?.is_empty());
    Ok(())
}

#[test]
fn starting_again_only_raises_the_window() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?.with_window()?;
    let first = setup.start()?;
    fs::write(setup.0.join("bin/window_calls"), "")?;

    // Execute
    let again = setup.start()?;

    // Assert
    assert!(first.status.success() && again.status.success(), "{}", String::from_utf8_lossy(&again.stderr));
    // Wait for the detached `egregore-ui` raise process to log its call, because `Window::open` returns as soon as
    // `status` answers against the already-open window.
    let raised = wait_for(|| setup.window_calls().ok()?.into_iter().find(|call| call == "outside "));
    assert!(raised.is_some(), "raises the window: {:?}", setup.window_calls()?);
    assert!(setup.daemon_starts()?.is_empty());
    Ok(())
}

#[test]
fn a_daemon_that_ends_while_it_starts_is_reported_with_its_last_words() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?.with_window()?;
    fs::write(setup.0.join("bin/daemon_ends"), "")?;

    // Execute
    let output = setup.start()?;

    // Assert
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("the daemon ended while it started: Error: the ledger is newer"), "{stderr}");
    Ok(())
}

#[test]
fn bare_egregore_refuses_when_aeon_is_unconfigured() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?.with_window()?;
    fs::write(setup.0.join("config.toml"), "")?;

    // Execute
    let output = setup.start()?;

    // Assert
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("[aeon]"), "{stderr}");
    assert!(setup.window_calls()?.is_empty(), "opens nothing");
    Ok(())
}

#[test]
fn daemon_run_opens_the_window_with_a_polling_daemon_and_resumes_the_one_that_runs() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?.with_window()?;
    let (config, ledger) = (setup.0.join("config.toml"), setup.0.join("egregore.db"));
    let (config, ledger) = (config.display().to_string(), ledger.display().to_string());
    let run = ["daemon", "run", "--config", &config, "--ledger", &ledger];

    // Execute
    let started = setup.run_cli(&run)?;
    let polling = setup.status()?;
    let pause = setup.run_cli(&["daemon", "pause", "--ledger", &ledger])?;
    let paused = setup.status()?;
    let resumed = setup.run_cli(&run)?;
    let resumed_status = setup.status()?;

    // Assert
    for output in [&started, &pause, &resumed] {
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }
    assert!(polling.contains("Daemon: polling"), "{polling}");
    assert!(paused.contains("Daemon: paused"), "{paused}");
    assert!(resumed_status.contains("Daemon: polling"), "{resumed_status}");
    assert_eq!(setup.daemon_starts()?.len(), 1, "the second run starts no other daemon");
    Ok(())
}

/// Repeats `attempt` until it returns something, for at most 30 seconds.
fn wait_for<T>(mut attempt: impl FnMut() -> Option<T>) -> Option<T> {
    (0..300).find_map(|_| {
        thread::sleep(Duration::from_millis(100));
        attempt()
    })
}

/// Accepts a daemon's connection as the window does, and returns it. The window is open until it is dropped.
fn accept_daemon(window: &UnixListener) -> io::Result<UnixStream> {
    window.set_nonblocking(true)?;
    let daemon = wait_for(|| window.accept().ok()).ok_or(io::ErrorKind::TimedOut)?.0;
    daemon.set_nonblocking(false)?;
    accept(daemon)
}

#[test]
fn a_daemon_in_the_window_runs_until_the_window_closes() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;
    fs::create_dir_all(setup.0.join(".run"))?;
    let sockets = temp_socket_dir("window");
    fs::create_dir_all(&sockets)?;
    let window = UnixListener::bind(sockets.join("w.sock"))?;
    let mut daemon = isolated::egregore(&setup.0)
        .args(["daemon", "serve", "--config"])
        .arg(setup.0.join("config.toml"))
        .arg("--ledger")
        .arg(setup.0.join("egregore.db"))
        .env("PATH", format!("{}:/usr/bin:/bin", setup.0.join("bin").display()))
        .env("EGREGORE_WINDOW", sockets.join("w.sock"))
        .current_dir(&setup.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let link = accept_daemon(&window);
    let connected = link.is_ok();
    thread::sleep(Duration::from_secs(1));
    let while_open = daemon.try_wait()?;

    // Execute
    drop(link);
    let closed = wait_for(|| daemon.try_wait().transpose());
    daemon.kill()?;

    // Assert
    assert!(connected, "the daemon never connected to its window");
    assert!(while_open.is_none(), "the daemon ended before its window: {while_open:?}");
    assert!(matches!(&closed, Some(Ok(status)) if status.success()), "{closed:?}");
    fs::remove_dir_all(&sockets)
}

#[test]
fn starting_refuses_naming_every_project_without_queue() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?.with_window()?;
    let mut projects = String::from(CLAUDE_AEON);
    for (name, manifest) in [("billing", ""), ("ledger", ""), ("shop", "[queue]\nunfiltered = true\n")] {
        let path = setup.0.join(name);
        fs::create_dir_all(path.join(".agents"))?;
        fs::write(path.join(".agents/egregore.toml"), format!("default_branch = \"main\"\n\n{manifest}"))?;
        projects.push_str(&format!("\n[projects.\"acme/{name}\"]\npath = \"{}\"\n", path.display()));
    }
    fs::write(setup.0.join("config.toml"), projects)?;

    // Execute
    let output = setup.start()?;

    // Assert
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("acme/billing: ") && stderr.contains("acme/ledger: "), "{stderr}");
    assert!(!stderr.contains("acme/shop"), "{stderr}");
    assert!(setup.window_calls()?.is_empty(), "starts nothing");
    Ok(())
}

#[test]
fn a_once_run_launches_the_aeon_unless_the_factory_is_stopped() -> io::Result<()> {
    for (before, launches) in [(None, 1), (Some("pause"), 1), (Some("stop"), 0)] {
        // Setup
        let setup = Setup::new()?;
        let ledger = setup.0.join("egregore.db").display().to_string();
        if let Some(command) = before {
            let set = setup.run_cli(&["daemon", command, "--ledger", &ledger])?;
            assert!(set.status.success(), "{}", String::from_utf8_lossy(&set.stderr));
        }

        // Execute
        let ran = setup.serve(&["--once"])?.output()?;

        // Assert
        assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
        assert_eq!(setup.hc_runs()?.len(), launches, "after {before:?}");
    }
    Ok(())
}

/// Returns the work the factory serves on `socket`, or `None` while it serves none.
fn served_work(socket: &Path) -> Option<Vec<WorkIssue>> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
    LocalSet::new().block_on(&runtime, async {
        let (service, task) = connect_uds::<fc::factory_service::Client>(socket).await.ok()?;
        let work = rpc_work(&service).await.ok();
        task.abort();
        work
    })
}

#[test]
fn a_running_daemon_serves_the_work_its_passes_publish() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;
    let mut run = setup.serve(&[])?;

    // Execute
    let mut daemon = run.stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    let socket = setup.0.join(".run/egregore/factory.sock");
    let work = wait_for(|| served_work(&socket));
    daemon.kill()?;
    daemon.wait()?;

    // Assert
    assert_eq!(work, Some(Vec::new()), "{:?}", setup.daemon_log());
    Ok(())
}

#[test]
fn a_daemon_serves_until_quit_and_logs_a_stop_set_meanwhile() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;
    let ledger = setup.0.join("egregore.db").display().to_string();
    let mut run = setup.serve(&[])?;
    let mut daemon = run.stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    let served = wait_for(|| setup.daemon_log());

    // Execute
    let stop = setup.run_cli(&["daemon", "stop", "--ledger", &ledger])?;
    let stopped = |log: &String| log.contains("asks working agents to end their turns");
    let logged = wait_for(|| setup.daemon_log().filter(stopped));
    let quit = setup.run_cli(&["daemon", "quit"])?;
    let ended = wait_for(|| daemon.try_wait().transpose());
    daemon.kill()?;

    // Assert
    assert!(served.is_some(), "no daemon served: {ended:?}");
    assert!(stop.status.success() && quit.status.success());
    assert!(logged.is_some(), "{:?}", setup.daemon_log());
    assert!(matches!(&ended, Some(Ok(status)) if status.success()), "{ended:?}");
    Ok(())
}

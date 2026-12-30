//! Runs a bare `egregore` against a fake `hc` and checks what it starts and what the maintainer is shown.

use crate::isolated;
use std::fs;
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use egregore_client::rpc_work;
use egregore_contracts::factory_capnp as fc;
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
  get) printf '{"address":"%s","status":{"state":"working"},"labels":{}}\n' "$2" ;;
  run)
    printf '%s\n' "$@" end-of-run >> "$dir/hc_runs"
    while [ $# -gt 0 ]; do
      [ "$1" = --name ] && echo "$2" >> "$dir/names"
      shift
    done ;;
  get) printf '{"address":"t-%s","status":"working"}' "$2" ;;
  attach) echo "$*" >> "$dir/hc_attach" ;;
esac
"#;

/// Fake `egregore-ui`: records each call. Without arguments it opens the window, and commands fail until it is open.
/// It refuses to focus a terminal once `no_pane` exists.
const FAKE_WINDOW: &str = r#"#!/bin/sh
dir=$(dirname "$0")
echo "${HC_TERMINAL_ID:-outside} $*" >> "$dir/window_calls"
[ $# -eq 0 ] && { touch "$dir/window_open"; exit 0; }
[ -f "$dir/window_open" ] || { echo "egregore-ui: no egregore window" >&2; exit 2; }
[ "$2" = pane.focus ] && [ -f "$dir/no_pane" ] && { echo '{"error":"no pane"}'; exit 1; }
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
        fs::write(path.join("bin/hc_attach"), "")?;
        fs::write(path.join("config.toml"), CLAUDE_AEON)?;
        Ok(Self(path))
    }

    /// Installs a fake `egregore-ui` on this setup's `PATH`.
    fn with_window(self) -> io::Result<Self> {
        write_executable(&self.0.join("bin/egregore-ui"), FAKE_WINDOW)?;
        fs::write(self.0.join("bin/window_calls"), "")?;
        Ok(self)
    }

    /// Returns each call of the fake `egregore-ui`, led by the Herdr terminal it saw.
    fn window_calls(&self) -> io::Result<Vec<String>> {
        Ok(fs::read_to_string(self.0.join("bin/window_calls"))?.lines().map(str::to_owned).collect())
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

    fn run_cli(&self, args: &[&str]) -> io::Result<Output> {
        self.cli_command(args).output()
    }

    fn cli_command(&self, args: &[&str]) -> Command {
        let mut command = isolated::egregore(&self.0);
        command
            .args(args)
            .env("PATH", format!("{}:/usr/bin:/bin", self.0.join("bin").display()))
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

    fn attached_to(&self) -> io::Result<String> {
        fs::read_to_string(self.0.join("bin/hc_attach"))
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
        drop(fs::remove_dir_all(&self.0));
    }
}

fn has_pair(run: &[String], flag: &str, value: &str) -> bool {
    run.windows(2).any(|pair| pair[0] == flag && pair[1] == value)
}

#[test]
fn outside_herdr_egregore_starts_itself_in_a_herdr_terminal_and_attaches_to_it() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;

    // Execute
    let output = setup.start()?;

    // Assert
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let runs = setup.hc_runs()?;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(has_pair(&runs[0], "--name", "egregore"), "{runs:?}");
    assert!(runs[0].contains(&"--no-parent".to_owned()), "{runs:?}");
    assert!(has_pair(&runs[0], "--config", &setup.0.join("config.toml").display().to_string()), "{runs:?}");
    assert!(has_pair(&runs[0], "--ledger", &setup.0.join("egregore.db").display().to_string()), "{runs:?}");
    assert!(!runs[0].contains(&"daemon".to_owned()), "the terminal runs bare egregore: {runs:?}");
    assert_eq!(setup.attached_to()?.trim(), "egregore");
    Ok(())
}

#[test]
fn with_the_window_installed_egregore_opens_it_and_runs_the_interface_there() -> io::Result<()> {
    for terminal in [None, Some("t-shell")] {
        // Setup
        let setup = Setup::new()?.with_window()?;

        // Execute
        let output = setup.start_in(terminal)?;

        // Assert
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert!(setup.hc_runs()?.is_empty(), "the window starts the terminal, not `hc run`");
        let calls = setup.window_calls()?;
        assert!(calls.contains(&"outside ".to_owned()), "opens a window that knows no Herdr terminal: {calls:?}");
        let started =
            calls.iter().find_map(|call| call.split_once("do interface.start ")).expect("starts the interface");
        let args: serde_json::Value = serde_json::from_str(started.1)?;
        let argv = args["argv"].as_array().expect("argv");
        let config = setup.0.join("config.toml").display().to_string();
        assert!(argv.windows(2).any(|pair| pair[0] == "--config" && pair[1] == config.as_str()), "{args}");
        let folder = args["folder"].as_str().expect("folder");
        assert_eq!(fs::canonicalize(folder)?, fs::canonicalize(&setup.0)?);
    }
    Ok(())
}

/// Returns the arguments that this setup's window got with `interface.start`.
fn interface_start(setup: &Setup) -> io::Result<serde_json::Value> {
    let calls = setup.window_calls()?;
    let started = calls.iter().find_map(|call| call.split_once("do interface.start "));
    Ok(serde_json::from_str(started.ok_or(io::ErrorKind::NotFound)?.1)?)
}

#[test]
fn the_interface_stays_behind_the_home_page_only_in_a_window_that_egregore_opened() -> io::Result<()> {
    // Setup
    let closed = Setup::new()?.with_window()?;
    let open = Setup::new()?.with_window()?;
    fs::write(open.0.join("bin/window_open"), "")?;

    // Execute
    let started = [closed.start()?, open.start()?];

    // Assert
    assert!(started.iter().all(|output| output.status.success()), "{started:?}");
    assert_eq!(interface_start(&closed)?["focus"], false);
    assert!(interface_start(&open)?.get("focus").is_none(), "an open window shows the interface");
    Ok(())
}

#[test]
fn over_ssh_egregore_starts_in_a_herdr_terminal_though_the_window_is_installed() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?.with_window()?;

    // Execute
    let output = setup.start_command(None).env("SSH_CONNECTION", "10.0.0.1 1 10.0.0.2 22").output()?;

    // Assert
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(setup.hc_runs()?.len(), 1);
    assert!(setup.window_calls()?.is_empty());
    Ok(())
}

#[test]
fn without_the_window_egregore_says_how_to_install_it() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;

    // Execute
    let output = setup.start()?;

    // Assert
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("cargo install --locked --git") && stderr.contains("egregore-ui"), "{stderr}");
    Ok(())
}

#[test]
fn starting_again_raises_the_window_that_shows_the_running_daemon() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?.with_window()?;
    fs::write(setup.0.join("bin/names"), "egregore\n")?;
    fs::write(setup.0.join("bin/window_open"), "")?;

    // Execute
    let shown = setup.start()?;
    let calls = setup.window_calls()?;
    fs::write(setup.0.join("bin/no_pane"), "")?;
    let elsewhere = setup.start()?;

    // Assert
    assert!(shown.status.success(), "{}", String::from_utf8_lossy(&shown.stderr));
    assert!(calls.iter().any(|call| call.contains("do pane.focus") && call.contains("t-egregore")), "{calls:?}");
    assert!(calls.contains(&"outside ".to_owned()), "raises the window: {calls:?}");
    assert!(!elsewhere.status.success(), "a daemon outside the window is reported");
    assert!(String::from_utf8_lossy(&elsewhere.stderr).contains("egregore is already running"));
    assert!(setup.hc_runs()?.is_empty());
    Ok(())
}

#[test]
fn bare_egregore_refuses_when_aeon_is_unconfigured() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;
    fs::write(setup.0.join("config.toml"), "")?;

    // Execute
    let output = setup.start()?;

    // Assert
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("[aeon]") && stderr.contains("egregore daemon run"), "{stderr}");
    assert!(setup.hc_runs()?.is_empty());
    Ok(())
}

#[test]
fn daemon_run_resumes_the_running_daemon_and_daemon_pause_pauses_it() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;
    let ledger = setup.0.join("egregore.db").display().to_string();
    assert!(setup.start()?.status.success());

    // Execute
    let run_out = setup.run_cli(&["daemon", "run", "--ledger", &ledger])?;
    let polling = setup.status()?;
    let pause_out = setup.run_cli(&["daemon", "pause", "--ledger", &ledger])?;
    let paused = setup.status()?;

    // Assert
    assert!(run_out.status.success(), "{}", String::from_utf8_lossy(&run_out.stderr));
    assert_eq!(setup.hc_runs()?.len(), 1, "does not spawn another daemon");
    assert!(polling.contains("Daemon: polling"), "{polling}");
    assert!(pause_out.status.success(), "{}", String::from_utf8_lossy(&pause_out.stderr));
    assert!(paused.contains("Daemon: paused"), "{paused}");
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
    let mut daemon = wait_for(|| window.accept().ok()).ok_or(io::ErrorKind::TimedOut)?.0;
    daemon.set_nonblocking(false)?;
    BufReader::new(&daemon).read_line(&mut String::new())?;
    daemon.write_all(b"{\"ok\":true,\"unlocks\":true}\n")?;
    Ok(daemon)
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
        .args(["daemon", "run", "--paused", "--config"])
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
fn starting_again_refuses_naming_the_running_daemon_and_starts_nothing() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;
    setup.start()?;

    // Execute
    let outside = setup.start()?;
    let inside = setup.start_in(Some("t-shell"))?;

    // Assert
    for output in [outside, inside] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        assert!(
            stderr.contains("egregore is already running. Its daemon's interface is terminal t-egregore"),
            "{stderr}"
        );
    }
    assert_eq!(setup.hc_runs()?.len(), 1, "the first start's terminal, and nothing more");
    Ok(())
}

#[test]
fn starting_refuses_in_the_maintainers_terminal_naming_every_project_without_pickup() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;
    let mut projects = String::from(CLAUDE_AEON);
    for (name, manifest) in [("billing", ""), ("ledger", ""), ("shop", "[pickup]\nunfiltered = true\n")] {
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
    assert!(setup.hc_runs()?.is_empty(), "starts nothing");
    Ok(())
}

#[test]
fn a_once_run_launches_the_aeon_only_while_the_factory_is_neither_paused_nor_stopped() -> io::Result<()> {
    for (before, launches) in [(None, 1), (Some("pause"), 0), (Some("stop"), 0)] {
        // Setup
        let setup = Setup::new()?;
        let (config, ledger) = (setup.0.join("config.toml"), setup.0.join("egregore.db"));
        let (config, ledger) = (config.display().to_string(), ledger.display().to_string());
        if let Some(command) = before {
            let set = setup.run_cli(&["daemon", command, "--ledger", &ledger])?;
            assert!(set.status.success(), "{}", String::from_utf8_lossy(&set.stderr));
        }

        // Execute
        let ran = setup.run_cli(&["daemon", "run", "--once", "--config", &config, "--ledger", &ledger])?;

        // Assert
        assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
        assert_eq!(setup.hc_runs()?.len(), launches, "after {before:?}");
    }
    Ok(())
}

#[test]
fn bare_egregore_in_its_terminal_runs_the_daemon_in_standby() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;

    // Execute
    let mut daemon = setup.start_command(Some("t-shell")).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    let paused = wait_for(|| setup.status().ok().filter(|status| status.contains("Daemon: paused")));
    daemon.kill()?;
    daemon.wait()?;

    // Assert
    assert!(paused.is_some(), "{:?}", setup.status()?);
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
    let (config, ledger) = (setup.0.join("config.toml"), setup.0.join("egregore.db"));
    let (config, ledger) = (config.display().to_string(), ledger.display().to_string());
    let mut run = setup.cli_command(&["daemon", "run", "--config", &config, "--ledger", &ledger]);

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
fn daemon_run_without_a_daemon_terminal_serves_until_quit_and_logs_a_stop_set_meanwhile() -> io::Result<()> {
    // Setup
    let setup = Setup::new()?;
    let (config, ledger) = (setup.0.join("config.toml"), setup.0.join("egregore.db"));
    let (config, ledger) = (config.display().to_string(), ledger.display().to_string());
    let mut run = setup.cli_command(&["daemon", "run", "--config", &config, "--ledger", &ledger]);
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

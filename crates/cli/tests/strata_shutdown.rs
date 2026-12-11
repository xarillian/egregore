//! The daemon stops the Strata servers that egregore started: at startup for a server a dead daemon left running, and
//! when SIGTERM stops it.

mod isolated;

use std::fs;
use std::io::{self, Read as _, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const MODEL: &str = "local/qwen";

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(name: &str) -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!("egregore-{name}-{}", std::process::id()));
        drop(fs::remove_dir_all(&path));
        fs::create_dir_all(path.join("bin"))?;
        Ok(Self(path))
    }

    fn write_script(&self, name: &str, body: &str) -> io::Result<()> {
        // A child shell writes the script, so no forked test process holds it open for writing when it runs.
        let path = self.0.join("bin").join(name);
        let mut writer = Command::new("sh")
            .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
            .arg(&path)
            .stdin(Stdio::piped())
            .spawn()?;
        writer.stdin.take().ok_or_else(|| io::Error::other("no stdin"))?.write_all(body.as_bytes())?;
        writer.wait()?.success().then_some(()).ok_or_else(|| io::Error::other("could not write script"))
    }

    /// Records that egregore started the server for `MODEL`, as `StrataServer` does after `serve`.
    fn mark_started(&self) -> io::Result<()> {
        let strata = self.0.join("state/egregore/strata");
        fs::create_dir_all(&strata)?;
        fs::write(strata.join("local%2Fqwen.started"), "")
    }

    fn marked_started(&self) -> bool {
        self.0.join("state/egregore/strata/local%2Fqwen.started").exists()
    }

    fn stop_calls(&self) -> usize {
        fs::read_to_string(self.0.join("stop.calls")).map_or(0, |text| text.lines().count())
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

/// Answers every request with a `/v1/models` listing that serves `MODEL`, as a running Strata server does.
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

fn start_daemon(dir: &Path, base_url: &str) -> io::Result<Child> {
    let stop = dir.join("bin/stop.sh");
    let config = format!(
        "[strata.\"{MODEL}\"]\nserve = [\"true\"]\nstop = [\"{}\"]\nbase_url = \"{base_url}\"\n",
        stop.display()
    );
    fs::write(dir.join("config.toml"), config)?;
    isolated::egregore(dir)
        .args(["daemon", "run", "--foreground", "--config"])
        .arg(dir.join("config.toml"))
        .arg("--ledger")
        .arg(dir.join("ledger.db"))
        .env("PATH", format!("{}:/usr/bin:/bin", dir.join("bin").display()))
        .env("XDG_STATE_HOME", dir.join("state"))
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

fn wait_until(deadline: Duration, done: impl Fn() -> bool) -> bool {
    let until = Instant::now() + deadline;
    while !done() && Instant::now() < until {
        thread::sleep(Duration::from_millis(50));
    }
    done()
}

fn wait_for_exit(child: &mut Child, deadline: Duration) -> io::Result<Option<ExitStatus>> {
    let until = Instant::now() + deadline;
    while Instant::now() < until {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        thread::sleep(Duration::from_millis(50));
    }
    child.kill()?;
    Ok(None)
}

#[test]
fn the_daemon_stops_a_server_left_by_a_dead_daemon_and_the_one_it_holds_on_sigterm() {
    // Setup
    let dir = ScratchDir::new("strata-shutdown").expect("scratch");
    dir.write_script("hc", "#!/bin/sh\nif [ \"$1\" = ls ]; then echo '{\"terminals\":[]}'; fi\nexit 0\n").expect("hc");
    let calls = dir.0.join("stop.calls");
    dir.write_script("stop.sh", &format!("#!/bin/sh\necho stop >> '{}'\n", calls.display())).expect("stop");
    let base_url = serving_strata().expect("strata");
    dir.mark_started().expect("marker");

    // Execute
    let mut daemon = start_daemon(&dir.0, &base_url).expect("daemon");
    let stopped_at_startup = wait_until(Duration::from_secs(20), || dir.stop_calls() == 1 && !dir.marked_started());
    dir.mark_started().expect("marker");
    let terminated = Command::new("kill").args(["-TERM", &daemon.id().to_string()]).status().expect("kill");
    let exit = wait_for_exit(&mut daemon, Duration::from_secs(20)).expect("wait");

    // Assert
    assert!(stopped_at_startup, "the daemon stops the server a dead daemon left running");
    assert!(terminated.success());
    assert!(exit.is_some_and(|status| status.success()), "SIGTERM ends the daemon cleanly: {exit:?}");
    assert_eq!(dir.stop_calls(), 2, "the daemon stops the server it holds as it exits");
}

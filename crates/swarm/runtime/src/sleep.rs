//! OS sleep and lid-close inhibition adapter implementing [`SleepInhibitor`].

use std::process::{Child, Command, Stdio};

use egregore_contracts::error::{Error, Result};
use egregore_contracts::{KeepAwake, SleepInhibitor};

/// Holds an OS sleep inhibitor subprocess (`systemd-inhibit` on Linux, `caffeinate` on macOS)
/// while automated coding runs are in progress. [`KeepAwake`] selects what the subprocess blocks.
///
/// On Linux the subprocess blocks in `--mode=block`, allowing lid-close suspend immediately once released. On macOS
/// `caffeinate -i -s` prevents idle and AC system sleep (battery clamshell sleep requires root `pmset disablesleep`,
/// which `egregore` avoids). Other platforms start no subprocess.
#[derive(Debug, Default)]
pub struct SystemSleepInhibitor {
    child: Option<Child>,
    held: Option<KeepAwake>,
    custom_command: Option<Vec<String>>,
}

impl SystemSleepInhibitor {
    /// Constructs an inhibitor backed by `command` instead of OS defaults (for tests).
    #[must_use]
    pub fn with_command(command: Vec<String>) -> Self {
        Self { child: None, held: None, custom_command: Some(command) }
    }

    fn spawn_inhibitor(&self, keep_awake: KeepAwake, reason: &str) -> Result<Option<Child>> {
        let argv = self.custom_command.clone().or_else(|| platform_inhibitor(Platform::current(), keep_awake, reason));
        argv.map(|argv| spawn(&argv)).transpose()
    }

    fn is_running(&mut self) -> Result<bool> {
        let Some(child) = self.child.as_mut() else {
            return Ok(false);
        };
        Ok(child.try_wait()?.is_none())
    }
}

#[derive(Debug, Clone, Copy)]
enum Platform {
    Linux,
    MacOs,
    Other,
}

impl Platform {
    const fn current() -> Self {
        if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Other
        }
    }
}

/// Returns the argv that holds `keep_awake` on `platform`, or `None` when nothing needs to run.
fn platform_inhibitor(platform: Platform, keep_awake: KeepAwake, reason: &str) -> Option<Vec<String>> {
    let argv = match (platform, keep_awake) {
        (Platform::Linux, KeepAwake::Computer) => systemd_inhibit("sleep:handle-lid-switch", reason),
        (Platform::Linux, KeepAwake::Screen) => systemd_inhibit("idle:sleep:handle-lid-switch", reason),
        (Platform::MacOs, KeepAwake::Computer) => owned(&["caffeinate", "-i", "-s"]),
        (Platform::MacOs, KeepAwake::Screen) => owned(&["caffeinate", "-d", "-i", "-s"]),
        (Platform::Other, _) | (_, KeepAwake::Off) => return None,
    };
    Some(argv)
}

fn systemd_inhibit(what: &str, reason: &str) -> Vec<String> {
    owned(&["systemd-inhibit", &format!("--what={what}"), "--who=egregore", "--why", reason, "--mode=block", "cat"])
}

fn owned(argv: &[&str]) -> Vec<String> {
    argv.iter().map(ToString::to_string).collect()
}

fn spawn(argv: &[String]) -> Result<Child> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| Error::Config("custom sleep inhibitor command must not be empty".to_owned()))?;
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    Ok(command.spawn()?)
}

/// Closes the input of `child`, kills it if it still runs, and reaps it.
fn stop(mut child: Child) -> Result<()> {
    drop(child.stdin.take());
    if child.try_wait()?.is_none() {
        let _kill = child.kill();
    }
    let _status = child.wait()?;
    Ok(())
}

impl SleepInhibitor for SystemSleepInhibitor {
    fn acquire(&mut self, keep_awake: KeepAwake, reason: &str) -> Result<()> {
        if keep_awake == KeepAwake::Off {
            return self.release();
        }
        if self.held == Some(keep_awake) && self.is_running()? {
            return Ok(());
        }
        // Start the replacement before stopping the old subprocess, to shorten the time with nothing blocked.
        let replacement = self.spawn_inhibitor(keep_awake, reason)?;
        let replaced = std::mem::replace(&mut self.child, replacement);
        self.held = Some(keep_awake);
        replaced.map_or(Ok(()), stop)
    }

    fn release(&mut self) -> Result<()> {
        self.held = None;
        self.child.take().map_or(Ok(()), stop)
    }

    fn is_active(&self) -> bool {
        self.held.is_some()
    }
}

impl Drop for SystemSleepInhibitor {
    fn drop(&mut self) {
        let _res = self.release();
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::thread;
    use std::time::Duration;

    use super::*;

    fn scratch_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("egregore-sleep-{label}-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    /// Waits until `path` holds `count` PIDs, one per line, and returns them.
    fn started(path: &Path, count: usize) -> Vec<String> {
        for _attempt in 0..500 {
            // The file does not exist until the first subprocess writes it.
            if let Ok(written) = fs::read_to_string(path)
                && written.lines().count() >= count
            {
                return written.lines().map(ToOwned::to_owned).collect();
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("{count} inhibitors did not start");
    }

    fn is_alive(pid: &str) -> bool {
        Command::new("kill").args(["-0", pid]).stderr(Stdio::null()).status().expect("run kill").success()
    }

    #[test]
    fn each_platform_runs_the_command_each_keep_awake_value_names() {
        // Setup
        let linux = |what: &str| {
            let what = format!("--what={what}");
            owned(&["systemd-inhibit", &what, "--who=egregore", "--why", "busy", "--mode=block", "cat"])
        };
        let expected = [
            (Platform::Linux, KeepAwake::Off, None),
            (Platform::Linux, KeepAwake::Computer, Some(linux("sleep:handle-lid-switch"))),
            (Platform::Linux, KeepAwake::Screen, Some(linux("idle:sleep:handle-lid-switch"))),
            (Platform::MacOs, KeepAwake::Off, None),
            (Platform::MacOs, KeepAwake::Computer, Some(owned(&["caffeinate", "-i", "-s"]))),
            (Platform::MacOs, KeepAwake::Screen, Some(owned(&["caffeinate", "-d", "-i", "-s"]))),
            (Platform::Other, KeepAwake::Off, None),
            (Platform::Other, KeepAwake::Computer, None),
            (Platform::Other, KeepAwake::Screen, None),
        ];

        // Execute
        let commands =
            expected.clone().map(|(platform, keep_awake, _)| platform_inhibitor(platform, keep_awake, "busy"));

        // Assert
        assert_eq!(commands, expected.map(|(_, _, command)| command));
    }

    /// Returns an inhibitor whose subprocess runs `shell`, appends its PID to `pids`, and holds until its input closes.
    fn recording_inhibitor(shell: &str, pids: &Path) -> SystemSleepInhibitor {
        let pids = pids.display().to_string();
        SystemSleepInhibitor::with_command(owned(&[shell, "-c", "echo $$ >> \"$0\"; exec cat", &pids]))
    }

    #[test]
    fn a_new_keep_awake_value_replaces_the_subprocess_and_the_same_value_keeps_it() {
        // Setup
        let pids = scratch_dir("replace").join("pids");
        drop(fs::remove_file(&pids));
        let mut inhibitor = recording_inhibitor("sh", &pids);

        // Execute
        inhibitor.acquire(KeepAwake::Computer, "busy").expect("acquire");
        let first = started(&pids, 1);
        inhibitor.acquire(KeepAwake::Computer, "busy").expect("keep holding");
        let kept = is_alive(&first[0]);
        inhibitor.acquire(KeepAwake::Screen, "busy").expect("replace");
        let both = started(&pids, 2);

        // Assert
        assert!(kept, "the same value keeps the subprocess");
        assert_eq!(both.len(), 2, "{both:?}");
        assert!(!is_alive(&first[0]), "the replaced subprocess is reaped");
        assert!(is_alive(&both[1]));
    }

    #[test]
    fn a_replacement_that_cannot_start_leaves_the_first_subprocess_held() {
        // Setup
        let dir = scratch_dir("failed-replace");
        let (shell, pids) = (dir.join("sh"), dir.join("pids"));
        drop(fs::remove_file(&shell));
        drop(fs::remove_file(&pids));
        std::os::unix::fs::symlink("/bin/sh", &shell).expect("link sh");
        let mut inhibitor = recording_inhibitor(&shell.display().to_string(), &pids);
        inhibitor.acquire(KeepAwake::Computer, "busy").expect("acquire");
        let first = started(&pids, 1);
        fs::remove_file(&shell).expect("unlink sh");

        // Execute
        let replaced = inhibitor.acquire(KeepAwake::Screen, "busy");

        // Assert
        assert!(replaced.is_err());
        assert!(inhibitor.is_active());
        assert!(is_alive(&first[0]));
    }

    #[test]
    fn releasing_stops_the_subprocess_and_leaves_the_inhibitor_inactive() {
        // Setup
        let pids = scratch_dir("release").join("pids");
        drop(fs::remove_file(&pids));
        let mut inhibitor = recording_inhibitor("sh", &pids);
        let idle = inhibitor.is_active();
        inhibitor.acquire(KeepAwake::Computer, "busy").expect("acquire");
        let held = inhibitor.is_active();
        let first = started(&pids, 1);

        // Execute
        inhibitor.release().expect("release");

        // Assert
        assert_eq!((idle, held, inhibitor.is_active()), (false, true, false));
        assert!(!is_alive(&first[0]));
    }

    #[test]
    fn a_subprocess_that_exited_is_started_again_for_the_same_value() {
        // Setup
        let pids = scratch_dir("exited").join("pids");
        drop(fs::remove_file(&pids));
        let path = pids.display().to_string();
        let mut inhibitor = SystemSleepInhibitor::with_command(owned(&["sh", "-c", "echo $$ >> \"$0\"", &path]));
        inhibitor.acquire(KeepAwake::Computer, "busy").expect("acquire");
        started(&pids, 1);

        // Execute
        let restarted = (0..500).any(|_attempt| {
            thread::sleep(Duration::from_millis(10));
            inhibitor.acquire(KeepAwake::Computer, "busy").expect("acquire again");
            fs::read_to_string(&pids).expect("read pids").lines().count() > 1
        });

        // Assert
        assert!(restarted);
    }
}

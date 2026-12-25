//! Caps the memory and CPU that mutation runs take from this machine.
//!
//! A mutant can loop forever while it allocates. Without a cap, its tests use all of the machine's memory before
//! cargo-mutants times them out.

use std::fs::{File, TryLockError};
use std::io::Write;
use std::path::Path;

use crate::runner::{Invocation, Result, Runner, report, run};

/// The systemd slice that holds every mutation run of this user, so that its limits bound all of them together.
const SLICE: &str = "egregore-mutants.slice";

const MEMORY_MAX: &str = "MemoryMax=25%";

/// Where cargo-mutants builds its copies of the workspace. `/tmp` is often held in memory, where the copies would count
/// against the cap.
const BUILD_DIR: &str = "/var/tmp";

/// Whether a mutation run shares its machine with other work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Machine {
    /// A workstation, where every run is capped.
    Shared,
    /// A GitHub Actions runner, where runs have no cap. Each runner exists for one job.
    CiRunner,
}

/// Exclusive use of this machine for one mutation run. The lock is released on drop or when the process ends.
#[derive(Debug)]
pub(crate) struct Turn {
    _lock: File,
}

impl Turn {
    /// Waits until no other mutation run holds `lock_file`, and says so on `out` when it has to wait.
    pub(crate) fn wait(lock_file: &Path, out: &mut dyn Write) -> Result<Self> {
        let cannot_lock = |err: std::io::Error| format!("cannot lock {}: {err}", lock_file.display());
        let lock = File::create(lock_file).map_err(cannot_lock)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                report(out, "waiting for another mutation run on this machine to finish")?;
                lock.lock().map_err(cannot_lock)?;
            }
            Err(TryLockError::Error(err)) => return Err(cannot_lock(err)),
        }
        Ok(Self { _lock: lock })
    }
}

/// Sets the slice's limits: a quarter of the machine's memory, no swap, and half of its `cpus`.
pub(crate) fn limit_slice(runner: &dyn Runner, cpus: usize) -> Result<()> {
    let limits = Invocation::new("systemctl", ["--user", "set-property", "--runtime", SLICE])
        .args([MEMORY_MAX, "MemorySwapMax=0"])
        .arg(format!("CPUQuota={}%", cpus * 50));
    run(runner, &limits).map_err(|err| {
        format!(
            "{err}\n\nMutation tests need a systemd user session.\nOn a pull request, they run in the `Mutation testing` \
             workflow."
        )
    })
}

/// Returns `invocation` run inside the slice. At the memory limit the kernel kills the largest process in the slice,
/// and `OOMPolicy=continue` keeps the others, so a runaway mutant fails its tests and the run goes on.
pub(crate) fn inside_slice(invocation: &Invocation) -> Invocation {
    Invocation::new("systemd-run", ["--user", "--scope", "--quiet", "--collect", "--slice", SLICE])
        .args(["--property", "OOMPolicy=continue", "--"])
        .command(invocation)
        .env("TMPDIR", BUILD_DIR)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;
    use std::{fs, thread};

    use super::{Turn, limit_slice};
    use crate::runner::fake::FakeRunner;

    #[test]
    fn a_machine_that_cannot_cap_the_run_says_where_the_mutants_run_instead() {
        // Setup
        let runner = FakeRunner::default().answer("systemctl --user set-property", 1, "");

        // Execute
        let refused = limit_slice(&runner, 16).expect_err("no systemd user session");

        // Assert
        assert!(refused.contains("exited with 1") && refused.contains("`Mutation testing` workflow"), "{refused}");
    }

    #[test]
    fn a_second_run_says_it_is_waiting_and_starts_when_the_first_ends() {
        // Setup
        let lock_file = std::env::temp_dir().join(format!("egregore-xtask-turn-{}", std::process::id()));
        let mut first_said = Vec::new();
        let first = Turn::wait(&lock_file, &mut first_said).expect("the first turn");
        let (started, second_started) = mpsc::channel();

        // Execute
        let second = thread::spawn({
            let lock_file = lock_file.clone();
            move || {
                let mut said = Vec::new();
                let turn = Turn::wait(&lock_file, &mut said).expect("the second turn");
                started.send(()).expect("the test is listening");
                drop(turn);
                String::from_utf8(said).expect("utf-8")
            }
        });
        let while_held = second_started.recv_timeout(Duration::from_millis(200));
        drop(first);
        let after_release = second_started.recv_timeout(Duration::from_secs(10));

        // Assert
        assert!(while_held.is_err(), "the second run started during the first");
        assert_eq!(after_release, Ok(()));
        assert_eq!(first_said, b"");
        assert!(second.join().expect("second run").contains("waiting for another mutation run"));
        fs::remove_file(lock_file).expect("remove the lock file");
    }
}

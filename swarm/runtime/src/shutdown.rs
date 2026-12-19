//! The daemon's stop request using `tokio::signal`: SIGINT, or the SIGHUP and SIGTERM a closing Herdr terminal sends.

use std::io;
use std::process::{self, Command};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use egregore_contracts::error::{Error, Result};
use tokio::signal::unix::{SignalKind, signal};

#[derive(Debug, Default)]
struct Inner {
    requested: AtomicBool,
    interrupted: AtomicBool,
    /// Counts calls to [`ShutdownSignal::wake`], so a sleeper can tell it was woken.
    wakes: AtomicU64,
    wait_lock: Mutex<()>,
    wake: Condvar,
}

impl Inner {
    fn request(&self) {
        self.requested.store(true, Ordering::SeqCst);
        self.wake.notify_all();
    }
}

/// Records whether the process was asked to stop.
#[derive(Debug, Clone)]
pub struct ShutdownSignal {
    inner: Arc<Inner>,
}

impl ShutdownSignal {
    /// Creates an uninstalled shutdown handle suitable for in-process RPC servers and tests.
    #[must_use]
    pub fn detached() -> Self {
        Self { inner: Arc::new(Inner::default()) }
    }

    /// Returns a signal that SIGINT, SIGTERM, and SIGHUP raise in place of ending the process. A second SIGINT ends
    /// the process forcefully so an operator can stop a daemon stuck in cleanup.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the signal listener thread or runtime cannot be started.
    pub fn install() -> Result<Self> {
        let inner = Arc::new(Inner::default());
        let bg = Arc::clone(&inner);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<std::result::Result<(), String>>();
        thread::Builder::new()
            .name("egregore-signal".to_owned())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    Ok(rt) => rt,
                    Err(err) => {
                        drop(ready_tx.send(Err(format!("tokio runtime for signals: {err}"))));
                        return;
                    }
                };
                rt.block_on(async move {
                    let mut sigint = match signal(SignalKind::interrupt()) {
                        Ok(s) => s,
                        Err(err) => {
                            drop(ready_tx.send(Err(format!("SIGINT handler: {err}"))));
                            return;
                        }
                    };
                    let mut sigterm = match signal(SignalKind::terminate()) {
                        Ok(s) => s,
                        Err(err) => {
                            drop(ready_tx.send(Err(format!("SIGTERM handler: {err}"))));
                            return;
                        }
                    };
                    let mut sighup = match signal(SignalKind::hangup()) {
                        Ok(s) => s,
                        Err(err) => {
                            drop(ready_tx.send(Err(format!("SIGHUP handler: {err}"))));
                            return;
                        }
                    };
                    drop(ready_tx.send(Ok(())));
                    loop {
                        tokio::select! {
                            _ = sigint.recv() => {
                                if bg.interrupted.swap(true, Ordering::SeqCst) {
                                    drop(Command::new("kill").args(["-KILL", &process::id().to_string()]).status());
                                    break;
                                }
                                bg.request();
                            }
                            _ = sigterm.recv() => bg.request(),
                            _ = sighup.recv() => bg.request(),
                        }
                    }
                });
            })
            .map_err(Error::Io)?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self { inner }),
            Ok(Err(msg)) => Err(Error::Io(io::Error::other(msg))),
            Err(err) => Err(Error::Io(io::Error::other(format!("signal thread exited early: {err}")))),
        }
    }

    /// Asks for a stop, as a signal would, waking any thread sleeping in [`ShutdownSignal::sleep`].
    pub fn request(&self) {
        self.inner.request();
    }

    /// Wakes any thread sleeping in [`ShutdownSignal::sleep`] without asking for a stop, as a pause or resume does.
    pub fn wake(&self) {
        self.inner.wakes.fetch_add(1, Ordering::SeqCst);
        self.inner.wake.notify_all();
    }

    /// Returns whether a stop was requested.
    #[must_use]
    pub fn requested(&self) -> bool {
        self.inner.requested.load(Ordering::SeqCst)
    }

    /// Sleeps for `duration`, or until a stop is requested or [`ShutdownSignal::wake`] is called.
    pub fn sleep(&self, duration: Duration) {
        let deadline = Instant::now() + duration;
        let Ok(mut guard) = self.inner.wait_lock.lock() else {
            return;
        };
        let wakes = self.inner.wakes.load(Ordering::SeqCst);
        while !self.requested() && self.inner.wakes.load(Ordering::SeqCst) == wakes {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            let Ok((next, _)) = self.inner.wake.wait_timeout(guard, left) else {
                return;
            };
            guard = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::{self, Command};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::ShutdownSignal;

    #[test]
    fn sigterm_requests_a_stop_and_ends_a_sleep_early_without_ending_the_process() {
        // Setup
        let shutdown = ShutdownSignal::install().expect("handlers");
        let before = shutdown.requested();

        // Execute
        let status = Command::new("kill").args(["-TERM", &process::id().to_string()]).status().expect("kill");
        let started = Instant::now();
        shutdown.sleep(Duration::from_secs(60));

        // Assert
        assert!(status.success());
        assert!(!before);
        assert!(shutdown.requested());
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_wake_ends_a_sleep_early_without_asking_for_a_stop() {
        // Setup
        let signal = ShutdownSignal::detached();
        let sleeper = signal.clone();
        let started = Instant::now();
        let slept = thread::spawn(move || sleeper.sleep(Duration::from_secs(30)));
        thread::sleep(Duration::from_millis(50));

        // Execute
        signal.wake();
        slept.join().expect("sleeper");

        // Assert
        assert!(started.elapsed() < Duration::from_secs(10), "the sleep ended at the wake");
        assert!(!signal.requested(), "a wake is not a stop");
    }
}

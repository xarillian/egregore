//! The daemon's stop request: SIGINT, or the SIGHUP and SIGTERM a closing Herdr terminal sends.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::flag;

use egregore_domain::error::Result;

/// How often [`ShutdownSignal::sleep`] checks for a stop request.
const CHECK_EVERY: Duration = Duration::from_millis(200);

/// Records whether the process was asked to stop.
#[derive(Debug, Clone)]
pub struct ShutdownSignal {
    requested: Arc<AtomicBool>,
}

impl ShutdownSignal {
    /// Returns a signal that SIGINT, SIGTERM, and SIGHUP raise in place of ending the process. A second SIGINT, as
    /// from Ctrl-C pressed twice, ends the process with status 1, so a person can stop a daemon stuck in its cleanup.
    /// More SIGTERM and SIGHUP signals change nothing, because a closing Herdr terminal sends both.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_domain::error::Error::Io`] when a handler cannot be installed.
    pub fn install() -> Result<Self> {
        let requested = Arc::new(AtomicBool::new(false));
        let interrupted = Arc::new(AtomicBool::new(false));
        // Register the exit before the flag, so the first SIGINT only sets the flag.
        flag::register_conditional_shutdown(SIGINT, 1, Arc::clone(&interrupted))?;
        flag::register(SIGINT, interrupted)?;
        for signal in [SIGINT, SIGTERM, SIGHUP] {
            flag::register(signal, Arc::clone(&requested))?;
        }
        Ok(Self { requested })
    }

    /// Asks for a stop, as a signal would, so the daemon's interface can stop the daemon it runs in.
    pub fn request(&self) {
        self.requested.store(true, Ordering::SeqCst);
    }

    /// Returns whether a stop was requested.
    #[must_use]
    pub fn requested(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }

    /// Sleeps for `duration`, or until a stop is requested.
    pub fn sleep(&self, duration: Duration) {
        let deadline = Instant::now() + duration;
        while !self.requested() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            thread::sleep(left.min(CHECK_EVERY));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use signal_hook::consts::SIGTERM;
    use signal_hook::low_level::raise;

    use super::ShutdownSignal;

    #[test]
    fn sigterm_requests_a_stop_and_ends_a_sleep_early_without_ending_the_process() {
        // Setup
        let shutdown = ShutdownSignal::install().expect("handlers");
        let before = shutdown.requested();

        // Execute
        raise(SIGTERM).expect("raise");
        let started = Instant::now();
        shutdown.sleep(Duration::from_secs(60));

        // Assert
        assert!(!before);
        assert!(shutdown.requested());
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}

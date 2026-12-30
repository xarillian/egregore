//! Runs work that blocks off the thread that serves the daemon's sockets.

use egregore_factory_rules::error::{Error, Result};

/// Runs `work` on a thread that may block, since git, SQLite, Herdr, the tracker, and the forge all block.
///
/// # Errors
///
/// Returns the error of `work`, and [`Error::Config`] when `work` panics.
pub(crate) async fn off_thread<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|err| Error::Config(err.to_string()))?
}

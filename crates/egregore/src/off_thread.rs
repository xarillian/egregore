//! Runs work that blocks off the thread that serves the daemon's sockets.

use std::path::Path;

use egregore_factory_ledger::{SqliteLedger, StateReader};
use egregore_factory_rules::error::{Error, Result};

/// Runs `work` on a thread that may block, since git, SQLite, Herdr, the tracker, and the forge all block.
///
/// # Errors
///
/// Returns the error of `work`, and [`Error::Config`] when `work` panics.
pub(crate) async fn off_thread<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|err| Error::Config(err.to_string()))?
}

/// Runs `read` on the database at `db_path`, on a thread that may block.
///
/// # Errors
///
/// Returns the error of `read` or of opening the database, and [`Error::Config`] when `read` panics.
pub(crate) async fn read_state<T: Send + 'static>(
    db_path: &Path,
    read: impl FnOnce(&StateReader) -> Result<T> + Send + 'static,
) -> Result<T> {
    let db_path = db_path.to_path_buf();
    off_thread(move || read(&StateReader::open(&db_path)?)).await
}

/// Runs `run` on the ledger at `db_path`, on a thread that may block.
///
/// # Errors
///
/// Returns the error of `run` or of opening the ledger, and [`Error::Config`] when `run` panics.
pub(crate) async fn with_ledger<T: Send + 'static>(
    db_path: &Path,
    run: impl FnOnce(&SqliteLedger) -> Result<T> + Send + 'static,
) -> Result<T> {
    let db_path = db_path.to_path_buf();
    off_thread(move || run(&SqliteLedger::open(&db_path)?)).await
}

//! Runs one Cap'n Proto session against a subsystem's Unix socket from synchronous CLI code.

use std::env;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use capnp::capability::FromClientHook;
use egregore_contracts::divining_capnp as dc;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::xdg::BOARD_SOCKET_ENV;
use egregore_ipc::rpc::{RpcTask, connect_uds};
use tokio::task::LocalSet;

/// Returns the socket the daemon gave the agent this command runs in, or `None` outside an agent. An agent the daemon
/// launched works only through its own socket, never straight on the database.
pub(crate) fn agent_socket() -> Option<PathBuf> {
    env::var_os(BOARD_SOCKET_ENV).filter(|socket| !socket.is_empty()).map(PathBuf::from)
}

/// Runs `op` against the service at `socket`.
///
/// # Errors
///
/// Returns [`Error::Config`] when no daemon answers at `socket` or the runtime cannot start, and the error `op` returns.
pub(crate) fn call<C: FromClientHook, T>(socket: &Path, op: impl AsyncFnOnce(C) -> Result<T>) -> Result<T> {
    block_on_local(async {
        let (service, connection) = connect_uds::<C>(socket)
            .await
            .map_err(|err| Error::Config(format!("no daemon answers at {}: {err}", socket.display())))?;
        disconnect_after(connection, op(service).await).await
    })?
}

/// Runs `op` against the service at `socket`, or returns `None` when nothing accepts the connection.
///
/// # Errors
///
/// Returns the error `op` returns once connected, or [`Error::Config`] if the runtime cannot start.
pub(crate) fn call_if_live<C: FromClientHook, T>(
    socket: &Path,
    op: impl AsyncFnOnce(C) -> Result<T>,
) -> Result<Option<T>> {
    block_on_local(async {
        let Ok((service, connection)) = connect_uds::<C>(socket).await else {
            return Ok(None);
        };
        disconnect_after(connection, op(service).await).await.map(Some)
    })?
}

/// Runs `op` as [`call_if_live`] does, and gives up when it takes longer than `limit`.
///
/// # Errors
///
/// Returns the errors of [`call_if_live`], and [`Error::Config`] when `op` takes longer than `limit`.
pub(crate) fn call_if_live_within<C: FromClientHook, T>(
    socket: &Path,
    limit: Duration,
    op: impl AsyncFnOnce(C) -> Result<T>,
) -> Result<Option<T>> {
    call_if_live(socket, async |service| {
        tokio::time::timeout(limit, op(service)).await.map_err(|_elapsed| {
            Error::Config(format!("the daemon at {} gave no answer within {limit:?}", socket.display()))
        })?
    })
}

/// How long a command waits for a desk, when the daemon calls git, the tracker, or the forge before it answers.
pub(crate) const ANSWER_WITHIN: Duration = Duration::from_secs(120);

/// Returns the refusal of `flag` in a command that goes through an agent's socket, because the daemon `chooses` what the
/// flag would set.
pub(crate) fn refused_flag(flag: &str, chooses: &str) -> Error {
    Error::Validation(format!("{flag} does not work with {BOARD_SOCKET_ENV} set, because the daemon chooses {chooses}"))
}

/// Asks a desk of the daemon at `socket` through `ask`. When the daemon takes the call but gives no answer within `limit`,
/// or its connection drops, the error ends with `unanswered`, because the daemon may have done the work by then.
///
/// # Errors
///
/// Returns [`Error::Config`] when no daemon answers, and the daemon's own error when it refuses or fails.
pub(crate) fn ask_desk<T>(
    socket: &Path,
    limit: Duration,
    unanswered: &str,
    ask: impl AsyncFnOnce(dc::divining_service::Client) -> capnp::Result<T>,
) -> Result<T> {
    let at = format!("{} ({BOARD_SOCKET_ENV})", socket.display());
    let no_answer = || Error::Config(format!("the daemon at {at} gave no answer. {unanswered}"));
    let answered = call_if_live(socket, async |service| match tokio::time::timeout(limit, ask(service)).await {
        Ok(Err(err)) if err.kind == capnp::ErrorKind::Disconnected => Err(no_answer()),
        Ok(answer) => Ok(answer?),
        Err(_elapsed) => Err(no_answer()),
    })?;
    answered.ok_or_else(|| Error::Config(format!("no daemon answers at {at}, so nothing was recorded")))
}

fn block_on_local<F: Future>(session: F) -> Result<F::Output> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| Error::Config(format!("tokio runtime failed: {err}")))?;
    Ok(LocalSet::new().block_on(&runtime, session))
}

async fn disconnect_after<T>(connection: RpcTask, out: T) -> T {
    connection.abort();
    drop(connection.await);
    out
}

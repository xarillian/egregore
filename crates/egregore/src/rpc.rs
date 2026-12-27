//! Runs one Cap'n Proto session against a subsystem's Unix socket from synchronous CLI code.

use std::env;
use std::future::Future;
use std::path::{Path, PathBuf};

use capnp::capability::FromClientHook;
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

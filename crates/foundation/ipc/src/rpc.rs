//! Two-party Cap'n Proto RPC wiring over Tokio streams, UDS listeners, and in-process duplex pairs.

use std::path::Path;
use std::time::Duration;

use capnp::capability::{Client, FromClientHook};
use capnp_rpc::{RpcSystem, rpc_twoparty_capnp, twoparty};
use egregore_contracts::error::Result;
use futures_util::AsyncReadExt as _;
use futures_util::io::{BufReader, BufWriter};
use tokio::io::{AsyncRead, AsyncWrite, duplex};
use tokio::net::UnixStream;
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::compat::TokioAsyncReadCompatExt as _;

use crate::uds::PrivateUnixListener;

/// Task handle driving a Cap'n Proto [`RpcSystem`] to completion on a `LocalSet`.
pub type RpcTask = JoinHandle<std::result::Result<(), capnp::Error>>;

/// Builds a server-side [`RpcSystem`] exposing `bootstrap` over `stream`.
pub fn serve_stream<S>(stream: S, bootstrap: Client) -> RpcSystem<rpc_twoparty_capnp::Side>
where
    S: AsyncRead + AsyncWrite + Unpin + 'static,
{
    rpc_system(stream, rpc_twoparty_capnp::Side::Server, Some(bootstrap))
}

/// Builds a client-side [`RpcSystem`] and its bootstrap capability handle over `stream`.
pub fn connect_stream<S, C>(stream: S) -> (C, RpcSystem<rpc_twoparty_capnp::Side>)
where
    S: AsyncRead + AsyncWrite + Unpin + 'static,
    C: FromClientHook,
{
    let mut system = rpc_system(stream, rpc_twoparty_capnp::Side::Client, None);
    let client: C = system.bootstrap(rpc_twoparty_capnp::Side::Server);
    (client, system)
}

/// Builds an [`RpcSystem`] for the `side` end of a two-party connection over `stream`.
fn rpc_system<S>(
    stream: S,
    side: rpc_twoparty_capnp::Side,
    bootstrap: Option<Client>,
) -> RpcSystem<rpc_twoparty_capnp::Side>
where
    S: AsyncRead + AsyncWrite + Unpin + 'static,
{
    let (reader, writer) = stream.compat().split();
    let network = twoparty::VatNetwork::new(BufReader::new(reader), BufWriter::new(writer), side, Default::default());
    RpcSystem::new(Box::new(network), bootstrap)
}

/// Wait after a failed accept, so a listener that keeps failing does not spin.
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);

/// Handle to a Unix domain socket RPC server running on the current `LocalSet`: its accept loop and its connections.
#[derive(Debug)]
pub struct UdsServerHandle {
    shutdown: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl UdsServerHandle {
    /// Stops the server and waits until its listener and every open connection are closed. A client loses each capability
    /// that it got through its connection.
    pub async fn shutdown(self) {
        let _sent = self.shutdown.send(());
        drop(self.task.await);
    }
}

/// Spawns a Cap'n Proto RPC accept loop for `listener` on the current `LocalSet`.
///
/// Each accepted connection is UID-verified against the socket owner before `make_bootstrap`
/// creates its root capability. A connection lasts at most as long as the server.
pub fn spawn_uds_server<F>(listener: PrivateUnixListener, make_bootstrap: F) -> UdsServerHandle
where
    F: Fn() -> Client + 'static,
{
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel();
    let task = tokio::task::spawn_local(async move {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                accepted = listener.accept_verified() => {
                    match accepted {
                        Ok(stream) => {
                            connections.spawn_local(serve_stream(stream, make_bootstrap()));
                        }
                        // Without file descriptors, accept fails at once and the connection stays queued.
                        Err(_) => tokio::time::sleep(ACCEPT_RETRY_DELAY).await,
                    }
                }
                Some(_ended) = connections.join_next() => {}
            }
        }
        connections.shutdown().await;
    });
    UdsServerHandle { shutdown: shutdown_tx, task }
}

/// Connects to a Cap'n Proto RPC server listening at the Unix socket `path` and spawns its RPC
/// driver task on the current `LocalSet`.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Io`] if connecting to `path` fails.
pub async fn connect_uds<C>(path: &Path) -> Result<(C, RpcTask)>
where
    C: FromClientHook,
{
    let stream = UnixStream::connect(path).await?;
    let (client, rpc_system) = connect_stream(stream);
    let task = tokio::task::spawn_local(rpc_system);
    Ok((client, task))
}

/// Connects an in-process client capability to `bootstrap` over a [`tokio::io::duplex`] stream on
/// the current `LocalSet`, returning the typed client and both RPC driver task handles.
pub fn connect_duplex<C>(bootstrap: Client, buffer_size: usize) -> (C, RpcTask, RpcTask)
where
    C: FromClientHook,
{
    let (client_io, server_io) = duplex(buffer_size);
    let server_rpc = serve_stream(server_io, bootstrap);
    let (client, client_rpc) = connect_stream(client_io);
    let server_task = tokio::task::spawn_local(server_rpc);
    let client_task = tokio::task::spawn_local(client_rpc);
    (client, client_task, server_task)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use capnp::capability::Rc;
    use egregore_contracts::ipc_capnp::{ping, scoped_ping};
    use egregore_test_support::temp_socket_dir;
    use tokio::task::LocalSet;

    use super::{connect_duplex, connect_uds, spawn_uds_server};
    use crate::uds::PrivateUnixListener;

    struct PingImpl;

    struct ScopedPingImpl {
        label: String,
    }

    impl ping::Server for PingImpl {
        async fn ping(self: Rc<Self>, params: ping::PingParams, mut results: ping::PingResults) -> capnp::Result<()> {
            let message = params.get()?.get_message()?.to_str()?.to_owned();
            results.get().set_reply(format!("pong: {message}"));
            Ok(())
        }

        async fn scope(
            self: Rc<Self>,
            params: ping::ScopeParams,
            mut results: ping::ScopeResults,
        ) -> capnp::Result<()> {
            let label = params.get()?.get_label()?.to_str()?.to_owned();
            let scoped: scoped_ping::Client = capnp_rpc::new_client(ScopedPingImpl { label });
            results.get().set_scoped(scoped);
            Ok(())
        }
    }

    impl scoped_ping::Server for ScopedPingImpl {
        async fn ping(
            self: Rc<Self>,
            params: scoped_ping::PingParams,
            mut results: scoped_ping::PingResults,
        ) -> capnp::Result<()> {
            let message = params.get()?.get_message()?.to_str()?.to_owned();
            results.get().set_reply(format!("[{}] pong: {message}", self.label));
            Ok(())
        }
    }

    async fn exercise_ping_and_scope(client: &ping::Client, label: &str) -> (String, String) {
        let mut ping_req = client.ping_request();
        ping_req.get().set_message("hello");
        let ping_resp = ping_req.send().promise.await.expect("ping response");
        let top_reply =
            ping_resp.get().expect("ping results").get_reply().expect("reply text").to_str().expect("utf8").to_owned();

        let mut scope_req = client.scope_request();
        scope_req.get().set_label(label);
        let scope_resp = scope_req.send().promise.await.expect("scope response");
        let scoped = scope_resp.get().expect("scope results").get_scoped().expect("scoped capability");

        let mut scoped_req = scoped.ping_request();
        scoped_req.get().set_message("status");
        let scoped_resp = scoped_req.send().promise.await.expect("scoped ping response");
        let scoped_reply = scoped_resp
            .get()
            .expect("scoped results")
            .get_reply()
            .expect("scoped reply")
            .to_str()
            .expect("utf8")
            .to_owned();

        (top_reply, scoped_reply)
    }

    #[tokio::test]
    async fn uds_ping_and_capability_delegation_on_local_set() {
        // Setup
        let dir = temp_socket_dir("rpc-uds");
        let sock = dir.join("ping.sock");
        let local = LocalSet::new();

        // Execute
        let (top_reply, scoped_reply) = local
            .run_until(async {
                let listener = PrivateUnixListener::bind(&sock).expect("bind uds listener");
                let server = spawn_uds_server(listener, || {
                    let root: ping::Client = capnp_rpc::new_client(PingImpl);
                    root.client
                });

                let (client, client_task) = connect_uds::<ping::Client>(&sock).await.expect("connect uds");
                let replies = exercise_ping_and_scope(&client, "worker-1").await;

                drop(client);
                client_task.abort();
                drop(client_task.await);
                server.shutdown().await;
                replies
            })
            .await;

        // Assert
        assert_eq!(top_reply, "pong: hello");
        assert_eq!(scoped_reply, "[worker-1] pong: status");
        assert!(!sock.exists());

        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn an_open_connection_and_its_capabilities_end_with_the_server() {
        // Setup
        let dir = temp_socket_dir("rpc-uds-shutdown");
        let sock = dir.join("ping.sock");

        // Execute
        let (before, after) = LocalSet::new()
            .run_until(async {
                let listener = PrivateUnixListener::bind(&sock).expect("bind uds listener");
                let server = spawn_uds_server(listener, || {
                    let root: ping::Client = capnp_rpc::new_client(PingImpl);
                    root.client
                });
                let (client, _client_task) = connect_uds::<ping::Client>(&sock).await.expect("connect uds");
                let mut scope = client.scope_request();
                scope.get().set_label("held");
                let scoped = scope.send().promise.await.expect("scope");
                let scoped = scoped.get().expect("results").get_scoped().expect("scoped capability");
                let call = async || {
                    let (mut root, mut held) = (client.ping_request(), scoped.ping_request());
                    root.get().set_message("hello");
                    held.get().set_message("hello");
                    [root.send().promise.await.is_ok(), held.send().promise.await.is_ok()]
                };

                let before = call().await;
                server.shutdown().await;
                (before, call().await)
            })
            .await;

        // Assert
        assert_eq!(before, [true, true]);
        assert_eq!(after, [false, false]);
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn duplex_ping_and_capability_delegation_on_local_set() {
        // Setup
        let local = LocalSet::new();

        // Execute
        let (top_reply, scoped_reply) = local
            .run_until(async {
                let root: ping::Client = capnp_rpc::new_client(PingImpl);
                let (client, client_task, server_task) = connect_duplex::<ping::Client>(root.client, 4096);
                let replies = exercise_ping_and_scope(&client, "inproc").await;

                drop(client);
                client_task.abort();
                server_task.abort();
                drop(client_task.await);
                drop(server_task.await);
                replies
            })
            .await;

        // Assert
        assert_eq!(top_reply, "pong: hello");
        assert_eq!(scoped_reply, "[inproc] pong: status");
    }

    #[tokio::test]
    async fn direct_local_set_capability_call_without_serialization() {
        // Setup
        let local = LocalSet::new();

        // Execute
        let (top_reply, scoped_reply) = local
            .run_until(async {
                let client: ping::Client = capnp_rpc::new_client(PingImpl);
                exercise_ping_and_scope(&client, "direct").await
            })
            .await;

        // Assert
        assert_eq!(top_reply, "pong: hello");
        assert_eq!(scoped_reply, "[direct] pong: status");
    }
}

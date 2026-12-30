//! The `KeyDesk` capability, and the thread that serves it on `keys.sock`.

use std::path::Path;
use std::sync::{Arc, mpsc};
use std::thread;

use capnp::capability::Rc;
use egregore_contracts::keys::Password;
use egregore_contracts::keys_capnp::key_desk;
use egregore_contracts::wire::keys::{write_page, write_unlocking};
use egregore_factory_rules::error::{Error, Result};
use egregore_ipc::rpc::spawn_uds_server;
use egregore_ipc::uds::PrivateUnixListener;
use tokio::sync::oneshot;
use tokio::task::{LocalSet, spawn_blocking, spawn_local};

use super::KeyDesk;

/// Serves a [`KeyDesk`] until it drops.
pub(crate) struct KeyDeskHost {
    stop: Option<oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl KeyDeskHost {
    /// Serves `desk` at `socket` on a thread of its own.
    ///
    /// # Errors
    ///
    /// Returns an error when another daemon already serves there, or the socket cannot be made private.
    pub(crate) fn start(desk: Arc<KeyDesk>, socket: &Path) -> Result<Self> {
        let (stop, stopped) = oneshot::channel();
        let (ready, is_ready) = mpsc::channel();
        let socket = socket.to_path_buf();
        let thread = thread::Builder::new()
            .name("egregore-keys".to_owned())
            .spawn(move || serve(desk, &socket, &ready, stopped))?;
        is_ready
            .recv()
            .map_err(|err| Error::Config(format!("the key desk's thread exited before it was ready: {err}")))??;
        Ok(Self { stop: Some(stop), thread: Some(thread) })
    }
}

impl Drop for KeyDeskHost {
    fn drop(&mut self) {
        // Dropping the sender stops the thread too.
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            drop(thread.join());
        }
    }
}

/// Serves until `stopped` fires or its sender drops, first telling `ready` whether the socket bound.
fn serve(desk: Arc<KeyDesk>, socket: &Path, ready: &mpsc::Sender<Result<()>>, stopped: oneshot::Receiver<()>) {
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(err) => return drop(ready.send(Err(err.into()))),
    };
    LocalSet::new().block_on(&runtime, async move {
        let listener = match PrivateUnixListener::bind(socket) {
            Ok(listener) => listener,
            Err(err) => return drop(ready.send(Err(err))),
        };
        let client: key_desk::Client = capnp_rpc::new_client(KeyDeskServer(desk));
        let server = spawn_uds_server(listener, move |_peer| client.clone().client);
        drop(ready.send(Ok(())));
        drop(stopped.await);
        server.shutdown().await;
    });
    // A password manager that still runs must not hold up the daemon's exit.
    runtime.shutdown_background();
}

struct KeyDeskServer(Arc<KeyDesk>);

impl KeyDeskServer {
    /// Runs `op`, which waits for programs, away from the thread that serves.
    async fn run<T: Send + 'static>(&self, op: impl FnOnce(&Arc<KeyDesk>) -> T + Send + 'static) -> capnp::Result<T> {
        let desk = Arc::clone(&self.0);
        spawn_blocking(move || op(&desk)).await.map_err(|err| capnp::Error::failed(err.to_string()))
    }

    /// Runs `change` as [`Self::run`] does, answering with the reason when it fails, and forgets the value it replaced
    /// once nothing can undo it.
    async fn change(&self, change: impl FnOnce(&Arc<KeyDesk>) -> Result<()> + Send + 'static) -> capnp::Result<()> {
        self.run(change).await?.map_err(|err| capnp::Error::from(Error::Validation(err.into_reason())))?;
        let desk = Arc::clone(&self.0);
        spawn_local(async move {
            if let Some(left) = desk.forget_expired() {
                tokio::time::sleep(left).await;
                desk.forget_expired();
            }
        });
        Ok(())
    }
}

impl key_desk::Server for KeyDeskServer {
    async fn page(self: Rc<Self>, _: key_desk::PageParams, mut results: key_desk::PageResults) -> capnp::Result<()> {
        let page = self.run(KeyDesk::page).await?;
        write_page(results.get().init_page(), &page);
        Ok(())
    }

    async fn save(self: Rc<Self>, params: key_desk::SaveParams, _: key_desk::SaveResults) -> capnp::Result<()> {
        let params = params.get()?;
        let (name, text) = (params.get_name()?.to_string()?, params.get_text()?.to_string()?);
        self.change(move |desk| desk.save(&name, &text)).await
    }

    async fn remove(self: Rc<Self>, params: key_desk::RemoveParams, _: key_desk::RemoveResults) -> capnp::Result<()> {
        let name = params.get()?.get_name()?.to_string()?;
        self.change(move |desk| desk.remove(&name)).await
    }

    async fn undo(self: Rc<Self>, params: key_desk::UndoParams, _: key_desk::UndoResults) -> capnp::Result<()> {
        let id = params.get()?.get_id();
        self.change(move |desk| desk.undo(id)).await
    }

    async fn unlock(
        self: Rc<Self>,
        params: key_desk::UnlockParams,
        mut results: key_desk::UnlockResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let manager = params.get_manager()?.into();
        let typed = Password::new(params.get_password()?.to_string()?);
        let unlocking = self.run(move |desk| desk.unlock(manager, &typed)).await?;
        write_unlocking(results.get(), &unlocking);
        Ok(())
    }

    async fn skip(self: Rc<Self>, params: key_desk::SkipParams, _: key_desk::SkipResults) -> capnp::Result<()> {
        let manager = params.get()?.get_manager()?.into();
        self.run(move |desk| desk.skip(manager)).await
    }
}

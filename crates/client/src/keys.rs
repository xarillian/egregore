//! The calls egregore's window makes on `keys.sock`, through [`kc::key_desk::Client`].

use egregore_contracts::error::Result;
use egregore_contracts::keys::{KeyPage, Password, PasswordManager, Unlocking};
use egregore_contracts::keys_capnp as kc;
use egregore_contracts::wire::keys::{read_page, read_unlocking};

/// Returns where each key is kept, the password manager the start waits for, and the change that can be undone.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC or decode failure.
pub async fn rpc_key_page(desk: &kc::key_desk::Client) -> Result<KeyPage> {
    let resp = desk.page_request().send().promise.await?;
    read_page(resp.get()?.get_page()?)
}

/// Keeps `text` as the key `name`: a value in the system keyring, a password manager reference in `secrets.env`.
///
/// # Errors
///
/// Returns why the daemon could not keep the key, which leaves it as it was.
pub async fn rpc_save_key(desk: &kc::key_desk::Client, name: &str, text: &str) -> Result<()> {
    let mut req = desk.save_request();
    req.get().set_name(name);
    req.get().set_text(text);
    req.send().promise.await?;
    Ok(())
}

/// Removes the key `name` from the system keyring and from `secrets.env`.
///
/// # Errors
///
/// Returns why the daemon could not remove the key, which leaves it as it was.
pub async fn rpc_remove_key(desk: &kc::key_desk::Client, name: &str) -> Result<()> {
    let mut req = desk.remove_request();
    req.get().set_name(name);
    req.send().promise.await?;
    Ok(())
}

/// Puts back what the change `id` replaced.
///
/// # Errors
///
/// Returns an error when the change can no longer be undone.
pub async fn rpc_undo_key(desk: &kc::key_desk::Client, id: u64) -> Result<()> {
    let mut req = desk.undo_request();
    req.get().set_id(id);
    req.send().promise.await?;
    Ok(())
}

/// Unlocks `manager` with what the operator `typed` and has the daemon read the keys it needs. 1Password ignores the
/// text.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC or decode failure.
pub async fn rpc_unlock(desk: &kc::key_desk::Client, manager: PasswordManager, typed: &Password) -> Result<Unlocking> {
    let mut req = desk.unlock_request();
    req.get().set_manager(manager.into());
    req.get().set_password(typed.expose());
    let resp = req.send().promise.await?;
    read_unlocking(resp.get()?)
}

/// Lets the daemon start without `manager`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](egregore_contracts::Error::Ipc) on RPC failure.
pub async fn rpc_skip_unlock(desk: &kc::key_desk::Client, manager: PasswordManager) -> Result<()> {
    let mut req = desk.skip_request();
    req.get().set_manager(manager.into());
    req.send().promise.await?;
    Ok(())
}

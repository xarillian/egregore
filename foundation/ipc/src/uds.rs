//! Owner-only Unix domain socket listener with `SO_PEERCRED` UID verification.

use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::{Path, PathBuf};

use egregore_contracts::error::{Error, Result};
use tokio::net::{UnixListener, UnixStream};

/// Kernel-reported credentials of a connected Unix domain socket peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerCredentials {
    pub uid: u32,
    pub gid: u32,
    pub pid: Option<i32>,
}

/// Checks that `peer.uid` matches `expected_uid`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] when the peer UID does not match `expected_uid`.
pub fn verify_same_uid(peer: PeerCredentials, expected_uid: u32) -> Result<()> {
    if peer.uid != expected_uid {
        return Err(Error::Ipc(format!("rejected peer UID {}; expected UID {expected_uid}", peer.uid)));
    }
    Ok(())
}

/// Unix domain socket bound inside a `0700` directory with `0600` socket permissions.
///
/// Dropping this handle removes the socket file so the next server starts cleanly.
#[derive(Debug)]
pub struct PrivateUnixListener {
    listener: UnixListener,
    path: PathBuf,
    owner_uid: u32,
}

impl PrivateUnixListener {
    /// Creates the parent directory with mode `0700`, refuses an active listener at `path`,
    /// removes a stale socket file if present, binds `path` with mode `0600`, and records the
    /// socket owner UID.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `path` has no parent directory or another server is already
    /// listening there, and [`Error::Io`] if directory, permission, or bind operations fail.
    pub fn bind(path: &Path) -> Result<Self> {
        let dir = path.parent().ok_or_else(|| Error::Config(format!("{} has no directory", path.display())))?;
        fs::create_dir_all(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        if path.exists() {
            if StdUnixStream::connect(path).is_ok() {
                return Err(Error::Config(format!("another server already listens at {}", path.display())));
            }
            fs::remove_file(path)?;
        }
        let listener = UnixListener::bind(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        let owner_uid = fs::metadata(path)?.uid();
        Ok(Self { listener, path: path.to_path_buf(), owner_uid })
    }

    /// Accepts the next incoming stream and verifies its peer UID matches the socket owner.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if accepting or reading peer credentials fails, or [`Error::Ipc`] if
    /// the peer UID does not match [`Self::owner_uid`].
    pub async fn accept_verified(&self) -> Result<(UnixStream, PeerCredentials)> {
        let (stream, _addr) = self.listener.accept().await?;
        let cred = stream.peer_cred()?;
        let peer = PeerCredentials { uid: cred.uid(), gid: cred.gid(), pid: cred.pid() };
        verify_same_uid(peer, self.owner_uid)?;
        Ok((stream, peer))
    }

    /// Returns the filesystem path of the bound socket.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the UID that owns the bound socket file.
    #[must_use]
    pub const fn owner_uid(&self) -> u32 {
        self.owner_uid
    }
}

impl Drop for PrivateUnixListener {
    fn drop(&mut self) {
        drop(fs::remove_file(&self.path));
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::UnixListener as StdUnixListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use egregore_contracts::error::Error;

    use super::{PeerCredentials, PrivateUnixListener, verify_same_uid};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_socket_dir(label: &str) -> PathBuf {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("eg-ipc-{label}-{}-{seq}", std::process::id()))
    }

    #[test]
    fn verify_same_uid_accepts_matching_and_rejects_mismatched_uid() {
        // Setup
        let matching = PeerCredentials { uid: 1000, gid: 1000, pid: Some(42) };
        let mismatched = PeerCredentials { uid: 1001, gid: 1001, pid: None };

        // Execute / Assert
        assert!(verify_same_uid(matching, 1000).is_ok());
        assert!(matches!(verify_same_uid(mismatched, 1000), Err(Error::Ipc(_))));
    }

    #[tokio::test]
    async fn bind_sets_private_permissions_and_drop_removes_socket() {
        // Setup
        let dir = temp_socket_dir("perms");
        let sock = dir.join("test.sock");

        // Execute
        let listener = PrivateUnixListener::bind(&sock).expect("bind socket");
        let dir_mode = fs::metadata(&dir).expect("dir metadata").permissions().mode() & 0o777;
        let sock_meta = fs::metadata(&sock).expect("sock metadata");
        let sock_mode = sock_meta.permissions().mode() & 0o777;
        let sock_uid = std::os::unix::fs::MetadataExt::uid(&sock_meta);
        let exists_while_alive = sock.exists();
        assert_eq!(listener.path(), sock.as_path());
        assert_eq!(listener.owner_uid(), sock_uid);
        drop(listener);

        // Assert
        assert_eq!(dir_mode, 0o700);
        assert_eq!(sock_mode, 0o600);
        assert!(exists_while_alive);
        assert!(!sock.exists());

        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn bind_replaces_stale_socket_and_refuses_active_listener() {
        // Setup
        let dir = temp_socket_dir("stale");
        fs::create_dir_all(&dir).expect("create temp dir");
        let sock = dir.join("svc.sock");
        let active = StdUnixListener::bind(&sock).expect("bind active listener");

        // Execute / Assert: active listener must be refused.
        let active_err = PrivateUnixListener::bind(&sock).expect_err("active socket must fail");
        assert!(matches!(active_err, Error::Config(_)));

        // Drop listener without removing the file to leave a stale socket.
        drop(active);
        assert!(sock.exists());

        let replaced = PrivateUnixListener::bind(&sock).expect("stale socket must be replaced");
        drop(replaced);
        assert!(!sock.exists());

        drop(fs::remove_dir_all(&dir));
    }
}

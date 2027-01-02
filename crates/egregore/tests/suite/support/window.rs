//! A stand-in for egregore's window, without which the daemon does not run.

use std::fs;
use std::io::{self, BufRead as _, BufReader, ErrorKind, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;

/// Opens a window whose socket is in `home`, and returns that socket. The window stays open until the test process ends.
pub(crate) fn open_window(home: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(home)?;
    let socket = home.join("open-window.sock");
    match fs::remove_file(&socket) {
        Err(failure) if failure.kind() != ErrorKind::NotFound => return Err(failure),
        Ok(()) | Err(_) => {}
    }
    let window = UnixListener::bind(&socket)?;
    thread::spawn(move || {
        let mut links = Vec::new();
        for daemon in window.incoming() {
            links.push(daemon.and_then(accept));
        }
    });
    Ok(socket)
}

/// Accepts `daemon` as the window does. The daemon stops when the returned stream drops.
pub(crate) fn accept(mut daemon: UnixStream) -> io::Result<UnixStream> {
    BufReader::new(daemon.try_clone()?).read_line(&mut String::new())?;
    daemon.write_all(b"{\"ok\":true}\n")?;
    Ok(daemon)
}

//! The daemon's credential socket. Agents' tools ask it for a credential instead of holding secrets, as `ssh-agent`
//! answers for the keys it holds. The daemon reads the secrets file once, and agents never see what it read.
//!
//! The socket sits in a directory only its owner can open, and that directory is its whole access control. Any process
//! of the operator's user may ask, and no process of another user may. A request is one line naming a credential,
//! `ready`, or `warnings`, which asks for what the daemon could not set up at startup as a JSON array of strings. The
//! answer is one line, `ok <value>` or `err <reason>`.

use std::fs;
use std::io::{self, BufRead as _, BufReader, ErrorKind, Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use egregore_domain::error::{Error, Result};
use egregore_domain::secrets::Credential;

use crate::xdg_path;

/// The word that asks whether the daemon is serving, answered `ok ready`.
const READY: &str = "ready";
/// The word that asks for the daemon's startup warnings.
const WARNINGS: &str = "warnings";
/// Bounds a request line, which only ever names a credential.
const MAX_REQUEST_BYTES: u64 = 64;
/// How long the daemon waits for a client to send its request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a client waits for its answer, which may mean minting a token over HTTP.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

/// Makes the credential an agent's tool asks for.
pub type Issuer = Box<dyn Fn(Credential) -> Result<String> + Send + 'static>;

/// Returns the socket's path, `$XDG_RUNTIME_DIR/egregore/broker.sock` (`~/.cache/egregore/broker.sock` without one).
///
/// # Errors
///
/// Returns [`Error::Config`] when neither `XDG_RUNTIME_DIR` nor `HOME` is set.
pub fn socket_path() -> Result<PathBuf> {
    xdg_path("XDG_RUNTIME_DIR", &[".cache"], "broker.sock", "the credential socket")
}

/// A socket being served. Dropping it removes the socket file, so the next daemon finds no stale one.
#[derive(Debug)]
pub struct Serving {
    path: PathBuf,
}

impl Drop for Serving {
    fn drop(&mut self) {
        drop(fs::remove_file(&self.path));
    }
}

/// Serves credentials from `issue` at `path` on a background thread for as long as the returned [`Serving`] lives.
///
/// # Errors
///
/// Returns [`Error::Config`] when another process already serves at `path`, and [`Error::Io`] when the socket or its
/// directory cannot be made private.
pub fn serve(path: &Path, issue: Issuer, warnings: &[String]) -> Result<Serving> {
    let listener = bind_private(path)?;
    let warnings = serde_json::to_string(warnings).map_err(|err| Error::Config(err.to_string()))?;
    thread::spawn(move || {
        for stream in listener.incoming() {
            let outcome = stream.map_err(Error::from).and_then(|stream| answer(stream, &issue, &warnings));
            if let Err(err) = outcome {
                drop(writeln!(io::stderr().lock(), "credential socket: {err}"));
            }
        }
    });
    Ok(Serving { path: path.to_path_buf() })
}

/// Asks the daemon at `path` for `credential`. Returns `None` when no daemon is serving there.
///
/// # Errors
///
/// Returns [`Error::Config`] with the daemon's reason when it cannot make the credential, and [`Error::Io`] when the
/// exchange breaks off.
pub fn request(path: &Path, credential: Credential) -> Result<Option<String>> {
    ask(path, credential.as_str())
}

/// Returns what the daemon serving at `path` could not set up at startup, or nothing when no daemon serves there.
///
/// # Errors
///
/// Returns an error when the daemon cannot be reached or answers with something other than a list of warnings.
pub fn startup_warnings(path: &Path) -> Result<Vec<String>> {
    match ask(path, WARNINGS)? {
        Some(warnings) => serde_json::from_str(&warnings)
            .map_err(|err| Error::Config(format!("the egregore daemon's warnings are unreadable: {err}"))),
        None => Ok(Vec::new()),
    }
}

/// Returns whether a daemon is serving credentials at `path`.
#[must_use]
pub fn is_serving(path: &Path) -> bool {
    matches!(ask(path, READY), Ok(Some(_)))
}

fn bind_private(path: &Path) -> Result<UnixListener> {
    let dir = path.parent().ok_or_else(|| Error::Config(format!("{} has no directory", path.display())))?;
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    if path.exists() {
        if UnixStream::connect(path).is_ok() {
            return Err(Error::Config(format!(
                "another egregore daemon already serves credentials at {}",
                path.display()
            )));
        }
        fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

fn answer(stream: UnixStream, issue: &Issuer, warnings: &str) -> Result<()> {
    stream.set_read_timeout(Some(REQUEST_TIMEOUT))?;
    let mut word = String::new();
    BufReader::new(&stream).take(MAX_REQUEST_BYTES).read_line(&mut word)?;
    let word = word.trim();
    // A process that only checks whether the socket is live connects and hangs up without asking.
    if word.is_empty() {
        return Ok(());
    }
    let reply = match word {
        READY => "ok ready".to_owned(),
        WARNINGS => format!("ok {warnings}"),
        _ => match Credential::named(word).map(issue) {
            Some(Ok(value)) => format!("ok {value}"),
            Some(Err(err)) => format!("err {}", one_line(&err.to_string())),
            None => format!("err `{}` is not a credential the daemon serves", one_line(word)),
        },
    };
    let mut stream = stream;
    writeln!(stream, "{reply}")?;
    Ok(())
}

fn ask(path: &Path, word: &str) -> Result<Option<String>> {
    let mut stream = match UnixStream::connect(path) {
        Ok(stream) => stream,
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    stream.set_read_timeout(Some(ANSWER_TIMEOUT))?;
    writeln!(stream, "{word}")?;
    let mut reply = String::new();
    BufReader::new(&stream).read_line(&mut reply)?;
    let reply = reply.trim_end_matches(['\r', '\n']);
    if let Some(value) = reply.strip_prefix("ok ") {
        return Ok(Some(value.to_owned()));
    }
    match reply.strip_prefix("err ") {
        Some(reason) => {
            Err(Error::Config(format!("the egregore daemon could not make the {word} credential: {reason}")))
        }
        None => Err(Error::Config(format!("the egregore daemon answered `{word}` with something unreadable"))),
    }
}

fn one_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

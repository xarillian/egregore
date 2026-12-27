//! The daemon's credential socket. Agents' tools ask it for a credential instead of holding secrets, as `ssh-agent`
//! answers for the keys it holds. The daemon reads the secrets file once, and agents never see what it read.
//!
//! The socket sits in a directory only its owner can open, and that directory is its whole access control. Any process
//! of the operator's user may ask, and no process of another user may. A request is one line naming a credential,
//! `ready`, `warnings`, which asks for what the daemon could not set up at startup as a JSON array of strings, or
//! `build`, which asks which executable the daemon started from. The answer is one line, `ok <value>` or
//! `err <reason>`.

use std::fs;
use std::io::{self, BufRead as _, BufReader, ErrorKind, Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use egregore_config::secrets::Credential;
use egregore_contracts::error::{Error, Result};

use crate::build_stamp::BuildStamp;
use crate::xdg_path;

/// The word that asks whether the daemon is serving, answered `ok ready`.
const READY: &str = "ready";
/// The word that asks for the daemon's startup warnings.
const WARNINGS: &str = "warnings";
/// The word that asks which build the daemon runs, answered with its [`BuildStamp`] line.
const BUILD: &str = "build";
/// Bounds a request line, which only ever names a credential.
const MAX_REQUEST_BYTES: u64 = 64;
/// How long the daemon waits for a client to send its request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a client waits for its answer, which may mean minting a token over HTTP.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

/// Makes the credential an agent's tool asks for.
pub type Issuer = Box<dyn Fn(Credential) -> Result<String> + Send + 'static>;

/// Returns the socket's path, `$XDG_RUNTIME_DIR/egregore/broker/broker.sock` (under `~/.cache` without one).
///
/// The directory holds nothing else, because a sandbox mounts it whole.
///
/// # Errors
///
/// Returns [`Error::Config`] when neither `XDG_RUNTIME_DIR` nor `HOME` is set.
pub fn socket_path() -> Result<PathBuf> {
    xdg_path("XDG_RUNTIME_DIR", &[".cache"], "broker/broker.sock", "the credential socket")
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

/// What the daemon knows about itself once it has started, and answers for on the socket.
#[derive(Debug)]
pub struct Startup<'a> {
    /// What the daemon could not set up.
    pub warnings: &'a [String],
    /// The executable the daemon started from.
    pub build: &'a BuildStamp,
}

/// Serves credentials from `issue` at `path` on a background thread for as long as the returned [`Serving`] lives.
///
/// # Errors
///
/// Returns [`Error::Config`] when another process already serves at `path`, and [`Error::Io`] when the socket or its
/// directory cannot be made private.
pub fn serve(path: &Path, issue: Issuer, startup: &Startup<'_>) -> Result<Serving> {
    let listener = bind_private(path)?;
    let facts = Facts {
        warnings: serde_json::to_string(startup.warnings).map_err(|err| Error::Config(err.to_string()))?,
        build: one_line(&startup.build.to_line()),
    };
    thread::spawn(move || {
        for stream in listener.incoming() {
            let outcome = stream.map_err(Error::from).and_then(|stream| answer(stream, &issue, &facts));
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

/// Which build a running daemon runs, as far as it can say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonBuild {
    /// The executable the daemon started from, as it was then.
    Stamped(BuildStamp),
    /// The daemon predates the `build` question, so it runs a build older than any that can ask it.
    Predates,
}

impl DaemonBuild {
    /// Returns the executable the daemon is older than, or `None` while it runs the one it started from.
    ///
    /// # Errors
    ///
    /// Returns an error when the daemon's executable, or this process's, cannot be read.
    pub fn newer_binary(&self) -> Result<Option<PathBuf>> {
        match self {
            Self::Stamped(stamp) => Ok(stamp.is_replaced()?.then(|| stamp.path().to_path_buf())),
            Self::Predates => Ok(Some(BuildStamp::current()?.path().to_path_buf())),
        }
    }
}

/// Returns which build the daemon serving at `path` runs, or `None` when no daemon serves there.
///
/// # Errors
///
/// Returns an error when the daemon cannot be reached or its answer is unreadable.
pub fn daemon_build(path: &Path) -> Result<Option<DaemonBuild>> {
    match exchange(path, BUILD)? {
        None => Ok(None),
        Some(Reply::Ok(stamp)) => Ok(Some(DaemonBuild::Stamped(BuildStamp::from_line(&stamp)?))),
        // A daemon that refuses the word does not know it.
        Some(Reply::Err(_)) => Ok(Some(DaemonBuild::Predates)),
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

/// The startup facts the daemon answers with, each already one line.
struct Facts {
    warnings: String,
    build: String,
}

fn answer(stream: UnixStream, issue: &Issuer, facts: &Facts) -> Result<()> {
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
        WARNINGS => format!("ok {}", facts.warnings),
        BUILD => format!("ok {}", facts.build),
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
    match exchange(path, word)? {
        None => Ok(None),
        Some(Reply::Ok(value)) => Ok(Some(value)),
        Some(Reply::Err(reason)) => {
            Err(Error::Config(format!("the egregore daemon could not make the {word} credential: {reason}")))
        }
    }
}

/// The daemon's answer to one request.
enum Reply {
    Ok(String),
    Err(String),
}

/// Sends `word` to the daemon at `path` and returns its answer, or `None` when no daemon serves there.
fn exchange(path: &Path, word: &str) -> Result<Option<Reply>> {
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
        return Ok(Some(Reply::Ok(value.to_owned())));
    }
    match reply.strip_prefix("err ") {
        Some(reason) => Ok(Some(Reply::Err(reason.to_owned()))),
        None => Err(Error::Config(format!("the egregore daemon answered `{word}` with something unreadable"))),
    }
}

fn one_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

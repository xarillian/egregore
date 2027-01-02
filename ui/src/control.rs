//! `egregore-ui do <command> [--arg value ... | json]`, `egregore-ui ls`, `egregore-ui commands`
//! and `egregore-ui status`: drive a running window from a shell (agents, tests)
//! over `$EGREGORE_UI_HOME/egregore-ui.sock`, one JSON line each way.

use crate::mods::{self, Request};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
#[cfg(unix)]
use std::os::unix::io::AsRawFd as _;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(windows)]
use uds_windows::{UnixListener, UnixStream};

/// Tells a terminal which window started it, by the path of that window's socket.
pub const WINDOW_ENV: &str = "EGREGORE_WINDOW";

pub fn socket() -> PathBuf {
    mods::app_dir().join("egregore-ui.sock")
}

/// The window a command goes to: that of the `home` it names, else the `window` it runs in, else the default one.
fn command_socket(home: Option<&Path>, window: Option<&Path>) -> PathBuf {
    match (home, window) {
        (Some(home), _) => home.join("egregore-ui.sock"),
        (None, Some(window)) => window.to_owned(),
        (None, None) => socket(),
    }
}

/// Serves the socket for this window. A live socket means another window owns this home.
pub fn listen(tx: async_channel::Sender<Request>) {
    let path = socket();
    if UnixStream::connect(&path).is_ok() {
        tracing::warn!("another egregore is serving {}; `egregore-ui do` goes there", path.display());
        return;
    }
    let listener = match bind_listener(&path) {
        Ok(l) => l,
        Err(e) => return tracing::warn!("cannot serve {}: {e}", path.display()),
    };
    let _ = std::thread::Builder::new().name("egregore-ui-control".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            let tx = tx.clone();
            std::thread::spawn(move || serve(stream, tx));
        }
    });
}

/// Binds the control socket at `path`, restricting permissions to the current user on Unix.
fn bind_listener(path: &Path) -> std::io::Result<UnixListener> {
    if let Some(dir) = path.parent()
        && !dir.exists()
    {
        std::fs::create_dir_all(dir)?;
        #[cfg(unix)]
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let listener = UnixListener::bind(path)?;
    #[cfg(unix)]
    if let Err(err) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
        drop(std::fs::remove_file(path));
        return Err(err);
    }
    Ok(listener)
}

#[cfg(unix)]
fn peer_uid(stream: &UnixStream) -> std::io::Result<libc::uid_t> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
        let mut len = libc::socklen_t::try_from(std::mem::size_of::<libc::ucred>())
            .map_err(|err| std::io::Error::other(err.to_string()))?;
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut cred).cast::<libc::c_void>(),
                &raw mut len,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(cred.uid)
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        let mut euid: libc::uid_t = 0;
        let mut egid: libc::gid_t = 0;
        let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &raw mut euid, &raw mut egid) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(euid)
    }
}

#[cfg(unix)]
fn is_same_uid(peer: libc::uid_t, expected: libc::uid_t) -> bool {
    peer == expected
}

#[cfg(unix)]
fn is_own_peer(stream: &UnixStream) -> bool {
    let expected = unsafe { libc::geteuid() };
    match peer_uid(stream) {
        Ok(uid) if is_same_uid(uid, expected) => true,
        Ok(uid) => {
            tracing::warn!("rejected control socket connection from UID {uid} (expected {expected})");
            false
        }
        Err(err) => {
            tracing::warn!("rejected control socket connection: cannot read peer UID: {err}");
            false
        }
    }
}

fn serve(stream: UnixStream, tx: async_channel::Sender<Request>) {
    #[cfg(unix)]
    if !is_own_peer(&stream) {
        return;
    }
    let mut line = String::new();
    let mut reader = BufReader::new(&stream);
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let reply = match serde_json::from_str::<Value>(&line) {
        // The daemon stops when this connection ends, so hold it until the daemon hangs up or this process ends.
        Ok(cmd) if cmd.get("daemon").is_some() => {
            if (&stream).write_all(b"{\"ok\":true}\n").is_ok() {
                let _ = std::io::copy(&mut reader, &mut std::io::sink());
            }
            return;
        }
        Ok(cmd) => {
            let timeout = Duration::from_secs(if cmd.get("shot").is_some() { 30 } else { 5 });
            let (reply_tx, reply_rx) = std::sync::mpsc::channel();
            let _ = tx.send_blocking(Request::Control { cmd, reply: reply_tx });
            reply_rx.recv_timeout(timeout).unwrap_or_else(|_| json!({ "error": "the window did not answer" }))
        }
        Err(e) => json!({ "error": format!("bad request: {e}") }),
    };
    let _ = (&stream).write_all(format!("{reply}\n").as_bytes());
}

/// One egregore per home: a second launch brings the running window to the
/// front and quits. True when one is running (even one too busy to answer:
/// a second window would ring every alert twice).
pub fn raise_running() -> bool {
    raise_running_at(&socket())
}

fn raise_running_at(path: &std::path::Path) -> bool {
    let Ok(mut stream) = UnixStream::connect(path) else { return false };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    if stream.write_all(format!("{}\n", json!({ "raise": true })).as_bytes()).is_ok() {
        let _ = BufReader::new(&stream).read_line(&mut String::new());
    }
    true
}

/// The client side; returns the process exit code.
pub fn client(args: &[String]) -> i32 {
    if args == ["commands"] {
        println!("{}", serde_json::to_string_pretty(&crate::commands::listing()).unwrap());
        return 0;
    }
    let cmd = match args {
        [verb, rest @ ..] if verb == "shot" && rest.len() <= 1 => {
            let path = PathBuf::from(rest.first().map(String::as_str).unwrap_or("egregore-shot.png"));
            let path = match std::path::absolute(path) {
                Ok(path) => path,
                Err(e) => return fail(&format!("cannot resolve screenshot path: {e}")),
            };
            if path.extension().is_none_or(|ext| !ext.eq_ignore_ascii_case("png")) {
                return fail("screenshot path must end in .png");
            }
            json!({ "shot": path })
        }
        [verb] if verb == "status" => json!({ "status": true }),
        [verb] if verb == "ls" => json!({ "ls": true }),
        [verb, command, rest @ ..] if verb == "do" => match parse_args(rest) {
            Ok(a) => json!({ "do": command, "args": a }),
            Err(e) => return fail(&e),
        },
        _ => {
            return fail(
                "usage: egregore-ui ls | egregore-ui commands | egregore-ui status | egregore-ui shot [file.png] | egregore-ui do <command> [--arg value ... | json]",
            );
        }
    };
    let named = |name| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    let socket = command_socket(named("EGREGORE_UI_HOME").as_deref(), named(WINDOW_ENV).as_deref());
    let mut stream = match UnixStream::connect(&socket) {
        Ok(s) => s,
        Err(e) => return fail(&format!("no egregore window at {}: {e}", socket.display())),
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(35)));
    let mut line = String::new();
    if stream.write_all(format!("{cmd}\n").as_bytes()).is_err() || BufReader::new(&stream).read_line(&mut line).is_err()
    {
        return fail("the window hung up");
    }
    let reply: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
    if args.first().is_some_and(|v| v == "shot") {
        if let Some(error) = reply.get("error") {
            return fail(error.as_str().unwrap_or("screenshot failed"));
        }
        let Some(path) = reply.get("path").and_then(Value::as_str) else {
            return fail("the window returned no screenshot path");
        };
        println!("{path}");
    } else {
        println!("{}", serde_json::to_string_pretty(&reply).unwrap_or_default());
    }
    if reply.get("error").is_some() { 1 } else { 0 }
}

/// `--name api --argv '["pi"]'` (values that parse as JSON are JSON), or one JSON object.
fn parse_args(rest: &[String]) -> Result<Value, String> {
    match rest {
        [] => Ok(Value::Null),
        [raw] if raw.trim_start().starts_with('{') => {
            serde_json::from_str(raw).map_err(|e| format!("args are not JSON: {e}"))
        }
        _ => {
            let mut out = serde_json::Map::new();
            let mut it = rest.iter();
            while let Some(flag) = it.next() {
                let key = flag.strip_prefix("--").ok_or_else(|| format!("expected --<arg>, got {flag:?}"))?;
                let value = it.next().ok_or_else(|| format!("--{key} needs a value"))?;
                let v = serde_json::from_str::<Value>(value)
                    .ok()
                    .filter(|v| !v.is_string())
                    .unwrap_or_else(|| Value::String(value.clone()));
                out.insert(key.to_owned(), v);
            }
            Ok(Value::Object(out))
        }
    }
}

/// Encode before opening the destination: GPU errors must not truncate a good shot.
pub fn save_shot<C: gpui::AppContext>(
    window: gpui::AnyWindowHandle,
    cx: &mut C,
    path: &std::path::Path,
) -> anyhow::Result<()> {
    let image = window.render_current_to_image(cx)?;
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, image.width(), image.height());
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        encoder.write_header()?.write_image_data(image.as_raw())?;
    }
    // A sibling temporary file keeps publication on the same filesystem.
    let temporary = path.with_file_name(format!(".egregore-shot-{}.png", std::process::id()));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
    let result = (|| -> anyhow::Result<()> {
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

fn fail(message: &str) -> i32 {
    eprintln!("egregore-ui: {message}");
    2
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn flag_values_that_parse_as_json_are_json() {
        let args: Vec<String> =
            ["--name", "eng-123", "--focus", "false", "--argv", r#"["claude"]"#].map(String::from).into();
        assert_eq!(parse_args(&args).unwrap(), json!({ "name": "eng-123", "focus": false, "argv": ["claude"] }));
    }

    #[test]
    fn a_daemons_connection_stays_open_until_the_daemon_hangs_up() {
        let (mut daemon, window) = UnixStream::pair().unwrap();
        let (tx, _requests) = async_channel::unbounded();
        let serving = std::thread::spawn(move || serve(window, tx));

        daemon.write_all(b"{\"daemon\":true}\n").unwrap();
        let mut reply = String::new();
        BufReader::new(&daemon).read_line(&mut reply).unwrap();
        daemon.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        // Read again after a signal, which can end a read before its timeout.
        let held = loop {
            let error = std::io::Read::read(&mut daemon, &mut [0]).unwrap_err();
            if error.kind() != std::io::ErrorKind::Interrupted {
                break error;
            }
        };
        drop(daemon);

        assert_eq!(reply, "{\"ok\":true}\n");
        assert!(matches!(held.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut), "{held}");
        serving.join().unwrap();
    }

    #[test]
    fn a_command_goes_to_the_named_home_then_the_window_it_runs_in() {
        let (home, window) = (std::path::Path::new("/home/ui"), std::path::Path::new("/win/egregore-ui.sock"));

        assert_eq!(command_socket(Some(home), Some(window)), home.join("egregore-ui.sock"));
        assert_eq!(command_socket(None, Some(window)), window);
        assert_eq!(command_socket(None, None), socket());
    }

    #[test]
    fn a_second_launch_raises_the_running_window() {
        let dir = std::env::temp_dir().join(format!("egregore-ui-raise-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("egregore-ui.sock");
        // Nothing running: this launch opens its own window.
        assert!(!raise_running_at(&path));
        // One running: it gets asked to come to the front.
        let listener = UnixListener::bind(&path).unwrap();
        let asked = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            (&stream).write_all(b"{\"ok\":true}\n").unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        });
        assert!(raise_running_at(&path));
        assert_eq!(asked.join().unwrap(), json!({ "raise": true }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn control_socket_sets_owner_only_permissions_and_verifies_peer_uid() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-ui-ctrl-perms-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        let path = dir.join("egregore-ui.sock");

        // Execute
        let listener = bind_listener(&path).expect("bind control socket");
        let dir_mode = std::fs::metadata(&dir).expect("dir metadata").permissions().mode() & 0o777;
        let sock_mode = std::fs::metadata(&path).expect("socket metadata").permissions().mode() & 0o777;
        let client = UnixStream::connect(&path).expect("connect");
        let (server, _) = listener.accept().expect("accept");
        let own = is_own_peer(&server);
        let expected_uid = unsafe { libc::geteuid() };

        // Assert
        assert_eq!(dir_mode, 0o700);
        assert_eq!(sock_mode, 0o600);
        assert!(own);
        assert!(is_same_uid(expected_uid, expected_uid));
        assert!(!is_same_uid(expected_uid.wrapping_add(1), expected_uid));
        drop((client, server, listener));
        drop(std::fs::remove_dir_all(&dir));
    }

    use proptest::prelude::*;

    fn argument() -> impl Strategy<Value = Value> {
        prop_oneof![
            any::<bool>().prop_map(Value::from),
            any::<i64>().prop_map(Value::from),
            prop::collection::vec("[ -~]{0,6}", 0..3).prop_map(Value::from),
            "[a-z][a-z \"{}-]{0,8}[.]".prop_map(Value::from),
        ]
    }

    proptest! {
        #[test]
        fn arguments_mean_the_same_as_flags_and_as_json(arguments in prop::collection::btree_map("[a-z]{1,8}", argument(), 1..5)) {
            // Setup
            let expected: Value = arguments.clone().into_iter().collect();
            let written = |value: &Value| value.as_str().map_or_else(|| value.to_string(), str::to_owned);
            let flags: Vec<String> = arguments.iter().flat_map(|(key, value)| [format!("--{key}"), written(value)]).collect();

            // Execute
            let (from_flags, from_json) = (parse_args(&flags), parse_args(&[expected.to_string()]));

            // Assert
            prop_assert_eq!(from_flags.as_ref(), Ok(&expected));
            prop_assert_eq!(from_json.as_ref(), Ok(&expected));
        }
    }
}

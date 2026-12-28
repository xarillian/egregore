//! `egregore divine` run by an agent posts and reads through the socket in `EGREGORE_BOARD_SOCKET`, and nowhere else.

use crate::isolated;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use egregore_contracts::factory_capnp::issue_desk;
use egregore_divining_domain::{AuthorRole, ThreadFilter};
use egregore_divining_server::{BoardIdentity, StoreHandle, spawn_agent_uds_server};
use egregore_divining_store::DiviningStore;
use tokio::sync::oneshot;
use tokio::task::LocalSet;

fn scratch_home(label: &str) -> io::Result<PathBuf> {
    let home = std::env::temp_dir().join(format!("egregore-board-{label}-{}", std::process::id()));
    drop(fs::remove_dir_all(&home));
    fs::create_dir_all(&home)?;
    Ok(home)
}

/// Serves `agent_id`'s socket over the store at `db` until the returned sender fires.
pub(crate) fn serve_agent(
    db: &Path,
    socket: &Path,
    agent_id: &str,
) -> io::Result<(oneshot::Sender<()>, thread::JoinHandle<()>)> {
    serve_agent_with_desk(db, socket, agent_id, || None)
}

/// Serves `agent_id`'s socket with the issue desk `desk` returns. The serving thread calls `desk`, since a desk cannot
/// cross threads.
pub(crate) fn serve_agent_with_desk(
    db: &Path,
    socket: &Path,
    agent_id: &str,
    desk: impl FnOnce() -> Option<issue_desk::Client> + Send + 'static,
) -> io::Result<(oneshot::Sender<()>, thread::JoinHandle<()>)> {
    let store = DiviningStore::open(db).map_err(io::Error::other)?;
    let (socket, agent_id) = (socket.to_path_buf(), agent_id.to_owned());
    let (stop, stopped) = oneshot::channel::<()>();
    let (ready, is_ready) = mpsc::channel();
    let join = thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(err) => return drop(ready.send(Err(err.to_string()))),
        };
        LocalSet::new().block_on(&runtime, async move {
            let server = match spawn_agent_uds_server(
                &socket,
                StoreHandle::spawn(store),
                BoardIdentity::servitor(agent_id),
                desk(),
            ) {
                Ok(server) => server,
                Err(err) => return drop(ready.send(Err(err.to_string()))),
            };
            drop(ready.send(Ok(())));
            drop(stopped.await);
            server.shutdown().await;
        });
    });
    is_ready.recv_timeout(Duration::from_secs(10)).map_err(io::Error::other)?.map_err(io::Error::other)?;
    Ok((stop, join))
}

/// Creates the checkout of issue #42 that a servitor works in.
pub(crate) fn issue_checkout(home: &Path) -> io::Result<PathBuf> {
    let checkout = home.join("app");
    fs::create_dir_all(checkout.join(".agents"))?;
    fs::write(checkout.join(".agents/egregore.toml"), "default_branch = \"main\"\n")?;
    fs::write(checkout.join("Cargo.lock"), "ureq 2\n")?;
    let steps: [&[&str]; 3] = [
        &["init", "--quiet", "--initial-branch=egregore/issue-42"],
        &["remote", "add", "origin", "https://github.com/acme/app.git"],
        &["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "--quiet", "--allow-empty", "-m", "base"],
    ];
    for args in steps {
        assert!(Command::new("git").args(args).current_dir(&checkout).status()?.success(), "git {args:?}");
    }
    Ok(checkout)
}

fn said(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

#[test]
fn a_servitor_asks_and_requests_approval_under_its_own_name_but_cannot_post() -> io::Result<()> {
    // Setup
    let home = scratch_home("agent-socket")?;
    let checkout = issue_checkout(&home)?;
    let db = home.join("egregore.db");
    let socket = home.join("agents/ldthmrgp.sock");
    let proposed = home.join("Cargo.lock.new");
    fs::write(&proposed, "ureq 3\n")?;
    let (stop, join) = serve_agent(&db, &socket, "ldthmrgp")?;
    let divine = |args: &[&str]| {
        isolated::egregore(&home)
            .arg("divine")
            .args(args)
            .current_dir(&checkout)
            .env("EGREGORE_BOARD_SOCKET", &socket)
            .output()
    };

    // Execute
    let approval = divine(&["approval", "--file", "Cargo.lock", &proposed.display().to_string(), "A CVE"])?;
    let asked = divine(&["ask", "Which store holds it?", "--why", "Both fit."])?;
    let posted = divine(&["post", "--title", "CI flakes on main"])?;
    let listed = divine(&["list"])?;
    stop.send(()).map_err(|()| io::Error::other("the agent socket stopped early"))?;
    join.join().map_err(|_panic| io::Error::other("the agent socket panicked"))?;

    // Assert
    assert!(approval.status.success(), "{}", said(&approval));
    assert!(asked.status.success(), "{}", said(&asked));
    assert!(!posted.status.success(), "a servitor has no general post: {}", said(&posted));
    let listing = said(&listed);
    assert!(listing.contains("Approve changes to 1 file") && listing.contains("Which store holds it?"), "{listing}");
    let store = DiviningStore::open(&db).map_err(io::Error::other)?;
    let threads = store.list_threads(None, ThreadFilter::All).map_err(io::Error::other)?;
    let authors: Vec<(&str, AuthorRole)> =
        threads.iter().map(|thread| (thread.author_id.as_str(), thread.author_role)).collect();
    assert_eq!(authors, [("ldthmrgp", AuthorRole::Servitor)]);
    let questions = store.questions().map_err(io::Error::other)?;
    assert_eq!((questions[0].agent.as_str(), questions[0].issue.as_str()), ("ldthmrgp", "#42"));
    drop(fs::remove_dir_all(&home));
    Ok(())
}

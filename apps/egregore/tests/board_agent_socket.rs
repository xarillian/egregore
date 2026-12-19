//! `egregore board` run by an agent posts and reads through the socket in `EGREGORE_BOARD_SOCKET`, and nowhere else.

mod isolated;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use egregore_divining_domain::{AuthorRole, ThreadFilter};
use egregore_divining_server::{BoardIdentity, StoreHandle, spawn_agent_uds_server};
use egregore_divining_store::DiviningStore;
use tokio::sync::oneshot;
use tokio::task::LocalSet;

fn scratch_home() -> io::Result<PathBuf> {
    let home = std::env::temp_dir().join(format!("egregore-board-agent-socket-{}", std::process::id()));
    drop(fs::remove_dir_all(&home));
    fs::create_dir_all(&home)?;
    Ok(home)
}

/// Serves `agent_id`'s socket over the store at `db` until the returned sender fires.
fn serve_agent(db: &Path, socket: &Path, agent_id: &str) -> io::Result<(oneshot::Sender<()>, thread::JoinHandle<()>)> {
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
            let server =
                match spawn_agent_uds_server(&socket, StoreHandle::spawn(store), BoardIdentity::servitor(agent_id)) {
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

#[test]
fn an_agent_posts_under_its_own_name_and_reads_the_board_through_its_socket() -> io::Result<()> {
    // Setup
    let home = scratch_home()?;
    let db = home.join("egregore.db");
    let socket = home.join("agents/ldthmrgp.sock");
    let (stop, join) = serve_agent(&db, &socket, "ldthmrgp")?;
    let board = |args: &[&str]| {
        isolated::egregore(&home).arg("board").args(args).env("EGREGORE_BOARD_SOCKET", &socket).output()
    };

    // Execute
    let posted = board(&[
        "post",
        "--question",
        "Bump ureq?",
        "--why",
        "A CVE",
        "--option",
        "yes",
        "--option",
        "no",
        "--recommendation",
        "yes",
        "--author",
        "xarillian",
    ])?;
    let listed = board(&["list"])?;
    let ranked = board(&["list", "--ranked"])?;
    stop.send(()).map_err(|()| io::Error::other("the agent socket stopped early"))?;
    join.join().map_err(|_panic| io::Error::other("the agent socket panicked"))?;

    // Assert
    assert!(posted.status.success(), "{}", String::from_utf8_lossy(&posted.stderr));
    assert!(listed.status.success(), "{}", String::from_utf8_lossy(&listed.stderr));
    assert!(String::from_utf8_lossy(&listed.stdout).contains("Bump ureq?"));
    assert!(ranked.status.success(), "{}", String::from_utf8_lossy(&ranked.stderr));
    assert!(String::from_utf8_lossy(&ranked.stdout).contains("Bump ureq?"));
    let threads = DiviningStore::open(&db)
        .map_err(io::Error::other)?
        .list_threads(None, ThreadFilter::All)
        .map_err(io::Error::other)?;
    let authors: Vec<(&str, AuthorRole)> =
        threads.iter().map(|thread| (thread.author_id.as_str(), thread.author_role)).collect();
    assert_eq!(authors, [("ldthmrgp", AuthorRole::Servitor)]);
    drop(fs::remove_dir_all(&home));
    Ok(())
}

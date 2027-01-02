//! What a running daemon does with a key that arrives, changes, or stays locked, as egregore's window handles it on
//! `keys.sock`.

use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use egregore_client::{
    KeyChangeKind, KeyPage, KeyState, Password, PasswordManager, Unlocking, rpc_key_page, rpc_remove_key, rpc_save_key,
    rpc_skip_unlock, rpc_undo_key, rpc_unlock,
};
use egregore_contracts::error::{Error, Result};
use egregore_contracts::files::write_if_changed;
use egregore_contracts::keys_capnp::key_desk;
use egregore_contracts::window::WINDOW_ENV;
use egregore_factory_rules::secrets::Credential;
use egregore_ipc::rpc::connect_uds;
use egregore_swarm_runtime::secrets::broker;
use egregore_test_support::write_executable;
use tokio::task::LocalSet;

use crate::processes::{Daemon, PATIENCE, wait_until};
use crate::support::window::accept;

const WAITS: &str = "Agents cannot work on acme/billing: FORGEJO_TOKEN is not set";
const STAYED_LOCKED: &str = "FORGEJO_TOKEN is not set, because Bitwarden stayed locked. Unlock Bitwarden in Config";
const CONNECTED: &str = "Connected acme/billing, which waited for a key.";

/// A daemon whose projects are `acme/billing` on Forgejo and `acme/web` on GitLab, with a keyring that keeps each entry
/// in a file, and a `bw` whose vault opens for `sesame` and that records what it was handed.
struct Machine {
    daemon: Daemon,
    config: String,
}

impl Machine {
    fn new() -> io::Result<Self> {
        let daemon = Daemon::new("keys")?;
        let home = daemon.home.display().to_string();
        let mut config = String::new();
        for (name, kind) in [("billing", "forgejo"), ("web", "gitlab")] {
            write_project(&daemon.home.join(name), kind)?;
            config.push_str(&format!("[projects.\"acme/{name}\"]\npath = \"{home}/{name}\"\n"));
        }
        let keyring = r#"#!/bin/sh
for name; do :; done
case "$1" in
  store) cat > "DIR/entry-$name" ;;
  lookup) [ -e "DIR/entry-$name" ] && cat "DIR/entry-$name" ;;
  clear) rm -f "DIR/entry-$name" ;;
esac
"#;
        let bw = r#"#!/bin/sh
echo "$*" >> 'DIR/bw-calls'
env >> 'DIR/bw-environment'
case "$1" in
  unlock) [ "$(cat)" = sesame ] || { echo 'The decryption operation failed' >&2; exit 1; }; echo s3 ;;
  get) echo "pw-$3" ;;
esac
"#;
        write_executable(&daemon.home.join("bin/secret-tool"), &keyring.replace("DIR", &home))?;
        write_executable(&daemon.home.join("bin/bw"), &bw.replace("DIR", &home))?;
        Ok(Self { daemon, config })
    }

    fn start(&mut self) -> io::Result<()> {
        self.daemon.start(&self.config)
    }

    fn write_secrets(&self, text: &str) -> io::Result<()> {
        let path = self.daemon.home.join(".config/egregore/secrets.env");
        write_if_changed(&path, text, Some(Permissions::from_mode(0o600))).map(drop)
    }

    fn socket(&self) -> PathBuf {
        self.daemon.home.join(".run/egregore/keys.sock")
    }

    fn on_desk<T>(&self, op: impl AsyncFnOnce(key_desk::Client) -> Result<T>) -> Result<T> {
        on_desk_at(&self.socket(), op)
    }

    fn page(&self) -> Result<KeyPage> {
        self.on_desk(async |desk| rpc_key_page(&desk).await)
    }

    fn forgejo_state(&self) -> Result<KeyState> {
        let rows = self.page()?.rows;
        let row = rows.iter().find(|row| row.name == "FORGEJO_TOKEN");
        row.map(|row| row.state).ok_or_else(|| Error::Config("no Forgejo row".to_owned()))
    }

    fn unlock(&self, typed: &str) -> Result<Unlocking> {
        let typed = Password::new(typed.to_owned());
        self.on_desk(async |desk| rpc_unlock(&desk, PasswordManager::Bitwarden, &typed).await)
    }

    /// Returns the Forgejo token that the daemon hands its agents.
    fn served(&self) -> Option<String> {
        let socket = self.daemon.home.join(".run/egregore/broker/broker.sock");
        broker::request(&socket, Credential::Forgejo).ok().flatten()
    }

    /// Waits until the start shows the window a password manager to unlock.
    fn wait_for_request(&self) -> io::Result<()> {
        let is_asked = || self.page().is_ok_and(|page| page.request == Some(PasswordManager::Bitwarden));
        wait_until(PATIENCE, is_asked).then_some(()).ok_or_else(|| io::Error::other("the start asked for nothing"))
    }
}

fn on_desk_at<T>(socket: &Path, op: impl AsyncFnOnce(key_desk::Client) -> Result<T>) -> Result<T> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    LocalSet::new().block_on(&runtime, async {
        let (desk, _connection) = connect_uds::<key_desk::Client>(socket).await?;
        op(desk).await
    })
}

fn write_project(path: &Path, kind: &str) -> io::Result<()> {
    fs::create_dir_all(path.join(".agents"))?;
    let host = format!("kind = \"{kind}\"\nhost = \"http://127.0.0.1:9\"\n");
    fs::write(
        path.join(".agents/egregore.toml"),
        format!(
            "default_branch = \"main\"\n[forge]\n{host}[tracker]\nkind = \"{kind}\"\nmaintainer = \"austin\"\n[queue]\nunfiltered = true\n\
             [classifier]\nbackend = \"harness\"\n"
        ),
    )
}

/// The window's end of the link that a daemon inside it keeps open.
struct FakeWindow {
    listener: UnixListener,
    socket: PathBuf,
}

impl FakeWindow {
    fn open(home: &Path) -> io::Result<Self> {
        let socket = home.join("window.sock");
        Ok(Self { listener: UnixListener::bind(&socket)?, socket })
    }

    /// Accepts the daemon. The window closes when the returned stream drops.
    fn accept(&self) -> io::Result<UnixStream> {
        accept(self.listener.accept()?.0)
    }
}

/// Returns every file under `dir` that holds `text`.
fn files_with(dir: &Path, text: &str) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            found.extend(files_with(&entry.path(), text)?);
        } else if kind.is_file() && String::from_utf8_lossy(&fs::read(entry.path())?).contains(text) {
            found.push(entry.path());
        }
    }
    Ok(found)
}

#[test]
fn a_project_without_its_key_waits_while_the_others_run_and_connects_once_the_window_saves_the_key() -> Result<()> {
    // Setup
    let mut machine = Machine::new()?;
    machine.start()?;
    machine.daemon.wait_for_lines("[web]", 1)?;
    machine.daemon.wait_for_listings(machine.daemon.listings() + 2)?;
    let (repeated, before) = (machine.daemon.lines(WAITS), machine.forgejo_state()?);

    // Execute
    machine.on_desk(async |desk| rpc_save_key(&desk, "FORGEJO_TOKEN", "pasted-key").await)?;
    machine.daemon.wait_for_lines(CONNECTED, 1)?;
    let (served, after) = (machine.served(), machine.forgejo_state()?);

    // Assert
    assert_eq!((repeated, before), (1, KeyState::Missing), "no pass repeats the warning of the start");
    assert_eq!((served.as_deref(), after), (Some("pasted-key"), KeyState::Set));
    assert!(files_with(&machine.daemon.home.join(".local"), "pasted-key")?.is_empty());
    assert!(machine.daemon.terminate()?, "the daemon that read the key is the one that started");
    Ok(())
}

#[test]
fn a_key_that_arrives_in_the_keyring_or_the_file_by_hand_is_used_without_a_restart() -> Result<()> {
    // Setup
    let mut machine = Machine::new()?;
    machine.start()?;
    let without_a_key = machine.forgejo_state()?;

    // Execute
    fs::write(machine.daemon.home.join("entry-FORGEJO_TOKEN"), "from-keyring")?;
    machine.daemon.wait_for_lines(CONNECTED, 1)?;
    let from_keyring = machine.served();
    machine.write_secrets("FORGEJO_TOKEN=from-file\n")?;
    machine.daemon.wait_for_lines("Reloaded the keys.", 1)?;
    let from_file = machine.served();

    // Assert
    assert_eq!(without_a_key, KeyState::Missing);
    assert_eq!((from_keyring.as_deref(), from_file.as_deref()), (Some("from-keyring"), Some("from-file")));
    Ok(())
}

#[test]
fn a_key_that_leaves_makes_its_project_wait_and_the_daemon_runs_on() -> Result<()> {
    // Setup
    let mut machine = Machine::new()?;
    machine.write_secrets("FORGEJO_TOKEN=from-file\n")?;
    machine.start()?;
    machine.daemon.wait_for_lines("[billing]", 1)?;

    // Execute
    machine.write_secrets("# nothing\n")?;
    machine.daemon.wait_for_lines(WAITS, 1)?;
    machine.daemon.wait_for_listings(machine.daemon.listings() + 2)?;

    // Assert
    assert_eq!(machine.daemon.lines(WAITS), 1);
    assert_eq!(machine.served(), None);
    assert!(machine.daemon.terminate()?);
    Ok(())
}

#[test]
fn in_a_window_the_start_waits_until_the_typed_password_opens_bitwarden_and_keeps_it_nowhere() -> Result<()> {
    // Setup
    let mut machine = Machine::new()?;
    machine.write_secrets("FORGEJO_TOKEN=bw://forgejo\n")?;
    let window = FakeWindow::open(&machine.daemon.home)?;
    machine.daemon.begin(&machine.config, &[(WINDOW_ENV, &window.socket)])?;
    let _link = window.accept()?;
    machine.wait_for_request()?;

    // Execute
    let refused = machine.unlock("typed-wrong")?;
    let asked_again = machine.page()?.request;
    let accepted = machine.unlock("sesame")?;
    machine.daemon.wait_for_lines("[billing]", 1)?;

    // Assert
    assert_eq!((refused, accepted), (Unlocking::Refused, Unlocking::Unlocked));
    assert_eq!(asked_again, Some(PasswordManager::Bitwarden));
    assert_eq!((machine.page()?.request, machine.served().as_deref()), (None, Some("pw-forgejo")));
    let calls = fs::read_to_string(machine.daemon.home.join("bw-calls"))?;
    assert_eq!(calls, "unlock --raw\nunlock --raw\nget password forgejo\nlock\n");
    assert!(files_with(&machine.daemon.home, "typed-wrong")?.is_empty());
    let fake_bw = machine.daemon.home.join("bin/bw");
    assert_eq!(files_with(&machine.daemon.home, "sesame")?, [fake_bw], "only the fake itself knows the password");
    Ok(())
}

#[test]
fn a_skipped_password_manager_lets_the_start_go_on_and_unlocks_later() -> Result<()> {
    // Setup
    let mut machine = Machine::new()?;
    machine.write_secrets("FORGEJO_TOKEN=bw://forgejo\n")?;
    let window = FakeWindow::open(&machine.daemon.home)?;
    machine.daemon.begin(&machine.config, &[(WINDOW_ENV, &window.socket)])?;
    let _link = window.accept()?;
    machine.wait_for_request()?;

    // Execute
    machine.on_desk(async |desk| rpc_skip_unlock(&desk, PasswordManager::Bitwarden).await)?;
    machine.daemon.wait_for_lines("[web]", 1)?;
    let warned = machine.daemon.lines(STAYED_LOCKED);
    let (skipped, was_started) = (machine.forgejo_state()?, machine.daemon.home.join("bw-calls").exists());
    let unlocked = machine.unlock("sesame")?;
    machine.daemon.wait_for_lines(CONNECTED, 1)?;

    // Assert
    assert_eq!((skipped, was_started, warned), (KeyState::Locked, false, 1));
    assert_eq!((unlocked, machine.served().as_deref()), (Unlocking::Unlocked, Some("pw-forgejo")));
    Ok(())
}

#[test]
fn a_window_that_closes_during_the_request_ends_the_start_cleanly() -> Result<()> {
    // Setup
    let mut machine = Machine::new()?;
    machine.write_secrets("FORGEJO_TOKEN=bw://forgejo\n")?;
    let window = FakeWindow::open(&machine.daemon.home)?;
    machine.daemon.begin(&machine.config, &[(WINDOW_ENV, &window.socket)])?;
    let link = window.accept()?;
    machine.wait_for_request()?;

    // Execute
    drop(link);
    let is_clean = machine.daemon.wait()?;

    // Assert
    assert!(is_clean);
    assert_eq!(machine.daemon.listings(), 0, "the start ends before the first pass");
    Ok(())
}

#[test]
fn the_window_removes_a_key_and_takes_the_removal_back() -> Result<()> {
    // Setup
    let mut machine = Machine::new()?;
    let entry = machine.daemon.home.join("entry-FORGEJO_TOKEN");
    fs::write(&entry, "from-keyring")?;
    machine.start()?;

    // Execute
    machine.on_desk(async |desk| rpc_remove_key(&desk, "FORGEJO_TOKEN").await)?;
    let (is_kept, removed) = (entry.exists(), machine.page()?.change);
    let id = removed.as_ref().map(|change| change.id).ok_or_else(|| Error::Config("no change".to_owned()))?;
    machine.on_desk(async |desk| rpc_undo_key(&desk, id).await)?;

    // Assert
    assert_eq!((is_kept, removed.map(|change| change.kind)), (false, Some(KeyChangeKind::Removed)));
    assert_eq!(fs::read_to_string(&entry)?, "from-keyring");
    assert_eq!((machine.page()?.change, machine.forgejo_state()?), (None, KeyState::Set));
    Ok(())
}

#[test]
fn no_other_socket_of_the_daemon_answers_as_a_key_desk() -> Result<()> {
    // Setup
    let mut machine = Machine::new()?;
    machine.start()?;
    let run = machine.daemon.home.join(".run/egregore");

    // Execute
    let answers = ["divining.sock", "swarm.sock", "factory.sock", "agents/aeon/swarm.sock"]
        .map(|name| (name, on_desk_at(&run.join(name), async |desk| rpc_key_page(&desk).await)));

    // Assert
    assert!(machine.page().is_ok());
    for (name, answer) in answers {
        assert!(run.join(name).exists(), "{name}");
        assert!(answer.is_err(), "{name} answers as a key desk");
    }
    Ok(())
}

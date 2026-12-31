use std::fs::{self, Permissions};
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use egregore_contracts::keys::{
    KeyChangeKind, KeyLoss, KeyNeed, KeyRow, KeySource, KeyState, Password, PasswordManager, Unlocking,
};
use egregore_contracts::wire::keys::write_page;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::RepoId;
use egregore_factory_rules::secrets::Secret;
use egregore_swarm_runtime::secrets::{Keyring, OpSignIn, SecretTools, Terminal};
use egregore_test_support::{temp_socket_dir, write_executable};
use proptest::prelude::*;

use super::KeyDesk;
use crate::held_secrets::HeldSecrets;
use crate::live_machine::Live;
use crate::needed_secrets::{SecretNeed, Without};

/// Whether the operator is logged in to `gh`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GhLogin {
    LoggedIn,
    LoggedOut,
}

/// A home with a secrets file and a keyring that keeps each entry in a file.
struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        let home = Self(temp_socket_dir("desk"));
        let keyring = r#"#!/bin/sh
cd 'DIR'
[ -e refusing ] && [ "$1" != lookup ] && { echo 'the keyring is locked' >&2; exit 1; }
for name; do :; done
case "$1" in
  store) cat > "entry-$name" ;;
  lookup) echo "$name" >> lookups; [ ! -e slow ] || { rm slow; sleep 3; }; [ ! -e hanging ] || sleep 30; [ -e "entry-$name" ] && cat "entry-$name" ;;
  clear) rm -f "entry-$name" ;;
esac
"#;
        let keyring = keyring.replace("DIR", &home.0.display().to_string());
        write_executable(&home.0.join("secret-tool"), &keyring).expect("keyring");
        home
    }

    fn file(&self) -> PathBuf {
        self.0.join("secrets.env")
    }

    fn write(&self, text: &str) {
        fs::write(self.file(), text).expect("secrets file");
        fs::set_permissions(self.file(), Permissions::from_mode(0o600)).expect("private");
    }

    fn text(&self) -> Option<String> {
        fs::read_to_string(self.file()).ok()
    }

    /// Installs a Bitwarden that accepts every password and gives `value` for every item.
    fn install_bitwarden(&self, value: &str) {
        let bw = format!("#!/bin/sh\ncase \"$1\" in unlock) echo s3 ;; get) echo {value} ;; esac\n");
        write_executable(&self.0.join("bw"), &bw).expect("bw");
    }

    fn keep(&self, secret: Secret, value: &str) {
        fs::write(self.0.join(format!("entry-{secret}")), value).expect("keyring entry");
    }

    fn kept(&self, secret: Secret) -> Option<String> {
        fs::read_to_string(self.0.join(format!("entry-{secret}"))).ok()
    }

    /// Makes the keyring refuse every change from here on.
    fn lock_keyring(&self) {
        fs::write(self.0.join("refusing"), "").expect("refusal");
    }

    /// Returns how often the keyring was asked for an entry.
    fn lookups(&self) -> usize {
        fs::read_to_string(self.0.join("lookups")).map_or(0, |asked| asked.lines().count())
    }

    /// Opens a desk over this home, where the environment sets `set` and `needs` need their secrets.
    fn desk(&self, set: Vec<Secret>, needs: Vec<SecretNeed>) -> Arc<KeyDesk> {
        self.desk_with("", GhLogin::LoggedOut, set, needs)
    }

    /// Opens a desk as [`Self::desk`] does, for a machine `config`, where the operator may be logged in to `gh`.
    fn desk_with(&self, config: &str, login: GhLogin, set: Vec<Secret>, needs: Vec<SecretNeed>) -> Arc<KeyDesk> {
        let tools = SecretTools {
            op: self.0.join("op"),
            bw: self.0.join("bw"),
            keyring: Keyring::Program(self.0.join("secret-tool")),
            session: None,
            op_sign_in: OpSignIn::Operator,
            terminal: Terminal::Absent,
        };
        let environment = move |secret: Secret| set.contains(&secret).then(|| value_in("environment", secret));
        let secrets = HeldSecrets::open(self.file(), tools, Box::new(environment)).expect("readable");
        let config = DaemonConfig::parse(config).expect("machine config");
        Arc::new(KeyDesk::new(
            Arc::new(secrets),
            Live::new(config),
            Live::new(needs),
            Box::new(move || login == GhLogin::LoggedIn),
        ))
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

/// Returns a value that says which source it came from.
fn value_in(source: &str, secret: Secret) -> String {
    format!("{source}-value-of-{secret}").to_lowercase()
}

fn forgejo_need() -> SecretNeed {
    let project = RepoId::parse("acme/billing").expect("repo");
    SecretNeed {
        secret: Secret::ForgejoToken,
        project,
        reason: "acme/billing is on Forgejo".to_owned(),
        without: Without::NoAgents,
    }
}

fn row(desk: &Arc<KeyDesk>, secret: Secret) -> KeyRow {
    desk.page().rows.into_iter().find(|row| row.name == secret.name()).expect("listed")
}

#[test]
fn a_saved_value_goes_to_the_keyring_and_leaves_the_file() {
    // Setup
    let home = Home::new();
    home.write("# mine\nFORGEJO_TOKEN=bw://forgejo\nGL_TOKEN=glpat-x\n");
    let desk = home.desk(Vec::new(), vec![forgejo_need()]);

    // Execute
    desk.save("FORGEJO_TOKEN", " pasted \n").expect("saved");
    let row = row(&desk, Secret::ForgejoToken);

    // Assert
    assert_eq!(home.kept(Secret::ForgejoToken).as_deref(), Some("pasted"));
    assert_eq!(home.text().as_deref(), Some("# mine\nGL_TOKEN=glpat-x\n"));
    assert_eq!((row.state, row.source), (KeyState::Set, Some(KeySource::Keyring)));
    assert_eq!(row.needs, [KeyNeed { project: "acme/billing".to_owned(), loss: KeyLoss::Agents }]);
    assert_eq!(desk.secrets.value(Secret::ForgejoToken).as_deref(), Some("pasted"), "in use at once");
}

#[test]
fn a_saved_reference_goes_to_the_file_through_its_symlink_and_keeps_it_private() {
    // Setup
    let home = Home::new();
    let dotfiles = home.0.join("dotfiles.env");
    home.write("GITLAB_TOKEN=glpat-x\n");
    fs::rename(home.file(), &dotfiles).expect("move");
    symlink(&dotfiles, home.file()).expect("link");
    home.keep(Secret::ForgejoToken, "earlier");
    let desk = home.desk(Vec::new(), vec![forgejo_need()]);

    // Execute
    desk.save("FORGEJO_TOKEN", "bw://forgejo").expect("saved");
    let row = row(&desk, Secret::ForgejoToken);

    // Assert
    assert_eq!(home.text().as_deref(), Some("GITLAB_TOKEN=glpat-x\nFORGEJO_TOKEN=bw://forgejo\n"));
    assert!(fs::symlink_metadata(home.file()).expect("link").is_symlink());
    assert_eq!(fs::metadata(&dotfiles).expect("file").permissions().mode() & 0o777, 0o600);
    assert_eq!(home.kept(Secret::ForgejoToken), None);
    let reference = KeySource::Reference { manager: PasswordManager::Bitwarden, text: "bw://forgejo".to_owned() };
    assert_eq!((row.state, row.source, row.unread), (KeyState::Locked, None, Some(reference)));
}

#[test]
fn a_reference_in_quotes_is_a_reference() {
    // Setup
    let home = Home::new();
    let desk = home.desk(Vec::new(), Vec::new());

    // Execute
    desk.save("FORGEJO_TOKEN", "\"bw://forgejo\"").expect("saved");

    // Assert
    assert_eq!(home.text().as_deref(), Some("FORGEJO_TOKEN=bw://forgejo\n"));
    assert_eq!(home.kept(Secret::ForgejoToken), None);
}

#[test]
fn saving_the_same_reference_again_forgets_the_value_that_was_read_for_it() {
    // Setup
    let home = Home::new();
    home.write("FORGEJO_TOKEN=bw://forgejo\n");
    home.install_bitwarden("earlier");
    let desk = home.desk(Vec::new(), vec![forgejo_need()]);
    let unlocking = desk.unlock(PasswordManager::Bitwarden, &Password::new("typed".to_owned()));
    let read = desk.secrets.value(Secret::ForgejoToken);

    // Execute
    desk.save("FORGEJO_TOKEN", "bw://forgejo").expect("saved");

    // Assert
    assert_eq!((unlocking, read.as_deref()), (Unlocking::Unlocked, Some("earlier")));
    assert_eq!(desk.secrets.value(Secret::ForgejoToken), None);
    assert_eq!(row(&desk, Secret::ForgejoToken).state, KeyState::Locked);
}

#[test]
fn a_request_reaches_the_window_while_the_keyring_does_not_answer() {
    // Setup
    let home = Home::new();
    fs::write(home.0.join("hanging"), "").expect("hanging keyring");
    let desk = home.desk(Vec::new(), vec![forgejo_need()]);
    *desk.requested() = Some(PasswordManager::Bitwarden);

    // Execute
    let started = Instant::now();
    let page = desk.page();

    // Assert
    assert!(started.elapsed() < Duration::from_secs(5), "the window waits 5 seconds for a page");
    assert_eq!((page.request, page.rows), (Some(PasswordManager::Bitwarden), Vec::new()));
}

#[test]
fn the_first_reference_creates_a_private_file() {
    // Setup
    let home = Home::new();
    let desk = home.desk(Vec::new(), Vec::new());

    // Execute
    desk.save("TYPESAFE_API_KEY", "op://Private/Typesafe/credential").expect("saved");

    // Assert
    assert_eq!(home.text().as_deref(), Some("TYPESAFE_API_KEY=op://Private/Typesafe/credential\n"));
    assert_eq!(fs::metadata(home.file()).expect("file").permissions().mode() & 0o777, 0o600);
}

#[test]
fn a_change_that_the_keyring_refuses_leaves_both_places_as_they_were_and_says_why() {
    for text in ["pasted", "op://Private/Forgejo/token"] {
        // Setup
        let home = Home::new();
        home.write("FORGEJO_TOKEN=bw://forgejo\n");
        home.keep(Secret::ForgejoToken, "earlier");
        home.lock_keyring();
        let desk = home.desk(Vec::new(), Vec::new());

        // Execute
        let refused = desk.save("FORGEJO_TOKEN", text).expect_err("refused").to_string();

        // Assert
        assert!(refused.contains("the keyring is locked"), "{refused}");
        assert_eq!(home.kept(Secret::ForgejoToken).as_deref(), Some("earlier"), "{text}");
        assert_eq!(home.text().as_deref(), Some("FORGEJO_TOKEN=bw://forgejo\n"), "{text}");
        assert_eq!(desk.page().change, None, "{text}");
    }
}

#[test]
fn undo_puts_back_the_keyring_entry_and_the_file_once() {
    // Setup
    let home = Home::new();
    home.write("FORGEJO_TOKEN=bw://forgejo\n");
    home.keep(Secret::ForgejoToken, "earlier");
    let desk = home.desk(Vec::new(), Vec::new());

    // Execute
    desk.remove("FORGEJO_TOKEN").expect("removed");
    let removed = (home.kept(Secret::ForgejoToken), home.text());
    let change = desk.page().change.expect("a change to undo");
    desk.undo(change.id).expect("undone");
    let again = desk.undo(change.id);

    // Assert
    assert_eq!(removed, (None, Some(String::new())));
    assert_eq!((change.name.as_str(), change.kind), ("FORGEJO_TOKEN", KeyChangeKind::Removed));
    assert_eq!(home.kept(Secret::ForgejoToken).as_deref(), Some("earlier"));
    assert_eq!(home.text().as_deref(), Some("FORGEJO_TOKEN=bw://forgejo\n"));
    assert!(again.is_err());
}

#[test]
fn undo_of_a_change_to_a_reference_needs_no_second_unlock() {
    let changes: [fn(&KeyDesk) -> Result<()>; 3] = [
        |desk| desk.remove("FORGEJO_TOKEN"),
        |desk| desk.save("FORGEJO_TOKEN", "a-value"),
        |desk| desk.save("FORGEJO_TOKEN", "bw://another"),
    ];
    for change in changes {
        // Setup
        let home = Home::new();
        home.write("FORGEJO_TOKEN=bw://forgejo\n");
        home.install_bitwarden("earlier");
        let desk = home.desk(Vec::new(), vec![forgejo_need()]);
        let unlocking = desk.unlock(PasswordManager::Bitwarden, &Password::new("typed".to_owned()));
        change(&desk).expect("changed");
        let changed = desk.secrets.value(Secret::ForgejoToken);

        // Execute
        desk.undo(desk.page().change.expect("a change to undo").id).expect("undone");

        // Assert
        assert_eq!(unlocking, Unlocking::Unlocked);
        assert_ne!(changed.as_deref(), Some("earlier"));
        assert_eq!(desk.secrets.value(Secret::ForgejoToken).as_deref(), Some("earlier"));
        assert_eq!(home.text().as_deref(), Some("FORGEJO_TOKEN=bw://forgejo\n"));
    }
}

#[test]
fn undo_of_saving_the_same_reference_again_keeps_the_newer_value() {
    // Setup
    let home = Home::new();
    home.write("FORGEJO_TOKEN=bw://forgejo\n");
    home.install_bitwarden("earlier");
    let desk = home.desk(Vec::new(), vec![forgejo_need()]);
    let typed = Password::new("typed".to_owned());
    let unlocking = desk.unlock(PasswordManager::Bitwarden, &typed);
    home.install_bitwarden("newer");
    desk.save("FORGEJO_TOKEN", "bw://forgejo").expect("saved");
    let unlocking_again = desk.unlock(PasswordManager::Bitwarden, &typed);

    // Execute
    desk.undo(desk.page().change.expect("a change to undo").id).expect("undone");

    // Assert
    assert_eq!([unlocking, unlocking_again], [Unlocking::Unlocked, Unlocking::Unlocked]);
    assert_eq!(desk.secrets.value(Secret::ForgejoToken).as_deref(), Some("newer"));
}

#[test]
fn undo_refuses_when_the_file_changed_since() {
    // Setup
    let home = Home::new();
    home.write("GITLAB_TOKEN=glpat-x\n");
    let desk = home.desk(Vec::new(), Vec::new());
    desk.save("FORGEJO_TOKEN", "bw://forgejo").expect("saved");
    let id = desk.page().change.expect("a change to undo").id;

    // Execute
    home.write("GITLAB_TOKEN=glpat-y\n");
    let refused = desk.undo(id).expect_err("refused").to_string();

    // Assert
    assert!(refused.contains("secrets.env changed since"), "{refused}");
    assert_eq!(home.text().as_deref(), Some("GITLAB_TOKEN=glpat-y\n"));
}

#[test]
fn a_key_of_several_lines_or_none_or_an_unknown_name_is_refused() {
    // Setup
    let home = Home::new();
    let desk = home.desk(Vec::new(), Vec::new());

    // Execute
    let refused = [("FORGEJO_TOKEN", "one\ntwo"), ("FORGEJO_TOKEN", " "), ("AWS_KEY", "one")]
        .map(|(name, text)| desk.save(name, text).is_err());

    // Assert
    assert_eq!(refused, [true; 3]);
    assert_eq!((home.kept(Secret::ForgejoToken), home.text()), (None, None));
}

#[test]
fn a_change_can_be_undone_only_by_its_id_and_only_until_the_undo_time_is_over() {
    // Setup
    let home = Home::new();
    let desk = home.desk_with("undo_secs = 5", GhLogin::LoggedOut, Vec::new(), Vec::new());
    let undo_time = Duration::from_secs(5);
    let saved_at = SystemTime::now();

    // Execute
    desk.save("FORGEJO_TOKEN", "pasted").expect("saved");
    let change = desk.page().change.expect("a change to undo");
    let left = desk.forget_expired().expect("the change is at hand");
    let another = desk.undo(change.id + 1);
    thread::sleep(left + Duration::from_millis(50));
    let (shown, too_late) = (desk.page().change, desk.undo(change.id));
    let afterwards = desk.forget_expired();

    // Assert
    let until = UNIX_EPOCH + Duration::from_millis(change.undo_until_ms);
    let shown_time = until.duration_since(saved_at).expect("the undo ends after the save");
    assert!((Duration::from_secs(4)..Duration::from_secs(7)).contains(&shown_time), "{shown_time:?}");
    assert!(left > Duration::from_secs(1) && left <= undo_time, "{left:?}");
    assert!(another.is_err() && too_late.is_err());
    assert_eq!((shown, afterwards), (None, None));
    assert_eq!(home.kept(Secret::ForgejoToken).as_deref(), Some("pasted"));
}

#[test]
fn every_change_asks_the_daemon_for_a_pass_once() {
    // Setup
    let home = Home::new();
    let desk = home.desk(Vec::new(), Vec::new());
    let (asked, passes) = mpsc::channel();
    let hook = |asked: mpsc::Sender<()>| Box::new(move || asked.send(()).expect("the test listens"));
    desk.set_request_pass(hook(asked.clone())).expect("the first hook");

    // Execute
    let second = desk.set_request_pass(hook(asked));
    desk.save("FORGEJO_TOKEN", "pasted").expect("saved");
    let after_save = passes.try_iter().count();
    desk.remove("FORGEJO_TOKEN").expect("removed");
    let after_remove = passes.try_iter().count();
    desk.undo(desk.page().change.expect("a change to undo").id).expect("undone");
    let after_undo = passes.try_iter().count();

    // Assert
    assert!(second.is_err());
    assert_eq!((after_save, after_remove, after_undo), (1, 1, 1));
}

#[test]
fn the_gh_login_stands_in_for_the_github_token_and_for_no_other_key() {
    for (login, expected) in [(GhLogin::LoggedIn, Some(KeySource::GhLogin)), (GhLogin::LoggedOut, None)] {
        // Setup
        let home = Home::new();
        let desk = home.desk_with("", login, Vec::new(), vec![forgejo_need()]);

        // Execute
        let [github, forgejo] = [Secret::GitHubToken, Secret::ForgejoToken].map(|secret| row(&desk, secret));

        // Assert
        assert_eq!(github.source, expected, "{login:?}");
        assert_eq!((forgejo.source, forgejo.state), (None, KeyState::Missing), "{login:?}");
    }
}

#[test]
fn a_row_says_why_its_password_manager_failed_only_while_something_needs_the_key_from_it() {
    // Setup
    let home = Home::new();
    home.write("FORGEJO_TOKEN=bw://forgejo\n");
    write_executable(&home.0.join("bw"), "#!/bin/sh\necho 'You are not logged in.' >&2\nexit 1\n").expect("bw");
    let desk = home.desk(Vec::new(), vec![forgejo_need()]);

    // Execute
    let unlocking = desk.unlock(PasswordManager::Bitwarden, &Password::new("typed".to_owned()));
    let needed = row(&desk, Secret::ForgejoToken).failure;
    desk.needs.replace(Vec::new());
    let unneeded = row(&desk, Secret::ForgejoToken).failure;

    // Assert
    let reason = "Bitwarden is not logged in; run `bw login` in a terminal".to_owned();
    assert_eq!(unlocking, Unlocking::Failed(reason.clone()));
    assert_eq!((needed, unneeded), (Some(reason), None));
}

#[test]
fn a_second_page_asks_the_keyring_nothing_and_a_changed_need_or_identity_shows_at_once() {
    // Setup
    let home = Home::new();
    let desk = home.desk(Vec::new(), Vec::new());
    let first = desk.page();
    let asked = home.lookups();

    // Execute
    let started = Instant::now();
    let second = desk.page();
    let (took, asked_again) = (started.elapsed(), home.lookups());
    desk.needs.replace(vec![forgejo_need()]);
    let needed = row(&desk, Secret::ForgejoToken).state;
    desk.config.replace(DaemonConfig::parse("identity = \"servitor\"").expect("machine config"));
    let of_servitor = desk.page().rows;

    // Assert
    assert!(asked > 0);
    assert_eq!((second, asked_again), (first, asked));
    assert!(took < Duration::from_secs(1), "{took:?}");
    assert_eq!(needed, KeyState::Missing);
    let listed: Vec<_> =
        of_servitor.iter().map(|row| row.name.as_str()).filter(|name| name.contains("LINEAR")).collect();
    assert_eq!(listed, ["LINEAR_CLIENT_ID", "LINEAR_CLIENT_SECRET"]);
}

#[test]
fn a_key_from_outside_shows_after_ten_seconds_unless_the_keyring_kept_the_operator_waiting() {
    // Setup
    let [quick, slow] = [Home::new(), Home::new()];
    fs::write(slow.0.join("slow"), "").expect("slow keyring");
    let desks = [&quick, &slow].map(|home| home.desk(Vec::new(), vec![forgejo_need()]));
    let looked_up = || desks.iter().all(|desk| !desk.page().rows.is_empty());
    let is_looked_up = (0..100).any(|_| {
        looked_up() || {
            thread::sleep(Duration::from_millis(100));
            false
        }
    });

    // Execute
    for home in [&quick, &slow] {
        home.keep(Secret::ForgejoToken, "from-outside");
    }
    let soon = desks.each_ref().map(|desk| row(desk, Secret::ForgejoToken).state);
    thread::sleep(Duration::from_millis(10_100));
    let later = desks.each_ref().map(|desk| row(desk, Secret::ForgejoToken).state);

    // Assert
    assert!(is_looked_up);
    assert_eq!(soon, [KeyState::Missing; 2]);
    assert_eq!(later, [KeyState::Set, KeyState::Missing], "a keyring that prompted is not asked again so soon");
}

/// What the secrets file of a generated machine says about the Forgejo token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Written {
    Nowhere,
    Literal,
    Reference,
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]
    #[test]
    fn a_row_names_the_source_that_the_daemon_uses_and_the_later_ones_and_no_value_leaves_the_desk(
        in_environment in any::<bool>(),
        written in prop::sample::select(vec![Written::Nowhere, Written::Literal, Written::Reference]),
        in_keyring in any::<bool>(),
        is_needed in any::<bool>(),
    ) {
        // Setup
        let secret = Secret::ForgejoToken;
        let home = Home::new();
        let reference = KeySource::Reference { manager: PasswordManager::Bitwarden, text: "bw://forgejo".to_owned() };
        match written {
            Written::Nowhere => {}
            Written::Literal => home.write(&format!("{secret}={}", value_in("file", secret))),
            Written::Reference => home.write(&format!("{secret}=bw://forgejo")),
        }
        if in_keyring {
            home.keep(secret, &value_in("keyring", secret));
        }
        let set = if in_environment { vec![secret] } else { Vec::new() };
        let desk = home.desk(set, if is_needed { vec![forgejo_need()] } else { Vec::new() });

        // Execute
        let page = desk.page();
        let row = row(&desk, secret);
        let used = desk.secrets.value(secret);

        // Assert
        let mut holding = Vec::new();
        holding.extend(in_environment.then_some((KeySource::Environment, Some("environment"))));
        match written {
            Written::Nowhere => {}
            Written::Literal => holding.push((KeySource::SecretsFile, Some("file"))),
            Written::Reference => holding.push((reference.clone(), None)),
        }
        holding.extend(in_keyring.then_some((KeySource::Keyring, Some("keyring"))));
        let in_force = holding.iter().position(|(_, value)| value.is_some());
        let expected_value = in_force.and_then(|at| holding[at].1).map(|source| value_in(source, secret));
        let unread = (!in_environment && written == Written::Reference).then_some(reference);
        let (source, overrides, state) = match in_force {
            Some(at) => {
                let mut sources = holding.into_iter().skip(at).map(|(source, _)| source);
                (sources.next(), sources.collect(), KeyState::Set)
            }
            None => {
                let state = match (is_needed, written) {
                    (true, Written::Reference) => KeyState::Locked,
                    (true, _) => KeyState::Missing,
                    (false, _) => KeyState::Unneeded,
                };
                (None, Vec::new(), state)
            }
        };
        prop_assert_eq!(used, expected_value);
        prop_assert_eq!((row.source, row.unread, row.overrides, row.state), (source, unread, overrides, state));
        let mut message = capnp::message::Builder::new_default();
        write_page(message.init_root(), &page);
        let sent = String::from_utf8_lossy(&capnp::serialize::write_message_to_words(&message)).into_owned();
        prop_assert!(!sent.contains("-value-of-"));
    }
}

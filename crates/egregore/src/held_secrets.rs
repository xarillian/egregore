//! The secrets a daemon holds: what it read from `secrets.env` and the password managers, replaced as a whole whenever a
//! key changes.

use std::iter;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use egregore_contracts::keys::{KeySource, Password, PasswordManager, Unlocking};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::secrets::{Secret, SecretsFile};
use egregore_swarm_runtime::secrets::{
    LockedManager, Resolved, SecretTools, SecretValues, Terminal, UnlockFailure, Unread, WhyUnread, locked_managers,
    read_secrets_file, resolve_file, unlock,
};

use crate::live_machine::Live;
use crate::needed_secrets::SecretNeed;

/// Looks a secret up in the environment.
type FromEnvironment = Box<dyn Fn(Secret) -> Option<String> + Send + Sync>;

/// A daemon's secrets, and the revision of them, which grows with every change.
pub(crate) struct HeldSecrets {
    path: PathBuf,
    tools: SecretTools,
    environment: FromEnvironment,
    held: Live<Held>,
    changing: Mutex<()>,
}

/// What the daemon read at one revision.
#[derive(Clone)]
struct Held {
    file: Option<Arc<SecretsFile>>,
    values: SecretValues,
    unread: Vec<Unread>,
    revision: u64,
}

/// One source that keeps a secret, and its value unless it is in a password manager that was not read. It has no
/// `Debug`, so the value cannot slip into a log line.
pub(crate) struct Kept {
    pub(crate) source: KeySource,
    pub(crate) value: Option<String>,
}

/// Proof that no other thread changes a key meanwhile.
pub(crate) struct Changing<'a> {
    secrets: &'a HeldSecrets,
    _alone: MutexGuard<'a, ()>,
}

impl HeldSecrets {
    /// Reads the secrets file at `path` and holds every value written in it. Reads no password manager.
    ///
    /// # Errors
    ///
    /// Returns an error when the secrets file is unreadable.
    pub(crate) fn open(path: PathBuf, tools: SecretTools, environment: FromEnvironment) -> Result<Self> {
        let none = Held { file: None, values: SecretValues::default(), unread: Vec::new(), revision: 0 };
        let held = none.over(read_secrets_file(&path)?, &tools);
        Ok(Self { path, tools, environment, held: Live::new(held), changing: Mutex::new(()) })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) const fn tools(&self) -> &SecretTools {
        &self.tools
    }

    pub(crate) fn file(&self) -> Option<Arc<SecretsFile>> {
        self.held.current().file.clone()
    }

    pub(crate) fn revision(&self) -> u64 {
        self.held.current().revision
    }

    /// Returns every source that keeps `secret`, in the order egregore looks: the environment, `secrets.env`, and the
    /// keyring. Asks the keyring only once the caller gets there.
    pub(crate) fn sources(&self, secret: Secret) -> impl Iterator<Item = Kept> + '_ {
        let held = self.held.current();
        let environment = iter::once_with(move || {
            (self.environment)(secret).map(|value| Kept { source: KeySource::Environment, value: Some(value) })
        });
        let file = iter::once_with(move || held.in_file(secret));
        let keyring = iter::once_with(move || {
            let value = self.tools.keyring.lookup(secret.name())?;
            Some(Kept { source: KeySource::Keyring, value: Some(value) })
        });
        environment.chain(file).chain(keyring).flatten()
    }

    /// Returns `secret` from the first source that has a value. A password manager entry that was not read falls
    /// through to the keyring.
    pub(crate) fn value(&self, secret: Secret) -> Option<String> {
        self.sources(secret).find_map(|kept| kept.value)
    }

    /// Returns why a password manager left `secret` unread, if one was tried or skipped.
    pub(crate) fn why_unread(&self, secret: Secret) -> Option<WhyUnread> {
        let held = self.held.current();
        held.unread.iter().find(|unread| unread.secrets.contains(&secret)).map(|unread| unread.why.clone())
    }

    /// Returns the password managers that have to be unlocked before the daemon can read what `needs` name.
    pub(crate) fn locked(&self, needs: &[SecretNeed]) -> Vec<LockedManager> {
        let held = self.held.current();
        held.file
            .as_ref()
            .map_or_else(Vec::new, |file| locked_managers(file, &self.to_read(&held, file, needs), &self.tools))
    }

    /// Reads what `needs` name from the password managers, asking `question` on `terminal` before one that has to be
    /// unlocked starts. Returns a warning for each that failed. One that the operator skips gives no warning.
    pub(crate) fn read(
        &self,
        needs: &[SecretNeed],
        terminal: Terminal,
        question: impl Fn(&LockedManager) -> String,
    ) -> Vec<String> {
        let _changing = self.change();
        let mut held = (*self.held.current()).clone();
        let Some(file) = held.file.clone() else {
            return Vec::new();
        };
        let wanted = self.to_read(&held, &file, needs);
        if wanted.is_empty() {
            return held.unread.iter().filter_map(Unread::failure).collect();
        }
        let tools = SecretTools { terminal, ..self.tools.clone() };
        let resolved = resolve_file(&file, &wanted, &tools, question);
        held.revision += 1;
        held.values.absorb(resolved.values);
        held.unread.extend(resolved.unread);
        let failures = held.unread.iter().filter_map(Unread::failure).collect();
        self.held.replace(held);
        failures
    }

    /// Takes in a changed secrets file, and reads what `needs` name from the password managers that ask nobody. Returns
    /// the revision, which stays the same while another thread changes a key.
    ///
    /// # Errors
    ///
    /// Returns an error when the secrets file is unreadable, which leaves the secrets as they were.
    pub(crate) fn reread(&self, needs: &[SecretNeed]) -> Result<u64> {
        if let Ok(alone) = self.changing.try_lock() {
            Changing { secrets: self, _alone: alone }.reread(needs)?;
        }
        Ok(self.revision())
    }

    /// Waits until this thread alone may change a key.
    pub(crate) fn change(&self) -> Changing<'_> {
        Changing { secrets: self, _alone: self.changing.lock().unwrap_or_else(PoisonError::into_inner) }
    }

    /// Returns the secrets that `needs` name and `file` keeps in a password manager, unless the environment sets them,
    /// the daemon holds them, or their password manager was already tried.
    fn to_read(&self, held: &Held, file: &SecretsFile, needs: &[SecretNeed]) -> Vec<Secret> {
        self.needed_from(file, needs, |_| true)
            .into_iter()
            .filter(|secret| held.values.get(*secret).is_none())
            .filter(|secret| held.unread.iter().all(|unread| !unread.secrets.contains(secret)))
            .collect()
    }

    /// Returns the secrets that `needs` name and `file` keeps in a password manager that `is_wanted`, unless the
    /// environment sets them.
    fn needed_from(
        &self,
        file: &SecretsFile,
        needs: &[SecretNeed],
        is_wanted: impl Fn(PasswordManager) -> bool,
    ) -> Vec<Secret> {
        file.entries()
            .filter(|(_, source)| source.manager().is_some_and(&is_wanted))
            .map(|(secret, _)| secret)
            .filter(|secret| needs.iter().any(|need| need.secret == *secret))
            .filter(|secret| (self.environment)(*secret).is_none())
            .collect()
    }
}

impl Changing<'_> {
    /// Takes in a changed secrets file, as [`HeldSecrets::reread`] does.
    ///
    /// # Errors
    ///
    /// Returns an error when the secrets file is unreadable, which leaves the secrets as they were.
    pub(crate) fn reread(&self, needs: &[SecretNeed]) -> Result<()> {
        let HeldSecrets { path, tools, held, .. } = self.secrets;
        let before = held.current();
        let file = read_secrets_file(path)?;
        let is_changed = file.as_ref() != before.file.as_deref();
        let mut next = if is_changed { before.over(file, tools) } else { (*before).clone() };
        if self.read_unattended(&mut next, needs) || is_changed {
            next.revision += 1;
            held.replace(next);
        }
        Ok(())
    }

    /// Counts a change to `secret`, which the secrets file does not always show. Forgets what was read for it from a
    /// password manager, whose entry can hold another value by now.
    pub(crate) fn count(&self, secret: Secret) {
        let mut next = (*self.secrets.held.current()).clone();
        next.revision += 1;
        if next.is_in_manager(secret) {
            next.values = next.values.only(|held| held != secret);
            next.forget_unread(&[secret]);
        }
        self.secrets.held.replace(next);
    }

    /// Returns what was read for `secret` from the password manager that keeps it, which [`Self::count`] forgets.
    pub(crate) fn read_for(&self, secret: Secret) -> SecretValues {
        let held = self.secrets.held.current();
        if held.is_in_manager(secret) { held.values.only(|kept| kept == secret) } else { SecretValues::default() }
    }

    /// Holds what [`Self::read_for`] returned for `secret` again, unless its password manager gave a value since.
    pub(crate) fn hold_again(&self, secret: Secret, read: SecretValues) {
        let mut next = (*self.secrets.held.current()).clone();
        if read.get(secret).is_none() || next.values.get(secret).is_some() {
            return;
        }
        next.values.absorb(read);
        next.forget_unread(&[secret]);
        next.revision += 1;
        self.secrets.held.replace(next);
    }

    /// Unlocks `manager` with what the operator `typed` and reads what `needs` name from it.
    pub(crate) fn unlock(&self, manager: PasswordManager, typed: &Password, needs: &[SecretNeed]) -> Unlocking {
        let mut next = (*self.secrets.held.current()).clone();
        let Some(file) = next.file.clone() else {
            return Unlocking::Failed(format!("secrets.env names nothing in {manager}"));
        };
        let wanted = self.secrets.needed_from(&file, needs, |kept_in| kept_in == manager);
        let unlocking = match unlock(&file, manager, &wanted, typed, &self.secrets.tools) {
            Ok(Resolved { values, unread }) => {
                next.values.absorb(values);
                next.forget_unread(&wanted);
                next.unread.extend(unread);
                next.revision += 1;
                Unlocking::Unlocked
            }
            Err(UnlockFailure::Refused) => return Unlocking::Refused,
            Err(UnlockFailure::Failed(reason)) => {
                next.leave_unread(wanted, WhyUnread::Failed(reason.clone()));
                Unlocking::Failed(reason)
            }
        };
        self.secrets.held.replace(next);
        unlocking
    }

    /// Records that the operator skipped `manager`, so that nothing asks for what `needs` name in it again.
    pub(crate) fn skip(&self, manager: PasswordManager, needs: &[SecretNeed]) {
        let mut next = (*self.secrets.held.current()).clone();
        let Some(file) = next.file.clone() else {
            return;
        };
        next.leave_unread(self.secrets.needed_from(&file, needs, |kept_in| kept_in == manager), WhyUnread::Skipped);
        self.secrets.held.replace(next);
    }

    /// Reads what `needs` name from the password managers that ask nobody, and returns whether one was tried.
    fn read_unattended(&self, next: &mut Held, needs: &[SecretNeed]) -> bool {
        let Some(file) = next.file.clone() else {
            return false;
        };
        let mut wanted = self.secrets.to_read(next, &file, needs);
        let locked = locked_managers(&file, &wanted, &self.secrets.tools);
        wanted.retain(|secret| locked.iter().all(|locked| !locked.secrets.contains(secret)));
        if wanted.is_empty() {
            return false;
        }
        let resolved = resolve_file(&file, &wanted, &self.secrets.tools, |locked| locked.manager.to_string());
        next.values.absorb(resolved.values);
        next.unread.extend(resolved.unread);
        true
    }
}

impl Held {
    /// Returns what the daemon holds once the secrets file reads as `file`: every value written in it, and what was read
    /// from a password manager for each entry that stayed the same.
    fn over(&self, file: Option<SecretsFile>, tools: &SecretTools) -> Self {
        let mut next =
            Self { file: None, values: SecretValues::default(), unread: Vec::new(), revision: self.revision };
        let Some(file) = file else {
            return next;
        };
        let written: Vec<Secret> =
            file.entries().filter(|(_, source)| source.manager().is_none()).map(|(secret, _)| secret).collect();
        next.values.absorb(resolve_file(&file, &written, tools, |locked| locked.manager.to_string()).values);
        let stayed = |secret: Secret| {
            let before = self.file.as_ref().and_then(|before| before.source(secret));
            before.is_some() && before == file.source(secret)
        };
        next.values.absorb(self.values.only(stayed));
        next.unread.clone_from(&self.unread);
        next.keep_unread(stayed);
        next.file = Some(Arc::new(file));
        next
    }

    fn in_file(&self, secret: Secret) -> Option<Kept> {
        let kept = self.file.as_ref()?.source(secret)?;
        let source = match kept.manager().zip(kept.reference()) {
            Some((manager, text)) => KeySource::Reference { manager, text },
            None => KeySource::SecretsFile,
        };
        Some(Kept { source, value: self.values.get(secret).map(str::to_owned) })
    }

    fn is_in_manager(&self, secret: Secret) -> bool {
        self.file.as_ref().and_then(|file| file.source(secret)).is_some_and(|source| source.manager().is_some())
    }

    fn forget_unread(&mut self, secrets: &[Secret]) {
        self.keep_unread(|secret| !secrets.contains(&secret));
    }

    fn keep_unread(&mut self, is_kept: impl Fn(Secret) -> bool) {
        for unread in &mut self.unread {
            unread.secrets.retain(|secret| is_kept(*secret));
        }
        self.unread.retain(|unread| !unread.secrets.is_empty());
    }

    fn leave_unread(&mut self, secrets: Vec<Secret>, why: WhyUnread) {
        self.forget_unread(&secrets);
        if !secrets.is_empty() {
            self.unread.push(Unread { secrets, why });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;

    use egregore_contracts::keys::{Password, PasswordManager, Unlocking};
    use egregore_factory_rules::ports::RepoId;
    use egregore_factory_rules::secrets::Secret;
    use egregore_swarm_runtime::secrets::{Keyring, OpSignIn, SecretTools, Terminal, WhyUnread};
    use egregore_test_support::{temp_socket_dir, write_executable};
    use proptest::prelude::*;

    use super::HeldSecrets;
    use crate::needed_secrets::{SecretNeed, Without};

    /// A home with a secrets file, and password managers that are not installed until a test installs them.
    struct Home(PathBuf);

    impl Home {
        fn with(file: &str) -> Self {
            let home = Self(temp_socket_dir("held"));
            fs::create_dir_all(&home.0).expect("home");
            home.write(file);
            home
        }

        fn write(&self, file: &str) {
            fs::write(self.0.join("secrets.env"), file).expect("secrets file");
            fs::set_permissions(self.0.join("secrets.env"), Permissions::from_mode(0o600)).expect("private");
        }

        /// Installs a `bw` that opens for the text `sesame` and holds `pw-<item>` for every item.
        fn install_bw(&self) {
            let bw = "#!/bin/sh\ncase \"$1\" in\n  unlock) [ \"$(cat)\" = sesame ] || { echo 'The decryption operation \
                      failed' >&2; exit 1; }; echo s3 ;;\n  get) echo \"pw-$3\" ;;\nesac\n";
            write_executable(&self.0.join("bw"), bw).expect("bw");
        }

        fn hold(&self, session: Option<&str>, set: &'static [Secret]) -> HeldSecrets {
            let tools = SecretTools {
                op: self.0.join("op"),
                bw: self.0.join("bw"),
                keyring: Keyring::Absent,
                session: session.map(str::to_owned),
                op_sign_in: OpSignIn::Operator,
                terminal: Terminal::Absent,
            };
            let environment = |secret| set.contains(&secret).then(|| "from-environment".to_owned());
            HeldSecrets::open(self.0.join("secrets.env"), tools, Box::new(environment)).expect("readable")
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.0));
        }
    }

    fn need(secret: Secret) -> SecretNeed {
        let project = RepoId::parse("acme/widgets").expect("repo");
        SecretNeed { secret, project, reason: "acme/widgets".to_owned(), without: Without::NoAgents }
    }

    fn typed(text: &str) -> Password {
        Password::new(text.to_owned())
    }

    #[test]
    fn a_value_written_in_the_file_is_held_without_a_need_and_a_password_manager_is_left_alone() {
        // Setup
        let home = Home::with("FORGEJO_TOKEN=bw://forgejo\nGITLAB_TOKEN=glpat-x");
        let needs = [need(Secret::GitHubToken)];

        // Execute
        let secrets = home.hold(None, &[]);
        let warnings = secrets.read(&needs, Terminal::Absent, |locked| locked.manager.to_string());

        // Assert
        assert_eq!(secrets.value(Secret::GitLabToken).as_deref(), Some("glpat-x"));
        assert!(secrets.locked(&needs).is_empty() && warnings.is_empty(), "{warnings:?}");
        assert_eq!(secrets.why_unread(Secret::ForgejoToken), None);
    }

    #[test]
    fn an_edited_file_counts_as_one_change_and_keeps_what_was_read_for_an_entry_that_stayed() {
        // Setup
        let home = Home::with("FORGEJO_TOKEN=bw://forgejo\nGITLAB_TOKEN=glpat-x");
        home.install_bw();
        let secrets = home.hold(None, &[]);
        let needs = [need(Secret::ForgejoToken)];
        let unlocked = secrets.change().unlock(PasswordManager::Bitwarden, &typed("sesame"), &needs);
        let before = secrets.revision();

        // Execute
        home.write("FORGEJO_TOKEN=bw://forgejo\nGITLAB_TOKEN=glpat-y\n");
        let changed = secrets.reread(&needs).expect("reads");
        let unchanged = secrets.reread(&needs).expect("reads");
        let read = [Secret::ForgejoToken, Secret::GitLabToken].map(|secret| secrets.value(secret));

        // Assert
        assert_eq!(unlocked, Unlocking::Unlocked);
        assert_eq!((changed, unchanged), (before + 1, before + 1));
        assert_eq!(read.each_ref().map(Option::as_deref), [Some("pw-forgejo"), Some("glpat-y")]);
    }

    #[test]
    fn an_entry_that_moved_to_another_item_is_locked_until_the_next_unlock_unless_a_session_is_open() {
        for (session, expected) in [(None, None), (Some("s3"), Some("pw-moved"))] {
            // Setup
            let home = Home::with("FORGEJO_TOKEN=bw://forgejo");
            home.install_bw();
            let secrets = home.hold(session, &[]);
            let needs = [need(Secret::ForgejoToken)];
            let unlocked = secrets.change().unlock(PasswordManager::Bitwarden, &typed("sesame"), &needs);

            // Execute
            home.write("FORGEJO_TOKEN=bw://moved");
            secrets.reread(&needs).expect("reads");

            // Assert
            assert_eq!(unlocked, Unlocking::Unlocked);
            assert_eq!(secrets.value(Secret::ForgejoToken).as_deref(), expected, "{session:?}");
            assert_eq!(secrets.locked(&needs).len(), usize::from(expected.is_none()), "{session:?}");
        }
    }

    #[test]
    fn an_unreadable_file_leaves_the_secrets_and_their_revision_as_they_were() {
        // Setup
        let home = Home::with("GITLAB_TOKEN=glpat-x");
        let secrets = home.hold(None, &[]);

        // Execute
        home.write("this is no entry");
        let reread = secrets.reread(&[]);

        // Assert
        assert!(reread.is_err());
        assert_eq!((secrets.value(Secret::GitLabToken).as_deref(), secrets.revision()), (Some("glpat-x"), 0));
    }

    #[test]
    fn a_skipped_password_manager_is_not_asked_about_again_and_still_unlocks_later() {
        // Setup
        let home = Home::with("FORGEJO_TOKEN=bw://forgejo");
        home.install_bw();
        let secrets = home.hold(None, &[]);
        let needs = [need(Secret::ForgejoToken)];

        // Execute
        secrets.change().skip(PasswordManager::Bitwarden, &needs);
        let (asked_again, why) = (secrets.locked(&needs), secrets.why_unread(Secret::ForgejoToken));
        let refused = secrets.change().unlock(PasswordManager::Bitwarden, &typed("guess"), &needs);
        let accepted = secrets.change().unlock(PasswordManager::Bitwarden, &typed("sesame"), &needs);

        // Assert
        assert!(asked_again.is_empty(), "{asked_again:?}");
        assert_eq!(why, Some(WhyUnread::Skipped));
        assert_eq!((refused, accepted), (Unlocking::Refused, Unlocking::Unlocked));
        assert_eq!(secrets.value(Secret::ForgejoToken).as_deref(), Some("pw-forgejo"));
        assert_eq!(secrets.why_unread(Secret::ForgejoToken), None);
    }

    #[test]
    fn an_item_that_an_unlocked_bitwarden_does_not_give_says_why_and_withholds_no_other_key() {
        // Setup
        let home = Home::with("FORGEJO_TOKEN=bw://forgejo\nGITLAB_TOKEN=bw://gone");
        let bw = "#!/bin/sh\ncase \"$1\" in unlock) echo s3 ;; get) [ \"$3\" = forgejo ] || { echo 'Not found.' >&2; \
                  exit 1; }; echo pw ;; esac\n";
        write_executable(&home.0.join("bw"), bw).expect("bw");
        let secrets = home.hold(None, &[]);
        let needs = [need(Secret::ForgejoToken), need(Secret::GitLabToken)];

        // Execute
        let unlocked = secrets.change().unlock(PasswordManager::Bitwarden, &typed("sesame"), &needs);

        // Assert
        assert_eq!(unlocked, Unlocking::Unlocked);
        assert_eq!(secrets.value(Secret::ForgejoToken).as_deref(), Some("pw"));
        assert_eq!(secrets.why_unread(Secret::ForgejoToken), None);
        let why = secrets.why_unread(Secret::GitLabToken);
        assert!(matches!(&why, Some(WhyUnread::Failed(reason)) if reason.contains("Not found.")), "{why:?}");
    }

    #[test]
    fn every_value_read_from_a_password_manager_raises_the_revision() {
        // Setup
        let home = Home::with("FORGEJO_TOKEN=bw://forgejo");
        home.install_bw();
        let needs = [need(Secret::ForgejoToken)];
        let (at_start, in_window) = (home.hold(Some("s3"), &[]), home.hold(None, &[]));

        // Execute
        let warnings = at_start.read(&needs, Terminal::Absent, |locked| locked.manager.to_string());
        let unlocked = in_window.change().unlock(PasswordManager::Bitwarden, &typed("sesame"), &needs);

        // Assert
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(unlocked, Unlocking::Unlocked);
        for secrets in [&at_start, &in_window] {
            assert_eq!(secrets.value(Secret::ForgejoToken).as_deref(), Some("pw-forgejo"));
            assert!(secrets.revision() > 0, "what was looked up before the read must not count any longer");
        }
    }

    #[test]
    fn a_change_forgets_what_a_password_manager_gave_for_the_key_and_no_value_written_in_the_file() {
        // Setup
        let home = Home::with("FORGEJO_TOKEN=bw://forgejo\nGITLAB_TOKEN=glpat-x");
        home.install_bw();
        let secrets = home.hold(None, &[]);
        let needs = [need(Secret::ForgejoToken)];
        let unlocked = secrets.change().unlock(PasswordManager::Bitwarden, &typed("sesame"), &needs);

        // Execute
        secrets.change().count(Secret::ForgejoToken);
        secrets.change().count(Secret::GitLabToken);

        // Assert
        assert_eq!(unlocked, Unlocking::Unlocked);
        assert_eq!(secrets.value(Secret::ForgejoToken), None);
        assert_eq!(secrets.value(Secret::GitLabToken).as_deref(), Some("glpat-x"));
    }

    #[test]
    fn unlocking_one_password_manager_leaves_the_other_one_skipped() {
        // Setup
        let home = Home::with("FORGEJO_TOKEN=bw://forgejo\nGITLAB_TOKEN=op://vault/gitlab/key");
        home.install_bw();
        let secrets = home.hold(None, &[]);
        let needs = [need(Secret::ForgejoToken), need(Secret::GitLabToken)];
        for manager in [PasswordManager::OnePassword, PasswordManager::Bitwarden] {
            secrets.change().skip(manager, &needs);
        }

        // Execute
        let unlocked = secrets.change().unlock(PasswordManager::Bitwarden, &typed("sesame"), &needs);

        // Assert
        assert_eq!(unlocked, Unlocking::Unlocked);
        assert_eq!(secrets.why_unread(Secret::ForgejoToken), None);
        assert_eq!(secrets.why_unread(Secret::GitLabToken), Some(WhyUnread::Skipped));
        assert!(secrets.locked(&needs).is_empty(), "nothing asks about a skipped password manager again");
    }

    /// Where a generated secrets file says a secret comes from.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Written {
        Nowhere,
        Literal,
        OnePassword,
        Bitwarden,
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]
        #[test]
        fn a_manager_is_asked_about_exactly_for_what_is_needed_and_the_environment_does_not_set(
            states in prop::collection::vec(
                (
                    prop::sample::select(vec![
                        Written::Nowhere, Written::Literal, Written::OnePassword, Written::Bitwarden,
                    ]),
                    any::<bool>(),
                    any::<bool>(),
                ),
                Secret::ALL.len(),
            ),
            has_session in any::<bool>(),
        ) {
            // Setup
            let of = |is_wanted: &dyn Fn(&(Written, bool, bool)) -> bool| -> Vec<Secret> {
                Secret::ALL.into_iter().zip(&states).filter(|(_, state)| is_wanted(state)).map(|(secret, _)| secret).collect()
            };
            let lines: String = Secret::ALL.into_iter().zip(&states).filter_map(|(secret, (written, ..))| match written {
                Written::Nowhere => None,
                Written::Literal => Some(format!("{secret}=value\n")),
                Written::OnePassword => Some(format!("{secret}=op://vault/{secret}/key\n")),
                Written::Bitwarden => Some(format!("{secret}=bw://{secret}\n")),
            }).collect();
            let home = Home::with(&lines);
            let mut secrets = home.hold(has_session.then_some("s3"), &[]);
            let set = of(&|state| state.2);
            secrets.environment = Box::new(move |secret| set.contains(&secret).then(|| "set".to_owned()));
            let needs: Vec<SecretNeed> = of(&|state| state.1).into_iter().map(need).collect();

            // Execute
            let locked: Vec<Vec<Secret>> = secrets.locked(&needs).into_iter().map(|locked| locked.secrets).collect();

            // Assert
            let mut expected = vec![of(&|state| *state == (Written::OnePassword, true, false))];
            if !has_session {
                expected.push(of(&|state| *state == (Written::Bitwarden, true, false)));
            }
            expected.retain(|secrets| !secrets.is_empty());
            let sorted = |mut managers: Vec<Vec<Secret>>| {
                managers.iter_mut().for_each(|secrets| secrets.sort());
                managers
            };
            prop_assert_eq!(sorted(locked), sorted(expected));
        }
    }
}

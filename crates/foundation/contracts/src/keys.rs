//! What the daemon tells egregore's window about its secrets, and what the window has it do. No type here holds a
//! secret's value but [`Password`], which never prints.

use std::fmt;

/// A program that keeps secrets and asks the operator before it gives one out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordManager {
    OnePassword,
    Bitwarden,
}

impl PasswordManager {
    const ONE_PASSWORD: &str = "1Password";
    const BITWARDEN: &str = "Bitwarden";

    /// Returns the name the operator knows the password manager by.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OnePassword => Self::ONE_PASSWORD,
            Self::Bitwarden => Self::BITWARDEN,
        }
    }
}

impl fmt::Display for PasswordManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a key is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    Environment,
    /// Written in `secrets.env` as it is.
    SecretsFile,
    /// In a password manager, which `secrets.env` names by the reference `text`.
    Reference {
        manager: PasswordManager,
        text: String,
    },
    Keyring,
    /// The operator's `gh` login, which stands in for a GitHub token.
    GhLogin,
}

/// Whether the daemon has a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyState {
    Set,
    Missing,
    /// A password manager holds the key, and the daemon has not read it.
    Locked,
    /// No source holds the key, and nothing needs it.
    Unneeded,
}

impl KeyState {
    /// Returns whether something needs the key and does not have it.
    #[must_use]
    pub const fn is_wanting(self) -> bool {
        match self {
            Self::Missing | Self::Locked => true,
            Self::Set | Self::Unneeded => false,
        }
    }
}

/// What stops without a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyLoss {
    Agents,
    Triage,
    Snags,
    /// Approve in the window, which posts a review in the name of the operator.
    Approvals,
}

/// Who needs a key, and what they lose without it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyNeed {
    pub project: String,
    pub loss: KeyLoss,
}

/// One key as the window lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRow {
    /// The environment variable that names the secret.
    pub name: String,
    pub needs: Vec<KeyNeed>,
    pub state: KeyState,
    /// The source in force.
    pub source: Option<KeySource>,
    /// The password manager reference that comes before `source`, while the daemon has not read it.
    pub unread: Option<KeySource>,
    /// The sources that also hold the key and that `source` overrides, first to last.
    pub overrides: Vec<KeySource>,
    /// Why the password manager of `unread` could not be read.
    pub failure: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyChangeKind {
    Saved,
    Removed,
}

/// The last change to a key, while it can be undone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyChange {
    pub id: u64,
    pub name: String,
    pub kind: KeyChangeKind,
    pub undo_until_ms: u64,
}

/// Everything the window shows about keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyPage {
    pub rows: Vec<KeyRow>,
    /// The password manager that the daemon's start waits for.
    pub request: Option<PasswordManager>,
    pub change: Option<KeyChange>,
}

/// How an unlock ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unlocking {
    Unlocked,
    /// The password manager did not accept the password.
    Refused,
    Failed(String),
}

/// A password manager's password. It has no `Display`, and `Debug` does not show it.
pub struct Password(String);

impl Password {
    #[must_use]
    pub const fn new(typed: String) -> Self {
        Self(typed)
    }

    /// Returns the password, to hand to the program that asked for it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password([REDACTED])")
    }
}

#[cfg(test)]
mod tests {
    use super::{KeyState, Password, PasswordManager};

    #[test]
    fn a_password_never_shows_in_debug_output() {
        // Setup
        let typed = "typed by the operator";

        // Execute
        let shown = format!("{:?}", Password::new(typed.to_owned()));

        // Assert
        assert_eq!(shown, "Password([REDACTED])");
    }

    #[test]
    fn a_password_reaches_the_program_that_asked_for_it_unchanged() {
        // Setup
        let typed = " typed by the operator ";

        // Execute
        let password = Password::new(typed.to_owned());

        // Assert
        assert_eq!(password.expose(), typed);
    }

    #[test]
    fn a_password_manager_prints_as_the_name_that_the_operator_knows() {
        // Execute
        let names = [PasswordManager::OnePassword, PasswordManager::Bitwarden].map(|manager| manager.to_string());

        // Assert
        assert_eq!(names, ["1Password", "Bitwarden"]);
    }

    #[test]
    fn only_a_missing_or_a_locked_key_is_wanting() {
        // Setup
        let states = [KeyState::Set, KeyState::Missing, KeyState::Locked, KeyState::Unneeded];

        // Execute
        let wanting = states.map(KeyState::is_wanting);

        // Assert
        assert_eq!(wanting, [false, true, true, false]);
    }
}

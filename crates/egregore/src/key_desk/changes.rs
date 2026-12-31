//! Saves, removes, and restores a key. A key is kept in one place: a value in the system keyring, or a password
//! manager reference in `secrets.env`.

use std::fs::{self, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::PoisonError;
use std::time::{Duration, Instant};

use egregore_contracts::files::{write_if_changed, write_through_links};
use egregore_contracts::keys::{KeyChange, KeyChangeKind};
use egregore_contracts::time::{as_ms, now_ms};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::secrets::{Secret, SecretSource, unquote, with_reference, without_secret};
use egregore_swarm_runtime::secrets::SecretValues;

use super::{KeyDesk, named};

/// The last change to a key, and what it replaced. It has no `Debug`, so a value cannot slip into a log line.
pub(super) struct Undoable {
    change: KeyChange,
    until: Instant,
    secret: Secret,
    before: Stored,
    /// What a password manager had given for the key.
    read: SecretValues,
    /// The text of `secrets.env` after the change.
    file_after: Option<String>,
}

/// What the two places that egregore writes to hold for one key.
struct Stored {
    keyring: Option<String>,
    /// The whole text of `secrets.env`, or `None` when there is no file.
    file: Option<String>,
}

impl KeyDesk {
    /// Keeps `text` as the key `name`, and clears the place it does not go to.
    pub(super) fn save(&self, name: &str, text: &str) -> Result<()> {
        let secret = named(name)?;
        // A reference copied from secrets.env can come with its quotes.
        let text = unquote(text.trim()).trim();
        if text.is_empty() || text.contains(['\n', '\r']) {
            return Err(Error::Validation("a key is one line of text".to_owned()));
        }
        let source = SecretSource::parse(text);
        self.change_key(secret, KeyChangeKind::Saved, |before| {
            let file = before.file.as_deref();
            Ok(match source {
                SecretSource::Literal(value) => {
                    Stored { keyring: Some(value), file: file.map(|text| without_secret(text, secret)) }
                }
                SecretSource::OnePassword(_) | SecretSource::Bitwarden(_) => {
                    Stored { keyring: None, file: Some(with_reference(file.unwrap_or_default(), secret, &source)?) }
                }
            })
        })
    }

    /// Removes the key `name` from both places.
    pub(super) fn remove(&self, name: &str) -> Result<()> {
        let secret = named(name)?;
        self.change_key(secret, KeyChangeKind::Removed, |before| {
            Ok(Stored { keyring: None, file: before.file.as_deref().map(|text| without_secret(text, secret)) })
        })
    }

    fn change_key(
        &self,
        secret: Secret,
        kind: KeyChangeKind,
        change: impl FnOnce(&Stored) -> Result<Stored>,
    ) -> Result<()> {
        let changing = self.secrets.change();
        let needs = self.needs.current();
        // Refuse a file that egregore could not read back before anything changes.
        changing.reread(&needs)?;
        let before = self.stored(secret)?;
        let after = change(&before)?;
        self.put(secret, &before, &after)?;
        let read = changing.count(secret);
        changing.reread(&needs)?;
        self.keep_undoable(secret, kind, before, read, after.file);
        drop(changing);
        self.use_changed_keys();
        Ok(())
    }

    /// Puts back what the change `id` replaced.
    pub(super) fn undo(&self, id: u64) -> Result<()> {
        let changing = self.secrets.change();
        let mut undoable = self.undoable.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(Undoable { secret, before, read, file_after, .. }) =
            undoable.as_ref().filter(|undoable| undoable.change.id == id && undoable.until > Instant::now())
        else {
            return Err(Error::Validation("it is too late to undo this change".to_owned()));
        };
        let now = self.stored(*secret)?;
        if now.file != *file_after {
            return Err(Error::Validation("secrets.env changed since, so egregore cannot undo this".to_owned()));
        }
        let (secret, read) = (*secret, read.clone());
        let kept_in = || self.secrets.file().and_then(|file| file.source(secret).cloned());
        let changed_to = kept_in();
        self.put(secret, &now, before)?;
        *undoable = None;
        drop(undoable);
        let read_since = changing.count(secret);
        changing.reread(&self.needs.current())?;
        if kept_in() == changed_to {
            // The password manager gave this one later, and for the same reference.
            changing.hold_again(secret, read_since);
        }
        changing.hold_again(secret, read);
        drop(changing);
        self.use_changed_keys();
        Ok(())
    }

    /// Forgets the change that `undo` can no longer take, with the value it replaced. Returns how long the change still
    /// at hand has, or `None` when there is none.
    pub(super) fn forget_expired(&self) -> Option<Duration> {
        let mut undoable = self.undoable.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        undoable.take_if(|undoable| undoable.until <= now);
        undoable.as_ref().map(|undoable| undoable.until.duration_since(now))
    }

    pub(super) fn change_to_undo(&self) -> Option<KeyChange> {
        let undoable = self.undoable.lock().unwrap_or_else(PoisonError::into_inner);
        undoable.as_ref().filter(|undoable| undoable.until > Instant::now()).map(|undoable| undoable.change.clone())
    }

    fn keep_undoable(
        &self,
        secret: Secret,
        kind: KeyChangeKind,
        before: Stored,
        read: SecretValues,
        file_after: Option<String>,
    ) {
        let undo_time = self.config.current().undo_secs.as_duration();
        let mut undoable = self.undoable.lock().unwrap_or_else(PoisonError::into_inner);
        let undo_ms = as_ms(undo_time);
        let undo_until_ms = now_ms().saturating_add(undo_ms);
        // The time a change was made at tells it apart from the changes of an earlier daemon.
        let id = undoable.as_ref().map_or(0, |last| last.change.id + 1).max(undo_until_ms);
        let change = KeyChange { id, name: secret.name().to_owned(), kind, undo_until_ms };
        *undoable = Some(Undoable { change, until: Instant::now() + undo_time, secret, before, read, file_after });
    }

    fn stored(&self, secret: Secret) -> Result<Stored> {
        let file = match fs::read_to_string(self.secrets.path()) {
            Ok(text) => Some(text),
            Err(err) if err.kind() == ErrorKind::NotFound => None,
            Err(err) => return Err(err.into()),
        };
        Ok(Stored { keyring: self.secrets.tools().keyring.entry(secret.name())?, file })
    }

    /// Moves `secret` from what is stored `now` to `next`. Writes the place that gains the key first, and restores it
    /// when the other one fails.
    fn put(&self, secret: Secret, now: &Stored, next: &Stored) -> Result<()> {
        let keyring = |from: &Stored, to: &Stored| {
            if from.keyring == to.keyring { Ok(()) } else { self.put_in_keyring(secret, to.keyring.as_deref()) }
        };
        let file = |from: &Stored, to: &Stored| {
            if from.file == to.file { Ok(()) } else { write_file(self.secrets.path(), to.file.as_deref()) }
        };
        if next.keyring.is_some() {
            keyring(now, next)?;
            file(now, next).map_err(|err| restored(err, keyring(next, now)))
        } else {
            file(now, next)?;
            keyring(now, next).map_err(|err| restored(err, file(next, now)))
        }
    }

    fn put_in_keyring(&self, secret: Secret, value: Option<&str>) -> Result<()> {
        let keyring = &self.secrets.tools().keyring;
        match value {
            Some(value) => keyring.store(secret.name(), value),
            None => keyring.remove(secret.name()),
        }
    }
}

/// Returns `err`, and also why the place written first could not be put back, if it could not.
fn restored(err: Error, restore: Result<()>) -> Error {
    match restore {
        Ok(()) => err,
        Err(also) => {
            Error::Config(format!("{}. The key is now in two places: {}", err.into_reason(), also.into_reason()))
        }
    }
}

/// Makes the secrets file at `path` read as `text`, or removes it. A file that exists keeps its mode and its symlinks,
/// and a new one is private to the operator.
fn write_file(path: &Path, text: Option<&str>) -> Result<()> {
    match text {
        None => fs::remove_file(path)?,
        Some(text) if path.exists() => write_through_links(path, text)?,
        Some(text) => {
            write_if_changed(path, text, Some(Permissions::from_mode(0o600)))?;
        }
    }
    Ok(())
}

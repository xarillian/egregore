//! Conversions between the [`crate::keys`] types and the generated `keys_capnp` builders and readers.

use crate::error::Result;
use crate::keys::{
    KeyChange, KeyChangeKind, KeyLoss, KeyNeed, KeyPage, KeyRow, KeySource, KeyState, PasswordManager, Unlocking,
};
use crate::keys_capnp as kc;
use crate::keys_capnp::key_source::Which;
use crate::wire::{list_len, read_optional, read_text, write_list};

/// Writes `page` into `builder`.
pub fn write_page(mut builder: kc::key_page::Builder<'_>, page: &KeyPage) {
    write_list(builder.reborrow().init_rows(list_len(page.rows.len())), &page.rows, write_row);
    if let Some(manager) = page.request {
        builder.set_has_request(true);
        builder.set_request(manager.into());
    }
    if let Some(change) = &page.change {
        builder.set_has_change(true);
        let mut written = builder.init_change();
        written.set_id(change.id);
        written.set_name(&change.name);
        written.set_kind(match change.kind {
            KeyChangeKind::Saved => kc::KeyChangeKind::Saved,
            KeyChangeKind::Removed => kc::KeyChangeKind::Removed,
        });
        written.set_undo_until_ms(change.undo_until_ms);
    }
}

fn write_row(mut builder: kc::key_row::Builder<'_>, row: &KeyRow) {
    builder.set_name(&row.name);
    write_list(builder.reborrow().init_needs(list_len(row.needs.len())), &row.needs, write_need);
    builder.set_state(match row.state {
        KeyState::Set => kc::KeyState::Set,
        KeyState::Missing => kc::KeyState::Missing,
        KeyState::Locked => kc::KeyState::Locked,
        KeyState::Unneeded => kc::KeyState::Unneeded,
    });
    if let Some(source) = &row.source {
        builder.set_has_source(true);
        write_source(builder.reborrow().init_source(), source);
    }
    if let Some(unread) = &row.unread {
        builder.set_has_unread(true);
        write_source(builder.reborrow().init_unread(), unread);
    }
    write_list(builder.reborrow().init_overrides(list_len(row.overrides.len())), &row.overrides, write_source);
    builder.set_failure(row.failure.as_deref().unwrap_or_default());
}

fn write_need(mut builder: kc::key_need::Builder<'_>, need: &KeyNeed) {
    if let Some(project) = &need.project {
        builder.set_has_project(true);
        builder.set_project(project);
    }
    builder.set_loss(match need.loss {
        KeyLoss::Agents => kc::KeyLoss::Agents,
        KeyLoss::Triage => kc::KeyLoss::Triage,
        KeyLoss::Snags => kc::KeyLoss::Snags,
        KeyLoss::Digest => kc::KeyLoss::Digest,
    });
}

fn write_source(mut builder: kc::key_source::Builder<'_>, source: &KeySource) {
    match source {
        KeySource::Environment => builder.set_environment(()),
        KeySource::SecretsFile => builder.set_secrets_file(()),
        KeySource::Reference { manager, text } => {
            let mut reference = builder.init_reference();
            reference.set_manager((*manager).into());
            reference.set_text(text);
        }
        KeySource::Keyring => builder.set_keyring(()),
        KeySource::GhLogin => builder.set_gh_login(()),
    }
}

impl From<PasswordManager> for kc::PasswordManager {
    fn from(manager: PasswordManager) -> Self {
        match manager {
            PasswordManager::OnePassword => Self::OnePassword,
            PasswordManager::Bitwarden => Self::Bitwarden,
        }
    }
}

impl From<kc::PasswordManager> for PasswordManager {
    fn from(manager: kc::PasswordManager) -> Self {
        match manager {
            kc::PasswordManager::OnePassword => Self::OnePassword,
            kc::PasswordManager::Bitwarden => Self::Bitwarden,
        }
    }
}

/// Reads a [`KeyPage`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](crate::Error::Ipc) if a field is unreadable or holds a value outside the schema.
pub fn read_page(reader: kc::key_page::Reader<'_>) -> Result<KeyPage> {
    Ok(KeyPage {
        rows: reader.get_rows()?.iter().map(read_row).collect::<Result<_>>()?,
        request: if reader.get_has_request() { Some(reader.get_request()?.into()) } else { None },
        change: if reader.get_has_change() { Some(read_change(reader.get_change()?)?) } else { None },
    })
}

fn read_change(reader: kc::key_change::Reader<'_>) -> Result<KeyChange> {
    Ok(KeyChange {
        id: reader.get_id(),
        name: read_text(reader.get_name())?,
        kind: match reader.get_kind()? {
            kc::KeyChangeKind::Saved => KeyChangeKind::Saved,
            kc::KeyChangeKind::Removed => KeyChangeKind::Removed,
        },
        undo_until_ms: reader.get_undo_until_ms(),
    })
}

fn read_row(reader: kc::key_row::Reader<'_>) -> Result<KeyRow> {
    Ok(KeyRow {
        name: read_text(reader.get_name())?,
        needs: reader.get_needs()?.iter().map(read_need).collect::<Result<_>>()?,
        state: match reader.get_state()? {
            kc::KeyState::Set => KeyState::Set,
            kc::KeyState::Missing => KeyState::Missing,
            kc::KeyState::Locked => KeyState::Locked,
            kc::KeyState::Unneeded => KeyState::Unneeded,
        },
        source: if reader.get_has_source() { Some(read_source(reader.get_source()?)?) } else { None },
        unread: if reader.get_has_unread() { Some(read_source(reader.get_unread()?)?) } else { None },
        overrides: reader.get_overrides()?.iter().map(read_source).collect::<Result<_>>()?,
        failure: Some(read_text(reader.get_failure())?).filter(|failure| !failure.is_empty()),
    })
}

fn read_need(reader: kc::key_need::Reader<'_>) -> Result<KeyNeed> {
    Ok(KeyNeed {
        project: read_optional(reader.get_has_project().then(|| reader.get_project()))?,
        loss: match reader.get_loss()? {
            kc::KeyLoss::Agents => KeyLoss::Agents,
            kc::KeyLoss::Triage => KeyLoss::Triage,
            kc::KeyLoss::Snags => KeyLoss::Snags,
            kc::KeyLoss::Digest => KeyLoss::Digest,
        },
    })
}

fn read_source(reader: kc::key_source::Reader<'_>) -> Result<KeySource> {
    let source = reader.which().map_err(|err| crate::Error::Ipc(err.to_string()))?;
    Ok(match source {
        Which::Environment(()) => KeySource::Environment,
        Which::SecretsFile(()) => KeySource::SecretsFile,
        Which::Reference(reference) => {
            KeySource::Reference { manager: reference.get_manager()?.into(), text: read_text(reference.get_text())? }
        }
        Which::Keyring(()) => KeySource::Keyring,
        Which::GhLogin(()) => KeySource::GhLogin,
    })
}

/// Writes how an unlock ended into the results of `KeyDesk.unlock`.
pub fn write_unlocking(mut builder: kc::key_desk::unlock_results::Builder<'_>, unlocking: &Unlocking) {
    let (result, reason) = match unlocking {
        Unlocking::Unlocked => (kc::UnlockResult::Unlocked, ""),
        Unlocking::Refused => (kc::UnlockResult::Refused, ""),
        Unlocking::Failed(reason) => (kc::UnlockResult::Failed, reason.as_str()),
    };
    builder.set_result(result);
    builder.set_reason(reason);
}

/// Reads how an unlock ended from the results of `KeyDesk.unlock`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](crate::Error::Ipc) if a field is unreadable or holds a value outside the schema.
pub fn read_unlocking(reader: kc::key_desk::unlock_results::Reader<'_>) -> Result<Unlocking> {
    Ok(match reader.get_result()? {
        kc::UnlockResult::Unlocked => Unlocking::Unlocked,
        kc::UnlockResult::Refused => Unlocking::Refused,
        kc::UnlockResult::Failed => Unlocking::Failed(read_text(reader.get_reason())?),
    })
}

#[cfg(test)]
mod properties {
    use proptest::option;
    use proptest::prelude::*;

    use super::*;

    fn manager() -> impl Strategy<Value = PasswordManager> {
        prop_oneof![Just(PasswordManager::OnePassword), Just(PasswordManager::Bitwarden)]
    }

    fn source() -> impl Strategy<Value = KeySource> {
        prop_oneof![
            Just(KeySource::Environment),
            Just(KeySource::SecretsFile),
            (manager(), any::<String>()).prop_map(|(manager, text)| KeySource::Reference { manager, text }),
            Just(KeySource::Keyring),
            Just(KeySource::GhLogin),
        ]
    }

    fn need() -> impl Strategy<Value = KeyNeed> {
        let losses = vec![KeyLoss::Agents, KeyLoss::Triage, KeyLoss::Snags, KeyLoss::Digest];
        (any::<Option<String>>(), prop::sample::select(losses)).prop_map(|(project, loss)| KeyNeed { project, loss })
    }

    fn row() -> impl Strategy<Value = KeyRow> {
        let states = vec![KeyState::Set, KeyState::Missing, KeyState::Locked, KeyState::Unneeded];
        (
            any::<String>(),
            prop::collection::vec(need(), 0..3),
            prop::sample::select(states),
            option::of(source()),
            option::of(source()),
            prop::collection::vec(source(), 0..3),
            // The wire spells no failure as an empty text.
            option::of(".+"),
        )
            .prop_map(|(name, needs, state, source, unread, overrides, failure)| KeyRow {
                name,
                needs,
                state,
                source,
                unread,
                overrides,
                failure,
            })
    }

    fn page() -> impl Strategy<Value = KeyPage> {
        let kinds = prop_oneof![Just(KeyChangeKind::Saved), Just(KeyChangeKind::Removed)];
        let change = (any::<u64>(), any::<String>(), kinds, any::<u64>())
            .prop_map(|(id, name, kind, undo_until_ms)| KeyChange { id, name, kind, undo_until_ms });
        (prop::collection::vec(row(), 0..4), option::of(manager()), option::of(change))
            .prop_map(|(rows, request, change)| KeyPage { rows, request, change })
    }

    proptest! {
        #[test]
        fn a_key_page_survives_the_wire(sent in page()) {
            // Setup
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_page(message.init_root(), &sent);
            let received = read_page(message.get_root_as_reader().expect("root")).expect("page");

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn how_an_unlock_ended_survives_the_wire(
            sent in prop_oneof![
                Just(Unlocking::Unlocked),
                Just(Unlocking::Refused),
                any::<String>().prop_map(Unlocking::Failed),
            ],
        ) {
            // Setup
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_unlocking(message.init_root(), &sent);
            let received = read_unlocking(message.get_root_as_reader().expect("root")).expect("unlocking");

            // Assert
            prop_assert_eq!(received, sent);
        }
    }
}

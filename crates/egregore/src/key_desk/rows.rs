//! Which keys the window lists, who needs each one, and where it is kept.

use std::panic::resume_unwind;
use std::sync::{Arc, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use egregore_contracts::keys::{KeyNeed, KeyRow, KeySource, KeyState};
use egregore_factory_rules::daemon::Identity;
use egregore_factory_rules::secrets::Secret;
use egregore_swarm_runtime::secrets::WhyUnread;

use super::KeyDesk;
use crate::credentials::{github_secrets, linear_secrets};
use crate::held_secrets::Kept;
use crate::needed_secrets::SecretNeed;

/// How long the rows count without a change of a key. The keyring and the `gh` login can change outside egregore, and
/// asking them starts a program for each key.
const SEEN_FOR: Duration = Duration::from_secs(10);

/// The rows at one revision of the keys, for one set of needs under one identity.
pub(super) struct SeenRows {
    revision: u64,
    identity: Identity,
    needs: Arc<Vec<SecretNeed>>,
    at: Instant,
    rows: Vec<KeyRow>,
}

impl KeyDesk {
    /// Returns a row for each key that the machine's identity can use.
    pub(super) fn rows(&self) -> Vec<KeyRow> {
        let needs = self.needs.current();
        let identity = self.config.current().identity();
        // An unreadable file leaves the keys as they were, and the daemon log says so before the next pass.
        let revision = self.secrets.reread(&needs).unwrap_or_else(|_unreadable| self.secrets.revision());
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let holds = |last: &SeenRows| {
            last.revision == revision
                && last.identity == identity
                && Arc::ptr_eq(&last.needs, &needs)
                && last.at.elapsed() < SEEN_FOR
        };
        if let Some(last) = seen.as_ref().filter(|last| holds(last)) {
            return last.rows.clone();
        }
        let rows = self.look_up_rows(identity, &needs);
        *seen = Some(SeenRows { revision, identity, needs, at: Instant::now(), rows: rows.clone() });
        rows
    }

    /// Looks up every row at the same time, because each lookup can wait for a program.
    fn look_up_rows(&self, identity: Identity, needs: &[SecretNeed]) -> Vec<KeyRow> {
        thread::scope(|scope| {
            let lookups: Vec<_> =
                listed(identity).into_iter().map(|secret| scope.spawn(move || self.row(secret, needs))).collect();
            lookups.into_iter().map(|lookup| lookup.join().unwrap_or_else(|panic| resume_unwind(panic))).collect()
        })
    }

    fn row(&self, secret: Secret, needs: &[SecretNeed]) -> KeyRow {
        let needs: Vec<KeyNeed> = needs
            .iter()
            .filter(|need| need.secret == secret)
            .map(|need| KeyNeed { project: need.project.as_ref().map(ToString::to_string), loss: need.without.loss() })
            .collect();
        let kept: Vec<Kept> = self.secrets.sources(secret).collect();
        let is_needed = !needs.is_empty();
        let mut row = KeyRow {
            name: secret.name().to_owned(),
            needs,
            state: if is_needed { KeyState::Missing } else { KeyState::Unneeded },
            source: None,
            overrides: Vec::new(),
            failure: None,
        };
        if let Some(in_force) = kept.iter().position(|kept| kept.value.is_some()) {
            let mut sources = kept.into_iter().skip(in_force).map(|kept| kept.source);
            row.state = KeyState::Set;
            row.source = sources.next();
            row.overrides = sources.collect();
        } else if secret == Secret::GitHubToken && (self.uses_gh_login)() {
            row.state = KeyState::Set;
            row.source = Some(KeySource::GhLogin);
        } else if let Some(unread) = kept.into_iter().next() {
            row.source = Some(unread.source);
            if is_needed {
                row.state = KeyState::Locked;
                row.failure = match self.secrets.why_unread(secret) {
                    Some(WhyUnread::Failed(reason)) => Some(reason),
                    Some(WhyUnread::Skipped) | None => None,
                };
            }
        }
        row
    }
}

/// Returns the keys that `identity` can use, in the order the window lists them.
fn listed(identity: Identity) -> Vec<Secret> {
    let everyones = [Secret::TypesafeApiKey, Secret::ForgejoToken, Secret::GitLabToken];
    everyones
        .into_iter()
        .chain(linear_secrets(identity).iter().copied())
        .chain(github_secrets(identity).iter().copied())
        .chain([Secret::ResendApiKey])
        .collect()
}

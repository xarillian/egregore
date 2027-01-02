//! Which keys the window lists, who needs each one, and where it is kept.

use std::sync::{Arc, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use egregore_contracts::keys::{KeyNeed, KeyRow, KeySource, KeyState};
use egregore_factory_rules::daemon::Identity;
use egregore_factory_rules::secrets::Secret;
use egregore_swarm_runtime::secrets::WhyUnread;

use super::KeyDesk;
use crate::credentials::linear_secrets;
use crate::held_secrets::Kept;
use crate::needed_secrets::SecretNeed;

/// How long the rows count without a change of a key. The keyring and the `gh` login can change outside egregore, and
/// asking them starts a program for each key.
const SEEN_FOR: Duration = Duration::from_secs(10);
/// How long a page waits for a lookup of the rows, which is less than the window waits for the page.
const LOOKED_WITHIN: Duration = Duration::from_secs(2);
/// How long the rows count when the lookup took longer than [`LOOKED_WITHIN`]. The keyring probably asked the operator
/// to unlock it, and must not ask again every [`SEEN_FOR`].
const PROMPTED_FOR: Duration = Duration::from_secs(300);

/// The rows of the last lookup, and whether another one runs.
#[derive(Default)]
pub(super) struct Seen {
    rows: Option<SeenRows>,
    is_looking: bool,
}

struct SeenRows {
    of: Shown,
    until: Instant,
    rows: Vec<KeyRow>,
}

/// What the rows show: one revision of the keys, for one set of needs under one identity.
#[derive(Clone)]
struct Shown {
    revision: u64,
    identity: Identity,
    needs: Arc<Vec<SecretNeed>>,
}

impl PartialEq for Shown {
    fn eq(&self, other: &Self) -> bool {
        self.revision == other.revision && self.identity == other.identity && Arc::ptr_eq(&self.needs, &other.needs)
    }
}

impl KeyDesk {
    /// Returns a row for each key that the machine's identity can use. Returns the rows of the last lookup when a new
    /// one takes longer than [`LOOKED_WITHIN`], and none before the first one ends.
    pub(super) fn rows(self: &Arc<Self>) -> Vec<KeyRow> {
        let needs = self.needs.current();
        // An unreadable file leaves the keys as they were, and the daemon log says so before the next pass.
        let revision = self.secrets.reread(&needs).unwrap_or_else(|_unreadable| self.secrets.revision());
        let wanted = Shown { revision, identity: self.config.current().identity(), needs };
        let deadline = Instant::now() + LOOKED_WITHIN;
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let now = Instant::now();
            if let Some(last) = seen.rows.as_ref().filter(|last| now >= deadline || last.holds(&wanted, now)) {
                return last.rows.clone();
            }
            if now >= deadline {
                return Vec::new();
            }
            if !seen.is_looking {
                seen.is_looking = self.start_lookup(wanted.clone());
            }
            let waited = self.looked.wait_timeout(seen, deadline.duration_since(now));
            seen = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Looks the rows up on a thread of its own, one row after the other, so that a locked keyring asks once at a time.
    /// Returns whether the thread started.
    fn start_lookup(self: &Arc<Self>, wanted: Shown) -> bool {
        let desk = Arc::clone(self);
        let look = move || {
            let started = Instant::now();
            let rows = listed(wanted.identity).into_iter().map(|secret| desk.row(secret, &wanted.needs)).collect();
            let holds_for = if started.elapsed() < LOOKED_WITHIN { SEEN_FOR } else { PROMPTED_FOR };
            let mut seen = desk.seen.lock().unwrap_or_else(PoisonError::into_inner);
            *seen = Seen {
                rows: Some(SeenRows { of: wanted, until: Instant::now() + holds_for, rows }),
                is_looking: false,
            };
            desk.looked.notify_all();
        };
        thread::Builder::new().name("egregore-key-rows".to_owned()).spawn(look).is_ok()
    }

    fn row(&self, secret: Secret, needs: &[SecretNeed]) -> KeyRow {
        let needs: Vec<KeyNeed> = needs
            .iter()
            .filter(|need| need.secret == secret)
            .map(|need| KeyNeed { project: need.project.to_string(), loss: need.without.loss() })
            .collect();
        let mut kept: Vec<Kept> = self.secrets.sources(secret).collect();
        let is_needed = !needs.is_empty();
        let in_force = kept.iter().position(|kept| kept.value.is_some()).unwrap_or(kept.len());
        let mut held = kept.split_off(in_force).into_iter().map(|kept| kept.source);
        let uses_gh_login = || secret == Secret::GitHubToken && (self.uses_gh_login)();
        let source = held.next().or_else(|| uses_gh_login().then_some(KeySource::GhLogin));
        let unread = kept.into_iter().next().map(|kept| kept.source);
        let failure = match self.secrets.why_unread(secret) {
            Some(WhyUnread::Failed(reason)) if is_needed && unread.is_some() => Some(reason),
            Some(WhyUnread::Failed(_) | WhyUnread::Skipped) | None => None,
        };
        let state = match (&source, is_needed) {
            (Some(_), _) => KeyState::Set,
            (None, true) if unread.is_some() => KeyState::Locked,
            (None, true) => KeyState::Missing,
            (None, false) => KeyState::Unneeded,
        };
        KeyRow { name: secret.name().to_owned(), needs, state, source, unread, overrides: held.collect(), failure }
    }
}

impl SeenRows {
    fn holds(&self, wanted: &Shown, now: Instant) -> bool {
        self.of == *wanted && now < self.until
    }
}

/// Returns the keys that `identity` can use, in the order the window lists them.
fn listed(identity: Identity) -> Vec<Secret> {
    let everyones = [
        Secret::TypesafeApiKey,
        Secret::ForgejoToken,
        Secret::ForgejoOperatorToken,
        Secret::GitLabToken,
        Secret::GitLabOperatorToken,
    ];
    // The servitor does not act with the GitHub token, and egregore approves with it in the name of the operator.
    everyones.into_iter().chain(linear_secrets(identity).iter().copied()).chain([Secret::GitHubToken]).collect()
}

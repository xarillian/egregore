//! In-memory mailbox of messages held for resting agents waiting on a harness slot.

use std::collections::BTreeMap;

use egregore_contracts::HeldMessage;

/// Tracks held messages per repository, preserving the earliest `held_at` timestamp for unchanged entries.
#[derive(Debug, Default)]
pub struct Mailbox {
    by_repo: BTreeMap<String, Vec<(HeldMessage, u64)>>,
}

impl Mailbox {
    /// Replaces the held messages for `repo`, keeping prior `held_at` times when `(terminal, about)` matches.
    pub fn replace(&mut self, repo: &str, held: &[HeldMessage], at_epoch_secs: u64) {
        let prior: BTreeMap<(String, String), u64> = self
            .by_repo
            .get(repo)
            .into_iter()
            .flatten()
            .map(|(msg, held_at)| ((msg.terminal.clone(), msg.about.clone()), *held_at))
            .collect();
        let next = held
            .iter()
            .map(|msg| {
                let key = (msg.terminal.clone(), msg.about.clone());
                let held_at = prior.get(&key).copied().unwrap_or(at_epoch_secs);
                (msg.clone(), held_at)
            })
            .collect();
        self.by_repo.insert(repo.to_owned(), next);
    }

    /// Returns the held messages for `repo`, sorted by `(held_at, terminal, about)`.
    #[must_use]
    pub fn for_repo(&self, repo: &str) -> Vec<(HeldMessage, u64)> {
        let mut entries = self.by_repo.get(repo).cloned().unwrap_or_default();
        entries.sort_by(|(a, ta), (b, tb)| {
            ta.cmp(tb).then_with(|| a.terminal.cmp(&b.terminal)).then_with(|| a.about.cmp(&b.about))
        });
        entries
    }
}

#[cfg(test)]
mod tests {
    use egregore_contracts::HeldMessage;

    use super::Mailbox;

    #[test]
    fn replacing_messages_keeps_first_held_time_for_existing_entries() {
        // Setup
        let mut mailbox = Mailbox::default();
        let first = HeldMessage { terminal: "t1".to_owned(), about: "CI".to_owned(), reason: "full".to_owned() };
        let second = HeldMessage { terminal: "t2".to_owned(), about: "review".to_owned(), reason: "full".to_owned() };
        mailbox.replace("acme/app", std::slice::from_ref(&first), 100);

        // Execute
        mailbox.replace("acme/app", &[first.clone(), second.clone()], 400);
        let held = mailbox.for_repo("acme/app");

        // Assert
        assert_eq!(held, [(first, 100), (second, 400)]);
    }
}

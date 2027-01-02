//! Tells servitors what the aeon and the operator said to them, once each has a slot to act on it, and archons what the
//! operator said about their pull requests.

use crate::daemon::effect::{EffectKey, EffectKind, Intent, MessagePurpose};
use crate::daemon::mentions::archon_letters;
use crate::daemon::slots::Slots;
use crate::daemon::world::{REPO_LABEL, WorldView};
use crate::ports::{Letter, RepoId, TerminalInfo};

use super::Reconciler;

/// Hands each servitor the answers, replies, and verdicts it has not heard, and each archon the replies that mention its
/// pull requests.
#[derive(Debug, Clone, Copy, Default)]
pub struct BoardMailDelivery;

impl Reconciler for BoardMailDelivery {
    fn name(&self) -> &'static str {
        "board mail"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut slots = Slots::from_world(world);
        let to_archons = archon_letters(world).into_iter().map(|(owned, letter)| Intent::mail_letter(letter, owned));
        world
            .active_terminals()
            .filter_map(|terminal| Some((terminal, BoardMail::waiting_for(world, terminal)?)))
            .map(|(terminal, mail)| slots.deliver(world, terminal, MessagePurpose::BoardMail(Box::new(mail))))
            .chain(to_archons)
            .collect()
    }
}

/// The news one servitor hears in one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardMail {
    pub repo: RepoId,
    pub letters: Vec<Letter>,
}

impl BoardMail {
    /// Returns the news waiting for the servitor in `terminal`, or `None` when there is none, the terminal names no
    /// repository, as the aeon's does not, this pass already messaged it, it was asked to stop, or its issue is paused.
    fn waiting_for(world: &WorldView<'_>, terminal: &TerminalInfo) -> Option<Self> {
        let repo = RepoId::parse(terminal.labels.get(REPO_LABEL)?).ok()?;
        let letters = world.letters_for(terminal);
        let messaged = world.overlay.messaged_terminals.contains(&terminal.address);
        let held = messaged || world.has_stop_request(terminal) || world.is_paused_agent(terminal);
        (!letters.is_empty() && !held).then(|| Self { repo, letters: letters.to_vec() })
    }

    pub(crate) fn message(&self) -> String {
        join_letters(&self.letters)
    }

    pub(crate) fn describe(&self) -> String {
        let subjects: Vec<String> =
            self.letters.iter().map(|letter| format!("{} {}", letter.subject, letter.about)).collect();
        subjects.join(", ")
    }
}

/// Returns the one message that carries all of `letters`.
#[must_use]
pub fn join_letters(letters: &[Letter]) -> String {
    letters.iter().map(|letter| letter.text.as_str()).collect::<Vec<_>>().join("\n\n")
}

impl Letter {
    /// Returns the ledger keys that record the news as heard, one for each addressee.
    pub fn keys(&self) -> impl Iterator<Item = EffectKey> + '_ {
        self.addressees.iter().map(|addressee| letter_key(addressee, &self.id))
    }
}

/// Returns the key recording that `addressee` heard the news `letter` names.
#[must_use]
pub fn letter_key(addressee: &str, letter: &str) -> EffectKey {
    EffectKey { kind: EffectKind::BoardMail, subject: addressee.to_owned(), event: letter.to_owned() }
}

//! In-memory [`SpecStore`] and [`BoardStore`] test double, which the integration crate shares.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    BoardStore, HoldPost, IssueId, Letter, LintHold, Mention, NewStoredSpec, OpenRequest, RepoId, SpecReview,
    SpecRuling, SpecStore, StoredSpec,
};

/// Thread-safe in-memory [`SpecStore`] tracking spec revisions and review verdicts.
#[derive(Debug, Default)]
pub(crate) struct MemorySpecStore {
    specs: Mutex<Vec<StoredSpec>>,
    /// Where each revision's review stands, by spec id. A revision not listed waits for the aeon.
    reviews: Mutex<BTreeMap<String, SpecReview>>,
    open_requests: Mutex<Vec<OpenRequest>>,
    letters: Mutex<BTreeMap<String, Vec<Letter>>>,
    pub(crate) mentions: Mutex<Vec<Mention>>,
    /// Each notice posted, with its thread.
    pub(crate) notices: Mutex<Vec<(String, String)>>,
}

impl MemorySpecStore {
    /// Creates an empty in-memory spec store.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Replaces the approvals and questions no one has answered.
    pub(crate) fn set_open_requests(&self, open: Vec<OpenRequest>) -> Result<()> {
        *self.open_requests.lock().map_err(|e| Error::Database(e.to_string()))? = open;
        Ok(())
    }

    /// Sends `letter` to the agent named `to`.
    pub(crate) fn send_letter(&self, to: &str, mut letter: Letter) -> Result<()> {
        letter.addressees = BTreeSet::from([to.to_owned()]);
        let mut letters = self.letters.lock().map_err(|e| Error::Database(e.to_string()))?;
        letters.entry(to.to_owned()).or_default().push(letter);
        Ok(())
    }
}

impl BoardStore for MemorySpecStore {
    fn open_requests(&self) -> Result<Vec<OpenRequest>> {
        Ok(self.open_requests.lock().map_err(|e| Error::Database(e.to_string()))?.clone())
    }

    fn letters_to(&self, agent: &str) -> Result<Vec<Letter>> {
        let letters = self.letters.lock().map_err(|e| Error::Database(e.to_string()))?;
        Ok(letters.get(agent).cloned().unwrap_or_default())
    }

    fn mentions(&self) -> Result<Vec<Mention>> {
        Ok(self.mentions.lock().map_err(|e| Error::Database(e.to_string()))?.clone())
    }

    fn post_mention_notice(&self, thread: &str, text: &str, _: u64) -> Result<()> {
        let mut notices = self.notices.lock().map_err(|e| Error::Database(e.to_string()))?;
        notices.push((thread.to_owned(), text.to_owned()));
        Ok(())
    }

    fn post_lint_hold(&self, _: &LintHold, _: u64) -> Result<HoldPost> {
        Ok(HoldPost::Posted)
    }
}

impl SpecStore for MemorySpecStore {
    fn save_spec(&self, spec: &NewStoredSpec) -> Result<StoredSpec> {
        let mut guard = self.specs.lock().map_err(|e| Error::Database(e.to_string()))?;
        let next_rev = guard
            .iter()
            .filter(|s| s.repo == spec.repo && s.issue == spec.issue && s.episode == spec.episode)
            .map(|s| s.revision)
            .max()
            .unwrap_or(0)
            + 1;
        let stored = StoredSpec {
            id: format!("spec-{}", guard.len() + 1),
            repo: spec.repo.clone(),
            issue: spec.issue.clone(),
            episode: spec.episode,
            revision: next_rev,
            commit_sha: spec.commit_sha.clone(),
            author_id: spec.author_id.clone(),
            body: spec.body.clone(),
            created_at: spec.created_at,
        };
        guard.push(stored.clone());
        Ok(stored)
    }

    fn latest_spec(&self, repo: &RepoId, issue: &IssueId, episode: Option<u64>) -> Result<Option<StoredSpec>> {
        let guard = self.specs.lock().map_err(|e| Error::Database(e.to_string()))?;
        Ok(guard
            .iter()
            .filter(|s| s.repo == *repo && s.issue == *issue && episode.is_none_or(|ep| s.episode == ep))
            .max_by_key(|s| (s.episode, s.revision))
            .cloned())
    }

    fn spec_submitted(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool> {
        Ok(self.latest_spec(repo, issue, Some(episode))?.is_some())
    }

    fn spec_review(&self, spec: &StoredSpec) -> Result<SpecReview> {
        let reviews = self.reviews.lock().map_err(|e| Error::Database(e.to_string()))?;
        Ok(reviews.get(&spec.id).cloned().unwrap_or(SpecReview::WithAeon))
    }

    fn rule_on_spec(&self, spec: &StoredSpec, ruling: &SpecRuling) -> Result<()> {
        let mut reviews = self.reviews.lock().map_err(|e| Error::Database(e.to_string()))?;
        reviews.insert(spec.id.clone(), SpecReview::Ruled(ruling.clone()));
        Ok(())
    }

    fn send_spec_to_operator(&self, spec: &StoredSpec, _by: &str, _why: &str, _at: u64) -> Result<()> {
        let mut reviews = self.reviews.lock().map_err(|e| Error::Database(e.to_string()))?;
        reviews.insert(spec.id.clone(), SpecReview::WithOperator);
        Ok(())
    }
}

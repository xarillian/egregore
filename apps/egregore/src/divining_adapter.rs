//! Adapter bridging `egregore-divining-store` to the domain [`SpecStore`] port.

use std::path::Path;
use std::sync::Mutex;

use egregore_contracts::ids::BoardId;
use egregore_divining_domain::{
    Attachment, AttachmentPayload, AuthorRole, NewAttachment, NewSpec, NewThread, NewVerdict, SpecRecord, ThreadDetail,
    Urgency, VerdictKind,
};
use egregore_divining_store::DiviningStore;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{IssueId, NewStoredSpec, RepoId, SpecReviewOutcome, SpecStore, StoredSpec};

/// Thread-safe [`SpecStore`] implementation backed by `divining`'s `specs` and board tables in `egregore.db`.
pub(crate) struct DiviningSpecStore {
    inner: Mutex<DiviningStore>,
}

impl DiviningSpecStore {
    /// Opens `egregore.db` at `path` for `divining` spec and board operations.
    ///
    /// # Errors
    ///
    /// Returns database or I/O errors if `egregore.db` cannot be opened.
    pub(crate) fn open(path: &Path) -> Result<Self> {
        Ok(Self { inner: Mutex::new(DiviningStore::open(path)?) })
    }

    fn with_store<T>(&self, f: impl FnOnce(&DiviningStore) -> Result<T>) -> Result<T> {
        let guard = self.inner.lock().map_err(|err| Error::Database(format!("divining store lock poisoned: {err}")))?;
        f(&guard)
    }
}

impl SpecStore for DiviningSpecStore {
    fn save_spec(&self, spec: &NewStoredSpec) -> Result<StoredSpec> {
        self.with_store(|store| {
            let saved = store.save_spec(&NewSpec {
                repo: spec.repo.to_string(),
                issue: spec.issue.to_string(),
                episode: spec.episode,
                commit_sha: spec.commit_sha.clone(),
                author_id: spec.author_id.clone(),
                body: spec.body.clone(),
                created_at: spec.created_at,
            })?;
            Ok(to_stored(&saved, &spec.repo, &spec.issue))
        })
    }

    fn latest_spec(&self, repo: &RepoId, issue: &IssueId, episode: Option<u64>) -> Result<Option<StoredSpec>> {
        self.with_store(|store| {
            let found = store.latest_spec(&repo.to_string(), &issue.to_string(), episode)?;
            Ok(found.map(|rec| to_stored(&rec, repo, issue)))
        })
    }

    fn spec_submitted(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool> {
        Ok(self.latest_spec(repo, issue, Some(episode))?.is_some())
    }

    fn post_spec_draft(&self, spec: &StoredSpec, title: &str) -> Result<()> {
        self.with_store(|store| {
            store.post_thread(&NewThread {
                tags: Vec::new(),
                id: None,
                board_id: spec_board(&spec.repo.to_string())?,
                author_id: spec.author_id.clone(),
                author_role: AuthorRole::Servitor,
                title: format!("Spec draft for {} {}: {}", spec.repo, spec.issue, title.trim()),
                body: spec.body.clone(),
                urgency: Urgency::Blocking,
                parent_ref: Some(format!("{}{}", spec.repo, spec.issue)),
                attachments: vec![NewAttachment {
                    id: None,
                    payload: AttachmentPayload::SpecDraft {
                        repo: spec.repo.to_string(),
                        issue: spec.issue.to_string(),
                        episode: spec.episode,
                        spec_id: spec.id.clone(),
                        revision: spec.revision,
                        spec_path: String::new(),
                        commit_sha: spec.commit_sha.clone(),
                    },
                }],
                created_at: spec.created_at,
            })?;
            Ok(())
        })
    }

    fn record_spec_verdict(
        &self,
        repo: &RepoId,
        issue: &IssueId,
        episode: u64,
        outcome: SpecReviewOutcome,
        reviewed_at: u64,
    ) -> Result<()> {
        let draft = SpecDraftKey::new(repo, issue, episode);
        let verdict = match outcome {
            SpecReviewOutcome::Approved => VerdictKind::Approve,
            SpecReviewOutcome::Revised => VerdictKind::Revise,
        };
        self.with_store(|store| {
            let unanswered = draft.attachments(store)?.into_iter().find(|att| att.verdict.is_none());
            let attachment_id = match unanswered {
                Some(attachment) => attachment.id,
                // Ensure a reviewable spec_draft thread exists even when review happens without a prior post.
                None => match post_review_thread(store, &draft, reviewed_at)?.attachments.into_iter().next() {
                    Some(attachment) => attachment.id,
                    None => return Ok(()),
                },
            };
            store.submit_verdict(&NewVerdict::by_operator(attachment_id, verdict, reviewed_at))?;
            Ok(())
        })
    }

    fn spec_reviewed(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool> {
        let draft = SpecDraftKey::new(repo, issue, episode);
        self.with_store(|store| Ok(draft.attachments(store)?.iter().any(|att| att.verdict.is_some())))
    }
}

/// The repository, issue, and episode a `spec_draft` attachment is about.
struct SpecDraftKey {
    repo: String,
    issue: String,
    episode: u64,
}

impl SpecDraftKey {
    fn new(repo: &RepoId, issue: &IssueId, episode: u64) -> Self {
        Self { repo: repo.to_string(), issue: issue.to_string(), episode }
    }

    /// Returns the `spec_draft` attachments about this draft, from the most recently active thread on.
    fn attachments(&self, store: &DiviningStore) -> Result<Vec<Attachment>> {
        store.spec_draft_attachments(&self.repo, &self.issue, self.episode)
    }
}

/// Posts a `spec_draft` thread for `draft` from its latest stored spec, for a review that had no draft to answer.
fn post_review_thread(store: &DiviningStore, draft: &SpecDraftKey, at: u64) -> Result<ThreadDetail> {
    let SpecDraftKey { repo, issue, episode } = draft;
    let (spec_id, revision, commit_sha, body) = match store.latest_spec(repo, issue, Some(*episode))? {
        Some(spec) => (spec.id, spec.revision, spec.commit_sha, spec.body),
        None => (String::new(), 0, String::new(), String::new()),
    };
    let spec_path = if revision == 0 { format!("legacy/{issue}/episode-{episode}.md") } else { String::new() };
    store.post_thread(&NewThread {
        tags: Vec::new(),
        id: None,
        board_id: spec_board(repo)?,
        author_id: "factory".to_owned(),
        author_role: AuthorRole::Factory,
        title: format!("Spec review: {repo} {issue} (episode {episode})"),
        body,
        urgency: Urgency::Normal,
        parent_ref: Some(format!("{repo}{issue}")),
        attachments: vec![NewAttachment {
            id: None,
            payload: AttachmentPayload::SpecDraft {
                repo: repo.clone(),
                issue: issue.clone(),
                episode: *episode,
                spec_id,
                revision,
                spec_path,
                commit_sha,
            },
        }],
        created_at: at,
    })
}

/// Returns the board a repository's spec drafts go to, named after `owner/repo` as `owner-repo`.
fn spec_board(repo: &str) -> Result<BoardId> {
    BoardId::parse(&repo.replace('/', "-"))
}

fn to_stored(rec: &SpecRecord, repo: &RepoId, issue: &IssueId) -> StoredSpec {
    StoredSpec {
        id: rec.id.clone(),
        repo: repo.clone(),
        issue: issue.clone(),
        episode: rec.episode,
        revision: rec.revision,
        commit_sha: rec.commit_sha.clone(),
        author_id: rec.author_id.clone(),
        body: rec.body.clone(),
        created_at: rec.created_at,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use egregore_divining_domain::{ThreadFilter, VerdictKind};
    use egregore_divining_store::DiviningStore;
    use egregore_factory_rules::ports::{IssueId, NewStoredSpec, RepoId, SpecReviewOutcome, SpecStore as _};

    use super::DiviningSpecStore;

    fn spec_store() -> DiviningSpecStore {
        DiviningSpecStore { inner: Mutex::new(DiviningStore::open_in_memory().expect("store")) }
    }

    fn widgets() -> RepoId {
        RepoId::parse("acme/widgets").expect("repo")
    }

    /// Returns each thread's title with the verdicts on its attachments.
    fn threads(specs: &DiviningSpecStore) -> Vec<(String, Vec<Option<VerdictKind>>)> {
        specs
            .with_store(|store| {
                let mut threads = Vec::new();
                for summary in store.list_threads(None, ThreadFilter::All)? {
                    let detail = store.get_thread(&summary.id)?.expect("thread");
                    let verdicts =
                        detail.attachments.iter().map(|att| att.verdict.as_ref().map(|v| v.verdict)).collect();
                    threads.push((summary.title, verdicts));
                }
                Ok(threads)
            })
            .expect("threads")
    }

    #[test]
    fn a_review_answers_the_posted_draft_of_its_episode() {
        // Setup
        let specs = spec_store();
        let issue = IssueId::GitHub(42);
        let new = NewStoredSpec {
            repo: widgets(),
            issue: issue.clone(),
            episode: 2,
            commit_sha: "abc".to_owned(),
            author_id: "ldthmrgp".to_owned(),
            body: "Spec".to_owned(),
            created_at: 10,
        };
        let saved = specs.save_spec(&new).expect("saved");
        specs.post_spec_draft(&saved, "Add widgets").expect("posted");

        // Execute
        specs.record_spec_verdict(&widgets(), &issue, 2, SpecReviewOutcome::Revised, 20).expect("reviewed");

        // Assert
        assert_eq!(
            threads(&specs),
            [("Spec draft for acme/widgets #42: Add widgets".to_owned(), vec![Some(VerdictKind::Revise)])]
        );
        assert!(specs.spec_reviewed(&widgets(), &issue, 2).expect("reviewed"));
        assert!(!specs.spec_reviewed(&widgets(), &issue, 1).expect("other episode"));
    }

    #[test]
    fn a_review_with_no_posted_draft_posts_one_and_answers_it() {
        // Setup
        let specs = spec_store();
        let issue = IssueId::GitHub(7);

        // Execute
        specs.record_spec_verdict(&widgets(), &issue, 1, SpecReviewOutcome::Approved, 30).expect("reviewed");

        // Assert
        assert_eq!(
            threads(&specs),
            [("Spec review: acme/widgets #7 (episode 1)".to_owned(), vec![Some(VerdictKind::Approve)])]
        );
        assert!(specs.spec_reviewed(&widgets(), &issue, 1).expect("reviewed"));
    }

    #[test]
    fn an_unanswered_draft_is_not_reviewed() {
        // Setup
        let specs = spec_store();
        let issue = IssueId::GitHub(9);
        let new = NewStoredSpec {
            repo: widgets(),
            issue: issue.clone(),
            episode: 1,
            commit_sha: "abc".to_owned(),
            author_id: "ldthmrgp".to_owned(),
            body: "Spec".to_owned(),
            created_at: 10,
        };
        specs.post_spec_draft(&specs.save_spec(&new).expect("saved"), "Fix").expect("posted");

        // Execute
        let reviewed = specs.spec_reviewed(&widgets(), &issue, 1).expect("checked");

        // Assert
        assert!(!reviewed);
    }

    #[test]
    fn a_saved_spec_is_submitted_and_latest_matches_the_save() {
        // Setup
        let specs = spec_store();
        let repo = widgets();
        let issue = IssueId::GitHub(12);
        let before = specs.spec_submitted(&repo, &issue, 1).expect("submitted before");
        let new = NewStoredSpec {
            repo: repo.clone(),
            issue: issue.clone(),
            episode: 1,
            commit_sha: "abc123".to_owned(),
            author_id: "servitor-1".to_owned(),
            body: "# Spec body".to_owned(),
            created_at: 1_000,
        };

        // Execute
        let saved = specs.save_spec(&new).expect("saved");
        let after = specs.spec_submitted(&repo, &issue, 1).expect("submitted after");
        let latest = specs.latest_spec(&repo, &issue, None).expect("latest").expect("some");
        let episode = specs.latest_spec(&repo, &issue, Some(1)).expect("latest episode");
        let other = specs.latest_spec(&repo, &issue, Some(2)).expect("other episode");

        // Assert
        assert!(!before);
        assert!(after);
        assert_eq!(latest.id, saved.id);
        assert_eq!(latest.repo, repo);
        assert_eq!(latest.issue, issue);
        assert_eq!(latest.episode, 1);
        assert_eq!(latest.revision, saved.revision);
        assert_eq!(latest.commit_sha, "abc123");
        assert_eq!(latest.author_id, "servitor-1");
        assert_eq!(latest.body, "# Spec body");
        assert_eq!(latest.created_at, 1_000);
        assert_eq!(episode.as_ref(), Some(&latest));
        assert_eq!(other, None);
    }
}

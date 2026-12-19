//! Adapter bridging `egregore-divining-store` to the domain [`SpecStore`] port.

use std::path::Path;
use std::sync::Mutex;

use egregore_contracts::ids::BoardId;
use egregore_contracts::operator_name;
use egregore_divining_domain::{
    AttachmentKind, AttachmentPayload, AuthorRole, NewAttachment, NewSpec, NewThread, NewVerdict, SpecRecord,
    ThreadFilter, Urgency, VerdictKind,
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
        let store = DiviningStore::open(path).map_err(|err| Error::Database(err.to_string()))?;
        Ok(Self { inner: Mutex::new(store) })
    }

    fn with_store<T>(&self, f: impl FnOnce(&DiviningStore) -> Result<T>) -> Result<T> {
        let guard = self.inner.lock().map_err(|err| Error::Database(format!("divining store lock poisoned: {err}")))?;
        f(&guard)
    }
}

impl SpecStore for DiviningSpecStore {
    fn save_spec(&self, spec: &NewStoredSpec) -> Result<StoredSpec> {
        self.with_store(|store| {
            let saved = store
                .save_spec(&NewSpec {
                    repo: spec.repo.to_string(),
                    issue: spec.issue.to_string(),
                    episode: spec.episode,
                    commit_sha: spec.commit_sha.clone(),
                    author_id: spec.author_id.clone(),
                    body: spec.body.clone(),
                    created_at: spec.created_at,
                })
                .map_err(|err| Error::Database(err.to_string()))?;
            Ok(to_stored(&saved, &spec.repo, &spec.issue))
        })
    }

    fn latest_spec(&self, repo: &RepoId, issue: &IssueId, episode: Option<u64>) -> Result<Option<StoredSpec>> {
        self.with_store(|store| {
            let found = store
                .latest_spec(&repo.to_string(), &issue.to_string(), episode)
                .map_err(|err| Error::Database(err.to_string()))?;
            Ok(found.map(|rec| to_stored(&rec, repo, issue)))
        })
    }

    fn spec_submitted(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool> {
        Ok(self.latest_spec(repo, issue, Some(episode))?.is_some())
    }

    fn post_spec_draft(&self, spec: &StoredSpec, title: &str) -> Result<()> {
        self.with_store(|store| {
            let board_slug = spec.repo.to_string().replace('/', "-");
            let board_id = BoardId::parse(&board_slug).map_err(|err| Error::Validation(err.to_string()))?;
            let thread_title = format!("Spec draft: {} {} — {}", spec.repo, spec.issue, title.trim());
            store
                .post_thread(&NewThread {
                    tags: Vec::new(),
                    id: None,
                    board_id,
                    author_id: spec.author_id.clone(),
                    author_role: AuthorRole::Servitor,
                    title: thread_title,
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
                })
                .map_err(|err| Error::Database(err.to_string()))?;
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
        self.with_store(|store| {
            let verdict_kind = match outcome {
                SpecReviewOutcome::Approved => VerdictKind::Approve,
                SpecReviewOutcome::Revised => VerdictKind::Revise,
            };
            let repo_str = repo.to_string();
            let issue_str = issue.to_string();
            let threads =
                store.list_threads(None, ThreadFilter::All).map_err(|err| Error::Database(err.to_string()))?;
            for summary in threads {
                let Some(detail) = store.get_thread(&summary.id).map_err(|err| Error::Database(err.to_string()))?
                else {
                    continue;
                };
                for att in detail.attachments {
                    if att.kind != AttachmentKind::SpecDraft || att.verdict.is_some() {
                        continue;
                    }
                    if let Ok(AttachmentPayload::SpecDraft { repo: r, issue: i, episode: ep, .. }) =
                        att.decode_payload()
                        && r == repo_str
                        && i == issue_str
                        && ep == episode
                    {
                        store
                            .submit_verdict(&NewVerdict {
                                attachment_id: att.id,
                                actor_id: operator_name(),
                                actor_role: AuthorRole::Operator,
                                verdict: verdict_kind,
                                choice: None,
                                note: String::new(),
                                message_id: None,
                                resolved_at: reviewed_at,
                            })
                            .map_err(|err| Error::Database(err.to_string()))?;
                        return Ok(());
                    }
                }
            }
            // Ensure a reviewable spec_draft thread exists even when review happens without a prior post.
            let latest = store
                .latest_spec(&repo_str, &issue_str, Some(episode))
                .map_err(|err| Error::Database(err.to_string()))?;
            let (spec_id, revision, commit_sha, body) = match latest {
                Some(spec) => (spec.id, spec.revision, spec.commit_sha, spec.body),
                None => (String::new(), 0, String::new(), String::new()),
            };
            let board_slug = repo_str.replace('/', "-");
            let board_id = BoardId::parse(&board_slug).map_err(|err| Error::Validation(err.to_string()))?;
            let posted = store
                .post_thread(&NewThread {
                    tags: Vec::new(),
                    id: None,
                    board_id,
                    author_id: "factory".to_owned(),
                    author_role: AuthorRole::Factory,
                    title: format!("Spec review: {repo_str} {issue_str} (episode {episode})"),
                    body,
                    urgency: Urgency::Normal,
                    parent_ref: Some(format!("{repo_str}{issue_str}")),
                    attachments: vec![NewAttachment {
                        id: None,
                        payload: AttachmentPayload::SpecDraft {
                            repo: repo_str,
                            issue: issue_str,
                            episode,
                            spec_id,
                            revision,
                            spec_path: if revision == 0 {
                                format!("legacy/{issue}/episode-{episode}.md")
                            } else {
                                String::new()
                            },
                            commit_sha,
                        },
                    }],
                    created_at: reviewed_at,
                })
                .map_err(|err| Error::Database(err.to_string()))?;
            if let Some(att) = posted.attachments.first() {
                store
                    .submit_verdict(&NewVerdict {
                        attachment_id: att.id.clone(),
                        actor_id: operator_name(),
                        actor_role: AuthorRole::Operator,
                        verdict: verdict_kind,
                        choice: None,
                        note: String::new(),
                        message_id: None,
                        resolved_at: reviewed_at,
                    })
                    .map_err(|err| Error::Database(err.to_string()))?;
            }
            Ok(())
        })
    }

    fn spec_reviewed(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool> {
        self.with_store(|store| {
            let repo_str = repo.to_string();
            let issue_str = issue.to_string();
            let threads =
                store.list_threads(None, ThreadFilter::All).map_err(|err| Error::Database(err.to_string()))?;
            for summary in threads {
                if summary.unresolved_attachments > 0 && summary.status == egregore_divining_domain::ThreadStatus::Open
                {
                    continue;
                }
                let Some(detail) = store.get_thread(&summary.id).map_err(|err| Error::Database(err.to_string()))?
                else {
                    continue;
                };
                for att in detail.attachments {
                    if att.kind != AttachmentKind::SpecDraft || att.verdict.is_none() {
                        continue;
                    }
                    if let Ok(AttachmentPayload::SpecDraft { repo: r, issue: i, episode: ep, .. }) =
                        att.decode_payload()
                        && r == repo_str
                        && i == issue_str
                        && ep == episode
                    {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        })
    }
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
    use std::sync::atomic::{AtomicU64, Ordering};

    use egregore_factory_rules::ports::{IssueId, NewStoredSpec, RepoId, SpecReviewOutcome, SpecStore as _};

    use super::DiviningSpecStore;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_db(label: &str) -> std::path::PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("eg-spec-adapter-{label}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        dir.join("egregore.db")
    }

    #[test]
    fn saves_posts_draft_and_records_verdict_on_matching_episode() {
        // Setup
        let db = temp_db("draft");
        let store = DiviningSpecStore::open(&db).expect("open");
        let repo = RepoId::parse("acme/app").expect("repo");
        let issue = IssueId::GitHub(42);

        // Execute
        let before_submit = store.spec_submitted(&repo, &issue, 1).expect("before");
        let saved = store
            .save_spec(&NewStoredSpec {
                repo: repo.clone(),
                issue: issue.clone(),
                episode: 1,
                commit_sha: "abc123".to_owned(),
                author_id: "servitor-1".to_owned(),
                body: "# Spec body".to_owned(),
                created_at: 1_000,
            })
            .expect("save");
        let after_submit = store.spec_submitted(&repo, &issue, 1).expect("after");
        store.post_spec_draft(&saved, "Add feature").expect("post draft");
        let reviewed_before = store.spec_reviewed(&repo, &issue, 1).expect("rev before");
        store.record_spec_verdict(&repo, &issue, 1, SpecReviewOutcome::Approved, 1_050).expect("record verdict");
        let reviewed_after = store.spec_reviewed(&repo, &issue, 1).expect("rev after");
        let other_ep_reviewed = store.spec_reviewed(&repo, &issue, 2).expect("other ep");
        let latest = store.latest_spec(&repo, &issue, None).expect("latest").expect("some");

        // Assert
        assert!(!before_submit);
        assert!(after_submit);
        assert!(!reviewed_before);
        assert!(reviewed_after);
        assert!(!other_ep_reviewed);
        assert_eq!(latest.id, saved.id);
        assert_eq!(latest.body, "# Spec body");
        drop(std::fs::remove_dir_all(db.parent().expect("parent")));
    }

    #[test]
    fn record_spec_verdict_creates_fallback_thread_when_no_open_draft_exists() {
        // Setup
        let db = temp_db("fallback");
        let store = DiviningSpecStore::open(&db).expect("open");
        let repo = RepoId::parse("acme/app").expect("repo");
        let issue = IssueId::GitHub(99);

        // Execute
        store.record_spec_verdict(&repo, &issue, 2, SpecReviewOutcome::Revised, 2_000).expect("fallback verdict");
        let reviewed = store.spec_reviewed(&repo, &issue, 2).expect("reviewed");

        // Assert
        assert!(reviewed);
        drop(std::fs::remove_dir_all(db.parent().expect("parent")));
    }
}

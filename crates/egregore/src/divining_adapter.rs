//! Adapter bridging `egregore-divining-store` to the domain [`SpecStore`] port.

use std::path::Path;
use std::sync::Mutex;

use egregore_contracts::ids::BoardId;
use egregore_contracts::is_aeon_name;
use egregore_divining_domain::{
    AttachmentPayload, AuthorRole, NewAttachment, NewSpec, NewThread, ParentRef, SpecRecord, Urgency,
};
use egregore_divining_store::DiviningStore;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{IssueId, NewStoredSpec, RepoId, SpecReview, SpecRuling, SpecStore, StoredSpec};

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

    #[cfg(test)]
    pub(crate) fn in_memory() -> Self {
        Self { inner: Mutex::new(DiviningStore::open_in_memory().expect("store")) }
    }

    pub(crate) fn with_store<T>(&self, f: impl FnOnce(&DiviningStore) -> Result<T>) -> Result<T> {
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

    fn spec_review(&self, spec: &StoredSpec) -> Result<SpecReview> {
        self.with_store(|store| store.spec_review(&spec.id))
    }

    fn rule_on_spec(&self, spec: &StoredSpec, ruling: &SpecRuling) -> Result<()> {
        self.with_store(|store| store.rule_on_spec(&spec.id, ruling))
    }

    fn send_spec_to_operator(&self, spec: &StoredSpec, by: &str, why: &str, at: u64) -> Result<()> {
        self.with_store(|store| {
            let Some(record) = store.get_spec(&spec.id)? else {
                return Err(Error::Database(format!("spec `{}` is gone", spec.id)));
            };
            // Never post as the operator, because the store marks an operator's own thread as read.
            let role = if is_aeon_name(by) { AuthorRole::Aeon } else { AuthorRole::Factory };
            let sender = SpecSender { id: by.to_owned(), role };
            store.post_thread(&spec_thread(&record, why, sender, at)?).map(drop)
        })
    }
}

/// Who puts a spec before the operator, and so hears their verdict on it.
pub(crate) struct SpecSender {
    pub(crate) id: String,
    pub(crate) role: AuthorRole,
}

/// Builds the board thread that asks the operator to approve or deny `spec`, saying `why` it needs them.
///
/// # Errors
///
/// Returns [`Error::Validation`] if the spec's repository gives no valid board name.
pub(crate) fn spec_thread(spec: &SpecRecord, why: &str, sender: SpecSender, at: u64) -> Result<NewThread> {
    let SpecRecord { id, repo, issue, episode, revision, commit_sha, body, .. } = spec;
    Ok(NewThread {
        tags: Vec::new(),
        id: None,
        board_id: spec_board(&RepoId::parse(repo)?)?,
        author_id: sender.id,
        author_role: sender.role,
        title: format!("Spec for {repo} {issue}, revision {revision}"),
        body: format!("{}\n\n{body}", why.trim()),
        urgency: Urgency::Blocking,
        parent_ref: Some(ParentRef::issue(repo, issue)),
        attachments: vec![NewAttachment {
            id: None,
            payload: AttachmentPayload::SpecDraft {
                repo: repo.clone(),
                issue: issue.clone(),
                episode: *episode,
                spec_id: id.clone(),
                revision: *revision,
                spec_path: String::new(),
                commit_sha: commit_sha.clone(),
            },
        }],
        created_at: at,
    })
}

/// Returns the board a repository's specs go to, named after `owner/repo` as `owner-repo`.
pub(crate) fn spec_board(repo: &RepoId) -> Result<BoardId> {
    BoardId::parse(&repo.board_slug())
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
    use egregore_divining_domain::{AuthorRole, NewVerdict, ParentRef, ThreadFilter, VerdictKind};
    use egregore_factory_rules::ports::{
        BoardStore as _, IssueId, NewStoredSpec, RepoId, SpecReview, SpecRuling, SpecStore as _, SpecVerdict,
        StoredSpec,
    };

    use super::DiviningSpecStore;

    fn spec_store() -> DiviningSpecStore {
        DiviningSpecStore::in_memory()
    }

    fn widgets() -> RepoId {
        RepoId::parse("acme/widgets").expect("repo")
    }

    fn submitted(specs: &DiviningSpecStore) -> StoredSpec {
        let new = NewStoredSpec {
            repo: widgets(),
            issue: IssueId::GitHub(42),
            episode: 2,
            commit_sha: "abc".to_owned(),
            author_id: "spec-#42".to_owned(),
            body: "1. Add widgets.".to_owned(),
            created_at: 10,
        };
        specs.save_spec(&new).expect("saved")
    }

    #[test]
    fn a_spec_stays_off_the_board_until_it_is_sent_to_the_operator() {
        // Setup
        let specs = spec_store();
        let spec = submitted(&specs);
        let list = || specs.with_store(|store| store.list_threads(None, ThreadFilter::All)).expect("threads");
        let before = list();

        // Execute
        specs.send_spec_to_operator(&spec, "factory", "No aeon is configured to review it.", 20).expect("sent");

        // Assert
        let after = list();
        assert!(before.is_empty(), "{before:?}");
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].title, "Spec for acme/widgets #42, revision 1");
        assert_eq!(after[0].parent_ref, Some(ParentRef::issue("acme/widgets", "#42")));
        assert_eq!(after[0].body, "No aeon is configured to review it.\n\n1. Add widgets.");
        assert_eq!(specs.spec_review(&spec).expect("review"), SpecReview::WithOperator);
    }

    #[test]
    fn the_aeon_hears_the_operators_refusal_of_a_spec_it_approved_first() {
        // Setup
        let specs = spec_store();
        let spec = submitted(&specs);
        specs.send_spec_to_operator(&spec, "aeon", "aeon approved this spec.", 20).expect("sent");
        let thread = specs.with_store(|store| store.list_threads(None, ThreadFilter::All)).expect("threads").remove(0);
        let detail = specs.with_store(|store| store.get_thread(&thread.id)).expect("read").expect("thread");
        let refusal = NewVerdict {
            note: "Keep the old flag.".to_owned(),
            ..NewVerdict::by_operator(detail.attachments[0].id.clone(), VerdictKind::Refuse, 30)
        };

        // Execute
        specs.with_store(|store| store.submit_verdict(&refusal)).expect("verdict");

        // Assert
        assert_eq!((thread.author_id.as_str(), thread.author_role), ("aeon", AuthorRole::Aeon));
        let letters = specs.letters_to("aeon").expect("letters");
        assert!(letters.len() == 1 && letters[0].text.contains("Keep the old flag."), "{letters:?}");
    }

    #[test]
    fn a_ruling_settles_the_spec() {
        // Setup
        let specs = spec_store();
        let spec = submitted(&specs);
        let ruling =
            SpecRuling { verdict: SpecVerdict::Denied, by: "aeon".to_owned(), reason: "No tests.".to_owned(), at: 20 };

        // Execute
        specs.rule_on_spec(&spec, &ruling).expect("ruled");

        // Assert
        assert_eq!(specs.spec_review(&spec).expect("review"), SpecReview::Ruled(ruling));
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

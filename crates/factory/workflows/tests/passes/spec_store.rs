//! In-memory [`SpecStore`] and [`BoardStore`] test double, which the integration crate shares.

use std::collections::BTreeMap;
use std::sync::Mutex;

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    BlockingRequest, BoardStore, HoldPost, IssueAnswer, IssueId, IssueQuestion, Letter, LintHold, Mention,
    NewStoredSpec, OpenIssueQuestion, OpenRequest, RepoId, ReviewAnswer, ReviewInquiry, SpecOnBoard, SpecReview,
    SpecRuling, SpecStore, StallAnswer, StallQuestion, StoredSpec,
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
    /// The requests work waited on, one list for each time they were recorded.
    pub(crate) blocking: Mutex<Vec<Vec<BlockingRequest>>>,
    issue_questions: Mutex<Vec<(OpenIssueQuestion, IssueAnswer)>>,
    /// Each question about a stalled agent's work, on the thread `thr-stall-<position>`, with what the operator answered.
    stall_questions: Mutex<Vec<(StallQuestion, StallAnswer)>>,
    /// Each question about a review, on the thread `thr-review-<position>`, with what the operator answered.
    pub(crate) review_questions: Mutex<Vec<(ReviewInquiry, ReviewAnswer)>>,
    /// Each spec put on the board, on a thread named by its spec id, with what its thread says last.
    spec_threads: Mutex<Vec<(SpecOnBoard, String)>>,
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
    pub(crate) fn send_letter(&self, to: &str, letter: Letter) -> Result<()> {
        let mut letters = self.letters.lock().map_err(|e| Error::Database(e.to_string()))?;
        letters.entry(to.to_owned()).or_default().push(letter);
        Ok(())
    }

    /// Returns each spec put on the board, open or not, with what its thread says last: why the operator is asked, or why
    /// the spec was withdrawn.
    pub(crate) fn spec_threads(&self) -> Result<Vec<(SpecOnBoard, String)>> {
        Ok(self.spec_threads.lock().map_err(|e| Error::Database(e.to_string()))?.clone())
    }

    /// Returns each question asked about a stalled agent's work, oldest first.
    pub(crate) fn stall_questions(&self) -> Result<Vec<StallQuestion>> {
        let questions = self.stall_questions.lock().map_err(|e| Error::Database(e.to_string()))?;
        Ok(questions.iter().map(|(question, _)| question.clone()).collect())
    }

    /// Answers every question about a stalled agent's work as the operator does.
    pub(crate) fn answer_stall_questions(&self, given: &StallAnswer) -> Result<()> {
        let mut questions = self.stall_questions.lock().map_err(|e| Error::Database(e.to_string()))?;
        questions.iter_mut().for_each(|(_, answer)| *answer = given.clone());
        Ok(())
    }

    /// Answers every open question about a review.
    pub(crate) fn answer_review_questions(&self, given: ReviewAnswer) -> Result<()> {
        let mut questions = self.review_questions.lock().map_err(|e| Error::Database(e.to_string()))?;
        let open = questions.iter_mut().filter(|(_, answer)| *answer == ReviewAnswer::Unanswered);
        open.for_each(|(_, answer)| *answer = given);
        Ok(())
    }

    /// Answers the issue question in `thread` as the operator does.
    pub(crate) fn answer_issue_question(&self, thread: &str, given: &IssueAnswer) -> Result<()> {
        let mut questions = self.issue_questions.lock().map_err(|e| Error::Database(e.to_string()))?;
        for (_, answer) in questions.iter_mut().filter(|(question, _)| question.thread == thread) {
            *answer = given.clone();
        }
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

    fn post_mention_notice(&self, thread: &str, _: &str, text: &str, _: u64) -> Result<()> {
        let mut notices = self.notices.lock().map_err(|e| Error::Database(e.to_string()))?;
        notices.push((thread.to_owned(), text.to_owned()));
        Ok(())
    }

    fn post_lint_hold(&self, _: &LintHold, _: u64) -> Result<HoldPost> {
        Ok(HoldPost::Posted)
    }

    fn record_blocking_requests(&self, requests: &[BlockingRequest], _: u64) -> Result<()> {
        self.blocking.lock().map_err(|e| Error::Database(e.to_string()))?.push(requests.to_vec());
        Ok(())
    }

    fn ask_about_issue(&self, question: &IssueQuestion, _: u64) -> Result<String> {
        let mut questions = self.issue_questions.lock().map_err(|e| Error::Database(e.to_string()))?;
        let thread = format!("thr-{}", questions.len() + 1);
        let IssueQuestion { repo, issue_id, .. } = question;
        let open = OpenIssueQuestion { thread: thread.clone(), repo: repo.to_string(), issue: issue_id.to_string() };
        questions.push((open, IssueAnswer::Unanswered));
        Ok(thread)
    }

    fn open_issue_questions(&self) -> Result<Vec<OpenIssueQuestion>> {
        let questions = self.issue_questions.lock().map_err(|e| Error::Database(e.to_string()))?;
        let open = questions.iter().filter(|(_, answer)| *answer == IssueAnswer::Unanswered);
        Ok(open.map(|(question, _)| question.clone()).collect())
    }

    fn issue_answer(&self, thread: &str) -> Result<IssueAnswer> {
        let questions = self.issue_questions.lock().map_err(|e| Error::Database(e.to_string()))?;
        let asked = questions.iter().find(|(question, _)| question.thread == thread);
        Ok(asked.map_or(IssueAnswer::Withdrawn, |(_, answer)| answer.clone()))
    }

    fn ask_about_stall(&self, question: &StallQuestion, _: u64) -> Result<String> {
        let mut questions = self.stall_questions.lock().map_err(|e| Error::Database(e.to_string()))?;
        let thread = format!("thr-stall-{}", questions.len() + 1);
        questions.push((question.clone(), StallAnswer::Unanswered));
        Ok(thread)
    }

    fn stall_answer(&self, thread: &str) -> Result<StallAnswer> {
        let questions = self.stall_questions.lock().map_err(|e| Error::Database(e.to_string()))?;
        let gone = StallAnswer::HandBack { note: String::new(), at: 0 };
        let mut asked = questions.iter().enumerate();
        let found = asked.find(|(index, _)| format!("thr-stall-{}", index + 1) == thread);
        Ok(found.map_or(gone, |(_, (_, answer))| answer.clone()))
    }

    fn ask_about_review(&self, inquiry: &ReviewInquiry, _: u64) -> Result<String> {
        let mut questions = self.review_questions.lock().map_err(|e| Error::Database(e.to_string()))?;
        questions.push((inquiry.clone(), ReviewAnswer::Unanswered));
        Ok(format!("thr-review-{}", questions.len()))
    }

    fn review_answer(&self, thread: &str) -> Result<ReviewAnswer> {
        let questions = self.review_questions.lock().map_err(|e| Error::Database(e.to_string()))?;
        let mut asked = questions.iter().zip(1..);
        let found = asked.find(|(_, position)| format!("thr-review-{position}") == thread);
        Ok(found.map_or(ReviewAnswer::Withdrawn, |((_, answer), _)| *answer))
    }

    fn withdraw_question(&self, thread: &str, _: &str, _: u64) -> Result<()> {
        if self.review_answer(thread)? == ReviewAnswer::Unanswered {
            return self.answer_review_questions(ReviewAnswer::Withdrawn);
        }
        if self.issue_answer(thread)? == IssueAnswer::Unanswered {
            self.answer_issue_question(thread, &IssueAnswer::Withdrawn)?;
        }
        Ok(())
    }

    fn specs_on_board(&self) -> Result<Vec<SpecOnBoard>> {
        let threads = self.spec_threads()?;
        let reviews = self.reviews.lock().map_err(|e| Error::Database(e.to_string()))?;
        let open = threads.into_iter().filter(|(spec, _)| reviews.get(&spec.thread) == Some(&SpecReview::WithOperator));
        Ok(open.map(|(spec, _)| spec).collect())
    }

    fn withdraw_spec(&self, thread: &str, why: &str, _: u64) -> Result<()> {
        let mut threads = self.spec_threads.lock().map_err(|e| Error::Database(e.to_string()))?;
        for (_, said) in threads.iter_mut().filter(|(spec, _)| spec.thread == thread) {
            why.clone_into(said);
        }
        self.reviews.lock().map_err(|e| Error::Database(e.to_string()))?.remove(thread);
        Ok(())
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

    fn send_spec_to_operator(&self, spec: &StoredSpec, _by: &str, why: &str, _at: u64) -> Result<()> {
        let mut reviews = self.reviews.lock().map_err(|e| Error::Database(e.to_string()))?;
        reviews.insert(spec.id.clone(), SpecReview::WithOperator);
        let posted = SpecOnBoard {
            thread: spec.id.clone(),
            repo: spec.repo.to_string(),
            issue: spec.issue.to_string(),
            episode: spec.episode,
        };
        self.spec_threads.lock().map_err(|e| Error::Database(e.to_string()))?.push((posted, why.to_owned()));
        Ok(())
    }
}

//! The questions issue triage puts to the operator, kept in the ledger and on the board.

use std::fmt;

use egregore_contracts::digest::fnv1a_digest;
use egregore_factory_rules::daemon::effect::{EffectKey, issue_question_key};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{
    BoardStore, CommentAuthorKind, IssueAnswer, IssueId, IssueQuestion, LedgerStore, RepoId, TrackerIssue,
};

/// The stores a triage on this machine writes to. The ledger remembers which text of an issue each question was about.
#[derive(Clone, Copy)]
pub struct TriageStores<'a> {
    pub ledger: &'a dyn LedgerStore,
    pub board: &'a dyn BoardStore,
    pub now_epoch_secs: u64,
}

impl fmt::Debug for TriageStores<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TriageStores").finish_non_exhaustive()
    }
}

impl TriageStores<'_> {
    /// Returns the board thread that asked about `issue` as it reads now, and what the operator answered on it.
    pub(crate) fn answer_about(&self, repo: &RepoId, issue: &TrackerIssue) -> Result<Option<(String, IssueAnswer)>> {
        let EffectKey { kind, subject, event } = question_key(repo, issue);
        let asked = self.ledger.applied_effects(kind, &subject)?.into_iter().find(|effect| effect.event == event);
        let Some(thread) = asked.and_then(|effect| effect.detail) else { return Ok(None) };
        let answer = self.board.issue_answer(&thread)?;
        Ok(Some((thread, answer)))
    }

    /// Asks the operator whether to start `issue`, for `reasons`, in place of any open question about it. Returns the
    /// board thread.
    pub(super) fn ask_about(&self, repo: &RepoId, issue: &TrackerIssue, reasons: &[String]) -> Result<String> {
        self.withdraw_questions_about(repo, &issue.id)?;
        let question = IssueQuestion {
            repo: repo.clone(),
            issue_id: issue.id.clone(),
            title: issue.title.clone(),
            reasons: reasons.to_vec(),
        };
        let thread = self.board.ask_about_issue(&question, self.now_epoch_secs)?;
        self.ledger.renew_effect(&question_key(repo, issue), self.now_epoch_secs, &thread)?;
        Ok(thread)
    }

    /// Withdraws every open question about `issue_id`, which issue triage judged again.
    pub(super) fn withdraw_questions_about(&self, repo: &RepoId, issue_id: &IssueId) -> Result<()> {
        let (repo, issue) = (repo.to_string(), issue_id.to_string());
        for question in self.board.open_issue_questions()? {
            if question.repo == repo && question.issue == issue {
                let why = "Issue triage judged the issue again.";
                self.board.withdraw_issue_question(&question.thread, why, self.now_epoch_secs)?;
            }
        }
        Ok(())
    }

    /// Forgets the answer about `issue`, so issue triage asks again when the maintainer offers the same text again.
    pub(super) fn forget_answer_about(&self, repo: &RepoId, issue: &TrackerIssue) -> Result<()> {
        self.ledger.forget_effect(&question_key(repo, issue))
    }
}

/// Returns the key of the question about `issue` with the text issue triage judges: its title, its body, and the
/// comments people wrote.
fn question_key(repo: &RepoId, issue: &TrackerIssue) -> EffectKey {
    let written = issue.comments.iter().filter(|comment| comment.author_kind == CommentAuthorKind::Human);
    let comments = written.flat_map(|comment| [comment.author.as_bytes(), comment.body.as_bytes()]);
    let body = issue.body.as_deref().unwrap_or("");
    let text = [issue.title.as_bytes(), body.as_bytes()].into_iter().chain(comments);
    issue_question_key(repo, &issue.id, fnv1a_digest(text))
}

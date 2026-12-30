//! The questions issue triage puts to the operator, kept in the ledger and on the board.

use std::fmt;

use egregore_factory_rules::daemon::effect::{EffectKey, issue_question_key};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::fingerprint::fnv1a_64;
use egregore_factory_rules::ports::{
    BoardStore, IssueAnswer, IssueId, IssueQuestion, LedgerStore, RepoId, TrackerIssue,
};

use super::judged_issue;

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
        let Some(thread) = self.thread_about(repo, issue)? else { return Ok(None) };
        let answer = self.board.issue_answer(&thread)?;
        Ok(Some((thread, answer)))
    }

    /// Returns the board thread that asked about `issue` as it reads now.
    pub(crate) fn thread_about(&self, repo: &RepoId, issue: &TrackerIssue) -> Result<Option<String>> {
        Ok(self.ledger.applied_effect(&question_key(repo, issue))?.and_then(|effect| effect.detail))
    }

    /// Asks the operator whether to start `issue`, for `reasons`. Returns the board thread.
    pub(super) fn ask_about(&self, repo: &RepoId, issue: &TrackerIssue, reasons: &[String]) -> Result<String> {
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
        let open = self.board.open_issue_questions()?;
        open.iter().filter(|question| question.is_about(repo, issue_id)).try_for_each(|question| {
            let why = "Issue triage judged the issue again.";
            self.board.withdraw_issue_question(&question.thread, why, self.now_epoch_secs)
        })
    }

    /// Forgets the answer about `issue`, so issue triage asks again when the maintainer offers the same text again.
    pub(super) fn forget_answer_about(&self, repo: &RepoId, issue: &TrackerIssue) -> Result<()> {
        self.ledger.forget_effect(&question_key(repo, issue))
    }
}

/// Returns the key of the question about `issue` with the text issue triage judges.
fn question_key(repo: &RepoId, issue: &TrackerIssue) -> EffectKey {
    issue_question_key(repo, &issue.id, fnv1a_64(judged_issue(issue).to_string().as_bytes()))
}

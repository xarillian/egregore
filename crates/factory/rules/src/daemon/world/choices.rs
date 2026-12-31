//! What the operator chose about single issues, as reconcilers read it.

use egregore_contracts::issue_control::SlotGate;

use super::{ProjectWorld, WorldView, fingerprint_of};
use crate::daemon::lint_gate::maintainer_approved;
use crate::daemon::work_state::{issue_of_agent, issue_of_fingerprint, issue_of_pull_request};
use crate::fingerprint::Fingerprint;
use crate::ports::{ChosenIssue, IssueId, OpenPullRequest, PullRequestChange, RepoId, StartChoice, TerminalInfo};

impl<'a> WorldView<'a> {
    /// Returns what the operator chose about `issue` in `repo`, or `None` when they chose nothing.
    #[must_use]
    pub fn chosen(&self, repo: &RepoId, issue: &IssueId) -> Option<&'a ChosenIssue> {
        self.ledger.issue_choices.get(&(repo.clone(), issue.clone()))
    }

    /// Returns whether the operator paused `issue`. No reconciler launches or messages an agent for it.
    #[must_use]
    pub fn is_paused(&self, repo: &RepoId, issue: &IssueId) -> bool {
        self.chosen(repo, issue).is_some_and(ChosenIssue::is_paused)
    }

    /// Returns whether the agent in `terminal` works on an issue that the operator paused.
    pub(crate) fn is_paused_agent(&self, terminal: &TerminalInfo) -> bool {
        self.has_paused_issue()
            && (issue_of_agent(self, terminal).is_some_and(|(repo, issue)| self.is_paused(&repo, &issue))
                || fingerprint_of(terminal).is_some_and(|fingerprint| self.is_paused_work(&fingerprint)))
    }

    /// Returns whether `fingerprint` is stored for an issue that the operator paused, or for its pull request.
    pub(crate) fn is_paused_work(&self, fingerprint: &Fingerprint) -> bool {
        self.has_paused_issue()
            && self.snapshot.projects.iter().any(|project| {
                issue_of_fingerprint(self, &project.repo, fingerprint)
                    .is_some_and(|issue| self.is_paused(&project.repo, &issue))
            })
    }

    fn has_paused_issue(&self) -> bool {
        self.ledger.issue_choices.values().any(ChosenIssue::is_paused)
    }

    /// Returns whether the operator keeps `pr` from merging, or can still undo its release.
    #[must_use]
    pub(crate) fn is_held(&self, project: &ProjectWorld, pr: &OpenPullRequest) -> bool {
        self.chosen_for_pull_request(project, pr).is_some_and(|chosen| chosen.is_held(self.snapshot.now_epoch_secs))
    }

    /// Returns what the operator chose about the issue of `pr`, or `None` when they chose nothing.
    pub(crate) fn chosen_for_pull_request(
        &self,
        project: &ProjectWorld,
        pr: &OpenPullRequest,
    ) -> Option<&'a ChosenIssue> {
        if self.ledger.issue_choices.is_empty() {
            return None;
        }
        self.chosen(&project.repo, &issue_of_pull_request(self, project, pr)?)
    }

    /// Returns whether an agent took the operator's send-back `change`.
    pub(crate) fn has_agent_taken(&self, change: &PullRequestChange) -> bool {
        self.ledger.taken_send_backs.contains(&change.id)
    }

    /// Returns whether the maintainer approved `pr`'s head, on the forge or through the window. Review triage can still
    /// have to pass it.
    #[must_use]
    pub(crate) fn is_approved(&self, project: &ProjectWorld, pr: &OpenPullRequest) -> bool {
        let change = self.ledger.pull_request_changes.get(&(project.repo.clone(), pr.number));
        maintainer_approved(pr, project.forge, &project.maintainer)
            || change.is_some_and(|change| change.approved(&pr.head_sha))
    }

    /// Returns the start of `issue` that is due and that no claim took.
    #[must_use]
    pub fn start_of(&self, repo: &RepoId, issue: &IssueId) -> Option<StartChoice> {
        self.chosen(repo, issue)?.choice.start
    }

    /// Returns when the undo time of adding `issue` to the queue ends (Unix epoch seconds), while it runs.
    #[must_use]
    pub(crate) fn just_added(&self, repo: &RepoId, issue: &IssueId) -> Option<u64> {
        self.chosen(repo, issue)?.just_added(self.snapshot.now_epoch_secs)
    }

    /// Returns whether the implementing agent that takes over the spec of `issue` waits for a free slot.
    #[must_use]
    pub(crate) fn handover_slots(&self, repo: &RepoId, issue: &IssueId) -> SlotGate {
        self.chosen(repo, issue).map_or(SlotGate::Respected, |chosen| chosen.choice.handover_slots)
    }
}

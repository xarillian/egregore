//! The pull requests and issues of one project that wait for the operator, which the Inbox page of the window lists.

use std::collections::BTreeMap;
use std::fmt;

use egregore_contracts::graph::{GraphNode, GraphProgress, NodeMembership};
use egregore_contracts::work::{LinesChanged, OperatorAsk, Step, WorkAgent, WorkForOperator, WorkReactions};
use egregore_factory_rules::daemon::operator_send_back::send_back_refusal;
use egregore_factory_rules::daemon::work_state::{
    HeldPullRequest, WorkState, issue_of_pull_request, pull_requests_held_for_operator,
};
use egregore_factory_rules::daemon::world::{ProjectWorld, WorldView};
use egregore_factory_rules::daemon_log::DaemonLog;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{
    ChosenIssue, FeedbackVerdict, IssueId, LedgerStore, OpenPullRequest, RepoId, ReviewVerdicts, SentBackBy,
    ShownPullRequest, TriageFeedback,
};

use crate::daemon::{ProjectHandle, logged, tolerated};
use crate::work_registry::{pull_request_work_id, work_id};

/// How long the answer of the tracker about the last verdict on an issue stands before the daemon asks it again.
const ASK_AGAIN_SECS: u64 = 3600;

/// Where the verdicts of triage are read from, and where a failed read is logged.
#[derive(Clone, Copy)]
pub struct VerdictSource<'a> {
    pub ledger: &'a dyn LedgerStore,
    pub log: &'a dyn DaemonLog,
}

impl fmt::Debug for VerdictSource<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VerdictSource").finish_non_exhaustive()
    }
}

/// What waits for the operator in one project, each list ordered by number.
#[derive(Debug, Clone, Default)]
pub(crate) struct OperatorWork {
    pub(crate) pull_requests: Vec<HeldForOperator>,
    pub(crate) issues: Vec<UnderSpecifiedForOperator>,
    sizes: Sizes,
    feedback: BTreeMap<IssueId, Feedback>,
}

/// An under-specified issue that waits for the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnderSpecifiedForOperator {
    pub(crate) issue: IssueId,
    pub(crate) work: WorkForOperator,
}

/// Returns whether the operator removed or started an under-specified issue, taking it out of the inbox.
pub(crate) fn issue_is_answered(chosen: Option<&ChosenIssue>) -> bool {
    chosen.is_some_and(|chosen| chosen.is_left_out() || chosen.has_start())
}

/// A pull request that is held for the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldForOperator {
    pub work: WorkForOperator,
    /// The version that `work` shows.
    pub shown: ShownPullRequest,
    /// Why no agent can take it back, or `None` when one can.
    pub no_agent: Option<String>,
}

/// What the forge answered for the size of each held pull request, by its number and head. The size is `None` when the
/// forge does not say.
type Sizes = BTreeMap<(u64, String), Option<LinesChanged>>;

/// What the tracker answered for one issue at `asked_at` (Unix epoch seconds).
#[derive(Debug, Clone)]
struct Feedback {
    asked_at: u64,
    /// `None` when no comment on the issue states a verdict.
    verdict: Option<TriageFeedback>,
}

/// What the [`OperatorWork`] of one project is read from.
pub(crate) struct OperatorWorkSource<'a> {
    pub(crate) view: &'a WorldView<'a>,
    pub(crate) handle: &'a ProjectHandle<'a>,
    pub(crate) project: &'a ProjectWorld,
    pub(crate) states: &'a BTreeMap<(RepoId, IssueId), WorkState>,
    /// The nodes of the project's dependency graph, or `None` when it has not been read.
    pub(crate) nodes: Option<&'a [GraphNode]>,
    /// The agents at work, by the issue that each works on.
    pub(crate) agents: &'a BTreeMap<(RepoId, IssueId), Vec<WorkAgent>>,
    pub(crate) verdicts: VerdictSource<'a>,
    /// What the project last published.
    pub(crate) kept: &'a OperatorWork,
}

impl OperatorWorkSource<'_> {
    /// Reads what waits for the operator. A read of the tracker or the forge that fails is logged, and the next
    /// publication tries it again.
    ///
    /// # Errors
    ///
    /// Returns an error when the ledger cannot be read or the log cannot be written.
    pub(crate) fn read(&self) -> Result<OperatorWork> {
        let mut work = OperatorWork::default();
        work.pull_requests = self.pull_requests(&mut work.sizes)?;
        match self.nodes {
            Some(nodes) => work.issues = self.issues(nodes, &mut work.feedback)?,
            None => {
                work.issues.clone_from(&self.kept.issues);
                work.feedback.clone_from(&self.kept.feedback);
            }
        }
        Ok(work)
    }

    fn pull_requests(&self, sizes: &mut Sizes) -> Result<Vec<HeldForOperator>> {
        let mut held = pull_requests_held_for_operator(self.view, self.project);
        if held.is_empty() {
            return Ok(Vec::new());
        }
        held.sort_by_key(|held| held.pull_request.number);
        let stored = self.verdicts.ledger.review_verdicts(&self.handle.repo);
        let stored = self.logged("read stored review verdicts", stored)?;
        held.into_iter().map(|held| self.pull_request(held, &stored, sizes)).collect()
    }

    fn pull_request(
        &self,
        held: HeldPullRequest<'_>,
        stored: &ReviewVerdicts,
        sizes: &mut Sizes,
    ) -> Result<HeldForOperator> {
        let HeldPullRequest { pull_request: pr, hold } = held;
        let key = format!("#{}", pr.number);
        let size = self.size(pr, sizes)?;
        let issue = issue_of_pull_request(self.view, self.project, pr);
        let work = WorkForOperator {
            id: pull_request_work_id(&self.handle.repo, pr.number),
            project: self.handle.repo.to_string(),
            key,
            title: pr.title.clone(),
            url: Some(self.handle.forge.pull_request_url(pr.number)),
            ask: OperatorAsk::HeldPullRequest { hold, size },
            reasons: hold_reasons(pr, stored),
            revision: pr.head_sha.clone(),
            reactions: WorkReactions::default(),
            issue: issue.as_ref().map(|issue| work_id(&self.handle.repo, issue)),
        };
        let repo = self.handle.repo.clone();
        Ok(HeldForOperator {
            work,
            shown: ShownPullRequest { repo, number: pr.number, head_sha: pr.head_sha.clone(), issue },
            no_agent: send_back_refusal(self.view, self.project, pr).map(|refusal| refusal.to_string()),
        })
    }

    /// Returns the size of the head of `pr`, and keeps the answer of the forge in `sizes`. The forge is asked once for each
    /// head, and again after a failed read.
    fn size(&self, pr: &OpenPullRequest, sizes: &mut Sizes) -> Result<Option<LinesChanged>> {
        let head = (pr.number, pr.head_sha.clone());
        let answer = match self.kept.sizes.get(&head) {
            Some(size) => Some(*size),
            None => {
                self.tolerated("read the size of a held pull request", self.handle.forge.pull_request_size(pr.number))?
            }
        };
        if let Some(size) = answer {
            sizes.insert(head, size);
        }
        Ok(answer.flatten())
    }

    fn issues(
        &self,
        nodes: &[GraphNode],
        feedback: &mut BTreeMap<IssueId, Feedback>,
    ) -> Result<Vec<UnderSpecifiedForOperator>> {
        let mut marked: Vec<(IssueId, &GraphNode)> =
            nodes.iter().filter_map(|node| Some((self.marked_issue(node)?, node))).collect();
        if marked.is_empty() {
            return Ok(Vec::new());
        }
        marked.sort_by_key(|(issue, _)| issue.telemetry_number());
        let sent_back = self.verdicts.ledger.issues_sent_back(&self.handle.repo);
        let mut sent_back = self.logged("read the issues that triage sent back", sent_back)?;
        let mut issues = Vec::new();
        for (issue, node) in marked {
            let recorded = sent_back.remove(&issue.telemetry_number()).map(|verdict| TriageFeedback {
                verdict: FeedbackVerdict::SentBack { by: SentBackBy::IssueTriage, reasons: verdict.reasons },
                at: verdict.recorded_at_epoch_secs,
            });
            // The ledger can hold the verdict of an older `egregore triage issue` where triage runs in CI.
            let written = self.feedback(&issue, feedback)?;
            let newest = [recorded, written].into_iter().flatten().max_by_key(|feedback| feedback.at);
            let Some(TriageFeedback {
                verdict: FeedbackVerdict::SentBack { by: SentBackBy::IssueTriage, reasons },
                at,
            }) = newest
            else {
                continue;
            };
            let work = WorkForOperator {
                id: format!("issue:{}", work_id(&self.handle.repo, &issue)),
                project: self.handle.repo.to_string(),
                key: node.key.clone(),
                title: node.title.clone(),
                url: node.url.clone(),
                ask: OperatorAsk::UnderSpecifiedIssue,
                reasons,
                revision: at.to_string(),
                reactions: WorkReactions::default(),
                issue: Some(work_id(&self.handle.repo, &issue)),
            };
            issues.push(UnderSpecifiedForOperator { issue, work });
        }
        Ok(issues)
    }

    /// Returns the issue of `node` if the tracker marks it under-specified and no agent has started it.
    fn marked_issue(&self, node: &GraphNode) -> Option<IssueId> {
        if node.membership != NodeMembership::Inside || node.progress != GraphProgress::NotStarted {
            return None;
        }
        let issue = IssueId::parse_for_tracker(&node.key, self.project.tracker).ok()?;
        let marked = node.status.eq_ignore_ascii_case(self.handle.tracker.under_specified_status())
            || self.project.listed_issue(&issue).is_some_and(|listed| self.project.left_judged_in_place(listed));
        (marked && !self.is_started(&issue) && !self.is_answered(&issue)).then_some(issue)
    }

    /// Returns whether the operator removed or started `issue`.
    fn is_answered(&self, issue: &IssueId) -> bool {
        issue_is_answered(self.view.chosen(&self.handle.repo, issue))
    }

    fn is_started(&self, issue: &IssueId) -> bool {
        let key = (self.handle.repo.clone(), issue.clone());
        let state = self.states.get(&key);
        self.agents.contains_key(&key) || state.is_some_and(|state| state.step != Step::Queued)
    }

    /// Returns the last verdict on `issue` that the tracker shows, and keeps the answer in `answers` for
    /// [`ASK_AGAIN_SECS`]. After a failed read, the last answer stands. Returns `None` for a project whose issues the daemon
    /// triages, since the ledger of this machine has each of their verdicts.
    fn feedback(&self, issue: &IssueId, answers: &mut BTreeMap<IssueId, Feedback>) -> Result<Option<TriageFeedback>> {
        if self.project.tracker.triages_queued_issues() {
            return Ok(None);
        }
        let now = self.view.snapshot.now_epoch_secs;
        let kept = self.kept.feedback.get(issue);
        let answer = match kept.filter(|kept| now.saturating_sub(kept.asked_at) < ASK_AGAIN_SECS) {
            Some(kept) => Some(kept.clone()),
            None => self
                .tolerated("read the feedback of issue triage", self.handle.tracker.triage_feedback(issue))?
                .map(|verdict| Feedback { asked_at: now, verdict })
                .or_else(|| kept.cloned()),
        };
        let Some(answer) = answer else { return Ok(None) };
        let verdict = answer.verdict.clone();
        answers.insert(issue.clone(), answer);
        Ok(verdict)
    }

    fn logged<T>(&self, call: &str, read: Result<T>) -> Result<T> {
        logged(self.verdicts.log, Some(&self.handle.repo), call, read)
    }

    fn tolerated<T>(&self, call: &str, read: Result<T>) -> Result<Option<T>> {
        tolerated(self.verdicts.log, Some(&self.handle.repo), call, read)
    }
}

/// Returns why review triage held the head of `pr`. The status description is cut to the length that a forge accepts, so
/// it stands in only where the ledger has no verdict, as when review triage runs in CI.
fn hold_reasons(pr: &OpenPullRequest, stored: &ReviewVerdicts) -> Vec<String> {
    let recorded = stored.get(&(pr.number, pr.head_sha.clone())).map(|verdict| verdict.reasons.clone());
    recorded.filter(|reasons| !reasons.is_empty()).unwrap_or_else(|| {
        let held = pr.review_triage.iter().filter(|verdict| !verdict.passed() && !verdict.description.is_empty());
        held.map(|verdict| verdict.description.clone()).collect()
    })
}

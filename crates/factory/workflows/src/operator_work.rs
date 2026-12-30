//! The pull requests and issues of one project that wait for the operator, which the Inbox page of the window lists.

use std::collections::BTreeMap;
use std::fmt;

use egregore_contracts::graph::{GraphNode, GraphProgress, NodeMembership};
use egregore_contracts::work::{LinesChanged, OperatorAsk, Step, WorkAgent, WorkForOperator, WorkReactions};
use egregore_factory_rules::daemon::work_state::{HeldPullRequest, WorkState, pull_requests_held_for_operator};
use egregore_factory_rules::daemon::world::{ProjectWorld, WorldView};
use egregore_factory_rules::daemon_log::DaemonLog;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{
    IssueId, LedgerStore, OpenPullRequest, RepoId, ReviewVerdicts, SentBackBy, TriageFeedback,
};

use crate::daemon::{ProjectHandle, logged, tolerated};
use crate::work_registry::work_id;

/// How long the answer that issue triage did not send an issue back stands before the tracker is asked again.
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
    pub(crate) pull_requests: Vec<WorkForOperator>,
    pub(crate) issues: Vec<WorkForOperator>,
    sizes: Sizes,
    feedback: BTreeMap<IssueId, Feedback>,
}

/// What the forge answered for the size of each held pull request, by its number and head. The size is `None` when the
/// forge does not say.
type Sizes = BTreeMap<(u64, String), Option<LinesChanged>>;

/// What the tracker answered for one issue at `asked_at` (Unix epoch seconds).
#[derive(Debug, Clone)]
struct Feedback {
    asked_at: u64,
    /// `None` when issue triage did not send the issue back.
    findings: Option<Findings>,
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

/// What triage said about an issue, and when.
#[derive(Debug, Clone)]
struct Findings {
    reasons: Vec<String>,
    revision: String,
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

    fn pull_requests(&self, sizes: &mut Sizes) -> Result<Vec<WorkForOperator>> {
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
    ) -> Result<WorkForOperator> {
        let HeldPullRequest { pull_request: pr, hold } = held;
        let key = format!("#{}", pr.number);
        let size = self.size(pr, sizes)?;
        Ok(WorkForOperator {
            // A GitLab issue and merge request can share a number.
            id: format!("pull_request:{}{key}", self.handle.repo),
            project: self.handle.repo.to_string(),
            key,
            title: pr.title.clone(),
            url: Some(self.handle.forge.pull_request_url(pr.number)),
            ask: OperatorAsk::HeldPullRequest { hold, size },
            reasons: hold_reasons(pr, stored),
            revision: pr.head_sha.clone(),
            reactions: WorkReactions::default(),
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

    fn issues(&self, nodes: &[GraphNode], feedback: &mut BTreeMap<IssueId, Feedback>) -> Result<Vec<WorkForOperator>> {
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
            let recorded = sent_back.remove(&issue.telemetry_number()).map(|verdict| Findings {
                reasons: verdict.reasons,
                revision: verdict.recorded_at_epoch_secs.to_string(),
            });
            let findings = match recorded {
                Some(findings) => Some(findings),
                None => self.feedback(&issue, feedback)?,
            };
            issues.extend(findings.map(|Findings { reasons, revision }| WorkForOperator {
                id: format!("issue:{}", work_id(&self.handle.repo, &issue)),
                project: self.handle.repo.to_string(),
                key: node.key.clone(),
                title: node.title.clone(),
                url: node.url.clone(),
                ask: OperatorAsk::UnderSpecifiedIssue,
                reasons,
                revision,
                reactions: WorkReactions::default(),
            }));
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
        (marked && !self.is_started(&issue)).then_some(issue)
    }

    fn is_started(&self, issue: &IssueId) -> bool {
        let key = (self.handle.repo.clone(), issue.clone());
        let state = self.states.get(&key);
        self.agents.contains_key(&key) || state.is_some_and(|state| state.step != Step::Queued)
    }

    /// Returns what issue triage wrote on `issue` in a project whose triage runs in CI, where the ledger of this machine
    /// has no verdict, and keeps the answer of the tracker in `answers`. An issue that stays marked keeps what issue
    /// triage wrote. The answer that it wrote nothing stands for [`ASK_AGAIN_SECS`].
    fn feedback(&self, issue: &IssueId, answers: &mut BTreeMap<IssueId, Feedback>) -> Result<Option<Findings>> {
        if self.project.tracker.triages_at_pickup() {
            return Ok(None);
        }
        let now = self.view.snapshot.now_epoch_secs;
        let stands = |kept: &&Feedback| kept.findings.is_some() || now.saturating_sub(kept.asked_at) < ASK_AGAIN_SECS;
        let answer = match self.kept.feedback.get(issue).filter(stands) {
            Some(kept) => Some(kept.clone()),
            None => self
                .tolerated("read the feedback of issue triage", self.handle.tracker.triage_feedback(issue))?
                .map(|feedback| Feedback { asked_at: now, findings: findings_of_issue_triage(feedback) }),
        };
        let Some(answer) = answer else { return Ok(None) };
        let findings = answer.findings.clone();
        answers.insert(issue.clone(), answer);
        Ok(findings)
    }

    fn logged<T>(&self, call: &str, read: Result<T>) -> Result<T> {
        logged(self.verdicts.log, Some(&self.handle.repo), call, read)
    }

    fn tolerated<T>(&self, call: &str, read: Result<T>) -> Result<Option<T>> {
        tolerated(self.verdicts.log, Some(&self.handle.repo), call, read)
    }
}

fn findings_of_issue_triage(feedback: Option<TriageFeedback>) -> Option<Findings> {
    feedback
        .filter(|feedback| feedback.by == SentBackBy::IssueTriage)
        .map(|feedback| Findings { reasons: feedback.reasons, revision: feedback.sent_back_at.to_string() })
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

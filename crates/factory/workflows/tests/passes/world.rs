//! A factory of two projects held in memory, over a real ledger.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use egregore_contracts::error::{Error, Result};
use egregore_contracts::queue::QueueChoices;
use egregore_contracts::work::LinesChanged;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::{MergeMethod, ProjectConfig, TrackerKind, TriageOnFail};
use egregore_factory_rules::daemon::world::{FINGERPRINT_LABEL, HARNESS_LABEL, REPO_LABEL, STAGE_LABEL};
use egregore_factory_rules::daemon::{DaemonConfig, QueuedIssue};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::labels::{LabelSpec, Priority};
use egregore_factory_rules::ports::*;
use egregore_factory_rules::triage::review_rules::REVIEW_TRIAGE;
use egregore_factory_workflows::daemon::{
    DaemonDeps, InMemoryMirrorStore, PassContext, PassSummary, ProjectHandle, run_pass,
};
use egregore_factory_workflows::spec::SpecDesk;

use crate::spec_store::MemorySpecStore;

/// What a test returns, so its body can use `?` on any error.
pub(crate) type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

const HARNESS: &str = "[harnesses.claude]\ndaytime_slots = 2\nnighttime_slots = 2\nstall_minutes = 30\n";

/// Picks ready issues up without a decision model.
const TRACKER: &str = "[tracker]\nkind = \"gitlab\"\n";

/// Fails a call no test expects.
fn unused<T>() -> Result<T> {
    Err(Error::Config("no test expects this call".to_owned()))
}

/// Whether the forge merges a pull request by itself once its checks pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AutoMerge {
    Off,
    On,
    /// On, and the forge fails to turn it off.
    Stuck,
}

pub(crate) fn lock<T>(held: &Mutex<T>) -> MutexGuard<'_, T> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Returns a failed CI run.
pub(crate) fn red() -> HeadCi {
    red_at(900)
}

fn red_at(failed_at_epoch_secs: u64) -> HeadCi {
    HeadCi::Failed(CiFailure {
        workflow_name: "CI".to_owned(),
        run_url: "https://ci.example/runs/7".to_owned(),
        run_id: Some(7),
        failed_at_epoch_secs,
        has_newer_run: false,
    })
}

/// Returns the question about #42 that `agent` asked the aeon at `asked_at`.
pub(crate) fn question(agent: &str, asked_at: u64) -> OpenRequest {
    OpenRequest {
        id: "q-1".to_owned(),
        agent: agent.to_owned(),
        asked_at,
        kind: RequestKind::Question(AskedQuestion {
            repo: "acme/app".to_owned(),
            issue: "#42".to_owned(),
            question: "Which store holds it?".to_owned(),
            why: "Both fit.".to_owned(),
            with: AnswerFrom::Aeon,
        }),
    }
}

/// The project `acme/app` under test, and an `acme/other` nothing happens in.
pub(crate) struct Factory {
    pub(crate) config: DaemonConfig,
    pub(crate) app: Project,
    pub(crate) other: Project,
    pub(crate) herdr: Herdr,
    pub(crate) worktrees: Worktrees,
    pub(crate) archons: Archons,
    pub(crate) runtime: Runtime,
    pub(crate) ledger: SqliteLedger,
    pub(crate) specs: MemorySpecStore,
    pub(crate) log: Lines,
    mirrors: InMemoryMirrorStore,
    /// The writes asked of either project's tracker and forge.
    writes: Journal,
}

impl Factory {
    /// Opens a factory whose machine config adds `machine` and whose `acme/app` manifest is `manifest`.
    pub(crate) fn new(machine: &str, manifest: &str) -> TestResult<Self> {
        let projects = "[projects.\"acme/app\"]\npath = \"/app\"\n[projects.\"acme/other\"]\npath = \"/other\"\n";
        let config = DaemonConfig::parse(&format!("{HARNESS}{projects}{machine}"))?;
        let herdr = Herdr::default();
        if config.aeon.is_some() {
            herdr.seed_aeon();
        }
        let worktrees = Worktrees { journal: Arc::clone(&herdr.journal), ..Worktrees::default() };
        let archons = Archons { journal: Arc::clone(&herdr.journal), ..Archons::default() };
        let writes = Journal::default();
        Ok(Self {
            archons,
            config,
            app: Project::new("acme/app", manifest, &writes)?,
            other: Project::new("acme/other", "", &writes)?,
            writes,
            herdr,
            worktrees,
            runtime: Runtime::default(),
            ledger: SqliteLedger::open_in_memory()?,
            specs: MemorySpecStore::new(),
            log: Lines::default(),
            mirrors: InMemoryMirrorStore::new(),
        })
    }

    /// Restarts the daemon, which keeps only its ledger, its board, and the agents' terminals.
    pub(crate) fn restart(&mut self) {
        self.runtime = Runtime::default();
        self.mirrors = InMemoryMirrorStore::new();
    }

    pub(crate) fn projects(&self) -> [ProjectHandle<'_>; 2] {
        [self.app.handle(), self.other.handle()]
    }

    pub(crate) fn deps(&self) -> DaemonDeps<'_> {
        DaemonDeps {
            worktrees: &self.worktrees,
            launcher: &self.herdr,
            ledger: &self.ledger,
            runtime_state: &self.runtime,
            mirrors: &self.mirrors,
            specs: &self.specs,
            board: &self.specs,
            log: &self.log,
            decision_model: &|_| Ok(None),
            review: None,
            archons: Some(&self.archons),
            machine_templates: None,
        }
    }

    /// Returns the cursor for closed pull requests that the daemon keeps for `acme/app`.
    pub(crate) fn closed_prs_cursor(&self) -> Result<Option<u64>> {
        Ok(self.mirrors.load_project_mirror(&self.app.repo)?.closed_prs_cursor)
    }

    pub(crate) fn pass(&self, now: u64) -> Result<PassSummary> {
        self.pass_with(now, &PassContext::default())
    }

    pub(crate) fn pass_with(&self, now: u64, context: &PassContext<'_>) -> Result<PassSummary> {
        run_pass(&self.config, &self.projects(), &self.deps(), 14, now, context)
    }

    pub(crate) fn desk(&self) -> SpecDesk<'_> {
        SpecDesk {
            tracker: &self.app.tracker,
            ledger: &self.ledger,
            specs: &self.specs,
            log: &self.log,
            approval: self.app.config.spec.approval,
        }
    }

    /// Returns each change the ledger kept, as `<subject> <field> <new value>`.
    pub(crate) fn changes(&self) -> Result<Vec<String>> {
        let changes = self.ledger.changes_after(0)?;
        Ok(changes
            .into_iter()
            .map(|Change { entry, .. }| {
                format!("{} {} {}", entry.subject, entry.field, entry.new.unwrap_or_else(|| "nothing".to_owned()))
            })
            .collect())
    }

    pub(crate) fn waits(&self, project: &Project) -> Result<Vec<String>> {
        Ok(self.ledger.waits(&project.repo)?.into_iter().map(|wait| wait.work).collect())
    }

    /// Returns the writes asked of the trackers and forges, oldest first.
    pub(crate) fn writes(&self) -> Vec<String> {
        lock(&self.writes).clone()
    }

    /// Returns the blocking requests that each pass and observation told the board, oldest first.
    pub(crate) fn recorded_blocking(&self) -> Vec<Vec<BlockingRequest>> {
        lock(&self.specs.blocking).clone()
    }

    pub(crate) fn other(&self) -> &Project {
        &self.other
    }

    /// Returns the open pull request last observed on `branch` of `acme/app`.
    pub(crate) fn pull_request_on_branch(&self, branch: &str) -> Result<Option<u64>> {
        self.mirrors.open_pull_request_on_branch(&self.app.repo, branch)
    }
}

/// One repository, its manifest, its issues, and its pull requests.
pub(crate) struct Project {
    pub(crate) repo: RepoId,
    /// Checkout the daemon reads lints from. No directory is there unless a test makes one.
    pub(crate) path: PathBuf,
    pub(crate) config: ProjectConfig,
    pub(crate) tracker: Tracker,
    pub(crate) forge: Forge,
}

impl Project {
    fn new(repo: &str, manifest: &str, writes: &Journal) -> Result<Self> {
        let repo = RepoId::parse(repo)?;
        Ok(Self {
            config: ProjectConfig::parse(&format!("{TRACKER}{manifest}"))?,
            path: PathBuf::from("/").join(repo.to_string()),
            tracker: Tracker { writes: Arc::clone(writes), ..Tracker::default() },
            forge: Forge {
                writes: Arc::clone(writes),
                repo: repo.clone(),
                open: Mutex::default(),
                closed: Mutex::default(),
                down: Mutex::default(),
                reports: Mutex::default(),
                closed_down: Mutex::default(),
                runs: Mutex::default(),
                runs_down: Mutex::default(),
                triage_posted_at: Mutex::default(),
                reviews: Mutex::default(),
                label_events: Mutex::default(),
                feedback: Mutex::default(),
                unlisted_threads: Mutex::default(),
                origin: Mutex::new(PullRequestOrigin::SameRepository),
                auto_merge: Mutex::new(AutoMerge::Off),
                status_poster: Mutex::new(Err("no test expects this status".to_owned())),
                size: Mutex::new(Ok(None)),
                size_reads: Mutex::default(),
            },
            repo,
        })
    }

    fn handle(&self) -> ProjectHandle<'_> {
        ProjectHandle {
            repo: self.repo.clone(),
            path: self.path.clone(),
            config: self.config.clone(),
            tracker: &self.tracker,
            forge: &self.forge,
        }
    }

    /// Makes the daemon triage the project's issues when it picks them up, as it does on GitHub.
    pub(crate) fn triage_in_the_queue(&mut self) {
        self.config.tracker.kind = TrackerKind::GitHub;
    }

    /// Files an issue for the daemon to triage.
    pub(crate) fn offer(&self, number: u64, title: &str) {
        self.file(number, title);
        self.tracker.change(number, |issue| issue.stage = Stage::Triage);
    }

    /// Files a ready issue.
    pub(crate) fn file(&self, number: u64, title: &str) {
        lock(&self.tracker.issues).push(QueuedIssue {
            repo: self.repo.clone(),
            issue_id: match self.config.tracker.kind {
                TrackerKind::GitHub => IssueId::GitHub(number),
                TrackerKind::GitLab | TrackerKind::Forgejo | TrackerKind::Linear => IssueId::GitLab(number),
            },
            stage: Stage::Ready,
            title: title.to_owned(),
            priority: Priority::Position(1),
            issue_type: None,
            labels: Vec::new(),
            created_at: "2026-12-07T00:00:00Z".to_owned(),
            branch_hint: None,
            open_blockers: Vec::new(),
            stage_actor: None,
            previous_stage: None,
            label_actors: Vec::new(),
        });
    }

    /// Opens a pull request for `issue` whose CI still runs.
    pub(crate) fn open_pull_request(&self, number: u64, issue: u64) {
        lock(&self.forge.open).push(OpenPullRequest {
            opened_at: None,
            lints: None,
            number,
            title: "Load the manifest".to_owned(),
            head_sha: "abc1234".to_owned(),
            head_ref: format!("egregore/issue-{issue}"),
            base_ref: "main".to_owned(),
            labels: Vec::new(),
            ci: HeadCi::Unfinished,
            review_triage: None,
            body: format!("Closes #{issue}"),
            label_actors: Vec::new(),
            mergeable: Mergeability::Clean,
            approval: Approval::None,
            origin: PullRequestOrigin::SameRepository,
            unresolved_threads: false,
        });
    }

    /// Puts every open pull request on `branch` with only `marker` in its body.
    pub(crate) fn rewrite_all(&self, branch: &str, marker: &str) {
        for pr in lock(&self.forge.open).iter_mut() {
            pr.head_ref = branch.to_owned();
            pr.body = marker.to_owned();
        }
    }

    /// Makes every open pull request conflict with `main`, its body ending with `marker`.
    pub(crate) fn conflict_all(&self, marker: &str) {
        self.mark_all(marker);
        lock(&self.forge.open).iter_mut().for_each(|pr| pr.mergeable = Mergeability::Conflicting);
    }

    /// Ends every open pull request's body with `marker`, which routes work on it to the agent that carries it.
    pub(crate) fn mark_all(&self, marker: &str) {
        lock(&self.forge.open).iter_mut().for_each(|pr| pr.body = format!("{}\n\n{marker}", pr.body));
    }

    /// Merges every open pull request.
    pub(crate) fn merge_all(&self, at: u64) {
        self.close_all(at, PullRequestEnding::Merged);
    }

    /// Closes every open pull request without merging it.
    pub(crate) fn abandon_all(&self, at: u64) {
        self.close_all(at, PullRequestEnding::Closed);
    }

    fn close_all(&self, at: u64, ending: PullRequestEnding) {
        let open = std::mem::take(&mut *lock(&self.forge.open));
        let closed = open.into_iter().map(|pr| ClosedPullRequest {
            number: pr.number,
            title: format!("Pull request {}", pr.number),
            url: self.forge.pull_request_url(pr.number),
            head_ref: pr.head_ref,
            base_ref: pr.base_ref,
            labels: pr.labels,
            merged: ending == PullRequestEnding::Merged,
            closed_at_epoch_secs: at,
            body: pr.body,
        });
        lock(&self.forge.closed).extend(closed);
    }
}

/// Records that `call` was asked to change something.
fn wrote(writes: &Journal, call: &str) {
    lock(writes).push(call.to_owned());
}

/// Records and fails a write no test lets through.
fn unused_write<T>(writes: &Journal, call: &str) -> Result<T> {
    wrote(writes, call);
    unused()
}

#[derive(Default)]
pub(crate) struct Tracker {
    issues: Mutex<Vec<QueuedIssue>>,
    /// The comments on every issue alike.
    pub(crate) comments: Mutex<Vec<IssueComment>>,
    /// The feedback of triage on every issue alike, or the error every read of it answers with.
    pub(crate) triage_feedback: Mutex<Option<std::result::Result<TriageFeedback, String>>>,
    feedback_reads: Mutex<usize>,
    writes: Journal,
    /// The error every listing of open issues answers with, while set.
    down: Mutex<Option<String>>,
    closed: Mutex<BTreeSet<IssueId>>,
    /// How many times the daemon asked for the state of issues.
    lookups: Mutex<usize>,
    /// The error every such question answers with, while set.
    lookup_down: Mutex<Option<String>>,
    /// What every read of the updated issues answers with.
    pub(crate) updated: Mutex<Vec<TrackedIssue>>,
    /// The time each read of the updated issues asked for, oldest first.
    pub(crate) updates_asked: Mutex<Vec<Option<u64>>>,
    /// The error every read of the updated issues answers with, while set.
    pub(crate) updates_down: Mutex<Option<String>>,
    /// The open issue that every listing leaves out, while set.
    unlisted: Mutex<Option<IssueId>>,
    /// The open issues that are at no stage, until something moves them to one.
    unstaged: Mutex<BTreeSet<IssueId>>,
    /// The error every claim answers with, while set.
    refusal: Mutex<Option<String>>,
    /// The error that every move to another stage answers with, while set.
    move_refusal: Mutex<Option<String>>,
    /// The error that every release answers with after it moved the issue, while set.
    pub(crate) release_comment_down: Mutex<Option<String>>,
}

impl Tracker {
    /// Reports GitLab issue `number` as `state` since `updated_at` to each read of the updated issues, and no other.
    pub(crate) fn update(&self, number: u64, state: IssueState, updated_at: u64) {
        *lock(&self.updated) = vec![TrackedIssue {
            id: IssueId::GitLab(number),
            title: "Load the manifest".to_owned(),
            state,
            opened_at: 100,
            closed_at: (state == IssueState::Closed).then_some(updated_at),
            updated_at,
        }];
    }

    /// Closes issue `number`, which leaves the open listing.
    pub(crate) fn close(&self, number: u64) {
        self.remove(number);
        lock(&self.closed).insert(IssueId::GitLab(number));
    }

    pub(crate) fn reopen(&self, number: u64) {
        lock(&self.closed).remove(&IssueId::GitLab(number));
    }

    pub(crate) fn fail_lookups_with(&self, error: Option<&str>) {
        *lock(&self.lookup_down) = error.map(str::to_owned);
    }

    pub(crate) fn lookups(&self) -> usize {
        *lock(&self.lookups)
    }

    /// Leaves open issue `number` at no stage, and out of every listing until something moves it to one.
    pub(crate) fn unstage(&self, number: u64) {
        lock(&self.unstaged).insert(IssueId::GitLab(number));
    }

    /// Leaves open issue `number` out of every listing.
    pub(crate) fn unlist(&self, number: u64) {
        *lock(&self.unlisted) = Some(IssueId::GitLab(number));
    }

    pub(crate) fn fail_with(&self, error: Option<&str>) {
        *lock(&self.down) = error.map(str::to_owned);
    }

    pub(crate) fn change(&self, number: u64, change: impl FnOnce(&mut QueuedIssue)) {
        if let Some(issue) = lock(&self.issues).iter_mut().find(|issue| issue.issue_id.telemetry_number() == number) {
            change(issue);
        }
    }

    pub(crate) fn refuse_moves(&self, error: Option<&str>) {
        *lock(&self.move_refusal) = error.map(str::to_owned);
    }

    pub(crate) fn refuse_claims(&self, error: Option<&str>) {
        *lock(&self.refusal) = error.map(str::to_owned);
    }

    pub(crate) fn stage(&self, number: u64) -> Option<Stage> {
        lock(&self.issues).iter().find(|issue| issue.issue_id == IssueId::GitLab(number)).map(|issue| issue.stage)
    }

    pub(crate) fn remove(&self, number: u64) {
        lock(&self.issues).retain(|issue| issue.issue_id.telemetry_number() != number);
    }

    pub(crate) fn feedback_reads(&self) -> usize {
        *lock(&self.feedback_reads)
    }
}

impl IssueTracker for Tracker {
    fn get_issue(&self, id: &IssueId) -> Result<TrackerIssue> {
        if let Some(error) = &*lock(&self.lookup_down) {
            return Err(Error::Tracker(error.clone()));
        }
        let issues = lock(&self.issues);
        let issue = issues.iter().find(|issue| issue.issue_id == *id);
        let issue = issue.ok_or_else(|| Error::Tracker(format!("no issue {id}")))?;
        Ok(TrackerIssue {
            id: id.clone(),
            title: issue.title.clone(),
            body: Some("# Acceptance Criteria\n\n- The manifest loads.".to_owned()),
            readiness_state: match issue.stage {
                Stage::Triage => IssueReadinessState::ReadyForTriage,
                Stage::UnderSpecified | Stage::Ready | Stage::InProgress | Stage::InReview | Stage::Closed => {
                    IssueReadinessState::OutsideTriageStage(format!("is at {}", issue.stage.as_str()))
                }
            },
            labels: issue.labels.clone(),
            issue_type: None,
            comments: lock(&self.comments).clone(),
            open_blockers: Vec::new(),
        })
    }
    fn list_open_issues(&self) -> Result<Vec<QueuedIssue>> {
        match &*lock(&self.down) {
            Some(error) => Err(Error::Tracker(error.clone())),
            None => {
                let unlisted = lock(&self.unlisted).clone();
                let unstaged = lock(&self.unstaged).clone();
                Ok(lock(&self.issues)
                    .iter()
                    .filter(|issue| Some(&issue.issue_id) != unlisted.as_ref())
                    .filter(|issue| !unstaged.contains(&issue.issue_id))
                    .cloned()
                    .collect())
            }
        }
    }
    fn list_issues_updated_since(&self, since: Option<u64>) -> Result<Vec<TrackedIssue>> {
        lock(&self.updates_asked).push(since);
        match &*lock(&self.updates_down) {
            Some(error) => Err(Error::Tracker(error.clone())),
            None => Ok(lock(&self.updated).clone()),
        }
    }
    fn find_issues(&self, issues: &BTreeSet<IssueId>) -> Result<FoundIssues> {
        if let Some(foreign) = issues.iter().find(|issue| issue.tracker() == TrackerKind::Linear) {
            return Err(Error::Validation(format!("{foreign} is an issue of another tracker")));
        }
        let open = lock(&self.issues);
        let unstaged = lock(&self.unstaged).intersection(issues).cloned().collect();
        let issues = open.iter().filter(|issue| issues.contains(&issue.issue_id)).cloned().collect();
        Ok(FoundIssues { issues, unstaged })
    }
    fn issues_passing_filter(&self, issues: &BTreeSet<IssueId>) -> Result<BTreeSet<IssueId>> {
        let open = lock(&self.issues);
        Ok(open.iter().map(|issue| &issue.issue_id).filter(|id| issues.contains(id)).cloned().collect())
    }
    fn count_passing_filter(&self) -> Result<u32> {
        unused()
    }
    fn queue_choices(&self) -> Result<QueueChoices> {
        unused()
    }
    fn issue_states_among(&self, issues: &BTreeSet<IssueId>) -> Result<BTreeMap<IssueId, IssueState>> {
        *lock(&self.lookups) += 1;
        match &*lock(&self.lookup_down) {
            Some(error) => Err(Error::Tracker(error.clone())),
            None => {
                let closed = lock(&self.closed).iter().map(|id| (id.clone(), IssueState::Closed)).collect::<Vec<_>>();
                let open = lock(&self.issues).iter().map(|issue| (issue.issue_id.clone(), IssueState::Open)).collect();
                Ok([closed, open].into_iter().flatten().filter(|(id, _)| issues.contains(id)).collect())
            }
        }
    }
    fn list_closed_unreleased_issues(&self) -> Result<Vec<ClosedIssue>> {
        Ok(Vec::new())
    }
    fn release_issue(&self, _: &IssueId, _: &[String]) -> Result<()> {
        unused_write(&self.writes, "release_issue")
    }
    fn claim_issue(&self, id: &IssueId) -> Result<IssueTransition> {
        wrote(&self.writes, "claim_issue");
        match &*lock(&self.refusal) {
            Some(error) => Err(Error::Tracker(error.clone())),
            None => self.set_stage(id, Stage::InProgress),
        }
    }
    fn mark_ready(&self, id: &IssueId, note: Option<&str>) -> Result<()> {
        wrote(&self.writes, &format!("mark_ready {id}: {}", note.unwrap_or("no note")));
        Ok(())
    }
    fn drop_claim(&self, id: &IssueId, note: &str) -> Result<()> {
        wrote(&self.writes, &format!("drop_claim {id}: {note}"));
        self.set_stage(id, Stage::UnderSpecified)?;
        lock(&self.release_comment_down).clone().map_or(Ok(()), |error| Err(Error::Tracker(error)))
    }
    fn mark_not_ready(&self, id: &IssueId, _: SentBackBy, reasons: &[String], _: TriageOnFail) -> Result<()> {
        wrote(&self.writes, &format!("mark_not_ready {id}: {}", reasons.join("\n")));
        Ok(())
    }
    fn under_specified_status(&self) -> &str {
        Stage::UnderSpecified.as_str()
    }
    fn triage_feedback(&self, _: &IssueId) -> Result<Option<TriageFeedback>> {
        *lock(&self.feedback_reads) += 1;
        lock(&self.triage_feedback).clone().transpose().map_err(Error::Tracker)
    }
    fn comment_on_issue(&self, _: &IssueId, _: &str) -> Result<()> {
        unused_write(&self.writes, "comment_on_issue")
    }
    fn close_as_solved(&self, _: &IssueId, _: &str) -> Result<()> {
        unused_write(&self.writes, "close_as_solved")
    }
    fn set_stage(&self, id: &IssueId, stage: Stage) -> Result<IssueTransition> {
        if let Some(error) = &*lock(&self.move_refusal) {
            return Err(Error::Tracker(error.clone()));
        }
        wrote(&self.writes, "set_stage");
        for issue in lock(&self.issues).iter_mut().filter(|issue| issue.issue_id == *id) {
            issue.stage = stage;
        }
        lock(&self.unstaged).remove(id);
        Ok(IssueTransition::State { to: format!("{stage:?}") })
    }
    fn revert_stage(&self, _: &IssueId, _: Stage, _: &str) -> Result<IssueTransition> {
        unused_write(&self.writes, "revert_stage")
    }
    fn create_issue(&self, _: &IssueDraft) -> Result<IssueId> {
        unused_write(&self.writes, "create_issue")
    }
    fn list_blocking_relations(&self, _: FinishedIssues) -> Result<Vec<RelatedIssue>> {
        Ok(lock(&self.issues)
            .iter()
            .map(|issue| RelatedIssue {
                key: issue.issue_id.to_string(),
                title: issue.title.clone(),
                status: issue.stage.as_str().to_owned(),
                progress: match issue.stage {
                    Stage::Triage | Stage::UnderSpecified | Stage::Ready => Progress::NotStarted,
                    Stage::InProgress | Stage::InReview => Progress::Started,
                    Stage::Closed => Progress::Finished,
                },
                membership: Membership::Inside,
                url: Some(format!("https://tracker.example/{}/{}", issue.repo, issue.issue_id)),
                blocked_by: Vec::new(),
            })
            .collect())
    }
}

pub(crate) struct Forge {
    repo: RepoId,
    writes: Journal,
    open: Mutex<Vec<OpenPullRequest>>,
    closed: Mutex<Vec<ClosedPullRequest>>,
    /// The error every listing of open pull requests answers with, while set.
    down: Mutex<Option<String>>,
    /// Conversation comments, on every pull request alike.
    reports: Mutex<Vec<ReportComment>>,
    /// The error every listing of closed pull requests answers with, while set.
    closed_down: Mutex<Option<String>>,
    /// The finished CI runs, on every pull request alike.
    runs: Mutex<Vec<FinishedRun>>,
    /// The error every listing of finished CI runs answers with, while set.
    runs_down: Mutex<Option<String>>,
    /// When the `Review triage` status was posted, which only a test of its hand-over sets.
    triage_posted_at: Mutex<Option<u64>>,
    reviews: Mutex<Vec<PrReview>>,
    label_events: Mutex<Vec<IssueEvent>>,
    /// The comments a pass hands to agents.
    feedback: Mutex<Vec<ForgeComment>>,
    /// Pull requests with an unresolved thread that the listing does not show.
    unlisted_threads: Mutex<BTreeSet<u64>>,
    origin: Mutex<PullRequestOrigin>,
    auto_merge: Mutex<AutoMerge>,
    /// The login that posts commit statuses, or the error every post answers with.
    status_poster: Mutex<std::result::Result<String, String>>,
    /// The size of every pull request alike, or the error every read of it answers with.
    size: Mutex<std::result::Result<Option<LinesChanged>, String>>,
    size_reads: Mutex<usize>,
}

impl Forge {
    /// Passes review triage, as `creator` posts it, on every open pull request.
    pub(crate) fn pass_review_triage(&self, creator: &str) {
        let verdict = StatusVerdict {
            state: "success".to_owned(),
            description: "May merge on its own".to_owned(),
            source: StatusSource::Forge(Some(creator.to_owned())),
        };
        lock(&self.open).iter_mut().for_each(|pr| pr.review_triage = Some(verdict.clone()));
    }

    /// Posts `verdict` as the `Review triage` status on every open pull request, or takes the status away.
    pub(crate) fn show_review_triage(&self, verdict: Option<&StatusVerdict>) {
        lock(&self.open).iter_mut().for_each(|pr| pr.review_triage = verdict.cloned());
    }

    /// Posts `verdict` as [`Forge::show_review_triage`] does, and answers reads of the status with `at`.
    pub(crate) fn post_review_triage(&self, verdict: &StatusVerdict, at: u64) {
        self.show_review_triage(Some(verdict));
        *lock(&self.triage_posted_at) = Some(at);
    }

    /// Returns the state, description, and login of the `Review triage` status on pull request `number`.
    pub(crate) fn shown_review_triage(&self, number: u64) -> Option<(String, String, StatusSource)> {
        let open = lock(&self.open);
        let shown = open.iter().find(|pr| pr.number == number)?.review_triage.clone()?;
        Some((shown.state, shown.description, shown.source))
    }

    /// Sets auto-merge on every open pull request.
    pub(crate) fn set_auto_merge(&self, auto_merge: AutoMerge) {
        *lock(&self.auto_merge) = auto_merge;
    }

    /// Accepts commit statuses as `poster`'s, or refuses each with the error.
    pub(crate) fn take_statuses(&self, poster: std::result::Result<&str, &str>) {
        *lock(&self.status_poster) = poster.map(str::to_owned).map_err(str::to_owned);
    }

    /// Pushes `head_sha` to every open pull request, whose CI and statuses start over.
    pub(crate) fn push(&self, head_sha: &str) {
        for pr in lock(&self.open).iter_mut() {
            pr.head_sha = head_sha.to_owned();
            pr.ci = HeadCi::Unfinished;
            pr.review_triage = None;
        }
    }

    /// Opens a thread on pull request `number` that only reading its threads shows, as on GitLab and Forgejo.
    pub(crate) fn open_unlisted_thread(&self, number: u64) {
        lock(&self.unlisted_threads).insert(number);
    }

    pub(crate) fn resolve_unlisted_threads(&self) {
        lock(&self.unlisted_threads).clear();
    }

    /// Has `author` approve `head_sha` in a review.
    pub(crate) fn review_as(&self, author: &str, head_sha: &str) {
        let (author, commit_id) = (author.to_owned(), head_sha.to_owned());
        lock(&self.reviews).push(PrReview { author, state: "APPROVED".to_owned(), commit_id });
    }

    /// Makes every open pull request one from a fork.
    pub(crate) fn open_from_fork(&self) {
        *lock(&self.origin) = PullRequestOrigin::Fork;
        lock(&self.open).iter_mut().for_each(|pr| pr.origin = PullRequestOrigin::Fork);
    }

    /// Has `actor` add `label` to every open pull request, after its CI ran.
    pub(crate) fn label_all(&self, label: &str, actor: &str) {
        lock(&self.open).iter_mut().for_each(|pr| pr.labels.push(label.to_owned()));
        lock(&self.label_events).push(IssueEvent {
            event: "labeled".to_owned(),
            label: Some(label.to_owned()),
            actor: Some(actor.to_owned()),
            created_at: "2026-12-08T00:00:00Z".to_owned(),
        });
    }

    /// Has the maintainer approve every open pull request's head.
    pub(crate) fn approve_all(&self) {
        lock(&self.open).iter_mut().for_each(|pr| pr.approval = Approval::Maintainer);
    }

    /// Answers each read of a pull request's size with `size`.
    pub(crate) fn measure(&self, size: std::result::Result<Option<LinesChanged>, &str>) {
        *lock(&self.size) = size.map_err(str::to_owned);
    }

    /// Returns how many times the size of a pull request was read.
    pub(crate) fn size_reads(&self) -> usize {
        *lock(&self.size_reads)
    }

    /// Leaves `body` as a comment `author` posted.
    pub(crate) fn comment(&self, author: &str, body: &str) {
        let mut comments = lock(&self.reports);
        let id = u64::try_from(comments.len()).unwrap_or(u64::MAX);
        comments.push(ReportComment { id, author: author.to_owned(), body: body.to_owned() });
    }

    /// Leaves `body` as the comment `id` that the maintainer wrote at `at` on pull request `number`, for the agent that
    /// opened it.
    pub(crate) fn give_feedback(&self, id: u64, number: u64, body: &str, at: u64) {
        lock(&self.feedback).push(ForgeComment {
            id,
            kind: CommentKind::Comment,
            target: CommentTarget::PullRequest(number),
            author: "maintainer".to_owned(),
            author_can_write: true,
            body: body.to_owned(),
            url: String::new(),
            created_at_epoch_secs: at,
            location: None,
        });
    }

    /// Posts the `Lints` status as `creator` on every open pull request.
    pub(crate) fn post_lints(&self, state: &str, description: &str, creator: &str, at: u64) {
        let verdict = StatusVerdict {
            state: state.to_owned(),
            description: description.to_owned(),
            source: StatusSource::Forge(Some(creator.to_owned())),
        };
        let status =
            CommitStatus { verdict, target_url: "https://ci.example/lints".to_owned(), created_at_epoch_secs: at };
        lock(&self.open).iter_mut().for_each(|pr| pr.lints = Some(status.clone()));
    }

    /// Ends CI on every open pull request with `ci`.
    pub(crate) fn finish_ci(&self, ci: &HeadCi) {
        lock(&self.open).iter_mut().for_each(|pr| pr.ci = ci.clone());
    }

    pub(crate) fn fail_with(&self, error: Option<&str>) {
        *lock(&self.down) = error.map(str::to_owned);
    }

    /// Passes CI on open pull request `number` and has the maintainer approve it, so a pass merges it.
    pub(crate) fn approve(&self, number: u64) {
        for pr in lock(&self.open).iter_mut().filter(|pr| pr.number == number) {
            (pr.ci, pr.approval) = (HeadCi::Passed, Approval::Maintainer);
        }
    }

    /// Moves every open pull request to `head_sha`, whose CI has yet to finish.
    pub(crate) fn push_all(&self, head_sha: &str) {
        for pr in lock(&self.open).iter_mut() {
            (pr.head_sha, pr.ci) = (head_sha.to_owned(), HeadCi::Unfinished);
        }
    }

    /// Ends a CI run, started a minute before `at`, on every open pull request's head with `outcome`.
    pub(crate) fn finish_run(&self, outcome: RunOutcome, at: u64) {
        let heads: Vec<String> = lock(&self.open).iter().map(|pr| pr.head_sha.clone()).collect();
        lock(&self.runs).extend(heads.into_iter().map(|head_sha| FinishedRun {
            outcome,
            head_sha,
            started_at_epoch_secs: at.saturating_sub(60),
            finished_at_epoch_secs: at,
        }));
        self.finish_ci(&match outcome {
            RunOutcome::Passed => HeadCi::Passed,
            RunOutcome::Failed => red_at(at),
        });
    }

    pub(crate) fn fail_run_listing_with(&self, error: &str) {
        *lock(&self.runs_down) = Some(error.to_owned());
    }

    pub(crate) fn fail_closed_listing_with(&self, error: &str) {
        *lock(&self.closed_down) = Some(error.to_owned());
    }
}

impl CodeForge for Forge {
    fn has_unresolved_threads(&self, pr: &OpenPullRequest) -> Result<bool> {
        Ok(pr.unresolved_threads || lock(&self.unlisted_threads).contains(&pr.number))
    }
    fn repo_id(&self) -> &RepoId {
        &self.repo
    }
    fn authenticated_actor(&self) -> Result<AuthenticatedActor> {
        Ok(AuthenticatedActor { login: "egregore-operator".to_owned(), is_bot: false })
    }
    fn comment_on_pull_request(&self, _: u64, _: &str) -> Result<()> {
        unused_write(&self.writes, "comment_on_pull_request")
    }
    fn report_comments(&self, _: u64, opening: &str) -> Result<Vec<ReportComment>> {
        Ok(lock(&self.reports).iter().filter(|comment| comment.body.starts_with(opening)).cloned().collect())
    }
    fn edit_pull_request_comment(&self, _: u64, _: u64, _: &str) -> Result<()> {
        unused_write(&self.writes, "edit_pull_request_comment")
    }
    fn pull_request_url(&self, number: u64) -> String {
        format!("https://forge.example/{}/pull/{number}", self.repo)
    }
    fn get_pull_request(&self, number: u64) -> Result<PullRequest> {
        let open = lock(&self.open);
        let pr = open.iter().find(|pr| pr.number == number);
        let pr = pr.ok_or_else(|| Error::Forge(format!("no open pull request {number}")))?;
        Ok(PullRequest {
            node_id: format!("node-{number}"),
            number,
            title: pr.title.clone(),
            body: pr.body.clone(),
            head_sha: pr.head_sha.clone(),
            head_ref: pr.head_ref.clone(),
            base_ref: pr.base_ref.clone(),
            base_sha: "base123".to_owned(),
            author: "egregore-servitor[bot]".to_owned(),
            origin: *lock(&self.origin),
            labels: pr.labels.clone(),
            auto_merge_enabled: *lock(&self.auto_merge) != AutoMerge::Off,
        })
    }
    fn pull_request_size(&self, _: u64) -> Result<Option<LinesChanged>> {
        *lock(&self.size_reads) += 1;
        lock(&self.size).clone().map_err(Error::Forge)
    }
    fn find_open_pr_for_commit(&self, _: &str) -> Result<Option<u64>> {
        unused()
    }
    fn dispatch_review_triage(&self, _: u64, _: &str, _: &str) -> Result<()> {
        unused_write(&self.writes, "dispatch_review_triage")
    }
    fn list_pr_reviews(&self, _: u64) -> Result<Vec<PrReview>> {
        Ok(lock(&self.reviews).clone())
    }
    fn list_issue_events(&self, _: u64) -> Result<Vec<IssueEvent>> {
        Ok(lock(&self.label_events).clone())
    }
    fn latest_ci_run(&self, _: &str) -> Result<Option<CiRun>> {
        Ok(Some(CiRun { conclusion: Some("success".to_owned()), created_at: "2026-12-07T00:00:00Z".to_owned() }))
    }
    fn head_pushed_by(&self, sha: &str) -> Result<Option<String>> {
        Ok(self.latest_ci_run(sha)?.map(|run| run.created_at))
    }
    fn default_branch_failure(&self, _: &str) -> Result<Option<String>> {
        Ok(None)
    }
    fn finished_workflow_runs(&self, _: &OpenPullRequest, _: &str) -> Result<Vec<FinishedRun>> {
        match &*lock(&self.runs_down) {
            Some(error) => Err(Error::Forge(error.clone())),
            None => Ok(lock(&self.runs).clone()),
        }
    }
    fn list_failed_triage_runs(&self) -> Result<Vec<FailedTriageRun>> {
        Ok(Vec::new())
    }
    fn first_error_line(&self, _: u64) -> Result<Option<String>> {
        unused()
    }
    fn failed_job_logs(&self, _: u64) -> Result<Vec<JobLog>> {
        Ok(Vec::new())
    }
    fn pull_request_for_branch(&self, branch: &str) -> Result<Option<BranchPullRequest>> {
        if let Some(pr) = lock(&self.open).iter().find(|pr| pr.head_ref == branch) {
            let (number, base_ref) = (pr.number, pr.base_ref.clone());
            return Ok(Some(BranchPullRequest { number, base_ref, state: BranchPullRequestState::Open }));
        }
        Ok(lock(&self.closed).iter().rfind(|pr| pr.head_ref == branch).map(|pr| {
            let state = if pr.merged {
                BranchPullRequestState::Merged { merge_commit_sha: pr.number.to_string() }
            } else {
                BranchPullRequestState::Closed
            };
            BranchPullRequest { number: pr.number, base_ref: pr.base_ref.clone(), state }
        }))
    }
    fn default_branch(&self) -> Result<String> {
        Ok("main".to_owned())
    }
    fn branch_head_sha(&self, _: &str) -> Result<String> {
        Ok("abc1234".to_owned())
    }
    fn contains_commit(&self, _: &str, _: &str) -> Result<bool> {
        Ok(true)
    }
    fn merge_pull_request(&self, _: u64, _: &str, _: MergeMethod) -> Result<HeadGuarded> {
        unused_write(&self.writes, "merge_pull_request")
    }
    fn approve_pull_request(&self, _: u64, _: &str) -> Result<HeadGuarded> {
        unused_write(&self.writes, "approve_pull_request")
    }
    fn update_pull_request_branch(&self, _: u64, _: &str) -> Result<HeadGuarded> {
        unused_write(&self.writes, "update_pull_request_branch")
    }
    fn change_pull_request_base(&self, _: u64, _: &str) -> Result<()> {
        unused_write(&self.writes, "change_pull_request_base")
    }
    fn list_open_pull_requests(&self) -> Result<Vec<OpenPullRequest>> {
        match &*lock(&self.down) {
            Some(error) => Err(Error::Forge(error.clone())),
            None => Ok(lock(&self.open).clone()),
        }
    }
    fn list_comments_since(&self, _: u64, _: &WatchedTargets) -> Result<Vec<ForgeComment>> {
        Ok(lock(&self.feedback).clone())
    }
    fn list_closed_pull_requests(&self, since: u64) -> Result<Vec<ClosedPullRequest>> {
        if let Some(error) = &*lock(&self.closed_down) {
            return Err(Error::Forge(error.clone()));
        }
        Ok(lock(&self.closed).iter().filter(|pr| pr.closed_at_epoch_secs >= since).cloned().collect())
    }
    fn commit_status(&self, sha: &str, context: &str) -> Result<Option<CommitStatus>> {
        let open = lock(&self.open);
        let verdict = open.iter().find(|pr| pr.head_sha == sha).and_then(|pr| pr.review_triage.clone());
        let posted_at = lock(&self.triage_posted_at).filter(|_| context == REVIEW_TRIAGE);
        Ok(verdict.zip(posted_at).map(|(verdict, created_at_epoch_secs)| CommitStatus {
            verdict,
            target_url: "https://ci.example/triage".to_owned(),
            created_at_epoch_secs,
        }))
    }
    fn create_pull_request(&self, _: &PullRequestDraft) -> Result<CreatedPullRequest> {
        unused_write(&self.writes, "create_pull_request")
    }
    fn create_commit_status(&self, request: &CommitStatusRequest) -> Result<()> {
        wrote(&self.writes, "create_commit_status");
        let login = lock(&self.status_poster).clone().map_err(Error::Forge)?;
        for pr in lock(&self.open).iter_mut().filter(|pr| pr.head_sha == request.sha) {
            pr.review_triage = Some(StatusVerdict {
                state: request.state.as_str().to_owned(),
                description: request.description.clone(),
                source: StatusSource::Forge(Some(login.clone())),
            });
        }
        Ok(())
    }
    fn branch_rulesets(&self, _: &str) -> Result<Vec<BranchRuleset>> {
        unused()
    }
    fn add_merge_rule(&self, _: u64, _: &RequiredCheck) -> Result<()> {
        unused_write(&self.writes, "add_merge_rule")
    }
    fn create_merge_rule(&self, _: &str, _: &str, _: &RequiredCheck) -> Result<String> {
        unused_write(&self.writes, "create_merge_rule")
    }
    fn environment_secret_names(&self, _: &str) -> Result<Option<Vec<String>>> {
        unused()
    }
    fn disable_auto_merge(&self, _: &str) -> Result<()> {
        wrote(&self.writes, "disable_auto_merge");
        let mut auto_merge = lock(&self.auto_merge);
        match *auto_merge {
            AutoMerge::Stuck => Err(Error::Forge("502 Bad Gateway".to_owned())),
            AutoMerge::On | AutoMerge::Off => {
                *auto_merge = AutoMerge::Off;
                Ok(())
            }
        }
    }
    fn list_labels(&self) -> Result<Vec<RemoteLabel>> {
        unused()
    }
    fn create_label(&self, _: LabelSpec) -> Result<()> {
        unused_write(&self.writes, "create_label")
    }
    fn update_label(&self, _: LabelSpec) -> Result<()> {
        unused_write(&self.writes, "update_label")
    }
}

/// The terminals agents run in, what was launched into them, and what was sent to them.
#[derive(Default)]
pub(crate) struct Herdr {
    terminals: Mutex<Vec<TerminalInfo>>,
    prompts: Mutex<Vec<String>>,
    sent: Mutex<Vec<(String, String)>>,
    listings: Mutex<usize>,
    /// The terminal address that takes no message, while set.
    refusing: Mutex<Option<String>>,
    /// The error every listing of terminals answers with, while set.
    down: Mutex<Option<String>>,
    named: Mutex<usize>,
    /// The address and finish time of each agent closed with [`Herdr::finish`].
    finished: Mutex<Vec<(String, u64)>>,
    /// The issue each agent was launched for, oldest first.
    issues: Mutex<Vec<Option<String>>>,
    launches: Mutex<Vec<AgentLaunchSpec>>,
    /// The last message of every session, while set.
    last_message: Mutex<Option<String>>,
    /// Why no session can be resumed, while set.
    resume_failure: Mutex<Option<(NotResumedCause, String)>>,
    /// Why every launch is refused, if it is.
    launch_refusal: Mutex<Option<String>>,
    /// The harnesses on which no new agent starts in time.
    hanging: Mutex<BTreeSet<String>>,
    journal: Journal,
}

impl Herdr {
    /// Returns the name of the agent that carries out `stage`.
    pub(crate) fn agent(&self, stage: &str) -> Option<String> {
        let terminals = lock(&self.terminals);
        terminals.iter().find(|t| t.labels.get(STAGE_LABEL).is_some_and(|label| label == stage))?.name.clone()
    }

    /// Puts the terminal of the agent named `agent` in `state`.
    pub(crate) fn turn(&self, agent: &str, state: &str) {
        for terminal in lock(&self.terminals).iter_mut().filter(|t| t.name.as_deref() == Some(agent)) {
            terminal.status_state = state.to_owned();
        }
    }

    /// Rests the agent named `agent` since `rested_at` at a usage limit that shows `resets_at`.
    pub(crate) fn rest_at_limit(&self, agent: &str, rested_at: u64, resets_at: Option<u64>) {
        for terminal in lock(&self.terminals).iter_mut().filter(|t| t.name.as_deref() == Some(agent)) {
            terminal.status_state = "idle".to_owned();
            terminal.activity.status_since_epoch_secs = Some(rested_at);
            terminal.activity.usage_limit = Some(UsageLimit { notice: "Usage limit reached".to_owned(), resets_at });
        }
    }

    /// Returns the fingerprint of the work the agent named `agent` carries.
    pub(crate) fn fingerprint(&self, agent: &str) -> Option<Fingerprint> {
        let terminals = lock(&self.terminals);
        let terminal = terminals.iter().find(|t| t.name.as_deref() == Some(agent))?;
        Fingerprint::parse(terminal.labels.get(FINGERPRINT_LABEL)?)
    }

    /// Opens a working agent on harness `claude` that the daemon launched for no issue, so it only holds a slot.
    pub(crate) fn seed_bystander(&self) {
        let labels = BTreeMap::from([(HARNESS_LABEL.to_owned(), "claude".to_owned())]);
        drop(self.open("bystander", Path::new("/"), "", labels));
    }

    /// Opens a working agent named `name` that carries `fingerprint` in `repo`.
    pub(crate) fn seed_carrier(&self, name: &str, repo: &RepoId, fingerprint: &Fingerprint) {
        let labels = [
            (HARNESS_LABEL, "claude".to_owned()),
            (REPO_LABEL, repo.to_string()),
            (FINGERPRINT_LABEL, fingerprint.to_string()),
        ];
        let labels = labels.map(|(label, value)| (label.to_owned(), value)).into();
        drop(self.open(name, Path::new("/"), "", labels));
    }

    /// Refuses each message to the agent named `agent`, or takes every message again for `None`.
    pub(crate) fn refuse_sends_to(&self, agent: Option<&str>) {
        *lock(&self.refusing) = agent.map(|name| format!("t-{name}"));
    }

    pub(crate) fn seed_aeon(&self) {
        drop(self.open("aeon", Path::new("/"), "", BTreeMap::new()));
    }

    /// Opens a second terminal, named `name`, on the work of the agent named `agent`.
    pub(crate) fn double(&self, agent: &str, name: &str) {
        let mut terminals = lock(&self.terminals);
        let doubled = terminals.iter().find(|terminal| terminal.name.as_deref() == Some(agent)).map(|terminal| {
            TerminalInfo { address: format!("t-{name}"), name: Some(name.to_owned()), ..terminal.clone() }
        });
        terminals.extend(doubled);
    }

    pub(crate) fn close(&self, agent: &str) {
        lock(&self.terminals).retain(|terminal| terminal.name.as_deref() != Some(agent));
    }

    /// Closes the terminal of the agent named `agent`, whose process finished at `at`.
    pub(crate) fn finish(&self, agent: &str, at: u64) {
        lock(&self.finished).push((format!("t-{agent}"), at));
        self.close(agent);
    }

    /// Returns the issue each agent was launched for, oldest first.
    pub(crate) fn launched_issues(&self) -> Vec<Option<String>> {
        lock(&self.issues).clone()
    }

    /// Returns every launch asked for, refused ones included, oldest first.
    pub(crate) fn launches(&self) -> Vec<AgentLaunchSpec> {
        lock(&self.launches).clone()
    }

    /// Ends the transcript of every session with `message`.
    pub(crate) fn say_last(&self, message: &str) {
        *lock(&self.last_message) = Some(message.to_owned());
    }

    /// Refuses every new session at a usage limit, because of `reason`, and leaves the terminal that shows it.
    pub(crate) fn refuse_launches(&self, reason: &str) {
        *lock(&self.launch_refusal) = Some(reason.to_owned());
    }

    /// Starts no new agent in time on `harnesses`, and starts them again on every other harness.
    pub(crate) fn hang_at_start(&self, harnesses: &[&str]) {
        *lock(&self.hanging) = harnesses.iter().map(|&harness| harness.to_owned()).collect();
    }

    /// Refuses to resume any session, because of `cause` and with `reason` as its text.
    pub(crate) fn refuse_resumes(&self, cause: NotResumedCause, reason: &str) {
        *lock(&self.resume_failure) = Some((cause, reason.to_owned()));
    }

    /// Resumes sessions again after [`Self::refuse_resumes`].
    pub(crate) fn accept_resumes(&self) {
        *lock(&self.resume_failure) = None;
    }

    /// Returns the prompts agents were launched with, oldest first.
    pub(crate) fn prompts(&self) -> Vec<String> {
        lock(&self.prompts).clone()
    }

    /// Returns and forgets what was sent to the agent named `agent`.
    pub(crate) fn take_sent(&self, agent: &str) -> Vec<String> {
        let address = format!("t-{agent}");
        let (heard, rest) = std::mem::take(&mut *lock(&self.sent)).into_iter().partition(|(to, _)| *to == address);
        *lock(&self.sent) = rest;
        let heard: Vec<(String, String)> = heard;
        heard.into_iter().map(|(_, text)| text).collect()
    }

    pub(crate) fn fail_with(&self, error: &str) {
        *lock(&self.down) = Some(error.to_owned());
    }

    /// Returns how many times the terminals were listed.
    pub(crate) fn listings(&self) -> usize {
        *lock(&self.listings)
    }

    /// Returns how many passes asked for the tabs to be named.
    pub(crate) fn namings(&self) -> usize {
        *lock(&self.named)
    }

    fn open(&self, name: &str, cwd: &Path, prompt: &str, labels: BTreeMap<String, String>) -> LaunchOutcome {
        let address = format!("t-{name}");
        lock(&self.prompts).push(prompt.to_owned());
        lock(&self.terminals).push(TerminalInfo {
            address: address.clone(),
            name: Some(name.to_owned()),
            cwd: cwd.to_path_buf(),
            status_state: "working".to_owned(),
            labels,
            activity: TerminalActivity::default(),
        });
        LaunchOutcome::Launched { terminal_address: address, tab: TabNaming::Named }
    }
}

impl HarnessLauncher for Herdr {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        *lock(&self.listings) += 1;
        match &*lock(&self.down) {
            Some(error) => Err(Error::Config(error.clone())),
            None => Ok(lock(&self.terminals).clone()),
        }
    }
    fn launch(&self, spec: &AgentLaunchSpec) -> Result<LaunchOutcome> {
        lock(&self.journal).push(format!("launch {}", spec.work.kind));
        lock(&self.issues).push(spec.issue.clone());
        lock(&self.launches).push(spec.clone());
        if let Some((cause, reason)) = lock(&self.resume_failure).clone().filter(|_| spec.resume.is_some()) {
            return Ok(LaunchOutcome::NotResumed { reason, cause });
        }
        if lock(&self.hanging).contains(&spec.harness) {
            return Ok(LaunchOutcome::NotStarted { reason: "did not enter `working`".to_owned() });
        }
        let labels = [
            (HARNESS_LABEL, spec.harness.clone()),
            (REPO_LABEL, spec.repo.to_string()),
            (STAGE_LABEL, spec.work.kind.clone()),
        ];
        let fingerprint = spec.fingerprint.as_ref().map(|fingerprint| (FINGERPRINT_LABEL, fingerprint.to_string()));
        let labels = labels.into_iter().chain(fingerprint).map(|(label, value)| (label.to_owned(), value));
        let opened =
            self.open(&spec.name, &spec.worktree, &spec.prompt, labels.chain(spec.work.labels.clone()).collect());
        Ok(match lock(&self.launch_refusal).clone() {
            Some(reason) => LaunchOutcome::RateLimited { reason },
            None => opened,
        })
    }
    fn launch_aeon(&self, spec: &AeonLaunchSpec) -> Result<LaunchOutcome> {
        lock(&self.journal).push("launch aeon".to_owned());
        Ok(self.open(&spec.name, &spec.cwd, &spec.prompt, BTreeMap::new()))
    }
    fn send(&self, address: &str, text: &str) -> Result<()> {
        if lock(&self.refusing).as_deref() == Some(address) {
            return Err(Error::Config("the terminal takes no input".to_owned()));
        }
        lock(&self.journal).push(format!("send {address}"));
        lock(&self.sent).push((address.to_owned(), text.to_owned()));
        Ok(())
    }
    fn kill_and_remove(&self, address: &str) -> Result<()> {
        lock(&self.journal).push(format!("close {address}"));
        lock(&self.terminals).retain(|terminal| terminal.address != address);
        Ok(())
    }
    fn finished_at(&self, address: &str) -> Result<Option<u64>> {
        Ok(lock(&self.finished).iter().find(|(terminal, _)| terminal == address).map(|(_, at)| *at))
    }
    fn last_message(&self, _: &AgentSession) -> Result<Option<String>> {
        Ok(lock(&self.last_message).clone())
    }

    fn name_pending_tabs(&self, _: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
        *lock(&self.named) += 1;
        Ok(Vec::new())
    }
}

/// What was done to terminals and worktrees, in order.
type Journal = Arc<Mutex<Vec<String>>>;

/// Opens every worktree without touching the disk.
#[derive(Default)]
pub(crate) struct Worktrees {
    journal: Journal,
    checkouts: Mutex<Vec<Checkout>>,
    /// What the next calls to bring guarded files answer, oldest first. With none left, nothing is brought.
    guarded: Mutex<VecDeque<Result<GuardedFiles>>>,
    /// The worktrees that hold uncommitted changes.
    dirty: Mutex<BTreeSet<PathBuf>>,
    /// Why the shared target directory cannot be created.
    shared_target_error: Mutex<Option<String>>,
}

impl Worktrees {
    /// Fails each later call for the shared target directory with `error`.
    pub(crate) fn fail_shared_target_with(&self, error: &str) {
        *lock(&self.shared_target_error) = Some(error.to_owned());
    }

    /// Lists `checkout` among the repository's checkouts from now on.
    pub(crate) fn hold(&self, checkout: Checkout) {
        lock(&self.checkouts).push(checkout);
    }

    /// Leaves uncommitted changes in the worktree at `path`.
    pub(crate) fn soil(&self, path: &Path) {
        lock(&self.dirty).insert(path.to_path_buf());
    }

    /// Returns the path of every checkout.
    pub(crate) fn paths(&self) -> Vec<PathBuf> {
        lock(&self.checkouts).iter().map(|checkout| checkout.path.clone()).collect()
    }

    /// Answers one later call to bring guarded files with `answer`.
    pub(crate) fn answer_guarded(&self, answer: Result<GuardedFiles>) {
        lock(&self.guarded).push_back(answer);
    }

    /// Returns and forgets the journal.
    pub(crate) fn take_journal(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.journal))
    }
}

impl WorktreeManager for Worktrees {
    fn list_managed(&self, _: &Path) -> Result<Vec<Checkout>> {
        Ok(lock(&self.checkouts).iter().filter(|checkout| !checkout.path.starts_with("/archons")).cloned().collect())
    }
    fn list_checkouts(&self, _: &Path) -> Result<Vec<Checkout>> {
        Ok(lock(&self.checkouts).clone())
    }
    fn open_or_reuse(&self, _: &Path, _: &str, slug: &str, _: &str) -> Result<PathBuf> {
        Ok(PathBuf::from("/worktrees").join(slug))
    }
    fn open_for_pull_request(&self, _: &Path, slug: &str, _: &str) -> Result<PathBuf> {
        Ok(PathBuf::from("/worktrees").join(slug))
    }
    fn write_fingerprint(&self, _: &Path, _: &Fingerprint) -> Result<()> {
        Ok(())
    }
    fn read_fingerprint(&self, _: &Path) -> Result<Option<Fingerprint>> {
        Ok(None)
    }
    fn is_dirty(&self, worktree: &Path) -> Result<bool> {
        Ok(lock(&self.dirty).contains(worktree))
    }
    fn unpushed_commits(&self, _: &Path) -> Result<Vec<CommitMessage>> {
        Ok(Vec::new())
    }
    fn has_commits_beyond(&self, _: &Path, _: &str) -> Result<bool> {
        Ok(false)
    }
    fn tear_down(&self, _: &Path, _: &[String]) -> Result<()> {
        unused()
    }
    fn remove_worktree(&self, _: &Path, worktree: &Path, _: &str) -> Result<()> {
        lock(&self.checkouts).retain(|checkout| checkout.path != worktree);
        Ok(())
    }
    fn shared_target_dir(&self, repo_path: &Path) -> Result<PathBuf> {
        match lock(&self.shared_target_error).clone() {
            Some(error) => Err(Error::Config(error)),
            None => Ok(repo_path.join("target")),
        }
    }
    fn bring_guarded_files(&self, worktree: &Path, _: &str, tip: &str) -> Result<GuardedFiles> {
        lock(&self.journal).push(format!("bring {tip} into {}", worktree.display()));
        lock(&self.guarded).pop_front().unwrap_or_else(|| Ok(GuardedFiles::Brought(Vec::new())))
    }
    fn copy_commit(&self, _: &Path, commit: &str, default_branch: &str, copy: &Path) -> Result<String> {
        lock(&self.journal).push(format!("copy {commit} to {}", copy.display()));
        Ok(format!("base-on-{default_branch}"))
    }
    fn review_copies_dir(&self) -> Result<PathBuf> {
        Ok(PathBuf::from("/reviews"))
    }
    fn remove_copy(&self, copy: &Path) -> Result<()> {
        lock(&self.journal).push(format!("remove {}", copy.display()));
        Ok(())
    }
}

/// The mailboxes of the machine's archons, which take each event once as the store does.
#[derive(Default)]
pub(crate) struct Archons {
    journal: Journal,
    queued: Mutex<Vec<PullRequestMail>>,
    letters: Mutex<Vec<(String, Letter)>>,
    unfinished: Mutex<BTreeSet<(RepoId, u64)>>,
    occupied: Mutex<BTreeSet<String>>,
}

impl Archons {
    /// Returns every message queued so far, oldest first.
    pub(crate) fn queued(&self) -> Vec<PullRequestMail> {
        lock(&self.queued).clone()
    }

    /// Returns every letter queued so far with the archon it is for, oldest first.
    pub(crate) fn letters(&self) -> Vec<(String, Letter)> {
        lock(&self.letters).clone()
    }

    /// Has every archon complete a turn on all of its mail.
    pub(crate) fn complete_turns(&self) {
        lock(&self.unfinished).clear();
    }

    /// Puts `archon` in a turn.
    pub(crate) fn occupy(&self, archon: &str) {
        lock(&self.occupied).insert(archon.to_owned());
    }

    /// Ends the turn of `archon`.
    pub(crate) fn rest(&self, archon: &str) {
        lock(&self.occupied).remove(archon);
    }
}

impl ArchonMailbox for Archons {
    fn queue(&self, mail: &PullRequestMail, _: u64) -> Result<()> {
        let mut queued = lock(&self.queued);
        if !queued.iter().any(|known| (&known.archon, &known.event) == (&mail.archon, &mail.event)) {
            lock(&self.unfinished).insert((mail.repo.clone(), mail.pr_number));
            queued.push(mail.clone());
        }
        Ok(())
    }
    fn queue_letter(&self, archon: &str, letter: &Letter, _: u64) -> Result<()> {
        lock(&self.letters).push((archon.to_owned(), letter.clone()));
        Ok(())
    }
    fn mailed_pull_requests(&self) -> Result<BTreeSet<(RepoId, u64)>> {
        Ok(lock(&self.unfinished).clone())
    }
    fn activity(&self, archon: &str) -> Result<ArchonActivity> {
        let occupied = lock(&self.occupied).contains(archon);
        Ok(if occupied { ArchonActivity::Occupied } else { ArchonActivity::Resting })
    }
    fn close_terminal(&self, archon: &str) -> Result<ArchonActivity> {
        let activity = self.activity(archon)?;
        if activity == ArchonActivity::Resting {
            lock(&self.journal).push(format!("close {archon}"));
        }
        Ok(activity)
    }
}

/// The swarm state a pass reads back on the next one.
#[derive(Default)]
pub(crate) struct Runtime {
    marks: Mutex<Vec<ActivityMark>>,
    cooldowns: Mutex<Vec<u64>>,
    /// The cooldowns already running when a pass starts.
    cooling: Mutex<Vec<Cooldown>>,
    /// When the operator ended every cooldown, in a moment that a pass can have read the ledger before.
    cooldowns_ended_at: Mutex<Option<u64>>,
    /// What each coming read of the memory limit answers. The last one stays.
    memory_limit: Mutex<VecDeque<Option<u64>>>,
    /// The session each agent reported, by terminal name.
    sessions: Mutex<BTreeMap<String, AgentSession>>,
    /// The models that answered each agent, with the time of the newest request to each, by terminal name.
    models: Mutex<BTreeMap<String, BTreeMap<String, u64>>>,
    down: Mutex<Option<String>>,
}

impl Runtime {
    /// Reports that the agent named `agent` runs in `session`.
    pub(crate) fn report_session(&self, agent: &str, session: &AgentSession) {
        lock(&self.sessions).insert(agent.to_owned(), session.clone());
    }

    /// Writes to the transcript of the agent named `agent` that `model` answered it at `at`.
    pub(crate) fn answer_with(&self, model: &str, agent: &str, at: u64) {
        lock(&self.models).entry(agent.to_owned()).or_default().insert(model.to_owned(), at);
    }

    /// Fails every pass with `error` once it has listed the terminals, until given `None`.
    pub(crate) fn fail_with(&self, error: Option<&str>) {
        *lock(&self.down) = error.map(str::to_owned);
    }

    /// Returns the end of each harness cooldown a pass set, oldest first.
    pub(crate) fn cooldowns(&self) -> Vec<u64> {
        lock(&self.cooldowns).clone()
    }

    /// Cools `harness` down until `until`.
    pub(crate) fn cool(&self, harness: &str, until: u64) {
        lock(&self.cooling).push(Cooldown { harness: harness.to_owned(), model: None, until });
    }

    /// Refuses the cooldowns of limits that showed at or before `at`.
    pub(crate) fn end_cooldowns_at(&self, at: u64) {
        *lock(&self.cooldowns_ended_at) = Some(at);
    }

    /// Answers the coming reads of the memory limit with `readings`, and every read after them with the last one.
    pub(crate) fn read_memory_limit(&self, readings: impl IntoIterator<Item = Option<u64>>) {
        *lock(&self.memory_limit) = readings.into_iter().collect();
    }

    /// Returns since when the agent named `agent` counts as doing the same thing.
    pub(crate) fn unchanged_since(&self, agent: &str) -> Option<u64> {
        let address = format!("t-{agent}");
        lock(&self.marks).iter().find(|mark| mark.terminal == address).map(|mark| mark.since)
    }
}

impl SwarmRuntimeState for Runtime {
    fn load_agent_activity(&self) -> Result<Vec<ActivityMark>> {
        Ok(lock(&self.marks).clone())
    }
    fn save_agent_activity(&self, marks: &[ActivityMark]) -> Result<()> {
        *lock(&self.marks) = marks.to_vec();
        Ok(())
    }
    fn agent_readings(&self) -> Result<AgentReadings> {
        let (sessions, models) = (lock(&self.sessions).clone(), lock(&self.models).clone());
        Ok(AgentReadings { sessions, models, ..AgentReadings::default() })
    }
    fn replace_held_messages(&self, _: &RepoId, _: &[HeldMessage], _: u64) -> Result<()> {
        lock(&self.down).clone().map_or(Ok(()), |error| Err(Error::Config(error)))
    }
    fn held_messages(&self, _: &RepoId) -> Result<Vec<(HeldMessage, u64)>> {
        Ok(Vec::new())
    }
    fn is_harness_in_cooldown(&self, _: &str, _: u64) -> Result<bool> {
        Ok(false)
    }
    fn set_harness_cooldown(&self, _: &str, ends_at: u64) -> Result<()> {
        lock(&self.cooldowns).push(ends_at);
        Ok(())
    }
    fn is_model_in_cooldown(&self, _: &str, _: &str, _: u64) -> Result<bool> {
        Ok(false)
    }
    fn set_model_cooldown(&self, _: &str, _: &str, _: u64) -> Result<()> {
        unused()
    }
    fn cooldowns(&self, now: u64) -> Result<Vec<Cooldown>> {
        Ok(lock(&self.cooling).iter().filter(|cooldown| cooldown.until > now).cloned().collect())
    }
    fn end_cooldowns(&self, _: &str, _: u64) -> Result<Vec<Cooldown>> {
        unused()
    }
    fn set_cooldown_unless_ended(&self, cooldown: &Cooldown, limited_at: u64) -> Result<bool> {
        if lock(&self.cooldowns_ended_at).is_some_and(|ended_at| limited_at <= ended_at) {
            return Ok(false);
        }
        self.set_harness_cooldown(&cooldown.harness, cooldown.until)?;
        Ok(true)
    }
    fn set_aeon_limit(&self, _: &str, _: Option<&str>, _: u64) -> Result<()> {
        unused()
    }
    fn launch_stop(&self, _: u64) -> Result<Option<u64>> {
        Ok(None)
    }
    fn set_launch_stop(&self, _: Option<u64>) -> Result<()> {
        Ok(())
    }
    fn memory_limit_since(&self) -> Result<Option<u64>> {
        let mut readings = lock(&self.memory_limit);
        Ok(if readings.len() > 1 { readings.pop_front() } else { readings.front().copied() }.flatten())
    }
}

/// The lines the daemon log printed.
#[derive(Default)]
pub(crate) struct Lines {
    printed: RefCell<Vec<String>>,
    /// The error every write answers with, while set.
    down: RefCell<Option<String>>,
}

impl Lines {
    pub(crate) fn fail_with(&self, error: &str) {
        *self.down.borrow_mut() = Some(error.to_owned());
    }

    /// Returns the lines that contain `text`.
    pub(crate) fn with(&self, text: &str) -> Vec<String> {
        self.printed.borrow().iter().filter(|line| line.contains(text)).cloned().collect()
    }
}

impl DaemonLog for Lines {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        if let Some(error) = &*self.down.borrow() {
            return Err(Error::Config(error.clone()));
        }
        self.printed.borrow_mut().push(event.notice(&|at| at.to_string()).line);
        Ok(())
    }
    fn local_time(&self, epoch_secs: u64) -> String {
        epoch_secs.to_string()
    }
}

/// Holds sleep off while told to, keeping what it was last told to keep awake.
#[derive(Default)]
pub(crate) struct Inhibitor(Option<KeepAwake>);

impl SleepInhibitor for Inhibitor {
    fn acquire(&mut self, keep_awake: KeepAwake, _: &str) -> Result<()> {
        self.0 = Some(keep_awake);
        Ok(())
    }
    fn release(&mut self) -> Result<()> {
        self.0 = None;
        Ok(())
    }
    fn is_active(&self) -> bool {
        self.0.is_some()
    }
}

/// Returns the lines of `egregore status` below the heading of `repo`.
pub(crate) fn project_lines<'l>(lines: &'l [String], repo: &str) -> impl Iterator<Item = &'l String> {
    let heading = format!("{repo} (");
    let below = lines.iter().skip_while(move |line| !line.starts_with(&heading)).skip(1);
    below.take_while(|line| line.starts_with(' '))
}

/// Opens a factory whose daemon holds `manifest` and whose agent on #42 has opened pull request 7 with passing CI, and
/// returns the agent's name.
pub(crate) fn open_for_review_under(manifest: &str) -> TestResult<(Factory, String)> {
    let factory = Factory::new("", manifest)?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
    let fingerprint = factory.herdr.fingerprint(&agent).ok_or("no fingerprint")?;
    factory.app.open_pull_request(7, 42);
    factory.app.mark_all(&fingerprint.marker());
    factory.app.forge.finish_ci(&HeadCi::Passed);
    Ok((factory, agent))
}

/// Runs `act` at each event for which `is_due`, as the operator may choose at any time.
pub(crate) struct ActsOnceDue<'a> {
    pub(crate) is_due: &'a dyn Fn(&DaemonEvent<'_>) -> bool,
    pub(crate) act: &'a dyn Fn(),
}

impl DaemonLog for ActsOnceDue<'_> {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        if (self.is_due)(event) {
            (self.act)();
        }
        Ok(())
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        epoch_secs.to_string()
    }
}

//! The work the daemon last read, which `WorkViewer` serves to clients.

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};

use egregore_contracts::graph::{GraphNode, NodeMembership};
use egregore_contracts::work::{
    MentionKind, MentionName, Step, WorkAgent, WorkCondition, WorkForOperator, WorkIssue, WorkPullRequest,
};
use egregore_factory_graph::GraphRegistry;
use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::daemon::QueuedIssue;
use egregore_factory_rules::daemon::mentions::{MentionedWork, mentionable_work};
use egregore_factory_rules::daemon::work_state::{UnchosenState, WorkState, WorkStates, issue_of_agent};
use egregore_factory_rules::daemon::world::{HARNESS_LABEL, MODEL_LABEL, ProjectWorld, STAGE_LABEL, WorldView};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::issue_control::{AgentPresence, IssueStanding};
use egregore_factory_rules::labels::Priority;
use egregore_factory_rules::ports::{
    ChosenIssues, DaemonPollingState, IssueId, PullRequestChange, PullRequestChanges, RepoId, TerminalInfo,
};

use crate::daemon::{ProjectHandle, is_read_in_full};
pub use crate::operator_work::HeldForOperator;
use crate::operator_work::{OperatorWork, OperatorWorkSource, VerdictSource};

/// The last published work of each polled project. The pass thread writes it and the RPC thread reads it, and every
/// clone shares it.
#[derive(Debug, Clone, Default)]
pub struct WorkRegistry {
    /// `None` until the first publication.
    published: Arc<RwLock<Option<Published>>>,
}

type Published = BTreeMap<RepoId, PublishedProject>;

/// What one project last published.
#[derive(Debug, Clone)]
struct PublishedProject {
    tracker: TrackerKind,
    /// When the pass that read the project began (Unix epoch seconds).
    read_at: u64,
    issues: Vec<PublishedIssue>,
    for_operator: OperatorWork,
    /// The names of the agents that work on a pull request of no issue.
    pull_request_agents: Vec<MentionName>,
}

/// What the operator did since a pass read one project.
#[derive(Clone, Copy)]
struct NewerChanges<'a> {
    repo: &'a RepoId,
    read_at: u64,
    changes: &'a PullRequestChanges,
}

impl<'a> NewerChanges<'a> {
    fn of(self, pull_request: u64) -> Option<&'a PullRequestChange> {
        self.changes.get(&(self.repo.clone(), pull_request)).filter(|change| change.is_newer_than(self.read_at))
    }
}

impl PublishedProject {
    fn unread(tracker: TrackerKind) -> Self {
        Self {
            tracker,
            read_at: 0,
            issues: Vec::new(),
            for_operator: OperatorWork::default(),
            pull_request_agents: Vec::new(),
        }
    }
}

/// What the state of an issue depends on beside what the daemon last read of the forge. A change of it therefore shows at
/// the next read, without a pass.
#[derive(Debug, Clone, Copy)]
pub struct Reading<'a> {
    pub polling: DaemonPollingState,
    pub chosen: &'a ChosenIssues,
    pub changes: &'a PullRequestChanges,
    pub now_epoch_secs: u64,
}

/// One issue as the daemon last read it.
#[derive(Debug, Clone)]
struct PublishedIssue {
    issue_id: IssueId,
    /// The issue without its conditions and its actions, which depend on the [`Reading`].
    summary: WorkIssue,
    state: UnchosenState,
    pull_request: Option<WorkPullRequest>,
    agents: Vec<WorkAgent>,
    /// The name that reaches the agent on the issue, while one works on it.
    mention: Option<MentionName>,
    rank: Rank,
}

/// Where an issue sorts: listed issues first, by [`QueuedIssue::dispatch_order`].
type Rank = (Listing, Priority, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Listing {
    Listed,
    Unlisted,
}

impl PublishedIssue {
    /// Returns the issue under `reading`, or `None` when the operator removed it from the queue.
    fn issue(&self, repo: &RepoId, read_at: u64, reading: &Reading<'_>) -> Option<WorkIssue> {
        let chosen = reading.chosen.get(&(repo.clone(), self.issue_id.clone()));
        let newer = NewerChanges { repo, read_at, changes: reading.changes };
        let change = self.state.pull_request.as_ref().and_then(|head| newer.of(head.number));
        let state = self.state.under(chosen, change, reading.now_epoch_secs)?;
        let standing = IssueStanding { step: Some(state.step), agent: self.agent_presence(), chosen };
        Some(WorkIssue {
            step: state.step,
            conditions: conditions(&state, reading.polling),
            actions: standing.allowed_actions(),
            ..self.summary.clone()
        })
    }

    fn agent_presence(&self) -> AgentPresence {
        if self.agents.is_empty() { AgentPresence::Absent } else { AgentPresence::Live }
    }
}

/// An issue of a published project, whatever the operator chose about it since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocatedIssue {
    pub repo: RepoId,
    pub issue_id: IssueId,
    /// The step the daemon last read it at, or `None` for an issue that is neither in the queue nor in progress.
    pub step: Option<Step>,
    pub agent: AgentPresence,
}

/// One published issue, and where to read the rest about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundWork {
    pub repo: RepoId,
    pub issue_id: IssueId,
    pub issue: WorkIssue,
    pub pull_request: Option<WorkPullRequest>,
    pub agents: Vec<WorkAgent>,
}

impl WorkRegistry {
    /// Creates a registry that nothing has been published to.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns every published issue under `reading`, in dispatch order, or `None` before the first publication. Leaves
    /// out a queued issue that the operator removed.
    #[must_use]
    pub fn issues(&self, reading: &Reading<'_>) -> Option<Vec<WorkIssue>> {
        self.read(|published| {
            let issues = in_dispatch_order(published).into_iter();
            issues.filter_map(|(repo, issue)| issue.issue(repo, published.get(repo)?.read_at, reading)).collect()
        })
    }

    /// Returns where the issue with `id` stands, `Some(None)` when `id` names no issue of a published project, and `None`
    /// before the first publication. The issue may be one that the daemon has never read.
    #[must_use]
    pub fn locate(&self, id: &str) -> Option<Option<LocatedIssue>> {
        self.read(|published| {
            if let Some((repo, found)) = find_published(published, id) {
                return Some(LocatedIssue {
                    repo: repo.clone(),
                    issue_id: found.issue_id.clone(),
                    step: Some(found.state.step),
                    agent: found.agent_presence(),
                });
            }
            let named =
                published.iter().find_map(|(repo, project)| Some((repo, issue_named(id, repo, project.tracker)?)));
            named.map(|(repo, issue_id)| LocatedIssue {
                repo: repo.clone(),
                issue_id,
                step: None,
                agent: AgentPresence::Absent,
            })
        })
    }

    /// Returns the tracker of each published project, or `None` before the first publication.
    #[must_use]
    pub fn trackers(&self) -> Option<BTreeMap<RepoId, TrackerKind>> {
        self.read(|published| published.iter().map(|(repo, project)| (repo.clone(), project.tracker)).collect())
    }

    /// Returns the agents that the daemon last saw on `issue`.
    #[must_use]
    pub fn agents_on(&self, repo: &RepoId, issue: &IssueId) -> Vec<WorkAgent> {
        let agents = self.read(|published| {
            let mut issues = published.get(repo)?.issues.iter();
            Some(issues.find(|published| published.issue_id == *issue)?.agents.clone())
        });
        agents.flatten().unwrap_or_default()
    }

    /// Returns the name of each agent that a mention reaches: those on issues in dispatch order, then those on pull
    /// requests of no issue. Returns none before the first publication.
    #[must_use]
    pub fn mentionable_agents(&self) -> Vec<MentionName> {
        let names = self.read(|published| {
            let on_issues = in_dispatch_order(published).into_iter().filter_map(|(_, issue)| issue.mention.clone());
            let on_pull_requests = published.values().flat_map(|project| project.pull_request_agents.iter().cloned());
            on_issues.chain(on_pull_requests).collect()
        });
        names.unwrap_or_default()
    }

    /// Returns the issue published under `id` as `reading` shows it, `Some(None)` when none is, and `None` before the first
    /// publication.
    #[must_use]
    pub fn find(&self, id: &str, reading: &Reading<'_>) -> Option<Option<FoundWork>> {
        self.read(|published| {
            let (repo, found) = find_published(published, id)?;
            Some(FoundWork {
                repo: repo.clone(),
                issue_id: found.issue_id.clone(),
                issue: found.issue(repo, published.get(repo)?.read_at, reading)?,
                pull_request: found.pull_request.clone(),
                agents: found.agents.clone(),
            })
        })
    }

    /// Returns what waits for the operator, held pull requests before issues and each by project and number, or `None`
    /// before the first publication. Leaves out a pull request that `changes` took from the operator since. The
    /// operator's reactions are not in it.
    #[must_use]
    pub fn for_operator(&self, changes: &PullRequestChanges) -> Option<Vec<WorkForOperator>> {
        self.read(|published| {
            let still_held = published.iter().flat_map(|(repo, project)| {
                let newer = NewerChanges { repo, read_at: project.read_at, changes };
                let is_held = move |held: &&HeldForOperator| {
                    let change = newer.of(held.shown.number);
                    change.is_none_or(|change| change.pull_request.head_sha != held.shown.head_sha)
                };
                project.for_operator.pull_requests.iter().filter(is_held).map(|held| &held.work)
            });
            still_held.chain(published.values().flat_map(|project| &project.for_operator.issues)).cloned().collect()
        })
    }

    /// Returns the held pull request that [`WorkRegistry::for_operator`] lists under `id`, whatever the operator did to it
    /// since. `Some(None)` when no pull request with this ID is held, and `None` before the first publication.
    #[must_use]
    pub fn held_pull_request(&self, id: &str) -> Option<Option<HeldForOperator>> {
        self.read(|published| {
            let mut held = published.values().flat_map(|project| &project.for_operator.pull_requests);
            held.find(|held| held.work.id == id).cloned()
        })
    }

    fn read<T>(&self, read: impl FnOnce(&Published) -> T) -> Option<T> {
        // Each publication replaces the whole value, so a writer that panicked left a readable one.
        self.published.read().unwrap_or_else(PoisonError::into_inner).as_ref().map(read)
    }

    /// Publishes the work `view` shows of `projects`, taking titles and links from `graphs`.
    ///
    /// A project that `view` could not read in full keeps what it last published, since a missing read can show an
    /// issue at the wrong step. A project not in `projects` is dropped.
    ///
    /// # Errors
    ///
    /// Returns an error, and publishes nothing, when the ledger of `verdicts` cannot be read or its log cannot be written.
    pub fn publish(
        &self,
        (view, work): (&WorldView<'_>, &WorkStates),
        projects: &[ProjectHandle<'_>],
        graphs: Option<&GraphRegistry>,
        verdicts: VerdictSource<'_>,
    ) -> Result<()> {
        // Only the pass thread publishes, so what it reads here stays the last publication while it builds the next
        // one. It takes the write lock only to swap that in, so a client never waits for the build.
        let mut previous = self.read(Published::clone).unwrap_or_default();
        let mut agents = agents_by_issue(view);
        let mentionable = mentionable_work(view);
        let mut next = Published::new();
        for handle in projects {
            let tracker = handle.config.tracker.kind;
            let kept = previous.remove(&handle.repo).unwrap_or_else(|| PublishedProject::unread(tracker));
            let Some(project) = view.project(&handle.repo).filter(|project| is_read_in_full(project)) else {
                next.insert(handle.repo.clone(), kept);
                continue;
            };
            let nodes = graphs.and_then(|graphs| graphs.get(&handle.repo.to_string())).map(|graph| graph.nodes);
            let nodes = nodes.as_deref();
            let waiting = OperatorWorkSource {
                view,
                handle,
                project,
                states: &work.chosen,
                nodes,
                agents: &agents,
                verdicts,
                kept: &kept.for_operator,
            };
            let for_operator = waiting.read()?;
            let source = ProjectSource {
                handle,
                project,
                nodes: nodes.unwrap_or_default(),
                kept: &kept.issues,
                mentionable: &mentionable,
            };
            let issues = work
                .unchosen
                .iter()
                .filter(|((repo, _), _)| *repo == handle.repo)
                .map(|(key, state)| source.issue(&key.1, state, agents.remove(key).unwrap_or_default()))
                .collect();
            next.insert(
                handle.repo.clone(),
                PublishedProject {
                    tracker,
                    read_at: view.snapshot.now_epoch_secs,
                    issues,
                    for_operator,
                    pull_request_agents: source.pull_request_agents(),
                },
            );
        }
        *self.published.write().unwrap_or_else(PoisonError::into_inner) = Some(next);
        Ok(())
    }
}

/// What one project's published issues are built from.
struct ProjectSource<'a> {
    handle: &'a ProjectHandle<'a>,
    project: &'a ProjectWorld,
    /// The nodes of the project's dependency graph.
    nodes: &'a [GraphNode],
    /// The project's last publication.
    kept: &'a [PublishedIssue],
    /// The work of every project's agents that a mention reaches.
    mentionable: &'a [MentionedWork],
}

impl ProjectSource<'_> {
    fn issue(&self, issue_id: &IssueId, state: &UnchosenState, agents: Vec<WorkAgent>) -> PublishedIssue {
        let listed = self.project.listed_issue(issue_id);
        let pull_request = state
            .pull_request
            .as_ref()
            .map(|head| WorkPullRequest { number: head.number, url: self.handle.forge.pull_request_url(head.number) });
        let summary = self.summary(issue_id, listed, state.step);
        let work = MentionedWork::Issue(self.handle.repo.clone(), issue_id.clone());
        let title = summary.title.clone().unwrap_or_else(|| summary.issue.clone());
        PublishedIssue {
            issue_id: issue_id.clone(),
            mention: self.mentionable.contains(&work).then(|| agent_name(&work, title)),
            summary,
            state: state.clone(),
            pull_request,
            agents,
            rank: rank(listed),
        }
    }

    fn pull_request_agents(&self) -> Vec<MentionName> {
        let of_project = self.mentionable.iter().filter(|work| *work.repo() == self.handle.repo);
        let named = of_project.filter_map(|work| {
            let MentionedWork::PullRequest(_, number) = work else { return None };
            let open = self.project.open_pull_request(*number);
            Some(agent_name(work, open.map_or_else(|| format!("#{number}"), |pr| pr.title.clone())))
        });
        named.collect()
    }

    /// Returns the issue without its conditions and its actions. A tracker stops listing a merged issue, so its title and
    /// link also come from the graph and from the last publication.
    fn summary(&self, issue_id: &IssueId, listed: Option<&QueuedIssue>, step: Step) -> WorkIssue {
        let repo = &self.handle.repo;
        let key = issue_id.to_string();
        let id = work_id(repo, issue_id);
        let node = self.nodes.iter().find(|node| node.membership == NodeMembership::Inside && node.key == key);
        let kept = self.kept.iter().find(|kept| kept.summary.id == id).map(|kept| &kept.summary);
        let title = listed
            .map(|listed| listed.title.clone())
            .or_else(|| node.map(|node| node.title.clone()))
            .or_else(|| kept.and_then(|kept| kept.title.clone()));
        let url = node.and_then(|node| node.url.clone()).or_else(|| kept.and_then(|kept| kept.url.clone()));
        let priority = listed.and_then(|listed| self.handle.config.labels.priority(listed.priority)).map(str::to_owned);
        WorkIssue {
            id,
            project: repo.to_string(),
            issue: key,
            unique_key: self.handle.config.has_unique_issue_keys(),
            title,
            priority,
            step,
            conditions: Vec::new(),
            actions: Vec::new(),
            url,
            labels: listed.map_or_else(Vec::new, |listed| listed.labels.clone()),
        }
    }
}

fn agent_name(work: &MentionedWork, about: String) -> MentionName {
    MentionName { name: work.name(), kind: MentionKind::Agent, about, project: Some(work.repo().to_string()) }
}

fn published_issues(published: &Published) -> impl Iterator<Item = (&RepoId, &PublishedIssue)> {
    published.iter().flat_map(|(repo, project)| project.issues.iter().map(move |issue| (repo, issue)))
}

fn find_published<'p>(published: &'p Published, id: &str) -> Option<(&'p RepoId, &'p PublishedIssue)> {
    published_issues(published).find(|(_, issue)| issue.summary.id == id)
}

fn in_dispatch_order(published: &Published) -> Vec<(&RepoId, &PublishedIssue)> {
    let mut issues: Vec<_> = published_issues(published).collect();
    issues.sort_by(|(_, a), (_, b)| a.rank.cmp(&b.rank).then_with(|| a.summary.id.cmp(&b.summary.id)));
    issues
}

/// Returns the agents working on each issue.
fn agents_by_issue(view: &WorldView<'_>) -> BTreeMap<(RepoId, IssueId), Vec<WorkAgent>> {
    let mut agents: BTreeMap<_, Vec<WorkAgent>> = BTreeMap::new();
    for terminal in view.active_terminals() {
        if let Some((issue, agent)) = issue_of_agent(view, terminal).zip(work_agent(terminal)) {
            agents.entry(issue).or_default().push(agent);
        }
    }
    agents
}

/// Returns the agent in `terminal`, or `None` for a terminal that runs no harness.
fn work_agent(terminal: &TerminalInfo) -> Option<WorkAgent> {
    let label = |key: &str| terminal.labels.get(key).cloned();
    Some(WorkAgent {
        name: terminal.name_or_address().to_owned(),
        terminal: terminal.address.clone(),
        stage: label(STAGE_LABEL),
        harness: label(HARNESS_LABEL)?,
        model: label(MODEL_LABEL),
    })
}

/// Returns what identifies `issue` among the issues of every project, such as `acme/app#12` or `acme/app/OPS-7`.
#[must_use]
pub fn work_id(repo: &RepoId, issue: &IssueId) -> String {
    match issue.number() {
        Some(_) => format!("{repo}{issue}"),
        None => format!("{repo}/{issue}"),
    }
}

/// Returns what identifies pull request `number` among what waits for the operator, such as `pull_request:acme/app#12`. An
/// issue and a merge request of a GitLab project can share a number.
#[must_use]
pub fn pull_request_work_id(repo: &RepoId, number: u64) -> String {
    format!("pull_request:{repo}#{number}")
}

/// Returns the issue of `repo` that [`work_id`] writes as `id`, or `None` when `id` is not one of that project.
fn issue_named(id: &str, repo: &RepoId, tracker: TrackerKind) -> Option<IssueId> {
    let key = id.strip_prefix(&repo.to_string())?;
    let issue = IssueId::parse_for_tracker(key.trim_start_matches('/'), tracker).ok()?;
    (work_id(repo, &issue) == id).then_some(issue)
}

fn rank(listed: Option<&QueuedIssue>) -> Rank {
    listed.map_or_else(
        || (Listing::Unlisted, Priority::Unset, String::new()),
        |listed| {
            let (priority, created_at) = listed.dispatch_order();
            (Listing::Listed, priority, created_at.to_owned())
        },
    )
}

fn conditions(state: &WorkState, polling: DaemonPollingState) -> Vec<WorkCondition> {
    state
        .conditions_while(polling)
        .iter()
        .map(|condition| WorkCondition {
            name: condition.name().to_owned(),
            reason: condition.to_string(),
            waits_on: condition.waits_on(),
            until: condition.until(),
        })
        .collect()
}

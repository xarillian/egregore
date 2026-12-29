//! The work the daemon last read, which `WorkViewer` serves to clients.

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};

use egregore_contracts::graph::{GraphNode, NodeMembership};
use egregore_contracts::work::{WorkAgent, WorkCondition, WorkIssue, WorkItem, WorkPullRequest};
use egregore_factory_graph::GraphRegistry;
use egregore_factory_rules::daemon::QueuedIssue;
use egregore_factory_rules::daemon::reconciler::forecast_dispatch;
use egregore_factory_rules::daemon::work_state::{WorkState, issue_of_agent, work_states};
use egregore_factory_rules::daemon::world::{HARNESS_LABEL, MODEL_LABEL, ProjectWorld, STAGE_LABEL, WorldView};
use egregore_factory_rules::labels::Priority;
use egregore_factory_rules::ports::{DaemonPollingState, IssueId, RepoId, TerminalInfo};

use crate::daemon::ProjectHandle;

/// The last published work of each polled project. The pass thread writes it and the RPC thread reads it, and every
/// clone shares it.
#[derive(Debug, Clone, Default)]
pub struct WorkRegistry {
    /// `None` until the first publication.
    published: Arc<RwLock<Option<Published>>>,
}

type Published = BTreeMap<RepoId, Vec<PublishedIssue>>;

/// One issue, with the conditions it has in each polling state. A pause or a resume therefore shows at the next read,
/// without reading the forge.
#[derive(Debug, Clone)]
struct PublishedIssue {
    issue_id: IssueId,
    /// The issue without its conditions, which depend on the polling state.
    summary: WorkIssue,
    polling: Vec<WorkCondition>,
    paused: Vec<WorkCondition>,
    pull_request: Option<WorkPullRequest>,
    agents: Vec<WorkAgent>,
    rank: Rank,
}

/// Where an issue sorts: listed issues first, by priority and then creation time, as dispatch takes them.
type Rank = (Listing, Priority, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Listing {
    Listed,
    Unlisted,
}

impl PublishedIssue {
    fn issue(&self, polling: DaemonPollingState) -> WorkIssue {
        let conditions = match polling {
            DaemonPollingState::Polling => &self.polling,
            DaemonPollingState::Paused => &self.paused,
        };
        WorkIssue { conditions: conditions.clone(), ..self.summary.clone() }
    }
}

/// One published issue, and where to read the rest about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundWork {
    pub repo: RepoId,
    pub issue_id: IssueId,
    /// The issue without its spec, questions, and history, which the registry does not hold.
    pub item: WorkItem,
}

impl WorkRegistry {
    /// Creates a registry that nothing has been published to.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns every published issue with the conditions it has while the daemon is in `polling`, in dispatch order, or
    /// `None` before the first publication.
    #[must_use]
    pub fn issues(&self, polling: DaemonPollingState) -> Option<Vec<WorkIssue>> {
        self.read(|published| {
            let mut issues: Vec<&PublishedIssue> = published.values().flatten().collect();
            issues.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.summary.id.cmp(&b.summary.id)));
            issues.into_iter().map(|issue| issue.issue(polling)).collect()
        })
    }

    /// Returns the issue published under `id`, `Some(None)` when none is, and `None` before the first publication.
    #[must_use]
    pub fn find(&self, id: &str, polling: DaemonPollingState) -> Option<Option<FoundWork>> {
        self.read(|published| {
            let mut issues = published.iter().flat_map(|(repo, issues)| issues.iter().map(move |issue| (repo, issue)));
            let (repo, found) = issues.find(|(_, issue)| issue.summary.id == id)?;
            let item = WorkItem {
                issue: found.issue(polling),
                pull_request: found.pull_request.clone(),
                agents: found.agents.clone(),
                spec: None,
                questions: Vec::new(),
                history: Vec::new(),
            };
            Some(FoundWork { repo: repo.clone(), issue_id: found.issue_id.clone(), item })
        })
    }

    fn read<T>(&self, read: impl FnOnce(&Published) -> T) -> Option<T> {
        // Each publication replaces the whole value, so a writer that panicked left a readable one.
        self.published.read().unwrap_or_else(PoisonError::into_inner).as_ref().map(read)
    }

    /// Publishes the work `view` shows of `projects`, taking titles and links from `graphs`.
    ///
    /// A project whose issues or open pull requests `view` could not read keeps what it last published. A project not
    /// in `projects` is dropped.
    pub(crate) fn publish(&self, view: &WorldView<'_>, projects: &[ProjectHandle<'_>], graphs: Option<&GraphRegistry>) {
        let forecast = forecast_dispatch(view);
        let states = |polling| work_states(view, &forecast, polling);
        let (polling, paused) = (states(DaemonPollingState::Polling), states(DaemonPollingState::Paused));
        let mut published = self.published.write().unwrap_or_else(PoisonError::into_inner);
        let mut previous = published.take().unwrap_or_default();
        let next = projects.iter().map(|handle| {
            let kept = previous.remove(&handle.repo).unwrap_or_default();
            let read = view.project(&handle.repo).filter(|project| was_read(project));
            let issues = read.map(|project| {
                let graph = graphs.and_then(|graphs| graphs.get(&handle.repo.to_string()));
                let nodes = graph.map_or_else(Vec::new, |graph| graph.nodes);
                let source = ProjectSource { view, handle, project, nodes, kept: &kept };
                let of_project = polling.iter().filter(|((repo, _), _)| *repo == handle.repo);
                of_project
                    .map(|(key, state)| {
                        let paused = paused.get(key).map_or_else(Vec::new, conditions);
                        source.issue(&key.1, state, paused)
                    })
                    .collect()
            });
            (handle.repo.clone(), issues.unwrap_or(kept))
        });
        *published = Some(next.collect());
    }
}

fn was_read(project: &ProjectWorld) -> bool {
    project.issues.as_ref().is_some() && project.open_prs.as_ref().is_some()
}

/// What one project's published issues are built from.
struct ProjectSource<'a> {
    view: &'a WorldView<'a>,
    handle: &'a ProjectHandle<'a>,
    project: &'a ProjectWorld,
    /// The nodes of the project's dependency graph.
    nodes: Vec<GraphNode>,
    /// The project's last publication.
    kept: &'a [PublishedIssue],
}

impl ProjectSource<'_> {
    fn issue(&self, issue_id: &IssueId, state: &WorkState, paused: Vec<WorkCondition>) -> PublishedIssue {
        let listed = self.project.listed_issue(issue_id);
        let pull_request = state
            .pull_request
            .map(|number| WorkPullRequest { number, url: self.handle.forge.pull_request_url(number) });
        PublishedIssue {
            issue_id: issue_id.clone(),
            summary: self.summary(issue_id, listed, state),
            polling: conditions(state),
            paused,
            pull_request,
            agents: self.agents(issue_id),
            rank: rank(listed),
        }
    }

    /// Returns the issue without its conditions. A tracker stops listing a merged issue, so its title and link also come
    /// from the graph and from the last publication.
    fn summary(&self, issue_id: &IssueId, listed: Option<&QueuedIssue>, state: &WorkState) -> WorkIssue {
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
        let priority = listed.and_then(|listed| listed.priority.name()).map(str::to_owned);
        WorkIssue {
            id,
            project: repo.to_string(),
            issue: key,
            title,
            priority,
            step: state.step,
            conditions: Vec::new(),
            url,
        }
    }

    fn agents(&self, issue_id: &IssueId) -> Vec<WorkAgent> {
        let repo = &self.handle.repo;
        let on_issue = |terminal: &&TerminalInfo| {
            issue_of_agent(self.view, terminal).is_some_and(|(of, issue)| of == *repo && issue == *issue_id)
        };
        self.view.active_terminals().filter(on_issue).filter_map(work_agent).collect()
    }
}

/// Returns the agent in `terminal`, or `None` for a terminal that runs no harness.
fn work_agent(terminal: &TerminalInfo) -> Option<WorkAgent> {
    let label = |key: &str| terminal.labels.get(key).cloned();
    Some(WorkAgent {
        name: terminal.name.clone().unwrap_or_else(|| terminal.address.clone()),
        terminal: terminal.address.clone(),
        stage: label(STAGE_LABEL),
        harness: label(HARNESS_LABEL)?,
        model: label(MODEL_LABEL),
    })
}

/// Returns what identifies `issue` among the issues of every project, such as `acme/app#12` or `acme/app/OPS-7`.
fn work_id(repo: &RepoId, issue: &IssueId) -> String {
    match issue.number() {
        Some(_) => format!("{repo}{issue}"),
        None => format!("{repo}/{issue}"),
    }
}

fn rank(listed: Option<&QueuedIssue>) -> Rank {
    listed.map_or_else(
        || (Listing::Unlisted, Priority::Unset, String::new()),
        |listed| (Listing::Listed, listed.priority, listed.created_at.clone()),
    )
}

fn conditions(state: &WorkState) -> Vec<WorkCondition> {
    state
        .conditions
        .iter()
        .map(|condition| WorkCondition {
            name: condition.name().to_owned(),
            reason: condition.to_string(),
            waits_on: condition.waits_on(),
            until: condition.until(),
        })
        .collect()
}

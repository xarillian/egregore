//! What a pass publishes for the desktop window.

use std::path::PathBuf;

use egregore_contracts::DaemonPollingState;
use egregore_contracts::work::WorkIssue;
use egregore_factory_graph::GraphRegistry;
use egregore_factory_rules::ports::{ChosenIssues, PullRequestChanges};
use egregore_factory_workflows::daemon::PassContext;
use egregore_factory_workflows::work_registry::{Reading, WorkRegistry};
use egregore_test_support::temp_socket_dir;

use crate::world::TestResult;

/// The registries a daemon publishes to, and the folder it draws its graphs in.
pub(crate) struct Published {
    pub(crate) work: WorkRegistry,
    pub(crate) graphs: GraphRegistry,
    drawings: PathBuf,
}

impl Published {
    pub(crate) fn new(label: &str) -> Self {
        Self { work: WorkRegistry::new(), graphs: GraphRegistry::new(), drawings: temp_socket_dir(label) }
    }

    pub(crate) fn context(&self) -> PassContext<'_> {
        PassContext {
            graph_dir: Some(&self.drawings),
            graph_registry: Some(&self.graphs),
            work_registry: Some(&self.work),
            ..PassContext::default()
        }
    }

    /// Returns `polling` with nothing that the operator did.
    pub(crate) fn reading(polling: DaemonPollingState) -> Reading<'static> {
        static NOTHING: ChosenIssues = ChosenIssues::new();
        static UNCHANGED: PullRequestChanges = PullRequestChanges::new();
        Reading { polling, chosen: &NOTHING, changes: &UNCHANGED, now_epoch_secs: 0 }
    }

    /// Returns each published issue with its title and the names of its conditions.
    pub(crate) fn issues(&self, polling: DaemonPollingState) -> TestResult<Vec<(String, String, Vec<String>)>> {
        let issues = self.work.issues(&Self::reading(polling)).ok_or("nothing was published")?;
        let read = |issue: WorkIssue| {
            let names = issue.conditions.into_iter().map(|condition| condition.name).collect();
            (issue.id, issue.title.unwrap_or_default(), names)
        };
        Ok(issues.into_iter().map(read).collect())
    }

    pub(crate) fn ids(&self) -> TestResult<Vec<String>> {
        Ok(self.issues(DaemonPollingState::Polling)?.into_iter().map(|(id, ..)| id).collect())
    }
}

//! The `QueueViewer` capability: asks a project's tracker about a queue filter that the manifest need not hold.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use capnp::capability::Rc;
use egregore_contracts::factory_capnp as fc;
use egregore_contracts::queue::QUEUE_TIME_LIMIT;
use egregore_contracts::wire::queue::write_choices;
use egregore_contracts::wire::text_str;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{IssueTracker, RepoId};
use tokio::time::timeout;

use crate::live_machine::Live;
use crate::off_thread::off_thread;
use crate::wiring::{build_tracker_with_machine, load_project};

/// Connects the tracker of a project under its manifest and the machine config.
type ConnectTracker = dyn Fn(&RepoId, &ProjectConfig, &DaemonConfig) -> Result<Box<dyn IssueTracker>> + Send + Sync;

/// Where `QueueViewer` finds a project and its tracker.
#[derive(Clone)]
pub(crate) struct QueueSources {
    config: Live<DaemonConfig>,
    connect_tracker: Arc<ConnectTracker>,
}

/// Returns a `QueueViewer` that reads `sources`.
pub(crate) fn queue_viewer_client(sources: QueueSources) -> fc::queue_viewer::Client {
    capnp_rpc::new_client(QueueViewerServer { sources, time_limit: QUEUE_TIME_LIMIT })
}

struct QueueViewerServer {
    sources: QueueSources,
    time_limit: Duration,
}

impl QueueViewerServer {
    /// Asks the tracker of `project`, under `queue` in place of the manifest's own table when there is one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] for a project that the machine config does not list and for a table that a manifest could
    /// not hold, and [`Error::Tracker`] when the tracker takes longer than the time limit.
    async fn ask<T: Send + 'static>(
        &self,
        project: String,
        queue: Option<serde_json::Value>,
        question: impl FnOnce(&dyn IssueTracker) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let sources = self.sources.clone();
        let asked = off_thread(move || question(&*sources.tracker(&project, queue)?));
        timeout(self.time_limit, asked).await.map_err(|_elapsed| {
            Error::Tracker(format!("the tracker did not answer within {} seconds", self.time_limit.as_secs()))
        })?
    }
}

impl QueueSources {
    /// Returns the sources of the projects in `config`. The ledger at `db_path` holds the issue stages of a Forgejo
    /// tracker.
    pub(crate) fn new(config: Live<DaemonConfig>, db_path: PathBuf) -> Self {
        let connect_tracker = Arc::new(move |repo: &RepoId, config: &ProjectConfig, machine: &DaemonConfig| {
            build_tracker_with_machine(repo, config, Some(machine), Some(&db_path))
        });
        Self { config, connect_tracker }
    }

    /// Connects the tracker of `project` as its manifest is on disk now, which the daemon may have refused to run.
    fn tracker(&self, project: &str, queue: Option<serde_json::Value>) -> Result<Box<dyn IssueTracker>> {
        let machine = self.config.current();
        let loaded = load_project(machine.known_project(project)?, &machine.defaults)?;
        let config = match queue {
            Some(queue) => loaded.config.with_queue(queue)?,
            None => loaded.config,
        };
        (self.connect_tracker)(&loaded.repo, &config, &machine)
    }
}

impl fc::queue_viewer::Server for QueueViewerServer {
    async fn choices(
        self: Rc<Self>,
        params: fc::queue_viewer::ChoicesParams,
        mut results: fc::queue_viewer::ChoicesResults,
    ) -> capnp::Result<()> {
        let project = text_str(params.get()?.get_project()?)?.to_owned();
        let choices = self.ask(project, None, |tracker| tracker.queue_choices()).await?;
        write_choices(results.get().init_choices(), &choices);
        Ok(())
    }

    async fn count_passing(
        self: Rc<Self>,
        params: fc::queue_viewer::CountPassingParams,
        mut results: fc::queue_viewer::CountPassingResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let project = text_str(params.get_project()?)?.to_owned();
        let queue = serde_json::from_str(text_str(params.get_queue()?)?)
            .map_err(|err| Error::Validation(format!("the queue filter is not JSON: {err}")))?;
        let issues = self.ask(project, Some(queue), |tracker| tracker.count_passing_filter()).await?;
        results.get().set_issues(issues);
        Ok(())
    }
}

#[cfg(test)]
mod tests;

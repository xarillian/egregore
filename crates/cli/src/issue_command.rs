//! Opens what an agent-facing issue command such as `spec submit` or `resolve` works against.

use std::io::Stdout;
use std::path::{Path, PathBuf};

use egregore_adapters::daemon_log::{self, DaemonLogWriter};
use egregore_adapters::git::{checkout_root, main_checkout_root, origin_url};
use egregore_adapters::ledger::SqliteLedger;
use egregore_domain::config::ProjectConfig;
use egregore_domain::error::Result;
use egregore_domain::ports::{IssueId, IssueTracker, RepoId};

use crate::{build_tracker, open_ledger};

/// The checkout, project, issue, and ports an agent's issue command runs against. `root` is the checkout the agent
/// works in, which may be a worktree; `config` comes from the main checkout, which holds the untracked `.agents/`.
pub(crate) struct IssueCommand {
    pub(crate) root: PathBuf,
    pub(crate) repo: RepoId,
    pub(crate) config: ProjectConfig,
    pub(crate) issue: IssueId,
    pub(crate) tracker: Box<dyn IssueTracker>,
    pub(crate) ledger: SqliteLedger,
    pub(crate) log: DaemonLogWriter<Stdout>,
}

impl IssueCommand {
    /// Opens `issue` in the checkout at `repo_path`, with the ledger at `ledger` or its default path.
    pub(crate) fn open(repo_path: &Path, issue: &str, ledger: Option<&Path>) -> Result<Self> {
        let root = checkout_root(repo_path)?;
        let repo = RepoId::from_remote_url(&origin_url(&root)?)?;
        let config = ProjectConfig::load_from_repo(&main_checkout_root(&root)?)?;
        let issue = IssueId::parse_for_tracker(issue, config.tracker.kind)?;
        let tracker = build_tracker(&repo, &config)?;
        let ledger = open_ledger(ledger)?;
        let log = DaemonLogWriter::stdout(daemon_log::default_path()?)?;
        Ok(Self { root, repo, config, issue, tracker, ledger, log })
    }
}

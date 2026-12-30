//! Opens what an issue command such as `spec submit` or `issue resolve` works against, and runs it. The CLI does this
//! itself outside a servitor's sandbox, and the daemon does it for a servitor through `issue_desk`.

use std::io::Stdout;
use std::path::{Path, PathBuf};

use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::{ManifestDefaults, ProjectConfig};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::comment_handover::{AgentMarker, CommentSignature};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog, LedgerLog, StructuredDaemonLog};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{IssueId, IssueTracker, RepoId};
use egregore_factory_rules::templates::COMMENT_SIGNATURE;
use egregore_factory_workflows::resolve::ResolveDesk;
use egregore_factory_workflows::spec::SpecDesk;
use egregore_swarm_runtime::daemon_log::{self, StructuredLogWriter};
use egregore_swarm_runtime::git::{checkout_root, commit_of, current_branch, main_checkout_root, origin_url};

use crate::divining_adapter::DiviningSpecStore;
use crate::issue_desk::ask_daemon;
use crate::rpc::agent_socket;
use crate::wiring::{
    build_tracker_with_machine, manifest_defaults, now_epoch_secs, open_ledger, readable_machine_config,
    resolve_ledger_path, template_scope,
};

/// The checkout an issue command runs against. `root` may be a worktree. `config` comes from the main checkout, which
/// holds the untracked `.agents/`.
pub(crate) struct IssueCheckout {
    pub(crate) root: PathBuf,
    pub(crate) repo: RepoId,
    pub(crate) config: ProjectConfig,
}

impl IssueCheckout {
    /// Reads the checkout at `path`, opening no database or connection.
    pub(crate) fn read(path: &Path, defaults: &ManifestDefaults) -> Result<Self> {
        let root = checkout_root(path)?;
        let repo = RepoId::from_remote_url(&origin_url(&root)?)?;
        let config = ProjectConfig::load_layered(&main_checkout_root(&root)?, defaults)?;
        Ok(Self { root, repo, config })
    }

    /// Parses `issue` as this project's tracker writes it.
    pub(crate) fn parse_issue(&self, issue: &str) -> Result<IssueId> {
        IssueId::parse_for_tracker(issue, self.config.tracker.kind)
    }

    /// Connects the tracker, acting as `machine`'s identity, and opens the database at `db_path`.
    pub(crate) fn connect(
        self,
        issue: IssueId,
        machine: Option<&DaemonConfig>,
        db_path: &Path,
    ) -> Result<IssueCommand> {
        let tracker = build_tracker_with_machine(&self.repo, &self.config, machine, Some(db_path))?;
        let ledger = open_ledger(Some(db_path))?;
        Ok(IssueCommand { checkout: self, issue, tracker, ledger, db_path: db_path.to_path_buf() })
    }
}

/// An issue in its checkout, with the tracker and database a command on it works through.
pub(crate) struct IssueCommand {
    pub(crate) checkout: IssueCheckout,
    issue: IssueId,
    tracker: Box<dyn IssueTracker>,
    ledger: SqliteLedger,
    db_path: PathBuf,
}

impl IssueCommand {
    /// Opens `issue` in the checkout at `repo_path`, with the database at `db_path` and this machine's own config.
    pub(crate) fn open(repo_path: &Path, issue: &str, db_path: &Path) -> Result<Self> {
        let checkout = IssueCheckout::read(repo_path, &manifest_defaults(None)?)?;
        let issue = checkout.parse_issue(issue)?;
        checkout.connect(issue, readable_machine_config().as_ref(), db_path)
    }

    pub(crate) const fn repo(&self) -> &RepoId {
        &self.checkout.repo
    }

    pub(crate) const fn issue(&self) -> &IssueId {
        &self.issue
    }

    /// Runs `work` at the spec desk, recording what it does in the database and then in `log`.
    pub(crate) fn at_spec_desk<T>(
        &self,
        log: &dyn DaemonLog,
        work: impl FnOnce(&SpecDesk<'_>) -> Result<T>,
    ) -> Result<T> {
        let specs = DiviningSpecStore::open(&self.db_path)?;
        let log = LedgerLog::new(&self.ledger, log, now_epoch_secs());
        work(&SpecDesk {
            tracker: self.tracker.as_ref(),
            ledger: &self.ledger,
            specs: &specs,
            log: &log,
            approval: self.checkout.config.spec.approval,
        })
    }

    /// Returns the commit a spec is written against: the default branch as the checkout last fetched it.
    pub(crate) fn spec_commit(&self) -> Result<String> {
        commit_of(&self.checkout.root, &format!("origin/{}", self.checkout.config.default_branch))
    }

    /// Returns what a comment on the issue ends with when an agent running `model` writes it. Logs a template that cannot
    /// be read to `log` and uses the shipped one, as a daemon pass does, so the comment is still posted.
    fn signature(&self, log: &dyn DaemonLog, model: Option<&str>) -> Result<CommentSignature> {
        let scope = template_scope(&self.checkout.root, self.checkout.config.forge.kind)?;
        let template = match COMMENT_SIGNATURE.find(&scope) {
            Ok(found) => found,
            Err(err) => {
                let error = err.to_string();
                log.record(&DaemonEvent::SourceFailed {
                    repo: self.repo(),
                    call: "read comment signature",
                    error: &error,
                })?;
                COMMENT_SIGNATURE.as_shipped()
            }
        };
        Ok(CommentSignature::new(template.text(), model, AgentMarker::for_issue(&self.issue)))
    }

    /// Returns the branch the checkout is on.
    pub(crate) fn branch(&self) -> Result<String> {
        current_branch(&self.checkout.root)
    }

    /// Closes the issue as already solved with `comment`, recording that it was solved on `branch`.
    pub(crate) fn resolve(&self, log: &dyn DaemonLog, branch: &str, comment: &str) -> Result<()> {
        let log = LedgerLog::new(&self.ledger, log, now_epoch_secs());
        let desk = ResolveDesk { tracker: self.tracker.as_ref(), ledger: &self.ledger, log: &log };
        desk.resolve(self.repo(), &self.issue, branch, comment)?;
        Ok(())
    }
}

/// What an agent asks of its issue, with the text that goes with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IssueRequest {
    /// Store this spec.
    SubmitSpec(String),
    /// Send the issue back to under-specified for this reason.
    BlockSpec(String),
    /// Close the issue as already solved with this comment.
    Resolve(String),
}

impl IssueRequest {
    /// Runs the request on `command`'s issue, logging to `log`. `model` is the model of the agent that asks, when known.
    pub(crate) fn run(&self, command: &IssueCommand, log: &dyn DaemonLog, model: Option<&str>) -> Result<()> {
        match self {
            Self::SubmitSpec(spec) => {
                let commit = command.spec_commit()?;
                command.at_spec_desk(log, |desk| {
                    desk.submit(command.repo(), command.issue(), spec, &commit, now_epoch_secs()).map(drop)
                })
            }
            Self::BlockSpec(reason) => {
                let signature = command.signature(log, model)?;
                command.at_spec_desk(log, |desk| desk.block(command.repo(), command.issue(), reason, &signature))
            }
            Self::Resolve(comment) => command.resolve(log, &command.branch()?, comment),
        }
    }

    /// Runs the request on `issue` for the checkout at `repo_path` and returns what to tell the agent. In an agent, the
    /// daemon runs it through the agent's socket. Elsewhere it runs here, with the database at `ledger` or its default
    /// path.
    pub(crate) fn perform(&self, repo_path: &Path, issue: &str, ledger: Option<&Path>) -> Result<String> {
        if let Some(socket) = agent_socket() {
            return Ok(self.closing_line(&ask_daemon(&socket, repo_path, issue, ledger, self)?));
        }
        let command = IssueCommand::open(repo_path, issue, &resolve_ledger_path(ledger)?)?;
        self.run(&command, &StructuredDaemonLog::new(&command_log()?), None)?;
        Ok(self.closing_line(&command.issue().to_string()))
    }

    fn closing_line(&self, issue: &str) -> String {
        match self {
            Self::SubmitSpec(_) => {
                format!("Stop here: an implementing agent takes {issue} over once the spec is approved.")
            }
            Self::BlockSpec(_) => format!("Stop here: {issue} waits for the operator."),
            Self::Resolve(_) => format!("Stop here: {issue} is closed as already solved."),
        }
    }
}

/// Opens the log an issue command writes from the command line: `daemon.log` and stdout.
pub(crate) fn command_log() -> Result<StructuredLogWriter<Stdout>> {
    StructuredLogWriter::stdout(daemon_log::default_path()?)
}

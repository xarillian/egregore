//! Makes an archon's worktrees in the daemon. An archon's sandbox shows the checkout of a project read-only, so
//! `worktree create` goes through its board socket to a `WorktreeDesk`, which takes only the projects in the archon's
//! `implement_in` and records that the archon owns the branch. `pr open` asks the desk whether the archon owns the
//! branch and how many of its pull requests are open.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use capnp::capability::Rc;
use egregore_contracts::{divining_capnp as dc, factory_capnp::worktree_desk};
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::{DaemonConfig, ProjectEntry};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::persistent::ArchonConfig;
use egregore_factory_rules::ports::{
    ArchonWorktree, BranchPullRequestState, CodeForge, ISSUE_BRANCH_PREFIX, LedgerStore as _, RepoId,
    WorktreeManager as _,
};
use egregore_swarm_runtime::sandbox::{ArchonFolder, SandboxHost};
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use egregore_swarm_store::SwarmStore;

use crate::live_machine::Live;
use crate::off_thread::off_thread;
use crate::rpc::{ANSWER_WITHIN, call_if_live_within};
use crate::wiring::{build_forge_with_machine, now_epoch_secs};

/// Connects the forge of a project, acting as the machine's identity.
type ConnectForge = dyn Fn(&RepoId, &ProjectConfig, &DaemonConfig) -> Result<Box<dyn CodeForge>> + Send + Sync;

/// What every archon's desk works with.
pub(crate) struct WorktreeDesks {
    db_path: PathBuf,
    machine: Live<DaemonConfig>,
    state_dir: PathBuf,
    connect_forge: Box<ConnectForge>,
}

impl WorktreeDesks {
    /// Returns the desks of this machine's archons over the database at `db_path`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the state directory cannot be resolved.
    pub(crate) fn for_machine(db_path: PathBuf, machine: Live<DaemonConfig>) -> Result<Self> {
        Ok(Self {
            db_path,
            machine,
            state_dir: SandboxHost::for_machine()?.state_dir,
            connect_forge: Box::new(|repo, config, machine| build_forge_with_machine(repo, config, Some(machine))),
        })
    }

    /// Returns the desk of `archon`.
    pub(crate) fn desk_for(self: &Arc<Self>, archon: &str) -> worktree_desk::Client {
        capnp_rpc::new_client(WorktreeDeskServer { archon: archon.to_owned(), desks: Arc::clone(self) })
    }

    /// Returns the worktrees of every archon, as the ledger records them.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] when the ledger cannot be read.
    pub(crate) fn recorded(&self) -> Result<Vec<ArchonWorktree>> {
        SqliteLedger::open(&self.db_path)?.archon_worktrees()
    }

    /// Makes a worktree of `repo` for `archon` on the new branch `branch`, records that the archon owns it, and has the
    /// daemon wake the archon, whose next turn can write there.
    fn create(&self, archon: &str, repo: &str, branch: &str) -> Result<PathBuf> {
        let machine = self.machine.current();
        let project = allowed_project(&machine, configured(&machine, archon)?, repo)?;
        if branch.starts_with(ISSUE_BRANCH_PREFIX) {
            return Err(Error::Validation(format!(
                "`{branch}` starts with `{ISSUE_BRANCH_PREFIX}`, which names the branches of issues. Name another one"
            )));
        }
        let repo = RepoId::parse(repo)?;
        let config = ProjectConfig::load_layered(&project.path, &machine.defaults)?;
        // The clean-up takes a branch's last pull request for its own, and would remove the new worktree at once.
        let forge = (self.connect_forge)(&repo, &config, &machine)?;
        if let Some(earlier) = forge.pull_request_for_branch(branch)? {
            return Err(Error::Validation(format!(
                "pull request #{} of {repo} was already on a branch called `{branch}`. Name another one",
                earlier.number
            )));
        }
        let worktrees = ArchonFolder::new(&self.state_dir, archon).worktrees();
        fs::create_dir_all(&worktrees)?;
        // Git lists a worktree with links resolved, and the clean-up finds the recorded path in that list.
        let path = worktrees.canonicalize()?.join(repo.folder_name()).join(branch.replace('/', "-"));
        LocalWorktreeManager.open_on_new_branch(&project.path, &config.default_branch, &path, branch)?;
        let worktree = ArchonWorktree {
            // The word after the branch gives a name without consonants a sigil, which a fingerprint needs.
            fingerprint: Fingerprint::mint(&repo, &format!("{archon}:{branch}"), &format!("{branch} archon")),
            repo,
            branch: branch.to_owned(),
            archon: archon.to_owned(),
            path,
        };
        match self.register(&worktree) {
            Ok(()) => Ok(worktree.path),
            Err(err) => Err(self.undo(&project.path, &worktree, err)),
        }
    }

    fn register(&self, worktree: &ArchonWorktree) -> Result<()> {
        let ArchonWorktree { repo, branch, archon, path, fingerprint } = worktree;
        LocalWorktreeManager.write_fingerprint(path, fingerprint)?;
        SqliteLedger::open(&self.db_path)?.record_archon_worktree(worktree)?;
        let now = now_epoch_secs();
        let reason = format!("Your worktree of {repo} on `{branch}` is ready to write to: {}", path.display());
        SwarmStore::open(&self.db_path)?.schedule_alarm(archon, now, &reason, SwarmStore::DAEMON, now)?;
        Ok(())
    }

    /// Removes `worktree`, its branch, and its row after `err`, and returns `err` with whatever could not be removed.
    fn undo(&self, project: &Path, worktree: &ArchonWorktree, err: Error) -> Error {
        let ArchonWorktree { repo, branch, path, .. } = worktree;
        let removed = LocalWorktreeManager.remove_worktree(project, path, branch);
        let forgot = SqliteLedger::open(&self.db_path).and_then(|ledger| ledger.forget_archon_worktree(repo, branch));
        match removed.and(forgot) {
            Ok(()) => err,
            Err(left) => Error::Git(format!("{err}; removing {} also failed: {left}", path.display())),
        }
    }

    /// Asks the forges which of `archon`'s branches have an open pull request. Refuses a `branch` of `repo` that is not
    /// one of them.
    fn open_pull_requests(&self, archon: &str, repo: &str, branch: &str) -> Result<ArchonPullRequests> {
        let machine = self.machine.current();
        let configured = configured(&machine, archon)?;
        let mut worktrees = self.recorded()?;
        worktrees.retain(|worktree| worktree.archon == archon);
        let asked = RepoId::parse(repo)?;
        if !worktrees.iter().any(|worktree| worktree.repo == asked && worktree.branch == branch) {
            return Err(Error::Validation(format!(
                "archon `{archon}` has no worktree of {repo} on `{branch}`, so work on its pull request would not \
                 reach it. Run `egregore worktree create {repo} <branch>`, and commit the change there"
            )));
        }
        let mut open = Vec::new();
        for worktree in worktrees {
            let repo = worktree.repo.to_string();
            // A project that left the config has no checkout to read a forge from.
            let Some(project) = machine.projects.iter().find(|project| project.repo == repo) else { continue };
            let config = ProjectConfig::load_layered(&project.path, &machine.defaults)?;
            let forge = (self.connect_forge)(&worktree.repo, &config, &machine)?;
            let pull_request = forge.pull_request_for_branch(&worktree.branch)?;
            open.extend(
                pull_request
                    .filter(|pull_request| pull_request.state == BranchPullRequestState::Open)
                    .map(|pull_request| format!("{repo}#{}", pull_request.number)),
            );
        }
        Ok(ArchonPullRequests {
            archon: archon.to_owned(),
            place: configured.place(""),
            limit: configured.open_pull_requests,
            open,
        })
    }
}

fn configured<'a>(machine: &'a DaemonConfig, archon: &str) -> Result<&'a ArchonConfig> {
    machine
        .archons
        .iter()
        .find(|configured| configured.name == archon)
        .ok_or_else(|| Error::Config(format!("the config has no archon `{archon}` any more")))
}

/// Returns the project `repo` when `archon` may change it.
fn allowed_project<'a>(machine: &'a DaemonConfig, archon: &'a ArchonConfig, repo: &str) -> Result<&'a ProjectEntry> {
    machine.projects_changed_by(archon).find(|project| project.repo == repo).ok_or_else(|| {
        let allowed = match archon.implement_in.as_slice() {
            [] => "It may change no project".to_owned(),
            allowed => format!("It may change {}", allowed.join(", ")),
        };
        Error::Validation(format!(
            "archon `{}` may not change `{repo}`. {allowed}, as `implement_in` in {} says",
            archon.name,
            archon.place("")
        ))
    })
}

struct WorktreeDeskServer {
    archon: String,
    desks: Arc<WorktreeDesks>,
}

impl WorktreeDeskServer {
    async fn answer<T: Send + 'static>(
        &self,
        ask: impl FnOnce(&WorktreeDesks, &str) -> Result<T> + Send + 'static,
    ) -> capnp::Result<T> {
        let (desks, archon) = (Arc::clone(&self.desks), self.archon.clone());
        Ok(off_thread(move || ask(&desks, &archon)).await?)
    }
}

impl worktree_desk::Server for WorktreeDeskServer {
    async fn create(
        self: Rc<Self>,
        params: worktree_desk::CreateParams,
        mut results: worktree_desk::CreateResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let (repo, branch) = (p.get_repo()?.to_string()?, p.get_branch()?.to_string()?);
        let path = self.answer(move |desks, archon| desks.create(archon, &repo, &branch)).await?;
        results.get().set_path(path.display().to_string());
        Ok(())
    }

    async fn open_pull_requests(
        self: Rc<Self>,
        params: worktree_desk::OpenPullRequestsParams,
        mut results: worktree_desk::OpenPullRequestsResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let (repo, branch) = (p.get_repo()?.to_string()?, p.get_branch()?.to_string()?);
        let asked = self.answer(move |desks, archon| desks.open_pull_requests(archon, &repo, &branch)).await?;
        let ArchonPullRequests { archon, place, limit, open } = asked;
        let mut answer = results.get();
        answer.set_archon(archon);
        answer.set_place(place);
        answer.set_limit(limit);
        answer.set_open(open.as_slice())
    }
}

/// The open pull requests of one archon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ArchonPullRequests {
    pub(crate) archon: String,
    /// The table or file that sets `limit`.
    pub(crate) place: String,
    pub(crate) limit: u32,
    /// Each as `owner/repo#number`.
    pub(crate) open: Vec<String>,
}

impl ArchonPullRequests {
    /// Checks that the archon may open one more pull request.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] naming the limit, the setting, and each open pull request.
    pub(crate) fn require_room(&self) -> Result<()> {
        let Self { archon, place, limit, open } = self;
        if u32::try_from(open.len()).is_ok_and(|count| count < *limit) {
            return Ok(());
        }
        Err(Error::Validation(format!(
            "archon `{archon}` has {} pull requests open, and `open_pull_requests` in {place} allows {limit}: {}. You can still push to them. Open the next one after one of them is merged or closed",
            open.len(),
            open.join(", ")
        )))
    }
}

/// Asks the daemon at `socket` to make a worktree of `repo` on the new branch `branch`, and returns its path.
///
/// # Errors
///
/// Returns [`Error::Config`] when no daemon answers in time, and the daemon's own error when it refuses or fails.
pub(crate) fn ask_create(socket: &Path, repo: &str, branch: &str) -> Result<PathBuf> {
    let made = call_if_live_within(socket, ANSWER_WITHIN, async |service: dc::divining_service::Client| {
        let desk = service.worktree_desk_request().send().promise.await?.get()?.get_desk()?;
        let mut call = desk.create_request();
        call.get().set_repo(repo);
        call.get().set_branch(branch);
        let answered = call.send().promise.await?;
        Ok(PathBuf::from(answered.get()?.get_path()?.to_string().map_err(capnp::Error::from)?))
    })?;
    made.ok_or_else(|| Error::Config(format!("no daemon answers at {}, so nothing was made", socket.display())))
}

/// Asks the daemon at `socket` for the open pull requests of the archon the socket belongs to, which wants to open one
/// from `branch` of `repo`. An agent without a desk and a missing daemon give `None`.
///
/// # Errors
///
/// Returns [`Error::Config`] when the daemon gives no answer in time, and the daemon's own error when it fails or when
/// the archon has no worktree on the branch.
pub(crate) fn ask_open_pull_requests(socket: &Path, repo: &str, branch: &str) -> Result<Option<ArchonPullRequests>> {
    let answered = call_if_live_within(socket, ANSWER_WITHIN, async |service: dc::divining_service::Client| {
        Ok(open_pull_requests(&service, repo, branch).await?)
    })?;
    Ok(answered.flatten())
}

async fn open_pull_requests(
    service: &dc::divining_service::Client,
    repo: &str,
    branch: &str,
) -> capnp::Result<Option<ArchonPullRequests>> {
    let desk = match service.worktree_desk_request().send().promise.await {
        Ok(response) => response.get()?.get_desk()?,
        // Only an archon has a desk, and a daemon from before this one knows of none.
        Err(refused) if matches!(refused.kind, capnp::ErrorKind::Failed | capnp::ErrorKind::Unimplemented) => {
            return Ok(None);
        }
        Err(err) => return Err(err),
    };
    let mut call = desk.open_pull_requests_request();
    call.get().set_repo(repo);
    call.get().set_branch(branch);
    let answered = call.send().promise.await?;
    let answer = answered.get()?;
    let mut open = Vec::new();
    for pull_request in answer.get_open()? {
        open.push(pull_request?.to_string()?);
    }
    Ok(Some(ArchonPullRequests {
        archon: answer.get_archon()?.to_string()?,
        place: answer.get_place()?.to_string()?,
        limit: answer.get_limit(),
        open,
    }))
}

#[cfg(test)]
mod tests;

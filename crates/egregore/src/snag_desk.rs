//! Records and files an agent's snags in the daemon. A servitor's sandbox hides `egregore.db`, the machine config, and
//! the checkouts of other projects, so `egregore snag` goes through the agent's board socket to a `SnagDesk`. The daemon
//! names the reporter from the socket, and finds a servitor's project in what it launched the servitor for.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use capnp::capability::Rc;
use egregore_contracts::{divining_capnp as dc, factory_capnp as fc, factory_capnp::snag_desk};
use egregore_divining_server::BoardIdentity;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{SnagInput, SnagKind};
use egregore_swarm_server::TerminalLister;

use crate::board_follow::list_terminals;
use crate::issue_desk::Assignment;
use crate::live_machine::Live;
use crate::rpc::{ANSWER_WITHIN, ask_desk};
use crate::snag_filing::{SnagFiling, SnagProject};

/// Most characters of a summary, and of a hypothesis.
const MAX_TEXT_CHARS: usize = 4_000;
/// Most characters of a model or a project name.
const MAX_NAME_CHARS: usize = 200;

/// A snag as an agent sends it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SnagReport {
    pub(crate) kind: SnagKind,
    pub(crate) summary: String,
    pub(crate) model: String,
    pub(crate) hypothesis: Option<String>,
    /// The project that `--project` names.
    pub(crate) project: Option<String>,
    /// The project of the directory that the agent ran the command in.
    pub(crate) here: String,
    pub(crate) file_issue: bool,
}

impl SnagReport {
    /// Returns the snag as the ledger records it for the project called `repo`.
    pub(crate) fn into_input(self, repo: String, reporter: Option<String>) -> SnagInput {
        let Self { kind, summary, model, hypothesis, .. } = self;
        SnagInput { kind, repo, model, summary, hypothesis, reporter }
    }

    fn write(&self, mut to: fc::snag_report::Builder<'_>) {
        to.set_kind(match self.kind {
            SnagKind::Repair => fc::SnagKind::Repair,
            SnagKind::Improvement => fc::SnagKind::Improvement,
        });
        to.set_summary(&self.summary);
        to.set_model(&self.model);
        to.set_has_hypothesis(self.hypothesis.is_some());
        to.set_hypothesis(self.hypothesis.as_deref().unwrap_or_default());
        to.set_has_project(self.project.is_some());
        to.set_project(self.project.as_deref().unwrap_or_default());
        to.set_here(&self.here);
        to.set_file_issue(self.file_issue);
    }

    fn read(from: fc::snag_report::Reader<'_>) -> capnp::Result<Self> {
        let hypothesis = from.get_hypothesis()?.to_string()?;
        let project = from.get_project()?.to_string()?;
        Ok(Self {
            kind: match from.get_kind()? {
                fc::SnagKind::Repair => SnagKind::Repair,
                fc::SnagKind::Improvement => SnagKind::Improvement,
            },
            summary: from.get_summary()?.to_string()?,
            model: from.get_model()?.to_string()?,
            hypothesis: from.get_has_hypothesis().then_some(hypothesis),
            project: from.get_has_project().then_some(project),
            here: from.get_here()?.to_string()?,
            file_issue: from.get_file_issue(),
        })
    }

    /// Refuses a report with a text over its limit, so that an agent cannot fill the database or an issue.
    fn check_lengths(&self) -> Result<()> {
        let fields = [
            ("summary", self.summary.as_str(), MAX_TEXT_CHARS),
            ("hypothesis", self.hypothesis.as_deref().unwrap_or_default(), MAX_TEXT_CHARS),
            ("model", &self.model, MAX_NAME_CHARS),
            ("project", self.project.as_deref().unwrap_or_default(), MAX_NAME_CHARS),
            ("name of the current project", &self.here, MAX_NAME_CHARS),
        ];
        for (field, text, max_chars) in fields {
            let chars = text.chars().count();
            if chars > max_chars {
                return Err(Error::Validation(format!(
                    "the {field} has {chars} characters, and the limit is {max_chars}, so nothing was recorded"
                )));
            }
        }
        Ok(())
    }
}

/// What the daemon did with a snag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReportedSnag {
    /// What to tell the agent.
    pub(crate) told: String,
    /// Whether the snag has an issue, from this report or an earlier one.
    pub(crate) has_issue: bool,
}

/// What every agent's desk works with: the daemon's database, config, and terminals.
pub(crate) struct SnagDesks {
    db_path: PathBuf,
    machine: Live<DaemonConfig>,
    list_terminals: TerminalLister,
    log: Arc<dyn DaemonLog + Send + Sync>,
}

impl SnagDesks {
    pub(crate) fn new(
        db_path: PathBuf,
        machine: Live<DaemonConfig>,
        list_terminals: TerminalLister,
        log: Arc<dyn DaemonLog + Send + Sync>,
    ) -> Self {
        Self { db_path, machine, list_terminals, log }
    }

    /// Returns the desk that records the snags of `reporter`.
    pub(crate) fn desk_for(self: &Arc<Self>, reporter: BoardIdentity) -> snag_desk::Client {
        capnp_rpc::new_client(SnagDeskServer { reporter, desks: Arc::clone(self) })
    }

    /// Returns where a snag about `project` goes. The error of a manifest that does not load quotes the manifest and names
    /// its path, which a sandbox hides from a servitor, so it goes to the daemon's log.
    fn filing(&self, project: &SnagProject, machine: &DaemonConfig) -> Result<SnagFiling> {
        let filing = project.filing(&machine.defaults, Some(machine), Some(&self.db_path));
        if let Err(error) = &filing {
            self.log.record(&DaemonEvent::CallFailed { repo: None, call: "read the manifest for a snag", error })?;
            return Err(Error::Config(format!(
                "the .agents/egregore.toml of {} does not load, so nothing was recorded. The daemon's log has the reason. \
                 Pass --no-issue to record the snag without an issue",
                project.name()
            )));
        }
        filing
    }

    /// Logs why the snag about `project` has no issue when `filing` was to open one. The agent is told too, but it cannot
    /// mend a tracker or a template that its sandbox hides.
    fn log_unfiled(&self, project: &SnagProject, filing: &SnagFiling, has_issue: &Result<bool>) -> Result<()> {
        let error = match (has_issue, filing) {
            (Err(error), _) => error.to_string(),
            (Ok(false), SnagFiling::Unavailable { reason, .. }) => reason.clone(),
            (Ok(_), _) => return Ok(()),
        };
        let Some(repo) = project.repo() else { return Ok(()) };
        self.log.record(&DaemonEvent::SourceFailed { repo, call: "file a snag", error: &error })
    }

    /// Records and files `report` under the name `reporter`. Returns `None`, and changes nothing, when the snag needs an
    /// issue and neither the report nor `assignment` nor the machine config names its project.
    fn report(
        &self,
        reporter: String,
        assignment: Option<Assignment>,
        report: SnagReport,
    ) -> Result<Option<ReportedSnag>> {
        let machine = self.machine.current();
        let project = match (&report.project, assignment) {
            (Some(name), _) => Some(SnagProject::named(machine.known_project(name)?)?),
            (None, Some(Assignment { repo, worktree, .. })) => Some(SnagProject::launched(repo, &worktree)),
            (None, None) => machine.project(&report.here).map(SnagProject::named).transpose()?,
        };
        let filing = match &project {
            _ if !report.file_issue => SnagFiling::NotRequested,
            Some(project) => self.filing(project, &machine)?,
            None => return Ok(None),
        };
        let repo = project.as_ref().map_or_else(|| report.here.clone(), |project| project.name().to_owned());
        let mut told = Vec::new();
        let has_issue = filing.report(Some(&self.db_path), &report.into_input(repo, Some(reporter)), &mut told);
        let logged = project.as_ref().map_or(Ok(()), |project| self.log_unfiled(project, &filing, &has_issue));
        // The agent needs the tracker's error, or the news that its snag is recorded, more than the failure of the log.
        let has_issue = has_issue?;
        if let Err(err) = logged {
            writeln!(told, "The daemon could not log this: {err}")?;
        }
        Ok(Some(ReportedSnag { told: String::from_utf8_lossy(&told).into_owned(), has_issue }))
    }
}

struct SnagDeskServer {
    reporter: BoardIdentity,
    desks: Arc<SnagDesks>,
}

impl SnagDeskServer {
    /// Returns what the daemon launched a servitor for, when its `report` names no project. The aeon and archons were
    /// launched for no project.
    async fn assignment(&self, report: &SnagReport) -> Result<Option<Assignment>> {
        if report.project.is_some() || !self.reporter.is_servitor() {
            return Ok(None);
        }
        let terminals = list_terminals(&self.desks.list_terminals).await?;
        Assignment::find(self.reporter.name(), &terminals).map(Some)
    }
}

impl snag_desk::Server for SnagDeskServer {
    async fn report(
        self: Rc<Self>,
        params: snag_desk::ReportParams,
        mut results: snag_desk::ReportResults,
    ) -> capnp::Result<()> {
        let report = SnagReport::read(params.get()?.get_report()?)?;
        report.check_lengths()?;
        let assignment = self.assignment(&report).await?;
        let reporter = self.reporter.name().to_owned();
        let desks = Arc::clone(&self.desks);
        // Leave the RPC thread, since git, SQLite, and the tracker all block.
        let ran = tokio::task::spawn_blocking(move || desks.report(reporter, assignment, report)).await;
        if let Some(ReportedSnag { told, has_issue }) = ran.map_err(|err| Error::Config(err.to_string()))?? {
            results.get().set_recorded(true);
            results.get().set_told(told);
            results.get().set_has_issue(has_issue);
        }
        Ok(())
    }
}

/// Sends `report` to the daemon at `socket`, and returns what the daemon did. Returns `None` when the daemon recorded
/// nothing, because the report names no project and the machine config does not list `here`.
///
/// # Errors
///
/// Returns [`Error::Config`] when no daemon answers, and the daemon's own error when it refuses or fails.
pub(crate) fn ask_desk_to_report(socket: &Path, report: &SnagReport) -> Result<Option<ReportedSnag>> {
    let unanswered =
        "The snag may still have been recorded and filed, so look for its issue before you report it again";
    ask_desk(socket, ANSWER_WITHIN, unanswered, async |service| send(&service, report).await)
}

async fn send(service: &dc::divining_service::Client, report: &SnagReport) -> capnp::Result<Option<ReportedSnag>> {
    let desk = service.snag_desk_request().send().promise.await?.get()?.get_desk()?;
    let mut call = desk.report_request();
    report.write(call.get().init_report());
    let answer = call.send().promise.await?;
    let answer = answer.get()?;
    if !answer.get_recorded() {
        return Ok(None);
    }
    Ok(Some(ReportedSnag { told: answer.get_told()?.to_string()?, has_issue: answer.get_has_issue() }))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::sync::Arc;

    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
    use egregore_factory_rules::error::{Error, Result};
    use egregore_factory_rules::ports::SnagKind;
    use egregore_test_support::git::TempRepo;

    use super::{SnagDesks, SnagReport};
    use crate::live_machine::Live;

    struct FullDisk;

    impl DaemonLog for FullDisk {
        fn record(&self, _event: &DaemonEvent<'_>) -> Result<()> {
            Err(Error::Config("no space left on device".to_owned()))
        }

        fn local_time(&self, epoch_secs: u64) -> String {
            epoch_secs.to_string()
        }
    }

    #[test]
    fn an_agent_hears_that_its_snag_is_recorded_when_the_daemon_cannot_log_why_it_has_no_issue() {
        // Setup
        let app = TempRepo::new("snag-full-disk").expect("directory");
        app.write(".agents/egregore.toml", "[tracker]\nkind = \"github\"\n").expect("manifest");
        app.init_git_with_base("main").expect("repository");
        fs::create_dir(app.path.join(".agents/templates")).expect("templates");
        symlink("/nonexistent/snag.md", app.path.join(".agents/templates/snag.md")).expect("link");
        let machine = format!("[projects.\"acme/app\"]\npath = {:?}\n", app.path);
        let machine = Live::new(DaemonConfig::parse(&machine).expect("machine config"));
        let desks =
            SnagDesks::new(app.path.join("daemon.db"), machine, Arc::new(|| Ok(Vec::new())), Arc::new(FullDisk));
        let report = SnagReport {
            kind: SnagKind::Repair,
            summary: "node is missing from PATH".to_owned(),
            model: "opus".to_owned(),
            hypothesis: None,
            project: Some("acme/app".to_owned()),
            here: "acme/app".to_owned(),
            file_issue: true,
        };

        // Execute
        let reported = desks.report("ldthmrgp".to_owned(), None, report).expect("recorded").expect("a project");

        // Assert
        assert!(!reported.has_issue);
        for said in ["Recorded snag", "No issue filed on acme/app", "no space left on device"] {
            assert!(reported.told.contains(said), "{}", reported.told);
        }
    }
}

#[cfg(test)]
mod properties {
    use capnp::message::Builder;
    use egregore_contracts::factory_capnp as fc;
    use egregore_factory_rules::ports::SnagKind;
    use proptest::option;
    use proptest::prelude::*;

    use super::SnagReport;

    fn reports() -> impl Strategy<Value = SnagReport> {
        let kind = prop_oneof![Just(SnagKind::Repair), Just(SnagKind::Improvement)];
        (
            kind,
            any::<String>(),
            any::<String>(),
            option::of(any::<String>()),
            option::of(any::<String>()),
            any::<String>(),
            any::<bool>(),
        )
            .prop_map(|(kind, summary, model, hypothesis, project, here, file_issue)| SnagReport {
                kind,
                summary,
                model,
                hypothesis,
                project,
                here,
                file_issue,
            })
    }

    proptest! {
        #[test]
        fn a_reader_returns_every_report_that_the_writer_wrote(report in reports()) {
            // Setup
            let mut message = Builder::new_default();

            // Execute
            report.write(message.init_root::<fc::snag_report::Builder<'_>>());
            let read = message.get_root_as_reader().and_then(SnagReport::read);

            // Assert
            prop_assert_eq!(read.expect("report"), report);
        }
    }
}

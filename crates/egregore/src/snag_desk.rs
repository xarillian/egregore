//! Records and files an agent's snags in the daemon. A servitor's sandbox hides `egregore.db`, the machine config, and
//! the checkouts of other projects, so `egregore snag` goes through the agent's board socket to a `SnagDesk`. The daemon
//! names the reporter from the socket, and finds a servitor's project in what it launched the servitor for.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use capnp::capability::Rc;
use egregore_contracts::{divining_capnp as dc, factory_capnp as fc, factory_capnp::snag_desk};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{SnagInput, SnagKind};
use egregore_swarm_server::TerminalLister;

use crate::board_follow::list_terminals;
use crate::issue_desk::Assignment;
use crate::live_machine::Live;
use crate::rpc::ask_desk;
use crate::snag_filing::{SnagFiling, SnagProject};

/// How long `egregore snag` waits for the daemon, which calls git and the tracker before it answers.
const ANSWER_WITHIN: Duration = Duration::from_secs(120);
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

/// The agent whose socket a desk is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reporter {
    /// Works on the project that the daemon launched it for.
    Servitor(String),
    /// The aeon or an archon, which works wherever it runs the command.
    Archon(String),
}

/// What every agent's desk works with: the daemon's database, config, and terminals.
pub(crate) struct SnagDesks {
    db_path: PathBuf,
    machine: Live<DaemonConfig>,
    list_terminals: TerminalLister,
}

impl SnagDesks {
    pub(crate) const fn new(db_path: PathBuf, machine: Live<DaemonConfig>, list_terminals: TerminalLister) -> Self {
        Self { db_path, machine, list_terminals }
    }

    /// Returns the desk that records the snags of `reporter`.
    pub(crate) fn desk_for(self: &Arc<Self>, reporter: Reporter) -> snag_desk::Client {
        capnp_rpc::new_client(SnagDeskServer { reporter, desks: Arc::clone(self) })
    }

    /// Records and files `report` under the name `reporter`, and returns what to tell the agent. Returns `None`, and
    /// changes nothing, when the snag needs an issue and neither the report nor `assignment` nor the machine config
    /// names its project.
    fn report(&self, reporter: String, assignment: Option<Assignment>, report: SnagReport) -> Result<Option<String>> {
        let machine = self.machine.current();
        let project = match (&report.project, assignment) {
            (Some(name), _) => Some(SnagProject::named(machine.known_project(name)?)?),
            (None, Some(Assignment { repo, worktree, .. })) => Some(SnagProject::launched(repo, &worktree)),
            (None, None) => machine.project(&report.here).map(SnagProject::named).transpose()?,
        };
        let filing = match &project {
            _ if !report.file_issue => SnagFiling::NotRequested,
            Some(project) => project.filing(&machine.defaults, Some(&machine), Some(&self.db_path))?,
            None => return Ok(None),
        };
        let SnagReport { kind, summary, model, hypothesis, here, .. } = report;
        let repo = project.map_or(here, |project| project.name().to_owned());
        let input = SnagInput { kind, repo, model, summary, hypothesis, reporter: Some(reporter) };
        let mut told = Vec::new();
        filing.report(Some(&self.db_path), &input, &mut told)?;
        Ok(Some(String::from_utf8_lossy(&told).into_owned()))
    }
}

struct SnagDeskServer {
    reporter: Reporter,
    desks: Arc<SnagDesks>,
}

impl SnagDeskServer {
    /// Returns the reporter's name, and what a servitor was launched for when `report` names no project.
    async fn identify(&self, report: &SnagReport) -> Result<(String, Option<Assignment>)> {
        match &self.reporter {
            Reporter::Servitor(name) if report.project.is_none() => {
                let terminals = list_terminals(&self.desks.list_terminals).await?;
                Ok((name.clone(), Some(Assignment::find(name, &terminals)?)))
            }
            Reporter::Servitor(name) | Reporter::Archon(name) => Ok((name.clone(), None)),
        }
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
        let (reporter, assignment) = self.identify(&report).await?;
        let desks = Arc::clone(&self.desks);
        // Leave the RPC thread, since git, SQLite, and the tracker all block.
        let ran = tokio::task::spawn_blocking(move || desks.report(reporter, assignment, report)).await;
        if let Some(told) = ran.map_err(|err| Error::Config(err.to_string()))?? {
            results.get().set_recorded(true);
            results.get().set_told(told);
        }
        Ok(())
    }
}

/// Sends `report` to the daemon at `socket`, and returns what the daemon tells the agent. Returns `None` when the daemon
/// recorded nothing, because the report names no project and the machine config does not list `here`.
///
/// # Errors
///
/// Returns [`Error::Config`] when no daemon answers, and the daemon's own error when it refuses or fails.
pub(crate) fn ask_desk_to_report(socket: &Path, report: &SnagReport) -> Result<Option<String>> {
    let unanswered =
        "The snag may still have been recorded and filed, so look for its issue before you report it again";
    ask_desk(socket, ANSWER_WITHIN, unanswered, async |service| send(&service, report).await)
}

async fn send(service: &dc::divining_service::Client, report: &SnagReport) -> capnp::Result<Option<String>> {
    let desk = service.snag_desk_request().send().promise.await?.get()?.get_desk()?;
    let mut call = desk.report_request();
    report.write(call.get().init_report());
    let answer = call.send().promise.await?;
    let answer = answer.get()?;
    Ok(if answer.get_recorded() { Some(answer.get_told()?.to_string()?) } else { None })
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

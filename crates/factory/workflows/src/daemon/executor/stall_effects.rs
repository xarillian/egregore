//! Effects that stop a stalled agent and carry its work on: in the same session, with a new agent, or with the operator.

use std::collections::BTreeSet;

use egregore_factory_rules::daemon::comment_handover::AgentMarker;
use egregore_factory_rules::daemon::effect::{LaunchIntent, ReplacedWork, Replacement};
use egregore_factory_rules::daemon::repair_fingerprint::RepairFingerprint;
use egregore_factory_rules::daemon::roles::PoolEntry;
use egregore_factory_rules::daemon::stall::{LabelledAgent, StallReport, resume_message, send_back_comment};
use egregore_factory_rules::daemon::world::{PassOverlay, WorldSnapshot};
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::error::Error;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    AgentLaunchSpec, AgentWork, IssueId, NotResumedCause, StallOutcome, StallQuestion, StalledRun,
};

use super::launch::{AgentCheckout, RepairTarget};
use super::{Applied, Executor, Failure, Outcome, PassSummary, attempt};
use crate::prompts::{assemble_stalled_repair_prompt, render_earlier_agent_section};
use crate::servitor::Servitor;

impl Executor<'_> {
    /// Records the stall and stops the agent's terminal. Its issue stays claimed, and the next pass follows the stall up.
    ///
    /// The record comes first, so that a pass that ends in between leaves a stall to follow up rather than a claimed
    /// issue without an agent.
    pub(super) fn stop_agent(
        &self,
        report: &StallReport,
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let agent = &report.observation.agent;
        let terminal = &agent.terminal;
        let last_message = self.last_message(agent)?;
        let stalled = self.deps.ledger.record_stall(terminal, &report.record(last_message), self.now_epoch_secs);
        attempt("record stall", stalled)?;
        attempt("stop stalled agent", self.deps.launcher.kill_and_remove(terminal))?;
        self.end_run(terminal, "stalled")?;
        overlay.stop_stalled(terminal);
        self.log(&DaemonEvent::AgentStopped { report })?;
        summary.stopped.push(terminal.clone());
        Ok(Applied::Done)
    }

    /// Returns the last message `agent` wrote, or `None` when it reported no session or its transcript cannot be read.
    fn last_message(&self, agent: &LabelledAgent) -> Outcome<Option<String>> {
        let session = attempt("read session", self.deps.ledger.run_session(&agent.terminal))?;
        let Some(session) = session else { return Ok(None) };
        let read = self.deps.launcher.last_message(&session);
        let read = self.deps.tolerate(Some(&agent.repo), "read last message", read);
        Ok(attempt("write daemon log", read)?.flatten())
    }

    /// Closes the terminal of `stalled` when the stop that recorded the stall did not.
    pub(super) fn close_stalled(
        &self,
        stalled: &StalledRun,
        snapshot: &WorldSnapshot,
        overlay: &mut PassOverlay,
    ) -> Outcome<()> {
        let terminal = &stalled.run.terminal;
        let is_open = snapshot.terminals.iter().any(|listed| stalled.ran_in(listed));
        if !is_open || overlay.killed_terminals.contains(terminal) {
            return Ok(());
        }
        attempt("stop stalled agent", self.deps.launcher.kill_and_remove(terminal))?;
        self.end_run(terminal, "stalled")?;
        overlay.close_terminals(std::slice::from_ref(terminal));
        Ok(())
    }

    /// Returns the fingerprint of the work of `stalled`, which every stall that gets a follow-up has.
    pub(super) fn stalled_fingerprint(&self, stalled: &StalledRun) -> Outcome<Fingerprint> {
        let missing = || Error::Validation(format!("the stalled run in {} has no fingerprint", stalled.run.terminal));
        attempt("read fingerprint", stalled.run.fingerprint.clone().ok_or_else(missing))
    }

    /// Builds the launch that continues the session of `stalled` in `checkout`. The agent keeps its name when no other
    /// agent took it, so that what the board addressed to it still arrives.
    pub(super) fn resumed_agent(
        &self,
        stalled: &StalledRun,
        work: &AgentWork,
        title: &str,
        checkout: AgentCheckout,
        entry: &PoolEntry,
        taken: &BTreeSet<String>,
    ) -> Outcome<AgentLaunchSpec> {
        let run = &stalled.run;
        let project = self.project(&run.repo)?;
        let mut servitor = match work {
            AgentWork::Spec(issue) | AgentWork::Implement(issue) | AgentWork::Review(issue) => {
                Servitor::for_issue(issue, title, taken)
            }
            AgentWork::Repair { pr_number } => Servitor::for_pull_request(*pr_number, title, taken),
        };
        if !taken.contains(&run.agent) {
            servitor.name.clone_from(&run.agent);
        }
        let mut entry = entry.clone();
        entry.model = run.model.clone().unwrap_or(entry.model);
        entry.effort = run.effort.clone().unwrap_or(entry.effort);
        let message = resume_message(stalled, self.config.max_session_stalls);
        let spec = self.launch_spec(project, servitor, &entry, work, message, checkout)?;
        Ok(AgentLaunchSpec { resume: run.session.clone(), ..spec })
    }

    /// Builds the launch of the new agent in `replacement`, or `None` when its worktree does not open.
    pub(super) fn replacing_agent(
        &self,
        replacement: &Replacement,
        snapshot: &WorldSnapshot,
        overlay: &PassOverlay,
    ) -> Outcome<Option<AgentLaunchSpec>> {
        let Replacement { stalled, work, note } = replacement;
        let earlier_agent = render_earlier_agent_section(stalled, note.as_deref());
        match work {
            ReplacedWork::Issue { plan, denial } => {
                let (stage, denial) = (stalled.run.stage, denial.as_deref());
                self.issue_agent(plan, stage, denial, Some(&earlier_agent), snapshot, overlay).map(Some)
            }
            ReplacedWork::PullRequest { pr, issue, checkout, entry } => {
                let repo = &stalled.run.repo;
                let target = RepairTarget {
                    repo,
                    pr_number: pr.number,
                    title: &pr.title,
                    head_ref: &pr.head_ref,
                    issue: issue.as_ref(),
                };
                let fingerprint = RepairFingerprint::Stored(self.stalled_fingerprint(stalled)?);
                let Some(site) = self.open_repair_site(&target, &fingerprint, checkout.as_deref())? else {
                    return Ok(None);
                };
                let prompt = |worktree: &_, signature: &_| {
                    assemble_stalled_repair_prompt(repo, pr, &earlier_agent, worktree, signature)
                };
                self.repair_spec(&target, site, entry, snapshot, overlay, prompt).map(Some)
            }
        }
    }

    /// Closes the terminal of a new agent that the harness refused, if it stayed. The terminal carries the fingerprint of
    /// the work, so it would pass for an agent that took the work over.
    pub(super) fn close_refused(&self, name: &str) -> Outcome<()> {
        let listed = attempt("list terminals", self.deps.launcher.list_terminals())?;
        match listed.iter().find(|terminal| terminal.name.as_deref() == Some(name)) {
            Some(refused) => attempt("close refused agent", self.deps.launcher.kill_and_remove(&refused.address)),
            None => Ok(()),
        }
    }

    /// Records that the harness did not continue the session of `launch`, so that the next pass starts a new agent. After
    /// the first timeout, the next pass resumes the session once more, because a machine under load starts it slowly.
    pub(super) fn follow_failed_resume(
        &self,
        launch: &LaunchIntent,
        reason: &str,
        cause: NotResumedCause,
        overlay: &mut PassOverlay,
    ) -> Outcome<Applied> {
        let LaunchIntent::Resume { stalled, .. } = launch else {
            let error = Error::Validation(format!("a new session was not resumed: {reason}"));
            return Err(Failure { call: "launch agent", error });
        };
        if cause == NotResumedCause::StartTimeout && stalled.resume_timeouts == 0 {
            attempt("record slow resume", self.deps.ledger.record_resume_timeout(stalled.id))?;
        } else {
            attempt("record failed resume", self.deps.ledger.record_resume_failure(stalled.id, reason))?;
            overlay.lose_session(stalled.id);
        }
        overlay.fail_resume(&stalled.run.harness);
        self.log(&DaemonEvent::SessionNotResumed { agent: &LabelledAgent::of_run(&stalled.run), reason })?;
        Ok(Applied::Deferred)
    }

    /// Asks the operator what becomes of the work of `stalled`, which nothing takes until they answer.
    pub(super) fn ask_about_stall(
        &self,
        stalled: &StalledRun,
        question: &StallQuestion,
        snapshot: &WorldSnapshot,
        overlay: &mut PassOverlay,
    ) -> Outcome<Applied> {
        self.close_stalled(stalled, snapshot, overlay)?;
        let thread = attempt("ask about stall", self.deps.board.ask_about_stall(question, self.now_epoch_secs))?;
        attempt("record stall question", self.deps.ledger.record_stall_question(stalled.id, &thread))?;
        self.log(&DaemonEvent::StallAsked { agent: &LabelledAgent::of_run(&stalled.run), thread: &thread })?;
        overlay.ask_about_stall(stalled.id, thread);
        Ok(Applied::Done)
    }

    /// Ends the stall of work that no longer needs the agent, and withdraws the question about it.
    pub(super) fn withdraw_stall(
        &self,
        stalled: &StalledRun,
        snapshot: &WorldSnapshot,
        overlay: &mut PassOverlay,
    ) -> Outcome<Applied> {
        self.close_stalled(stalled, snapshot, overlay)?;
        if let Some(thread) = &stalled.thread {
            let why = "The work moved on without an answer, so egregore no longer asks.";
            let withdrawn = self.deps.board.withdraw_question(thread, why, self.now_epoch_secs);
            attempt("withdraw stall question", withdrawn)?;
        }
        self.end_stall(stalled, StallOutcome::Withdrawn, overlay)?;
        Ok(Applied::Done)
    }

    /// Releases the issue of `stalled` with a report and the operator's `note` as a comment. The stall stays open, so that
    /// the next pass can keep agents off an open pull request of the issue.
    pub(super) fn send_back_stalled(
        &self,
        stalled: &StalledRun,
        issue: &IssueId,
        note: &str,
        snapshot: &WorldSnapshot,
        overlay: &mut PassOverlay,
    ) -> Outcome<Applied> {
        self.close_stalled(stalled, snapshot, overlay)?;
        // Sign the report so comment handover takes it for the stopped agent's own comment, not work for a new one.
        let signed = format!("{}\n\n{}", send_back_comment(stalled, note), AgentMarker::for_issue(issue));
        attempt("release stalled issue", self.project(&stalled.run.repo)?.tracker.drop_claim(issue, &signed))?;
        attempt("record issue sent back", self.deps.ledger.record_sent_back(stalled.id))?;
        self.note_stall_end(stalled, StallOutcome::SentBack, overlay)?;
        Ok(Applied::Done)
    }

    pub(super) fn end_stall(
        &self,
        stalled: &StalledRun,
        outcome: StallOutcome,
        overlay: &mut PassOverlay,
    ) -> Outcome<()> {
        attempt("record stall end", self.deps.ledger.end_stall(stalled.id, outcome, self.now_epoch_secs))?;
        self.note_stall_end(stalled, outcome, overlay)
    }

    fn note_stall_end(&self, stalled: &StalledRun, outcome: StallOutcome, overlay: &mut PassOverlay) -> Outcome<()> {
        overlay.end_stall(stalled.id, outcome);
        self.log(&DaemonEvent::StallEnded { agent: &LabelledAgent::of_run(&stalled.run), outcome })
    }
}

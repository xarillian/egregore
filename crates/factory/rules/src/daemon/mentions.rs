//! Who hears the agents the operator names with `@` in a reply.
//!
//! A name is the agent's work, such as `@issue-528` or `@pr-12`, so a reply that waits reaches whichever agent takes the
//! work next. The ledger records a hearing under that name for the same reason.

use std::collections::BTreeSet;

use egregore_contracts::board_name;
use egregore_contracts::ids::ISSUE_SLUG_PREFIX;

use crate::aeon::AEON_TERMINAL_NAME;
use crate::daemon::comment_handover::AgentMarker;
use crate::daemon::effect::{EffectKey, EffectKind, issue_subject, pr_subject};
use crate::daemon::implementing_agent::is_errored;
use crate::daemon::work_state::{issue_of_agent, issue_of_pull_request};
use crate::daemon::world::{
    MentionedIssue, ProjectWorld, REPO_LABEL, WorldSnapshot, WorldView, fingerprint_of, is_reviewer,
};
use crate::ports::{AgentStage, ArchonWorktree, IssueId, Letter, Mention, OpenPullRequest, RepoId, TerminalInfo};

/// The work a mention names in one project.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum MentionedWork {
    Issue(RepoId, IssueId),
    PullRequest(RepoId, u64),
}

impl MentionedWork {
    /// Returns the work `name` names in `project`, or `None` when the project's tracker has no such identifier.
    fn parse(name: &str, project: &ProjectWorld) -> Option<Self> {
        let repo = project.repo.clone();
        if let Some(number) = name.strip_prefix("pr-") {
            return Some(Self::PullRequest(repo, number.parse().ok()?));
        }
        let issue = IssueId::parse_for_tracker(name.strip_prefix(ISSUE_SLUG_PREFIX)?, project.tracker).ok()?;
        Some(Self::Issue(repo, issue))
    }

    #[must_use]
    pub const fn repo(&self) -> &RepoId {
        match self {
            Self::Issue(repo, _) | Self::PullRequest(repo, _) => repo,
        }
    }

    /// Returns the ledger subject that a hearing and a notice are recorded under. It leaves out the project, so that a
    /// mention stays heard once the daemon no longer polls the project that it went to.
    #[must_use]
    pub fn subject(&self) -> String {
        format!("@{}", self.name())
    }

    /// Returns the subject with the project, which older entries of the ledger are recorded under.
    fn subject_in_project(&self) -> String {
        match self {
            Self::Issue(repo, issue) => issue_subject(repo, issue),
            Self::PullRequest(repo, number) => pr_subject(repo, *number),
        }
    }

    /// Returns the name the operator types after the `@`.
    #[must_use]
    pub fn name(&self) -> String {
        let marker = match self {
            Self::Issue(_, issue) => AgentMarker::for_issue(issue),
            Self::PullRequest(_, number) => AgentMarker::for_pull_request(*number),
        };
        marker.name().to_owned()
    }

    /// Returns whether the name stands for the same work in every project that has it. A Linear team can serve several
    /// repositories, and its identifiers name one issue in all of them. Other trackers number the issues of each project
    /// on their own.
    const fn is_same_in_every_project(&self) -> bool {
        matches!(self, Self::Issue(_, IssueId::Linear(_)))
    }

    /// Returns whether the work is open in `project`, or `None` when its listing was not read.
    fn is_open(&self, project: &ProjectWorld) -> Option<bool> {
        match self {
            Self::Issue(_, issue) => project.issues.as_ref().map(|_| project.listed_issue(issue).is_some()),
            Self::PullRequest(_, number) => {
                project.open_prs.as_ref().map(|_| project.open_pull_request(*number).is_some())
            }
        }
    }
}

/// Why no agent took a mention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unheard {
    /// The next agent on the work gets the reply.
    Waits,
    /// A spec agent works on the issue's spec, so the implementing agent gets the reply.
    SpecAgentWorks,
    /// The work is closed, so no agent gets the reply.
    Closed,
}

/// What becomes of a mention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reception<'a> {
    Agent(&'a TerminalInfo),
    /// The archon that owns the branch of the pull request, which reads the reply in its mailbox.
    Archon(&'a ArchonWorktree),
    Unheard(Unheard),
    /// The state of the issue in the thread's project was not read.
    Unread,
}

/// What egregore replies in the thread when no agent took a mention.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionNotice {
    pub work: MentionedWork,
    /// The board thread that holds the reply.
    pub thread: String,
    /// The letter that carries the reply.
    pub letter: String,
    /// The id of the reply on the board.
    pub message: String,
    pub unheard: Unheard,
}

impl MentionNotice {
    /// Returns the key that keeps the notice from being posted twice.
    #[must_use]
    pub fn key(&self) -> EffectKey {
        mention_notice_key(&self.work.subject(), &self.letter)
    }

    #[must_use]
    pub fn text(&self) -> String {
        let work = match &self.work {
            MentionedWork::Issue(_, issue) => issue.to_string(),
            MentionedWork::PullRequest(_, number) => format!("#{number}"),
        };
        match self.unheard {
            Unheard::Waits => format!("No agent is working on {work}. The next one gets this reply."),
            Unheard::SpecAgentWorks => {
                format!("A spec agent is working on the spec of {work}. The implementing agent gets this reply.")
            }
            Unheard::Closed => format!("{work} is closed. No agent received this."),
        }
    }
}

/// Returns the key recording that the operator heard no agent took the mention in `letter` of the work under `subject`.
#[must_use]
pub fn mention_notice_key(subject: &str, letter: &str) -> EffectKey {
    EffectKey { kind: EffectKind::MentionNotice, subject: subject.to_owned(), event: letter.to_owned() }
}

/// Returns every ledger subject that a hearing of `name` in `mention` may be recorded under. Empty when `name` reaches no
/// agent the daemon runs.
#[must_use]
pub fn subjects_of(snapshot: &WorldSnapshot, mention: &Mention, name: &str) -> Vec<String> {
    if name == AEON_TERMINAL_NAME {
        return vec![AEON_TERMINAL_NAME.to_owned()];
    }
    let candidates = candidates(snapshot, mention, name);
    let subject = candidates.first().map(|(_, work)| work.subject());
    subject.into_iter().chain(candidates.iter().map(|(_, work)| work.subject_in_project())).collect()
}

/// Returns the letter of each mention that a live agent takes, under that agent's board name.
#[must_use]
pub fn mention_letters(world: &WorldView<'_>) -> Vec<(String, Letter)> {
    let mut letters = Vec::new();
    for (mention, name) in named_mentions(world) {
        let reader = if name == AEON_TERMINAL_NAME {
            Some((AEON_TERMINAL_NAME, AEON_TERMINAL_NAME.to_owned()))
        } else {
            match resolve(world, mention, name) {
                Some((work, Reception::Agent(terminal))) => board_name(terminal).zip(Some(work.subject())),
                Some((_, Reception::Archon(_) | Reception::Unheard(_) | Reception::Unread)) | None => None,
            }
        };
        if let Some((agent, subject)) = reader {
            letters.push((agent.to_owned(), addressed(mention, subject)));
        }
    }
    letters
}

/// Returns the letter of each mention of work that an archon owns, with the archon's worktree.
pub(crate) fn archon_letters<'a>(world: &WorldView<'a>) -> Vec<(&'a ArchonWorktree, Letter)> {
    let owned = named_mentions(world).filter_map(|(mention, name)| match resolve(world, mention, name)? {
        (_, Reception::Archon(owned)) if world.is_paused_work(&owned.fingerprint) => None,
        (work, Reception::Archon(owned)) => Some((owned, addressed(mention, work.subject()))),
        (_, Reception::Agent(_) | Reception::Unheard(_) | Reception::Unread) => None,
    });
    owned.collect()
}

fn addressed(mention: &Mention, subject: String) -> Letter {
    Letter { addressees: BTreeSet::from([subject]), ..mention.letter.clone() }
}

/// Returns each unheard mention with each name in it.
fn named_mentions<'a>(world: &WorldView<'a>) -> impl Iterator<Item = (&'a Mention, &'a String)> + use<'a> {
    world.ledger.mentions.iter().flat_map(|mention| mention.names.iter().map(move |name| (mention, name)))
}

/// Returns the issues of `project` that the tracker has to look up before a mention of them gets an answer or reaches an
/// agent. A mention with a notice needs no other answer, so its issue counts only while an agent or an archon does the
/// work in some project.
#[must_use]
pub fn issues_to_look_up(world: &WorldView<'_>, project: &ProjectWorld) -> BTreeSet<IssueId> {
    let unread = named_mentions(world).filter_map(|(mention, name)| match resolve(world, mention, name)? {
        (MentionedWork::Issue(repo, issue), Reception::Unread) if repo == project.repo => {
            (!has_notice(world, mention, name) || has_taker(world, mention, name)).then_some(issue)
        }
        _ => None,
    });
    unread.collect()
}

/// Returns the notices for the mentions that no agent took, leaving out those already posted.
#[must_use]
pub fn mention_notices(world: &WorldView<'_>) -> Vec<MentionNotice> {
    let unanswered = named_mentions(world).filter(|(mention, name)| !has_notice(world, mention, name));
    let notices = unanswered.filter_map(|(mention, name)| match resolve(world, mention, name)? {
        (work, Reception::Unheard(unheard)) => Some(MentionNotice {
            work,
            thread: mention.letter.subject.clone(),
            letter: mention.letter.id.clone(),
            message: mention.message.clone(),
            unheard,
        }),
        (_, Reception::Agent(_) | Reception::Archon(_) | Reception::Unread) => None,
    });
    notices.collect()
}

/// Returns the work of each live agent that a mention reaches, in the order of the terminals.
#[must_use]
pub fn mentionable_work(world: &WorldView<'_>) -> Vec<MentionedWork> {
    let mut reached: Vec<MentionedWork> = Vec::new();
    for work in world.active_terminals().filter_map(|terminal| work_of_agent(world, terminal)) {
        if !reached.contains(&work) && live_agent(world, &work).is_some() {
            reached.push(work);
        }
    }
    reached
}

/// Returns whether the thread already has the notice that no agent took `name` in `mention`.
fn has_notice(world: &WorldView<'_>, mention: &Mention, name: &str) -> bool {
    let posted =
        |subject: &String| world.ledger.mention_notices.contains(&mention_notice_key(subject, &mention.letter.id));
    subjects_of(world.snapshot, mention, name).iter().any(posted)
}

/// Returns the work `name` stands for in `mention`, and what becomes of the mention. `None` when `name` names no work, or
/// when a listing that decides the project was not read.
///
/// The project is the thread's own when it has the issue, open or closed. Else it is the first one where a live agent or
/// an archon does that work or where the work is open, starting with the thread's project. With no such project, it is
/// the first one. For work that is the same in every project, an agent or an archon in any of them comes before
/// these rules.
fn resolve<'a>(world: &WorldView<'a>, mention: &Mention, name: &str) -> Option<(MentionedWork, Reception<'a>)> {
    let of_thread = thread_project(world.snapshot, mention).map(|project| &project.repo);
    let candidates = candidates(world.snapshot, mention, name);
    if let Some(taken) = taker_of_shared(world, &candidates) {
        return Some(taken);
    }
    for (project, work) in &candidates {
        if let Some(taken) = taker(world, project, work) {
            return Some((work.clone(), taken));
        }
        if work.is_open(project)? {
            return Some((work.clone(), Reception::Unheard(unheard_while_open(world, work))));
        }
        if Some(&project.repo) == of_thread
            && let Some(reception) = looked_up_reception(world, project, work)
        {
            return Some((work.clone(), reception));
        }
    }
    let (project, work) = candidates.into_iter().next()?;
    let reception = match &work {
        MentionedWork::PullRequest(..) => Reception::Unheard(Unheard::Closed),
        MentionedWork::Issue(..) => {
            looked_up_reception(world, project, &work).unwrap_or(Reception::Unheard(Unheard::Waits))
        }
    };
    Some((work, reception))
}

/// Returns whether an agent or an archon in any project does the work `name` names.
fn has_taker(world: &WorldView<'_>, mention: &Mention, name: &str) -> bool {
    candidates(world.snapshot, mention, name).iter().any(|(project, work)| taker(world, project, work).is_some())
}

/// Returns the agent, or else the archon, that does `work` in `project`.
fn taker<'a>(world: &WorldView<'a>, project: &ProjectWorld, work: &MentionedWork) -> Option<Reception<'a>> {
    live_agent(world, work).map(Reception::Agent).or_else(|| owning_archon(world, project, work).map(Reception::Archon))
}

/// Returns what becomes of a mention of `work` that no agent does and that the open listing of `project` leaves out.
/// `None` when the tracker does not know the issue, and for a pull request, which no tracker is asked about.
fn looked_up_reception<'a>(
    world: &WorldView<'a>,
    project: &ProjectWorld,
    work: &MentionedWork,
) -> Option<Reception<'a>> {
    let MentionedWork::Issue(_, issue) = work else { return None };
    match project.mentioned_issues.as_ref().and_then(|looked_up| looked_up.get(issue)) {
        Some(MentionedIssue::Closed) => Some(Reception::Unheard(Unheard::Closed)),
        Some(MentionedIssue::Open) => Some(Reception::Unheard(unheard_while_open(world, work))),
        Some(MentionedIssue::Unknown) => None,
        None => Some(Reception::Unread),
    }
}

/// Returns who takes a mention of the candidates that are the same in every project: a live agent in any project, else an
/// archon.
fn taker_of_shared<'a>(
    world: &WorldView<'a>,
    candidates: &[(&ProjectWorld, MentionedWork)],
) -> Option<(MentionedWork, Reception<'a>)> {
    let shared = candidates.iter().filter(|(_, work)| work.is_same_in_every_project());
    let agent = shared.clone().find_map(|(_, work)| Some((work, Reception::Agent(live_agent(world, work)?))));
    let archon = || {
        shared.clone().find_map(|(project, work)| Some((work, Reception::Archon(owning_archon(world, project, work)?))))
    };
    let (work, reception) = agent.or_else(archon)?;
    Some((work.clone(), reception))
}

/// Returns why no agent took a mention of `work`, which is open.
fn unheard_while_open(world: &WorldView<'_>, work: &MentionedWork) -> Unheard {
    if has_spec_agent_at_work(world, work) { Unheard::SpecAgentWorks } else { Unheard::Waits }
}

/// Returns whether a spec agent works on the submitted spec of `work`, or has a denied one to revise, in any project
/// where the work is the same. The agent of a paused issue revises nothing until a resume.
fn has_spec_agent_at_work(world: &WorldView<'_>, work: &MentionedWork) -> bool {
    let MentionedWork::Issue(repo, issue) = work else { return false };
    let mut projects = world.snapshot.projects.iter().map(|project| &project.repo);
    projects.any(|of| (of == repo || work.is_same_in_every_project()) && is_spec_agent_at_work(world, of, issue))
}

fn is_spec_agent_at_work(world: &WorldView<'_>, repo: &RepoId, issue: &IssueId) -> bool {
    let Some(spec) = world.awaiting_handover(repo, issue) else { return false };
    let is_running = |agent: &TerminalInfo| !agent.status_state.is_empty() && !is_errored(agent);
    let revises = spec.denied_ruling().is_some() && !world.is_paused(repo, issue);
    let has_work = |agent: &TerminalInfo| revises || world.is_terminal_mid_turn(agent);
    world.agents_on(repo, issue, AgentStage::Spec).any(|agent| is_running(agent) && has_work(agent))
}

/// Returns the work `name` names in each project, the thread's project first and the others in config order.
fn candidates<'a>(
    snapshot: &'a WorldSnapshot,
    mention: &Mention,
    name: &str,
) -> Vec<(&'a ProjectWorld, MentionedWork)> {
    let of_thread = thread_project(snapshot, mention).map(|project| &project.repo);
    let mut projects: Vec<&ProjectWorld> = snapshot.projects.iter().collect();
    projects.sort_by_key(|project| Some(&project.repo) != of_thread);
    projects.into_iter().filter_map(|project| Some((project, MentionedWork::parse(name, project)?))).collect()
}

/// Returns the project whose issue or pull request the thread is about, else the one whose board holds the thread.
fn thread_project<'a>(snapshot: &'a WorldSnapshot, mention: &Mention) -> Option<&'a ProjectWorld> {
    let parent = mention.parent_ref.as_deref().unwrap_or_default();
    let of_parent = snapshot.projects.iter().filter(|project| parent_names_project(parent, project));
    // One repository's name can start another's, and a Linear reference has no separator after it.
    of_parent
        .max_by_key(|project| project.repo.to_string().len())
        .or_else(|| snapshot.projects.iter().find(|project| project.repo.board_slug() == mention.board))
}

fn parent_names_project(parent: &str, project: &ProjectWorld) -> bool {
    let Some(rest) = parent.strip_prefix(&project.repo.to_string()) else {
        return false;
    };
    let is_number = |digits: &str| !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit());
    rest.is_empty()
        || rest.strip_prefix('#').is_some_and(is_number)
        || IssueId::parse_for_tracker(rest, project.tracker).is_ok()
}

/// Returns the live agent that does `work`. An agent whose issue has a submitted spec has finished, so the implementing
/// agent hears the reply instead.
fn live_agent<'a>(world: &WorldView<'a>, work: &MentionedWork) -> Option<&'a TerminalInfo> {
    let agents: Vec<&TerminalInfo> = match work {
        MentionedWork::Issue(repo, issue) => {
            let does = |terminal: &&TerminalInfo| {
                !is_reviewer(terminal)
                    && issue_of_agent(world, terminal).is_some_and(|(of, own)| of == *repo && own == *issue)
            };
            world.active_terminals().filter(|terminal| !terminal.status_state.is_empty()).filter(does).collect()
        }
        MentionedWork::PullRequest(repo, number) => {
            let listed = world.project(repo).and_then(|project| project.open_pull_request(*number));
            let fingerprint = listed
                .and_then(|pr| world.pr_fingerprint(repo, pr))
                .or_else(|| world.own_fingerprint(repo, *number))?;
            world.live_agents_with(fingerprint).collect()
        }
    };
    let has_finished = |terminal: &TerminalInfo| {
        issue_of_agent(world, terminal).is_some_and(|(repo, issue)| world.awaiting_handover(&repo, &issue).is_some())
    };
    agents
        .into_iter()
        .filter(|terminal| board_name(terminal).is_some() && !has_finished(terminal))
        .min_by_key(|terminal| (is_errored(terminal), &terminal.address))
}

/// Returns the worktree of the archon that owns an open pull request of `work`, or `None` when the archon may no longer
/// change the project.
fn owning_archon<'a>(
    world: &WorldView<'a>,
    project: &ProjectWorld,
    work: &MentionedWork,
) -> Option<&'a ArchonWorktree> {
    let belongs = |pr: &&OpenPullRequest| match work {
        MentionedWork::PullRequest(_, number) => pr.number == *number,
        MentionedWork::Issue(_, issue) => issue_of_pull_request(world, project, pr).as_ref() == Some(issue),
    };
    let mut open = project.open_prs.as_ref()?.iter().filter(belongs);
    open.find_map(|pr| world.archon_worktree_of(&project.repo, pr)).filter(|owned| !world.is_barred(owned))
}

/// Returns the work the agent in `terminal` does: its issue, else the pull request its fingerprint is stored for.
fn work_of_agent(world: &WorldView<'_>, terminal: &TerminalInfo) -> Option<MentionedWork> {
    if let Some((repo, issue)) = issue_of_agent(world, terminal) {
        return Some(MentionedWork::Issue(repo, issue));
    }
    let repo = RepoId::parse(terminal.labels.get(REPO_LABEL)?).ok()?;
    let fingerprint = fingerprint_of(terminal)?;
    let number = world.pull_request_of_fingerprint(&repo, &fingerprint)?;
    Some(MentionedWork::PullRequest(repo, number))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::iter;
    use std::path::PathBuf;

    use proptest::prelude::*;
    use proptest::sample::select;

    use super::{
        MentionedWork, Reception, Unheard, issues_to_look_up, mention_letters, mention_notice_key, mentionable_work,
        resolve, subjects_of,
    };
    use crate::config::TrackerKind;
    use crate::daemon::effect::Effect;
    use crate::daemon::overrule::is_overruled;
    use crate::daemon::reconciler::{BoardMailDelivery, MentionNotices, Reconciler as _};
    use crate::daemon::world::testing::{empty_project, passed_pr, paused_issue, queued_issue};
    use crate::daemon::world::{
        FINGERPRINT_LABEL, HARNESS_LABEL, ISSUE_LABEL, LedgerSnapshot, MentionedIssue, Observed, PassOverlay,
        REPO_LABEL, STAGE_LABEL, SubmittedSpec, WorldDiff, WorldSnapshot, WorldView,
    };
    use crate::daemon::{DaemonConfig, QueuedIssue};
    use crate::fingerprint::Fingerprint;
    use crate::ports::{
        AgentStage, ArchonWorktree, IssueId, Letter, Mention, OpenPullRequest, RepoId, SpecReview, SpecRuling,
        SpecVerdict, Stage, TerminalActivity, TerminalInfo,
    };

    const PROJECTS: [&str; 3] = ["acme/app", "acme/app-web", "acme/other"];

    fn repo(name: &str) -> RepoId {
        RepoId::parse(name).expect("repo")
    }

    fn mention(board: &str, parent_ref: Option<&str>) -> Mention {
        let letter = Letter {
            id: "event 1".to_owned(),
            subject: "thr-1".to_owned(),
            about: String::new(),
            text: String::new(),
            addressees: BTreeSet::new(),
        };
        let parent_ref = parent_ref.map(str::to_owned);
        Mention { letter, message: "msg-1".to_owned(), names: BTreeSet::new(), board: board.to_owned(), parent_ref }
    }

    fn agent(project: &str, issue: &str) -> TerminalInfo {
        TerminalInfo {
            address: format!("t-{project}"),
            name: Some(format!("agent-{project}")),
            cwd: PathBuf::from("/"),
            status_state: "working".to_owned(),
            labels: BTreeMap::from([
                (HARNESS_LABEL.to_owned(), "claude".to_owned()),
                (REPO_LABEL.to_owned(), project.to_owned()),
                (ISSUE_LABEL.to_owned(), issue.to_owned()),
            ]),
            activity: TerminalActivity::default(),
        }
    }

    fn spec_agent(project: &str, issue: &str) -> TerminalInfo {
        let mut agent = agent(project, issue);
        agent.labels.insert(STAGE_LABEL.to_owned(), AgentStage::Spec.as_str().to_owned());
        agent
    }

    fn listed(project: &str, issue_id: IssueId) -> QueuedIssue {
        queued_issue(repo(project), issue_id, Stage::Ready)
    }

    fn world(terminals: Vec<TerminalInfo>) -> WorldSnapshot {
        let projects = PROJECTS.map(|name| empty_project(repo(name))).into();
        WorldSnapshot { projects, terminals, current_hour: 0, now_epoch_secs: 1_000 }
    }

    /// Returns the project a mention of `name` goes to, and the terminal that takes it or why none does.
    fn resolved(snapshot: &WorldSnapshot, mention: &Mention, name: &str) -> Option<(String, String)> {
        seen("", snapshot, &LedgerSnapshot::default(), |view| described(view, mention, name))
    }

    /// Returns what `look` sees of `snapshot` and `ledger` under the machine config `machine`.
    fn seen<T>(
        machine: &str,
        snapshot: &WorldSnapshot,
        ledger: &LedgerSnapshot,
        look: impl FnOnce(&WorldView<'_>) -> T,
    ) -> T {
        let config = DaemonConfig::parse(machine).expect("config");
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        look(&WorldView { config: &config, snapshot, diff: &diff, ledger, overlay: &overlay })
    }

    fn described(view: &WorldView<'_>, mention: &Mention, name: &str) -> Option<(String, String)> {
        let (work, reception) = resolve(view, mention, name)?;
        let reception = match reception {
            Reception::Agent(terminal) => terminal.address.clone(),
            Reception::Archon(owned) => owned.archon.clone(),
            Reception::Unheard(Unheard::Waits) => "waits".to_owned(),
            Reception::Unheard(Unheard::SpecAgentWorks) => "spec agent works".to_owned(),
            Reception::Unheard(Unheard::Closed) => "closed".to_owned(),
            Reception::Unread => "unread".to_owned(),
        };
        Some((work.repo().to_string(), reception))
    }

    /// Returns a mention of `names` on a thread about `acme/app#3`.
    fn naming(names: &[&str]) -> Mention {
        let names = names.iter().map(|name| (*name).to_owned()).collect();
        Mention { names, ..mention("general", Some("acme/app#3")) }
    }

    /// Returns a ledger in which no agent heard a mention of `names`.
    fn unheard(names: &[&str]) -> LedgerSnapshot {
        LedgerSnapshot { mentions: vec![naming(names)], ..LedgerSnapshot::default() }
    }

    /// Returns a ledger in which the spec of `acme/app#12` waits for its implementing agent.
    fn awaiting_implementation(ledger: LedgerSnapshot) -> LedgerSnapshot {
        with_spec(ledger, "acme/app", IssueId::GitHub(12), SpecReview::WithAeon)
    }

    /// Returns a ledger in which the submitted spec of `issue` in `project` stands at `review`.
    fn with_spec(ledger: LedgerSnapshot, project: &str, issue: IssueId, review: SpecReview) -> LedgerSnapshot {
        let spec = SubmittedSpec { episode: 1, revision: 1, review, delivered: BTreeSet::new() };
        let awaiting_handover = BTreeMap::from([((repo(project), issue), spec)]);
        LedgerSnapshot { awaiting_handover, ..ledger }
    }

    /// Returns the texts of the notices a pass posts, in order.
    fn notice_texts(snapshot: &WorldSnapshot, ledger: &LedgerSnapshot) -> Vec<String> {
        let intents = seen("", snapshot, ledger, |view| MentionNotices.reconcile(view));
        let texts = intents.into_iter().map(|intent| {
            let Effect::PostMentionNotice(notice) = &intent.effect else { panic!("not a notice: {intent:?}") };
            notice.text()
        });
        texts.collect()
    }

    #[test]
    fn the_aeon_and_the_agent_of_an_issue_each_get_a_letter_recorded_under_what_the_name_stands_for() {
        // Setup
        let snapshot = world(vec![agent("acme/app", "#12")]);

        // Execute
        let letters = seen("", &snapshot, &unheard(&["aeon", "issue-12", "issue-13"]), mention_letters);

        // Assert
        let addressed: Vec<_> = letters.into_iter().map(|(to, letter)| (to, letter.addressees)).collect();
        let under = |subject: &str| BTreeSet::from([subject.to_owned()]);
        let expected = [("aeon", under("aeon")), ("agent-acme/app", under("@issue-12"))];
        assert_eq!(addressed, expected.map(|(to, subjects)| (to.to_owned(), subjects)));
    }

    #[test]
    fn a_hearing_is_looked_up_under_the_name_and_the_work_of_every_project_and_the_aeon_has_one_subject() {
        // Setup
        let snapshot = world(Vec::new());

        // Execute
        let subjects = ["aeon", "pr-7", "nobody"].map(|name| subjects_of(&snapshot, &naming(&[name]), name));

        // Assert
        let in_projects = PROJECTS.map(|project| format!("{project} pull request 7"));
        let of_pull_request = iter::once("@pr-7".to_owned()).chain(in_projects).collect();
        assert_eq!(subjects, [vec!["aeon".to_owned()], of_pull_request, Vec::new()]);
    }

    #[test]
    fn a_mention_no_agent_took_gets_the_notice_of_open_or_closed_work_until_that_notice_is_recorded() {
        // Setup
        let mut snapshot = world(Vec::new());
        snapshot.projects[0].issues = Observed::Fresh(vec![listed("acme/app", IssueId::GitHub(12))]);
        snapshot.projects[0].mentioned_issues =
            Observed::Fresh(BTreeMap::from([(IssueId::GitHub(13), MentionedIssue::Closed)]));
        let ledger = unheard(&["issue-12", "issue-13", "pr-7"]);
        let recorded = LedgerSnapshot {
            mention_notices: BTreeSet::from([mention_notice_key("@issue-12", "event 1")]),
            ..ledger.clone()
        };

        // Execute
        let (first, later) = (notice_texts(&snapshot, &ledger), notice_texts(&snapshot, &recorded));

        // Assert
        let expected = [
            "No agent is working on #12. The next one gets this reply.",
            "#13 is closed. No agent received this.",
            "#7 is closed. No agent received this.",
        ];
        assert_eq!(first, expected);
        assert_eq!(later, expected[1..]);
    }

    #[test]
    fn a_mention_of_an_issue_never_goes_to_the_reviewer_of_its_change() {
        // Setup
        let mut reviewer = agent("acme/app", "#12");
        reviewer.labels.insert(STAGE_LABEL.to_owned(), AgentStage::Review.as_str().to_owned());
        let mut snapshot = world(vec![reviewer]);
        snapshot.projects[0].issues = Observed::Fresh(vec![listed("acme/app", IssueId::GitHub(12))]);

        // Execute
        let taken_by = resolved(&snapshot, &naming(&["issue-12"]), "issue-12");

        // Assert
        assert_eq!(taken_by, Some(("acme/app".to_owned(), "waits".to_owned())));
    }

    #[test]
    fn the_notice_of_a_submitted_spec_names_the_spec_agent_only_while_that_agent_has_work_on_it() {
        // Setup
        let denied = || {
            SpecReview::Ruled(SpecRuling {
                verdict: SpecVerdict::Denied,
                by: "aeon".to_owned(),
                reason: "Say which file.".to_owned(),
                at: 900,
            })
        };
        let writer =
            |status: &str| vec![TerminalInfo { status_state: status.to_owned(), ..spec_agent("acme/app", "#12") }];
        let texts = |terminals: Vec<TerminalInfo>, review: SpecReview, ledger: LedgerSnapshot| {
            let mut snapshot = world(terminals);
            snapshot.projects[0].issues = Observed::Fresh(vec![listed("acme/app", IssueId::GitHub(12))]);
            notice_texts(&snapshot, &with_spec(ledger, "acme/app", IssueId::GitHub(12), review))
        };
        let notice = |terminals, review| texts(terminals, review, unheard(&["issue-12"]));
        let paused_notice = |terminals, review| {
            let issue_choices = paused_issue(repo("acme/app"), IssueId::GitHub(12));
            texts(terminals, review, LedgerSnapshot { issue_choices, ..unheard(&["issue-12"]) })
        };

        // Execute
        let working = [
            notice(writer("working"), SpecReview::WithAeon),
            notice(writer("working"), denied()),
            notice(writer("idle"), denied()),
            paused_notice(writer("working"), SpecReview::WithAeon),
        ];
        let without_work = [
            notice(writer("idle"), SpecReview::WithAeon),
            notice(writer("error"), denied()),
            notice(writer(""), denied()),
            notice(Vec::new(), denied()),
            paused_notice(writer("idle"), denied()),
            paused_notice(writer("idle"), SpecReview::WithAeon),
        ];

        // Assert
        let named = "A spec agent is working on the spec of #12. The implementing agent gets this reply.";
        assert_eq!(working, [[named]; 4]);
        let unnamed = "No agent is working on #12. The next one gets this reply.";
        assert_eq!(without_work, [[unnamed]; 6]);
    }

    #[test]
    fn a_mention_with_a_notice_is_looked_up_again_only_while_an_agent_elsewhere_would_hear_it() {
        // Setup
        let ledger = LedgerSnapshot {
            mention_notices: BTreeSet::from([mention_notice_key("@issue-12", "event 1")]),
            ..unheard(&["issue-12"])
        };
        let worlds = [world(Vec::new()), world(vec![agent("acme/other", "#12")])];

        // Execute
        let looked_up =
            worlds.map(|snapshot| seen("", &snapshot, &ledger, |view| issues_to_look_up(view, &snapshot.projects[0])));

        // Assert
        assert_eq!(looked_up, [BTreeSet::new(), BTreeSet::from([IssueId::GitHub(12)])]);
    }

    #[test]
    fn only_the_project_a_mention_goes_to_looks_up_an_issue_that_it_does_not_list() {
        // Setup
        let snapshot = world(Vec::new());
        let ledger = unheard(&["issue-12", "pr-7"]);

        // Execute
        let looked_up =
            seen("", &snapshot, &ledger, |view| [0, 1, 2].map(|at| issues_to_look_up(view, &snapshot.projects[at])));

        // Assert
        assert_eq!(looked_up, [BTreeSet::from([IssueId::GitHub(12)]), BTreeSet::new(), BTreeSet::new()]);
    }

    #[test]
    fn work_with_two_agents_is_listed_once_and_an_issue_whose_spec_is_submitted_is_not() {
        // Setup
        let fingerprint = Fingerprint::parse("fxldr-aaaaaa").expect("fingerprint");
        let second = TerminalInfo { address: "t-second".to_owned(), ..agent("acme/app", "#12") };
        let mut repairer = agent("acme/other", "");
        repairer.labels.remove(ISSUE_LABEL);
        repairer.labels.insert(FINGERPRINT_LABEL.to_owned(), fingerprint.to_string());
        let snapshot = world(vec![agent("acme/app", "#12"), second, repairer]);
        let ledger = LedgerSnapshot {
            pull_request_fingerprints: BTreeMap::from([((repo("acme/other"), 7), fingerprint)]),
            ..LedgerSnapshot::default()
        };

        // Execute
        let working = seen("", &snapshot, &ledger, mentionable_work);
        let submitted = seen("", &snapshot, &awaiting_implementation(ledger), mentionable_work);

        // Assert
        let issue = MentionedWork::Issue(repo("acme/app"), IssueId::GitHub(12));
        let pull_request = MentionedWork::PullRequest(repo("acme/other"), 7);
        assert_eq!(working, [issue, pull_request.clone()]);
        assert_eq!(submitted, [pull_request]);
    }

    #[test]
    fn a_mention_of_an_archons_pull_request_or_its_issue_goes_to_its_mailbox_while_it_may_change_the_project() {
        // Setup
        let mut snapshot = world(Vec::new());
        let pr = OpenPullRequest { body: "Closes #12".to_owned(), ..passed_pr(7, "fix/loader") };
        snapshot.projects[0].open_prs = Observed::Fresh(vec![passed_pr(6, "fix/other"), pr]);
        let fingerprint = Fingerprint::parse("fxldr-aaaaaa").expect("fingerprint");
        let ledger = LedgerSnapshot {
            fingerprints: BTreeMap::from([((repo("acme/app"), IssueId::GitHub(12)), fingerprint.clone())]),
            archon_worktrees: vec![ArchonWorktree {
                repo: repo("acme/app"),
                branch: "fix/loader".to_owned(),
                archon: "herald".to_owned(),
                path: PathBuf::from("/archons/herald/worktrees/fix-loader"),
                fingerprint,
            }],
            ..unheard(&["issue-12", "pr-6", "pr-7"])
        };
        let project = "[projects.\"acme/app\"]\npath = \"/repo\"\n[archons.herald]\n";
        let allowed = format!("{project}implement_in = [\"acme/app\"]\n");

        let paused = paused_issue(repo("acme/app"), IssueId::GitHub(12));

        // Execute
        let intents = seen(&allowed, &snapshot, &ledger, |view| BoardMailDelivery.reconcile(view));
        let overruled = seen(&allowed, &snapshot, &ledger, |view| {
            intents.iter().map(|intent| is_overruled(view, &paused, &BTreeMap::new(), intent)).collect::<Vec<_>>()
        });
        let barred = seen(project, &snapshot, &ledger, |view| BoardMailDelivery.reconcile(view));
        let barred_reception = seen(project, &snapshot, &ledger, |view| described(view, &naming(&[]), "pr-7"));

        // Assert
        let mailed: Vec<_> = intents
            .into_iter()
            .map(|intent| {
                let Effect::MailLetter { owned, letter } = &intent.effect else { panic!("not a letter: {intent:?}") };
                (owned.archon.clone(), letter.addressees.clone())
            })
            .collect();
        let under = |subject: &str| ("herald".to_owned(), BTreeSet::from([subject.to_owned()]));
        assert_eq!(mailed, [under("@issue-12"), under("@pr-7")]);
        assert_eq!(overruled, [true, true], "a pause during the pass keeps the letters back");
        assert_eq!(barred, []);
        assert_eq!(barred_reception, Some(("acme/app".to_owned(), "waits".to_owned())));
    }

    #[test]
    fn an_agent_told_the_same_news_twice_reads_it_once_and_each_hearing_is_recorded() {
        // Setup
        let letter = |id: &str, to: &str| Letter {
            id: id.to_owned(),
            addressees: BTreeSet::from([to.to_owned()]),
            ..mention("general", None).letter
        };
        let mut ledger = LedgerSnapshot::default();

        // Execute
        for news in [letter("event 1", "a"), letter("event 1", "b"), letter("event 2", "a")] {
            ledger.address("agent-acme/app".to_owned(), news);
        }

        // Assert
        let read: Vec<_> = ledger.letters.values().flatten().map(|letter| letter.id.as_str()).collect();
        let keys: Vec<_> = ledger.letters.values().flatten().flat_map(Letter::keys).collect();
        assert_eq!(read, ["event 1", "event 2"]);
        assert_eq!(
            keys.iter().map(|key| (key.subject.as_str(), key.event.as_str())).collect::<Vec<_>>(),
            [("a", "event 1"), ("b", "event 1"), ("a", "event 2")]
        );
    }

    #[test]
    fn a_mention_goes_to_the_threads_own_project_when_two_have_the_issue() {
        // Setup
        let snapshot = world(PROJECTS.map(|project| agent(project, "#12")).into());
        let threads = [
            mention("general", Some("acme/app#3")),
            mention("general", Some("acme/app-web#3")),
            mention("acme-other", None),
            mention("general", None),
        ];

        // Execute
        let projects = threads.map(|thread| resolved(&snapshot, &thread, "issue-12").map(|(project, _)| project));

        // Assert
        let expected = ["acme/app", "acme/app-web", "acme/other", "acme/app"];
        assert_eq!(projects, expected.map(|project| Some(project.to_owned())));
    }

    #[test]
    fn a_parent_reference_of_an_unlisted_repository_does_not_match_a_shorter_prefix() {
        // Setup
        let mut snapshot = world(["acme/app", "acme/other"].map(|project| agent(project, "#12")).into());
        snapshot.projects.retain(|project| project.repo.to_string() != "acme/app-web");
        let thread = mention("acme-other", Some("acme/app-web#3"));

        // Execute
        let project = resolved(&snapshot, &thread, "issue-12").map(|(project, _)| project);

        // Assert
        assert_eq!(project.as_deref(), Some("acme/other"));
    }

    #[test]
    fn a_linear_issue_is_named_by_its_identifier_and_no_other_tracker_takes_it() {
        // Setup
        let mut snapshot = world(vec![agent("acme/other", "OPS-7")]);
        snapshot.projects[2].tracker = TrackerKind::Linear;

        // Execute
        let taken = resolved(&snapshot, &mention("general", Some("acme/app#3")), "issue-OPS-7");
        let name = MentionedWork::Issue(repo("acme/other"), IssueId::Linear("OPS-7".to_owned())).name();

        // Assert
        assert_eq!(taken, Some(("acme/other".to_owned(), "t-acme/other".to_owned())));
        assert_eq!(name, "issue-OPS-7");
    }

    /// Returns a world whose projects share a Linear team, where the lookup of OPS-7 in `acme/app` returned `state`.
    fn sharing_a_linear_team(state: Option<MentionedIssue>, terminals: Vec<TerminalInfo>) -> WorldSnapshot {
        let mut snapshot = world(terminals);
        snapshot.projects.iter_mut().for_each(|project| project.tracker = TrackerKind::Linear);
        let states = state.map(|state| BTreeMap::from([(ops_7(), state)]));
        snapshot.projects[0].mentioned_issues = states.map_or(Observed::Skipped, Observed::Fresh);
        snapshot
    }

    /// Returns [`sharing_a_linear_team`] where every project lists OPS-7 as open, as Linear does for a claimed issue.
    fn listing_ops_7(terminals: Vec<TerminalInfo>) -> WorldSnapshot {
        let mut snapshot = sharing_a_linear_team(None, terminals);
        for project in &mut snapshot.projects {
            project.issues = Observed::Fresh(vec![listed(&project.repo.to_string(), ops_7())]);
        }
        snapshot
    }

    fn ops_7() -> IssueId {
        IssueId::Linear("OPS-7".to_owned())
    }

    #[test]
    fn a_linear_issue_of_a_shared_team_reaches_its_agent_in_another_project_whether_or_not_the_threads_lists_it() {
        // Setup
        let worlds = |terminals: &dyn Fn() -> Vec<TerminalInfo>| {
            [
                listing_ops_7(terminals()),
                sharing_a_linear_team(None, terminals()),
                sharing_a_linear_team(Some(MentionedIssue::Open), terminals()),
                sharing_a_linear_team(Some(MentionedIssue::Closed), terminals()),
            ]
        };
        let received =
            |snapshot: WorldSnapshot| resolved(&snapshot, &mention("general", Some("acme/app#3")), "issue-OPS-7");

        // Execute
        let with_agent = worlds(&|| vec![agent("acme/other", "OPS-7")]).map(received);
        let without_agent = worlds(&Vec::new).map(received);

        // Assert
        let in_project = |project: &str, reception: &str| Some((project.to_owned(), reception.to_owned()));
        assert_eq!(with_agent, [(); 4].map(|()| in_project("acme/other", "t-acme/other")));
        let in_threads_project =
            ["waits", "unread", "waits", "closed"].map(|reception| in_project("acme/app", reception));
        assert_eq!(without_agent, in_threads_project);
    }

    #[test]
    fn a_linear_issue_of_a_shared_team_reaches_an_agent_before_an_archon_and_an_archon_before_a_spec_agent() {
        // Setup
        let writer = spec_agent("acme/app", "OPS-7");
        let ledger = LedgerSnapshot {
            archon_worktrees: vec![ArchonWorktree {
                repo: repo("acme/app-web"),
                branch: ops_7().issue_branch(),
                archon: "herald".to_owned(),
                path: PathBuf::from("/archons/herald/worktrees/ops-7"),
                fingerprint: Fingerprint::parse("fxldr-aaaaaa").expect("fingerprint"),
            }],
            ..with_spec(LedgerSnapshot::default(), "acme/app", ops_7(), SpecReview::WithAeon)
        };
        let machine =
            "[projects.\"acme/app-web\"]\npath = \"/repo\"\n[archons.herald]\nimplement_in = [\"acme/app-web\"]\n";
        let received = |terminals: Vec<TerminalInfo>| {
            let mut snapshot = listing_ops_7(terminals);
            snapshot.projects[1].open_prs = Observed::Fresh(vec![passed_pr(7, &ops_7().issue_branch())]);
            let thread = mention("general", Some("acme/app#3"));
            seen(machine, &snapshot, &ledger, |view| described(view, &thread, "issue-OPS-7"))
        };

        // Execute
        let with_agent = received(vec![writer.clone(), agent("acme/other", "OPS-7")]);
        let without_agent = received(vec![writer]);

        // Assert
        let in_project = |project: &str, reception: &str| Some((project.to_owned(), reception.to_owned()));
        assert_eq!(with_agent, in_project("acme/other", "t-acme/other"));
        assert_eq!(without_agent, in_project("acme/app-web", "herald"));
    }

    #[test]
    fn the_notice_of_a_linear_issue_of_a_shared_team_names_the_spec_agent_in_another_project_unless_the_issue_is_closed()
     {
        // Setup
        let writer = || vec![spec_agent("acme/other", "OPS-7")];
        let worlds = [
            listing_ops_7(writer()),
            sharing_a_linear_team(Some(MentionedIssue::Open), writer()),
            sharing_a_linear_team(Some(MentionedIssue::Closed), writer()),
        ];
        let ledger = with_spec(unheard(&["issue-OPS-7"]), "acme/other", ops_7(), SpecReview::WithAeon);

        // Execute
        let notices = worlds.map(|snapshot| notice_texts(&snapshot, &ledger));

        // Assert
        let named = "A spec agent is working on the spec of OPS-7. The implementing agent gets this reply.";
        assert_eq!(notices, [[named], [named], ["OPS-7 is closed. No agent received this."]]);
    }

    proptest! {
        #[test]
        fn the_name_of_any_work_names_that_work(number in any::<u64>(), team in "[A-Z]{2,5}", kind in 0..3) {
            // Setup
            let mut project = empty_project(repo("acme/app"));
            let work = match kind {
                0 => MentionedWork::Issue(repo("acme/app"), IssueId::GitHub(number)),
                1 => MentionedWork::PullRequest(repo("acme/app"), number),
                _ => {
                    project.tracker = TrackerKind::Linear;
                    MentionedWork::Issue(repo("acme/app"), IssueId::Linear(format!("{team}-{number}")))
                }
            };

            // Execute
            let named = MentionedWork::parse(&work.name(), &project);

            // Assert
            prop_assert_eq!(named, Some(work));
        }

        #[test]
        fn a_mention_stays_in_the_threads_project_that_has_the_issue_else_goes_to_the_first_that_does_the_work(
            thread in prop::option::of(0..PROJECTS.len()),
            live in any::<[bool; 3]>(),
            open in any::<[bool; 3]>(),
            looked_up in prop::array::uniform3(prop::option::of(select(vec![
                MentionedIssue::Closed,
                MentionedIssue::Open,
                MentionedIssue::Unknown,
            ]))),
        ) {
            // Setup
            let terminals = (0..3).filter(|at| live[*at]).map(|at| agent(PROJECTS[at], "#12")).collect();
            let mut snapshot = world(terminals);
            for (project, _) in snapshot.projects.iter_mut().zip(open).filter(|(_, open)| *open) {
                let issue = listed(&project.repo.to_string(), IssueId::GitHub(12));
                project.issues = Observed::Fresh(vec![issue]);
            }
            for (project, state) in snapshot.projects.iter_mut().zip(looked_up) {
                let states = state.map(|state| BTreeMap::from([(IssueId::GitHub(12), state)]));
                project.mentioned_issues = states.map_or(Observed::Skipped, Observed::Fresh);
            }
            let parent = thread.map(|at| format!("{}#3", PROJECTS[at]));
            let mention = mention("general", parent.as_deref());

            // Execute
            let taken = resolved(&snapshot, &mention, "issue-12");
            snapshot.terminals.reverse();
            let reversed = resolved(&snapshot, &mention, "issue-12");

            // Assert
            let mut order: Vec<usize> = (0..3).collect();
            order.sort_by_key(|at| Some(*at) != thread);
            let has_or_may_have = |at: usize| looked_up[at] != Some(MentionedIssue::Unknown);
            let first = order
                .iter()
                .copied()
                .find(|at| live[*at] || open[*at] || (Some(*at) == thread && has_or_may_have(*at)))
                .unwrap_or(order[0]);
            let reception = match looked_up[first] {
                _ if live[first] => format!("t-{}", PROJECTS[first]),
                _ if open[first] => "waits".to_owned(),
                Some(MentionedIssue::Closed) => "closed".to_owned(),
                Some(MentionedIssue::Open | MentionedIssue::Unknown) => "waits".to_owned(),
                None => "unread".to_owned(),
            };
            let project = PROJECTS[first].to_owned();
            prop_assert_eq!(&taken, &Some((project, reception)));
            prop_assert_eq!(taken, reversed);
        }
    }
}

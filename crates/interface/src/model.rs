//! What the interface knows and shows, and how each action of the maintainer's changes it.

use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};

use egregore_domain::daemon::world::STAGE_LABEL;
use egregore_domain::daemon_log::{DaemonEvent, MaintainerAsk};
use egregore_domain::ports::{DaemonPollingState, TerminalInfo};

use crate::log::{LogLine, Tone};
use crate::queue::{Answerable, Item, Kind, Queue};

/// Lines of log the interface keeps. `daemon.log` keeps them all.
const LOG_LINES: usize = 500;

/// Where the daemon is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    /// No startup step has finished yet.
    Initializing,
    Starting,
    Running,
}

/// One startup step as the interface shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) label: String,
    pub(crate) text: String,
    pub(crate) state: StepState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StepState {
    Running,
    Done,
    Warning,
}

/// The factory's agents, counted, with the stalled ones named.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Agents {
    pub working: usize,
    pub waiting: usize,
    pub stalled: Vec<String>,
}

impl Agents {
    /// Counts the agent terminals among `terminals`: those carrying a stage label. An agent whose terminal reports an
    /// error is stalled. One that is idle or done waits.
    #[must_use]
    pub fn count(terminals: &[TerminalInfo]) -> Self {
        let mut agents = Self::default();
        for terminal in terminals.iter().filter(|terminal| terminal.labels.contains_key(STAGE_LABEL)) {
            match terminal.status_state.as_str() {
                "error" => agents.stalled.push(terminal.name.clone().unwrap_or_else(|| terminal.address.clone())),
                "" | "idle" | "done" => agents.waiting += 1,
                _ => agents.working += 1,
            }
        }
        agents
    }
}

/// What the daemon's feed reports every few seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub queue: Queue,
    pub agents: Agents,
    pub polling: DaemonPollingState,
    /// Unix seconds when the snapshot was taken.
    pub now: u64,
    /// The same moment as local RFC 3339, for the log.
    pub time: String,
}

/// What reaches the interface from the daemon while it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    Log(LogLine),
    Snapshot(Snapshot),
    /// When the next pass starts, as local RFC 3339, or `None` when none is planned.
    NextPass(Option<String>),
    /// How many issues the last pass held back from dispatch.
    Queued(usize),
}

/// Counts the issues each pass holds back from dispatch, from the daemon's events.
#[derive(Debug, Default)]
pub struct QueuedCount(AtomicUsize);

impl QueuedCount {
    /// Takes in `event` and returns the count once a pass finishes. A pass that fails says nothing, since it may
    /// have stopped before it weighed every issue.
    pub fn observe(&self, event: &DaemonEvent<'_>) -> Option<Update> {
        if let DaemonEvent::PassStarted { .. } = event {
            self.0.store(0, Ordering::Relaxed);
        } else if let DaemonEvent::IssueWaiting { .. } = event {
            self.0.fetch_add(1, Ordering::Relaxed);
        } else if let DaemonEvent::PassFinished { .. } = event {
            return Some(Update::Queued(self.0.load(Ordering::Relaxed)));
        }
        None
    }
}

/// An item that began waiting on the maintainer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Awaiting {
    pub ask: MaintainerAsk,
    /// The repository, as `owner/name`.
    pub repo: String,
    pub issue: String,
    pub title: String,
}

impl Awaiting {
    fn of(item: &Item) -> Self {
        Self { ask: item.kind.into(), repo: item.repo.clone(), issue: item.issue.clone(), title: item.title.clone() }
    }
}

/// An answer to an approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Approve,
    Refuse,
}

/// Something the interface asks the daemon or Herdr to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    SetPolling(DaemonPollingState),
    /// Reads the machine config for the config view.
    ReadConfig,
    Answer {
        id: u64,
        text: String,
    },
    Judge {
        id: u64,
        verdict: Verdict,
    },
    ApproveSpec {
        repo: String,
        issue: String,
    },
    /// Opens the spec in the maintainer's editor and, once they save it, approves the revised spec.
    ReviseSpec {
        repo: String,
        issue: String,
        spec_file: Option<String>,
    },
    Stop,
}

/// What the maintainer did, read from a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Pause,
    Resume,
    Open(Kind),
    Back,
    Choose(usize),
    Write,
    Approve,
    Refuse,
    Revise,
    ShowConfig,
    HideConfig,
    Scroll(Scroll),
    AskStop,
    Stop,
    Type(char),
    Erase,
    Submit,
    Cancel,
}

/// A question the interface holds on the bottom line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Prompt {
    None,
    /// The maintainer writes an answer to the open decision.
    Writing(String),
    ConfirmStop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Screen {
    Main,
    Config,
}

/// Which way the config view moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scroll {
    Up,
    Down,
}

/// Everything the interface shows.
#[derive(Debug, Clone)]
pub(crate) struct Model {
    pub(crate) phase: Phase,
    pub(crate) steps: Vec<Step>,
    pub(crate) log: VecDeque<LogLine>,
    pub(crate) queue: Queue,
    pub(crate) agents: Agents,
    pub(crate) polling: DaemonPollingState,
    pub(crate) next_pass: Option<String>,
    /// Issues the last finished pass held back, or `None` before the first pass.
    pub(crate) queued: Option<usize>,
    pub(crate) open: Option<Kind>,
    pub(crate) prompt: Prompt,
    pub(crate) notice: Option<String>,
    pub(crate) screen: Screen,
    /// The machine config's lines, read each time the config view opens.
    pub(crate) config: Vec<String>,
    /// The config line at the top of the config view.
    pub(crate) config_top: usize,
    /// Log entries the maintainer has scrolled back past, newest first, or 0 to follow the log.
    pub(crate) log_back: usize,
    /// The demiurge's terminal, named on the status line.
    pub(crate) demiurge: String,
    pub(crate) now: u64,
    seen: BTreeSet<Answerable>,
    /// Items that began waiting and the daemon log has not recorded yet.
    arrived: Vec<Awaiting>,
}

impl Model {
    pub(crate) fn new() -> Self {
        Self {
            phase: Phase::Initializing,
            steps: Vec::new(),
            log: VecDeque::new(),
            queue: Queue::default(),
            agents: Agents::default(),
            polling: DaemonPollingState::Paused,
            next_pass: None,
            queued: None,
            open: None,
            prompt: Prompt::None,
            notice: None,
            screen: Screen::Main,
            config: Vec::new(),
            config_top: 0,
            log_back: 0,
            demiurge: String::new(),
            now: 0,
            seen: BTreeSet::new(),
            arrived: Vec::new(),
        }
    }

    /// Shows step `label` as running, saying what it is `doing`.
    pub(crate) fn begin_step(&mut self, label: &str, doing: &str) {
        self.steps.push(Step { label: label.to_owned(), text: doing.to_owned(), state: StepState::Running });
    }

    /// Marks step `label` as finished with what it found.
    pub(crate) fn finish_step(&mut self, label: &str, text: &str, state: StepState) {
        if let Some(step) =
            self.steps.iter_mut().rev().find(|step| step.label == label && step.state == StepState::Running)
        {
            step.text = text.to_owned();
            step.state = state;
        } else {
            self.steps.push(Step { label: label.to_owned(), text: text.to_owned(), state });
        }
        self.phase = Phase::Starting;
    }

    /// Ends startup: the steps move into the log and the interface shows the running factory.
    pub(crate) fn start_running(&mut self, time: &str) {
        let steps = std::mem::take(&mut self.steps);
        for step in steps {
            let tone = if step.state == StepState::Warning { Tone::Warning } else { Tone::Quiet };
            self.push_log(LogLine::step(&step.label, &step.text, time, tone));
        }
        self.phase = Phase::Running;
    }

    pub(crate) fn update(&mut self, update: Update) {
        match update {
            Update::Log(line) => self.push_log(line),
            Update::NextPass(at) => self.next_pass = at,
            Update::Queued(count) => self.queued = Some(count),
            Update::Snapshot(snapshot) => self.take_snapshot(snapshot),
        }
    }

    fn take_snapshot(&mut self, snapshot: Snapshot) {
        let arrived: Vec<Awaiting> =
            snapshot.queue.items().iter().filter(|item| !self.seen.contains(&item.answer)).map(Awaiting::of).collect();
        for item in snapshot.queue.items() {
            self.seen.insert(item.answer.clone());
        }
        self.arrived.extend(arrived);
        self.queue = snapshot.queue;
        self.agents = snapshot.agents;
        self.polling = snapshot.polling;
        self.now = snapshot.now;
        self.close_when_empty();
    }

    /// Returns the items that began waiting since the last call, for the daemon log to record.
    pub(crate) fn take_arrivals(&mut self) -> Vec<Awaiting> {
        std::mem::take(&mut self.arrived)
    }

    fn push_log(&mut self, line: LogLine) {
        self.log.push_back(line);
        // Hold a scrolled-back view on the same entries while new ones arrive.
        if self.log_back > 0 {
            self.log_back += 1;
        }
        while self.log.len() > LOG_LINES {
            self.log.pop_front();
        }
        self.log_back = self.log_back.min(self.log.len().saturating_sub(1));
    }

    /// Returns the item the maintainer has open: the oldest of the open kind.
    pub(crate) fn open_item(&self) -> Option<&Item> {
        self.open.and_then(|kind| self.queue.of_kind(kind).next())
    }

    /// Applies `action` and returns what the daemon or Herdr must do for it, if anything.
    pub(crate) fn apply(&mut self, action: Action) -> Option<Command> {
        self.notice = None;
        match action {
            Action::Pause => self.set_polling(DaemonPollingState::Paused),
            Action::Resume => self.set_polling(DaemonPollingState::Polling),
            Action::Open(kind) => {
                self.open_kind(kind);
                None
            }
            Action::Back => {
                self.open = None;
                None
            }
            Action::ShowConfig => {
                self.screen = Screen::Config;
                self.config_top = 0;
                Some(Command::ReadConfig)
            }
            Action::HideConfig => {
                self.screen = Screen::Main;
                None
            }
            Action::Scroll(way) => {
                if self.screen == Screen::Config {
                    self.scroll_config(way);
                } else {
                    self.scroll_log(way);
                }
                None
            }
            Action::AskStop => {
                self.prompt = Prompt::ConfirmStop;
                None
            }
            Action::Stop => Some(Command::Stop),
            Action::Cancel => {
                self.prompt = Prompt::None;
                None
            }
            Action::Write => {
                self.prompt = Prompt::Writing(String::new());
                None
            }
            Action::Type(character) => {
                if let Prompt::Writing(text) = &mut self.prompt {
                    text.push(character);
                }
                None
            }
            Action::Erase => {
                if let Prompt::Writing(text) = &mut self.prompt {
                    text.pop();
                }
                None
            }
            Action::Submit => self.submit_writing(),
            Action::Choose(number) => self.choose(number),
            Action::Approve => self.judge(Verdict::Approve),
            Action::Refuse => self.judge(Verdict::Refuse),
            Action::Revise => self.revise(),
        }
    }

    /// Shows the machine config's `text` in the config view, or leaves the view and says why it could not be read.
    pub(crate) fn config_read(&mut self, text: Result<String, String>) {
        match text {
            Ok(text) => self.config = text.lines().map(str::to_owned).collect(),
            Err(message) => {
                self.screen = Screen::Main;
                self.notice = Some(message);
            }
        }
    }

    fn scroll_log(&mut self, way: Scroll) {
        let oldest = self.log.len().saturating_sub(1);
        self.log_back = match way {
            Scroll::Up => (self.log_back + 1).min(oldest),
            Scroll::Down => self.log_back.saturating_sub(1),
        };
    }

    fn scroll_config(&mut self, way: Scroll) {
        let last = self.config.len().saturating_sub(1);
        self.config_top = match way {
            Scroll::Up => self.config_top.saturating_sub(1),
            Scroll::Down => (self.config_top + 1).min(last),
        };
    }

    fn set_polling(&mut self, polling: DaemonPollingState) -> Option<Command> {
        self.polling = polling;
        Some(Command::SetPolling(polling))
    }

    fn open_kind(&mut self, kind: Kind) {
        if self.queue.count(kind) == 0 {
            self.notice = Some(format!("no {} waits", kind.noun()));
            return;
        }
        self.open = Some(kind);
        self.screen = Screen::Main;
    }

    fn choose(&mut self, number: usize) -> Option<Command> {
        let item = self.open_item().filter(|item| item.kind == Kind::Decision)?;
        let text = item.options.get(number.checked_sub(1)?)?.clone();
        let Answerable::Decision(id) = item.answer else {
            return None;
        };
        self.answered(&Answerable::Decision(id));
        Some(Command::Answer { id, text })
    }

    fn submit_writing(&mut self) -> Option<Command> {
        let Prompt::Writing(text) = std::mem::replace(&mut self.prompt, Prompt::None) else {
            return None;
        };
        let Some(Answerable::Decision(id)) = self.open_item().map(|item| item.answer.clone()) else {
            return None;
        };
        if text.trim().is_empty() {
            return None;
        }
        self.answered(&Answerable::Decision(id));
        Some(Command::Answer { id, text })
    }

    fn judge(&mut self, verdict: Verdict) -> Option<Command> {
        let answer = self.open_item()?.answer.clone();
        let command = match (&answer, verdict) {
            (Answerable::Decision(id), _) if self.open == Some(Kind::Approval) => Command::Judge { id: *id, verdict },
            (Answerable::Spec { repo, issue }, Verdict::Approve) => {
                Command::ApproveSpec { repo: repo.clone(), issue: issue.clone() }
            }
            (Answerable::Decision(_) | Answerable::Spec { .. }, Verdict::Approve | Verdict::Refuse) => return None,
        };
        self.answered(&answer);
        Some(command)
    }

    fn revise(&mut self) -> Option<Command> {
        let item = self.open_item()?;
        let Answerable::Spec { repo, issue } = item.answer.clone() else {
            return None;
        };
        let spec_file = item.spec_file.clone();
        self.answered(&Answerable::Spec { repo: repo.clone(), issue: issue.clone() });
        Some(Command::ReviseSpec { repo, issue, spec_file })
    }

    /// Takes an answered item out of the queue at once, so the next one shows before the feed catches up.
    fn answered(&mut self, answer: &Answerable) {
        self.queue.remove(answer);
        self.close_when_empty();
    }

    fn close_when_empty(&mut self) {
        if self.open.is_some_and(|kind| self.queue.count(kind) == 0) {
            self.open = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use egregore_domain::daemon_log::MaintainerAsk;
    use egregore_domain::ports::DaemonPollingState;

    use super::{
        Action, Awaiting, Command, Model, Phase, Prompt, QueuedCount, Screen, Scroll, Snapshot, Update, Verdict,
    };
    use crate::log::LogLine;
    use crate::queue::{Answerable, Item, Kind, Queue};
    use egregore_domain::daemon::WaitReason;
    use egregore_domain::daemon_log::{DaemonEvent, PassTally};
    use egregore_domain::ports::{IssueId, RepoId};

    fn finished() -> DaemonEvent<'static> {
        let tally = PassTally { launched: 0, repaired: 0, cleaned: 0, paused: 0, rate_limited: 0, active: 0 };
        DaemonEvent::PassFinished { tally, took_secs: 1, next_pass_at: None, outlook: &[] }
    }

    #[test]
    fn each_finished_pass_reports_the_issues_it_held_back_and_the_next_pass_counts_afresh() {
        // Setup
        let repo = RepoId::parse("acme/green").expect("repo");
        let (four, five) = (IssueId::GitHub(4), IssueId::GitHub(5));
        let reason = WaitReason::OpenBlockers(vec!["#3".to_owned()]);
        let waiting = |issue_id| DaemonEvent::IssueWaiting { repo: &repo, issue_id, title: "t", reason: &reason };
        let started = DaemonEvent::PassStarted { projects: std::slice::from_ref(&repo) };
        let count = QueuedCount::default();

        // Execute
        let first: Vec<_> =
            [&started, &waiting(&four), &waiting(&five), &finished()].map(|event| count.observe(event)).into();
        let second: Vec<_> = [&started, &finished()].map(|event| count.observe(event)).into();

        // Assert
        assert_eq!(first, [None, None, None, Some(Update::Queued(2))]);
        assert_eq!(second, [None, Some(Update::Queued(0))]);
    }

    #[test]
    fn the_queued_count_is_unknown_until_a_pass_reports_it() {
        // Setup
        let mut model = Model::new();
        let before = model.queued;

        // Execute
        model.update(Update::Queued(3));

        // Assert
        assert_eq!((before, model.queued), (None, Some(3)));
    }

    fn item(kind: Kind, answer: Answerable, options: &[&str]) -> Item {
        Item {
            kind,
            answer,
            repo: "a/b".to_owned(),
            issue: "#423".to_owned(),
            title: "daemon sleep guard".to_owned(),
            since: Some(0),
            asker: "t9b".to_owned(),
            question: "Keep the alias?".to_owned(),
            why: String::new(),
            background: String::new(),
            options: options.iter().map(|option| (*option).to_owned()).collect(),
            recommendation: None,
            files: Vec::new(),
            spec_file: None,
        }
    }

    fn snapshot(items: Vec<Item>) -> Update {
        Update::Snapshot(Snapshot {
            queue: Queue::of(items),
            agents: super::Agents::default(),
            polling: DaemonPollingState::Paused,
            now: 60,
            time: "2026-12-13T16:42:00-06:00".to_owned(),
        })
    }

    #[test]
    fn a_decision_that_starts_waiting_arrives_once_however_many_snapshots_show_it() {
        // Setup
        let mut model = Model::new();
        let decision = item(Kind::Decision, Answerable::Decision(3), &["Remove it", "Keep it"]);

        // Execute
        model.update(snapshot(vec![decision.clone()]));
        let first = model.take_arrivals();
        model.update(snapshot(vec![decision]));
        let second = model.take_arrivals();

        // Assert
        let expected = Awaiting {
            ask: MaintainerAsk::Decision,
            repo: "a/b".to_owned(),
            issue: "#423".to_owned(),
            title: "daemon sleep guard".to_owned(),
        };
        assert_eq!(first, vec![expected]);
        assert!(second.is_empty());
    }

    #[test]
    fn choosing_an_option_answers_the_open_decision_with_its_text_and_closes_an_empty_kind() {
        // Setup
        let mut model = Model::new();
        model.update(snapshot(vec![item(Kind::Decision, Answerable::Decision(3), &["Remove it", "Keep it"])]));
        model.apply(Action::Open(Kind::Decision));

        // Execute
        let command = model.apply(Action::Choose(2));

        // Assert
        assert_eq!(command, Some(Command::Answer { id: 3, text: "Keep it".to_owned() }));
        assert_eq!(model.open, None);
    }

    #[test]
    fn a_written_answer_goes_to_the_open_decision_and_an_empty_one_goes_nowhere() {
        // Setup
        let mut model = Model::new();
        model.update(snapshot(vec![item(Kind::Decision, Answerable::Decision(3), &[])]));
        model.apply(Action::Open(Kind::Decision));
        model.apply(Action::Write);

        // Execute
        let empty = model.apply(Action::Submit);
        model.apply(Action::Write);
        for character in "no".chars() {
            model.apply(Action::Type(character));
        }
        let written = model.apply(Action::Submit);

        // Assert
        assert_eq!(empty, None);
        assert_eq!(written, Some(Command::Answer { id: 3, text: "no".to_owned() }));
        assert_eq!(model.prompt, Prompt::None);
    }

    #[test]
    fn an_approval_is_judged_and_a_spec_review_is_approved_by_repository_and_issue() {
        // Setup
        let spec = Answerable::Spec { repo: "a/b".to_owned(), issue: "#512".to_owned() };
        let mut model = Model::new();
        model.update(snapshot(vec![
            item(Kind::Approval, Answerable::Decision(7), &[]),
            item(Kind::SpecReview, spec, &[]),
        ]));

        // Execute
        model.apply(Action::Open(Kind::Approval));
        let refused = model.apply(Action::Refuse);
        model.apply(Action::Open(Kind::SpecReview));
        let approved = model.apply(Action::Approve);

        // Assert
        assert_eq!(refused, Some(Command::Judge { id: 7, verdict: Verdict::Refuse }));
        assert_eq!(approved, Some(Command::ApproveSpec { repo: "a/b".to_owned(), issue: "#512".to_owned() }));
    }

    #[test]
    fn opening_a_kind_with_nothing_waiting_says_so_and_opens_nothing() {
        // Setup
        let mut model = Model::new();

        // Execute
        let command = model.apply(Action::Open(Kind::Approval));

        // Assert
        assert_eq!((command, model.open), (None, None));
        assert_eq!(model.notice.as_deref(), Some("no approval waits"));
    }

    #[test]
    fn the_config_view_asks_for_the_config_and_scrolls_no_further_than_its_last_line() {
        // Setup
        let mut model = Model::new();
        model.phase = Phase::Running;

        // Execute
        let asked = model.apply(Action::ShowConfig);
        model.config_read(Ok("[demiurge]\nshow = \"daemon\"\n".to_owned()));
        for _ in 0..5 {
            model.apply(Action::Scroll(Scroll::Down));
        }

        // Assert
        assert_eq!(asked, Some(Command::ReadConfig));
        assert_eq!(model.screen, Screen::Config);
        assert_eq!(model.config, ["[demiurge]", "show = \"daemon\""]);
        assert_eq!(model.config_top, 1);
    }

    #[test]
    fn a_log_scrolled_back_stays_on_its_entries_while_new_ones_arrive() {
        // Setup
        let mut model = Model::new();
        model.phase = Phase::Running;
        let line = |text: &str| LogLine::warning("note", text, "16:40");
        for text in ["one", "two", "three"] {
            model.update(Update::Log(line(text)));
        }
        model.apply(Action::Scroll(Scroll::Up));

        // Execute
        model.update(Update::Log(line("four")));

        // Assert
        let newest_shown = model.log.len() - model.log_back - 1;
        assert_eq!(model.log[newest_shown].text, "two");
    }

    #[test]
    fn a_config_that_cannot_be_read_closes_the_view_and_says_why() {
        // Setup
        let mut model = Model::new();
        model.apply(Action::ShowConfig);

        // Execute
        model.config_read(Err("no such file".to_owned()));

        // Assert
        assert_eq!(model.screen, Screen::Main);
        assert_eq!(model.notice.as_deref(), Some("no such file"));
    }

    #[test]
    fn pausing_shows_paused_at_once_and_asks_the_daemon_to_pause() {
        // Setup
        let mut model = Model::new();
        model.polling = DaemonPollingState::Polling;

        // Execute
        let command = model.apply(Action::Pause);

        // Assert
        assert_eq!(command, Some(Command::SetPolling(DaemonPollingState::Paused)));
        assert_eq!(model.polling, DaemonPollingState::Paused);
    }
}

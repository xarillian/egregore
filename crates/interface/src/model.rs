//! What the interface knows and shows, and how each action of the operator's changes it.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use egregore_contracts::graph::GraphSnapshot;
use egregore_contracts::{AgentCounts, DaemonPollingState, operator_name};

use crate::board::{
    BoardAttachment, BoardAttachmentKind, BoardEngagement, BoardFeedItem, BoardReaction, BoardRemindWhen,
    BoardThreadDetail, BoardVerdict, EngagementBuffer, EngagementEventKind, Panel, ResolvedVerdict,
};
use crate::draft::{Caret, Draft};
use crate::graph::{GraphDir, move_focus, scroll_to};
use crate::log::{LogLine, Tone};
use egregore_style::ModeChoice;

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

/// A line on the bottom row in place of the key hints, until the operator's next key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Notice {
    pub(crate) text: String,
    pub(crate) tone: Tone,
    since: Instant,
}

/// How long a notice that confirms something stays before the key hints come back.
const DONE_FOR: Duration = Duration::from_secs(3);

impl Notice {
    /// Returns a notice that something failed or needs a look. It stays until the operator's next key.
    pub(crate) fn warning(text: impl Into<String>) -> Self {
        Self { text: text.into(), tone: Tone::Warning, since: Instant::now() }
    }

    /// Returns a notice that confirms what the operator just did. It goes after `DONE_FOR`.
    fn done(text: &str) -> Self {
        Self { text: text.to_owned(), tone: Tone::Quiet, since: Instant::now() }
    }

    fn expired(&self, now: Instant) -> bool {
        self.tone == Tone::Quiet && now.saturating_duration_since(self.since) >= DONE_FOR
    }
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

/// The factory's agents, counted, and the aeon's terminal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Agents {
    pub working: usize,
    pub waiting: usize,
    /// The working agents that were asked to stop.
    pub stopping: usize,
    /// Archons (long-lived persistent agents) currently working, starting, warm-idle, or attached.
    pub archons_active: usize,
    /// Total registered archons.
    pub archons_total: usize,
    /// The aeon's terminal, or empty while no aeon runs.
    pub aeon: String,
}

impl Agents {
    /// Converts summary counts returned by `SwarmObserver::snapshot`.
    #[must_use]
    pub fn from_counts(counts: &AgentCounts) -> Self {
        Self {
            working: counts.working,
            waiting: counts.waiting,
            stopping: counts.stopping,
            archons_active: 0,
            archons_total: 0,
            aeon: counts.aeon.clone(),
        }
    }
}

/// A harness, model, or aeon at its usage limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageLimit {
    /// The harness, `harness/model`, or `aeon`.
    pub name: String,
    /// The local time the limit ends, as the interface shows it.
    pub until: String,
}

/// The usage limits that keep agents from starting.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageLimits {
    /// The local time an agent can next start, or `None` while one can start now.
    pub no_agents_until: Option<String>,
    pub reached: Vec<UsageLimit>,
}

/// What the daemon's feed reports every few seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub feed: Vec<BoardFeedItem>,
    pub agents: Agents,
    pub polling: DaemonPollingState,
    pub limits: UsageLimits,
    /// Unix seconds when the snapshot was taken.
    pub now: u64,
    /// The same moment as local RFC 3339, for the log.
    pub time: String,
}

/// What reaches the interface from the daemon while it runs.
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    Log(LogLine),
    Snapshot(Snapshot),
    Graphs(Vec<GraphSnapshot>),
    ThreadLoaded(BoardThreadDetail),
    /// The machine config's day or night choice, which the session applies to how it draws.
    Mode(ModeChoice),
    PassEnded(LastPass),
}

/// How the last pass left the factory. Its times are local RFC 3339.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastPass {
    pub ended: String,
    /// When the next pass starts, or `None` when none is planned.
    pub next: Option<String>,
    /// One sentence for each part of each project's queue.
    pub queue: Vec<String>,
}

/// Something the interface asks the daemon or `divining` RPC to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    SetPolling(DaemonPollingState),
    /// Reads the machine config for the config view.
    ReadConfig,
    /// Fetches a full thread via `FeedViewer::get_thread`.
    OpenThread {
        thread_id: String,
    },
    /// Posts a reply via `FeedViewer::reply`.
    ReplyThread {
        thread_id: String,
        body: String,
    },
    /// Submits a typed verdict via `FeedViewer::submit_verdict`.
    SubmitVerdict {
        attachment_id: String,
        verdict: BoardVerdict,
        choice: Option<String>,
        note: String,
    },
    /// Fetches the spec body via `FeedViewer::get_spec`, opens `$EDITOR` on a temp file, and calls `revise_spec`.
    ReviseSpec {
        attachment_id: String,
        spec_id: String,
        issue: String,
    },
    /// Sets a reaction on a thread via `FeedViewer::set_reaction`.
    ReactThread {
        thread_id: String,
        reaction: BoardReaction,
    },
    /// Keeps a thread out of the feed until `when` via `FeedViewer::hold`.
    RemindThread {
        thread_id: String,
        when: BoardRemindWhen,
    },
    /// Records engagement events via `FeedViewer::record_engagement`.
    RecordEngagement(Vec<BoardEngagement>),
    Quit,
}

/// What the operator did, read from a key or click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Pause,
    Resume,
    SwitchPanel(Panel),
    OpenSelectedThread,
    CloseThread,
    ChooseOption(usize),
    WriteReply,
    Approve,
    Refuse,
    Revise,
    DismissThread,
    UpvoteThread,
    /// Asks when the open or selected thread should come back.
    AskRemindWhen,
    Remind(BoardRemindWhen),
    ShowConfig,
    HideConfig,
    Scroll(Scroll),
    GraphMove(GraphDir),
    GraphNextProject,
    GraphPrevProject,
    GraphResetView,
    AskQuit,
    Quit,
    Type(char),
    Erase,
    /// Removes the character under the cursor of the reply being written.
    Delete,
    /// Moves the cursor of the reply being written.
    Caret(Caret),
    Submit,
    Cancel,
}

/// A question the interface holds on the bottom line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Prompt {
    None,
    /// The operator writes a reply to the open thread.
    Writing(Draft),
    /// The operator writes why they deny the open thread's spec.
    Denying(Draft),
    /// The operator picks when this thread comes back.
    Reminding {
        thread_id: String,
        board_id: String,
    },
    ConfirmQuit,
}

impl Prompt {
    /// Returns the text being written, if any.
    pub(crate) const fn draft(&self) -> Option<&Draft> {
        match self {
            Self::Writing(draft) | Self::Denying(draft) => Some(draft),
            Self::None | Self::Reminding { .. } | Self::ConfirmQuit => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Screen {
    Main,
    Config,
}

/// Which way a list or log scrolls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scroll {
    Up,
    Down,
}

/// Everything the interface shows.
#[derive(Debug)]
pub(crate) struct Model {
    pub(crate) phase: Phase,
    pub(crate) steps: Vec<Step>,
    pub(crate) log: VecDeque<LogLine>,
    pub(crate) feed: Vec<BoardFeedItem>,
    pub(crate) selected: usize,
    pub(crate) open_thread: Option<BoardThreadDetail>,
    /// Rows of the open thread the operator has scrolled up past, or 0 to show its newest replies.
    pub(crate) thread_back: usize,
    /// Rows of the open thread above the top of the pane when it shows the oldest, as last drawn.
    pub(crate) thread_overflow: usize,
    /// Columns the reply being written wraps to, as last drawn, so up and down keep the cursor's column.
    pub(crate) prompt_width: usize,
    pub(crate) panel: Panel,
    pub(crate) agents: Agents,
    pub(crate) polling: DaemonPollingState,
    pub(crate) limits: UsageLimits,
    pub(crate) last_pass: Option<LastPass>,
    pub(crate) prompt: Prompt,
    pub(crate) notice: Option<Notice>,
    pub(crate) screen: Screen,
    /// The machine config's lines, read each time the config view opens.
    pub(crate) config: Vec<String>,
    /// The config line at the top of the config view.
    pub(crate) config_top: usize,
    /// Log entries the operator has scrolled back past, newest first, or 0 to follow the log.
    pub(crate) log_back: usize,
    pub(crate) now: u64,
    pub(crate) engagement: EngagementBuffer,
    immediate_engagement: Vec<BoardEngagement>,
    /// Last rendered clickable board-link region from the slot widget.
    pub(crate) board_link_rect: Option<ratatui::layout::Rect>,
    pub(crate) graphs: Vec<GraphSnapshot>,
    pub(crate) graph_project: usize,
    pub(crate) graph_selected: usize,
    pub(crate) graph_scroll_x: usize,
    pub(crate) graph_scroll_y: usize,
}

impl Model {
    pub(crate) fn new() -> Self {
        Self {
            phase: Phase::Initializing,
            steps: Vec::new(),
            log: VecDeque::new(),
            feed: Vec::new(),
            selected: 0,
            open_thread: None,
            thread_back: 0,
            thread_overflow: 0,
            prompt_width: 0,
            panel: Panel::Log,
            agents: Agents::default(),
            polling: DaemonPollingState::Paused,
            limits: UsageLimits::default(),
            last_pass: None,
            prompt: Prompt::None,
            notice: None,
            screen: Screen::Main,
            config: Vec::new(),
            config_top: 0,
            log_back: 0,
            now: 0,
            engagement: EngagementBuffer::new(),
            immediate_engagement: Vec::new(),
            board_link_rect: None,
            graphs: Vec::new(),
            graph_project: 0,
            graph_selected: 0,
            graph_scroll_x: 0,
            graph_scroll_y: 0,
        }
    }

    /// Returns how many threads have activity the operator has not read.
    pub(crate) fn unread(&self) -> usize {
        self.feed.iter().filter(|item| item.is_unread()).count()
    }

    fn mark_read(&mut self, thread_id: &str) {
        if let Some(item) = self.feed.iter_mut().find(|item| item.id == thread_id) {
            item.mark_read();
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

    /// Clears a notice that confirmed something once it has shown for long enough, and returns whether it did.
    pub(crate) fn expire_notice(&mut self, now: Instant) -> bool {
        let expired = self.notice.as_ref().is_some_and(|notice| notice.expired(now));
        if expired {
            self.notice = None;
        }
        expired
    }

    /// Applies `update` and returns what it asks for: the open thread again, when the feed shows newer activity on it.
    pub(crate) fn update(&mut self, update: Update) -> Option<Command> {
        match update {
            Update::Log(line) => self.push_log(line),
            Update::Mode(_) => {}
            Update::PassEnded(pass) => self.last_pass = Some(pass),
            Update::Graphs(graphs) => {
                self.graphs = graphs;
                self.graph_project = self.graph_project.min(self.graphs.len().saturating_sub(1));
                if let Some(snap) = self.graphs.get(self.graph_project) {
                    self.graph_selected = self.graph_selected.min(snap.nodes.len().saturating_sub(1));
                }
            }
            Update::Snapshot(snapshot) => {
                self.feed = snapshot.feed;
                self.selected = self.selected.min(self.feed.len().saturating_sub(1));
                self.agents = snapshot.agents;
                self.polling = snapshot.polling;
                self.limits = snapshot.limits;
                self.now = snapshot.now;
                let reload = self.reload_stale_thread();
                self.read_open_thread();
                return reload;
            }
            Update::ThreadLoaded(detail) => {
                self.mark_read(&detail.id);
                self.open_thread = Some(detail);
            }
        }
        None
    }

    /// Counts the open thread as read up to the activity it has loaded, since the operator is looking at it. The feed
    /// carries the store's read times, which can lag the read the interface just recorded.
    fn read_open_thread(&mut self) {
        let Some(thread) = &self.open_thread else {
            return;
        };
        let loaded = thread.last_activity_at;
        if let Some(item) = self.feed.iter_mut().find(|item| item.id == thread.id) {
            item.read_at = item.read_at.max(loaded);
        }
    }

    /// Returns a reload of the open thread when the feed shows activity on it newer than what is open. The open
    /// thread takes that time at once, so a reload that fails is not asked for again on every snapshot.
    fn reload_stale_thread(&mut self) -> Option<Command> {
        let thread = self.open_thread.as_mut()?;
        let newest = self.feed.iter().find(|item| item.id == thread.id)?.last_activity_at;
        if newest <= thread.last_activity_at {
            return None;
        }
        thread.last_activity_at = newest;
        let (thread_id, board_id) = (thread.id.clone(), thread.board_id.clone());
        // The operator sees the new activity in the open thread, so it is read, here and in the store.
        self.mark_read(&thread_id);
        let seen = BoardEngagement::on_thread(EngagementEventKind::ThreadOpened, &thread_id, &board_id, self.now);
        self.immediate_engagement.push(seen);
        Some(Command::OpenThread { thread_id })
    }

    /// Returns any immediate engagement events queued by actions.
    pub(crate) fn take_immediate_engagement(&mut self) -> Vec<BoardEngagement> {
        std::mem::take(&mut self.immediate_engagement)
    }

    /// Returns buffered high-frequency events when the flush interval or size cap has been reached.
    pub(crate) fn take_due_engagement(&mut self, now: Instant) -> Vec<BoardEngagement> {
        if self.engagement.should_flush(now) { self.engagement.take_all(now) } else { Vec::new() }
    }

    /// Drains any remaining high-frequency events (used on panel switch and exit).
    pub(crate) fn drain_all_engagement(&mut self, now: Instant) -> Vec<BoardEngagement> {
        let mut all = self.take_immediate_engagement();
        all.extend(self.engagement.take_all(now));
        all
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

    fn selected_item(&self) -> Option<&BoardFeedItem> {
        self.feed.get(self.selected)
    }

    /// Returns the open thread's first attachment still waiting for a verdict.
    pub(crate) fn active_unresolved_attachment(&self) -> Option<&BoardAttachment> {
        self.open_thread.as_ref()?.attachments.iter().find(|att| att.verdict.is_none())
    }

    /// Applies `action` and returns what the daemon or RPC client must do for it, if anything.
    pub(crate) fn apply(&mut self, action: Action) -> Option<Command> {
        self.notice = None;
        match action {
            Action::Pause => self.set_polling(DaemonPollingState::Paused),
            Action::Resume => self.set_polling(DaemonPollingState::Polling),
            Action::SwitchPanel(target) => self.switch_panel(target),
            Action::OpenSelectedThread => self.open_selected_thread(),
            Action::CloseThread => {
                self.open_thread = None;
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
                } else if self.panel == Panel::Board && self.open_thread.is_some() {
                    self.scroll_thread(way);
                } else if self.panel == Panel::Board {
                    self.scroll_board(way);
                } else if self.panel == Panel::Graph {
                    self.cycle_graph_node(way);
                } else if self.panel == Panel::Log {
                    self.scroll_log(way);
                }
                None
            }
            Action::GraphMove(dir) => {
                self.move_graph_focus(dir);
                None
            }
            Action::GraphNextProject => {
                self.step_graph_project(1);
                None
            }
            Action::GraphPrevProject => {
                self.step_graph_project(self.graphs.len().saturating_sub(1));
                None
            }
            Action::GraphResetView => {
                self.reset_graph_view();
                None
            }
            Action::AskQuit => {
                self.prompt = Prompt::ConfirmQuit;
                None
            }
            Action::Quit => Some(Command::Quit),
            Action::Cancel => {
                self.prompt = Prompt::None;
                None
            }
            Action::WriteReply => {
                self.prompt = Prompt::Writing(Draft::default());
                None
            }
            Action::Type(character) => self.edit_draft(|draft| draft.insert(character)),
            Action::Erase => self.edit_draft(Draft::erase),
            Action::Delete => self.edit_draft(Draft::delete),
            Action::Caret(way) => {
                let width = self.prompt_width;
                self.edit_draft(|draft| draft.move_caret(way, width))
            }
            Action::Submit => self.submit_draft(),
            Action::ChooseOption(number) => self.choose_poll_option(number),
            Action::Approve => self.judge_attachment(BoardVerdict::Approve, String::new()),
            Action::Refuse => self.refuse_attachment(),
            Action::Revise => self.revise_spec_attachment(),
            Action::DismissThread => {
                self.react_active_thread(BoardReaction::Dismiss, EngagementEventKind::ThreadDismissed)
            }
            Action::UpvoteThread => self.react_active_thread(BoardReaction::Upvote, EngagementEventKind::ReactionSet),
            Action::AskRemindWhen => {
                if let Some((thread_id, board_id)) = self.active_thread() {
                    self.prompt = Prompt::Reminding { thread_id, board_id };
                }
                None
            }
            Action::Remind(when) => self.remind(when),
        }
    }

    /// Shows the machine config's `text` in the config view, or leaves the view and says why it could not be read.
    pub(crate) fn config_read(&mut self, text: Result<String, String>) {
        match text {
            Ok(text) => self.config = text.lines().map(str::to_owned).collect(),
            Err(message) => {
                self.screen = Screen::Main;
                self.notice = Some(Notice::warning(message));
            }
        }
    }

    fn switch_panel(&mut self, target: Panel) -> Option<Command> {
        let was_board = self.panel == Panel::Board;
        self.panel = target;
        self.screen = Screen::Main;
        if target == Panel::Board {
            for item in &self.feed {
                self.engagement.push_high_frequency(BoardEngagement::on_thread(
                    EngagementEventKind::FeedImpression,
                    &item.id,
                    &item.board_id,
                    self.now,
                ));
            }
            return None;
        }
        if was_board {
            let events = self.engagement.take_all(Instant::now());
            if !events.is_empty() {
                return Some(Command::RecordEngagement(events));
            }
        }
        None
    }

    fn open_selected_thread(&mut self) -> Option<Command> {
        let item = self.selected_item()?;
        let event = BoardEngagement::on_thread(EngagementEventKind::ThreadOpened, &item.id, &item.board_id, self.now);
        let thread_id = item.id.clone();
        self.mark_read(&thread_id);
        self.thread_back = 0;
        self.immediate_engagement.push(event);
        Some(Command::OpenThread { thread_id })
    }

    fn scroll_log(&mut self, way: Scroll) {
        let oldest = self.log.len().saturating_sub(1);
        self.log_back = match way {
            Scroll::Up => (self.log_back + 1).min(oldest),
            Scroll::Down => self.log_back.saturating_sub(1),
        };
    }

    fn scroll_thread(&mut self, way: Scroll) {
        self.thread_back = match way {
            Scroll::Up => (self.thread_back + 1).min(self.thread_overflow),
            Scroll::Down => self.thread_back.saturating_sub(1),
        };
    }

    fn scroll_board(&mut self, way: Scroll) {
        if self.feed.is_empty() {
            return;
        }
        let previous = self.selected;
        self.selected = match way {
            Scroll::Up => self.selected.saturating_sub(1),
            Scroll::Down => (self.selected + 1).min(self.feed.len() - 1),
        };
        if self.selected != previous
            && let Some(skipped) = self.feed.get(previous)
        {
            self.engagement.push_high_frequency(BoardEngagement::on_thread(
                EngagementEventKind::ScrollSkip,
                &skipped.id,
                &skipped.board_id,
                self.now,
            ));
        }
    }

    fn cycle_graph_node(&mut self, way: Scroll) {
        let Some(snap) = self.graphs.get(self.graph_project) else { return };
        if snap.nodes.is_empty() {
            return;
        }
        self.graph_selected = match way {
            Scroll::Down => (self.graph_selected + 1) % snap.nodes.len(),
            Scroll::Up => (self.graph_selected + snap.nodes.len() - 1) % snap.nodes.len(),
        };
    }

    /// Focuses the nearest node in `dir` and scrolls it into view, or pans the canvas when no node lies that way.
    fn move_graph_focus(&mut self, dir: GraphDir) {
        let Some(snap) = self.graphs.get(self.graph_project) else { return };
        let Some(next) = move_focus(snap, self.graph_selected, dir) else {
            match dir {
                GraphDir::Right => self.graph_scroll_x = self.graph_scroll_x.saturating_add(6),
                GraphDir::Left => self.graph_scroll_x = self.graph_scroll_x.saturating_sub(6),
                GraphDir::Down => self.graph_scroll_y = self.graph_scroll_y.saturating_add(2),
                GraphDir::Up => self.graph_scroll_y = self.graph_scroll_y.saturating_sub(2),
            }
            return;
        };
        self.graph_selected = next;
        if let Some(node) = snap.nodes.get(next) {
            (self.graph_scroll_x, self.graph_scroll_y) = scroll_to(node);
        }
    }

    /// Moves `by` projects forward, wrapping around, and shows the new project from its start.
    fn step_graph_project(&mut self, by: usize) {
        if self.graphs.is_empty() {
            return;
        }
        self.graph_project = (self.graph_project + by) % self.graphs.len();
        self.reset_graph_view();
    }

    fn reset_graph_view(&mut self) {
        self.graph_selected = 0;
        self.graph_scroll_x = 0;
        self.graph_scroll_y = 0;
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

    fn choose_poll_option(&mut self, number: usize) -> Option<Command> {
        let att = self.active_unresolved_attachment()?;
        let BoardAttachmentKind::Poll { options, .. } = &att.payload else {
            return None;
        };
        let choice = options.get(number.checked_sub(1)?)?.clone();
        let attachment_id = att.id.clone();
        self.mark_open_attachment_resolved(&attachment_id, BoardVerdict::Choice, Some(choice.clone()));
        Some(Command::SubmitVerdict {
            attachment_id,
            verdict: BoardVerdict::Choice,
            choice: Some(choice),
            note: String::new(),
        })
    }

    fn edit_draft(&mut self, edit: impl FnOnce(&mut Draft)) -> Option<Command> {
        if let Prompt::Writing(draft) | Prompt::Denying(draft) = &mut self.prompt {
            edit(draft);
        }
        None
    }

    fn submit_draft(&mut self) -> Option<Command> {
        match std::mem::replace(&mut self.prompt, Prompt::None) {
            Prompt::Writing(draft) => self.submit_reply(draft.text()),
            Prompt::Denying(draft) => self.deny_spec(draft.text()),
            Prompt::None | Prompt::Reminding { .. } | Prompt::ConfirmQuit => None,
        }
    }

    fn submit_reply(&mut self, text: String) -> Option<Command> {
        let thread = self.open_thread.as_ref()?;
        if text.trim().is_empty() {
            return None;
        }
        self.immediate_engagement.push(BoardEngagement::on_thread(
            EngagementEventKind::ReplySent,
            &thread.id,
            &thread.board_id,
            self.now,
        ));
        let command = Command::ReplyThread { thread_id: thread.id.clone(), body: text };
        // Show the newest replies, where this one lands. A failed send replaces the notice with its error.
        self.thread_back = 0;
        self.notice = Some(Notice::done("reply sent"));
        Some(command)
    }

    /// Refuses the open file request, or asks why the open spec is denied.
    fn refuse_attachment(&mut self) -> Option<Command> {
        let att = self.active_unresolved_attachment()?;
        if matches!(att.payload, BoardAttachmentKind::SpecDraft { .. }) {
            self.prompt = Prompt::Denying(Draft::default());
            return None;
        }
        self.judge_attachment(BoardVerdict::Refuse, String::new())
    }

    fn deny_spec(&mut self, reason: String) -> Option<Command> {
        if reason.trim().is_empty() {
            self.notice = Some(Notice::warning("a denied spec needs a reason"));
            return None;
        }
        self.judge_attachment(BoardVerdict::Refuse, reason)
    }

    fn judge_attachment(&mut self, verdict: BoardVerdict, note: String) -> Option<Command> {
        let att = self.active_unresolved_attachment()?;
        let allowed = matches!(
            (&att.payload, verdict),
            (BoardAttachmentKind::FileRequest { .. }, BoardVerdict::Approve | BoardVerdict::Refuse)
                | (BoardAttachmentKind::SpecDraft { .. }, BoardVerdict::Approve | BoardVerdict::Refuse)
                | (BoardAttachmentKind::Note { .. }, BoardVerdict::Ack)
        );
        if !allowed {
            return None;
        }
        let attachment_id = att.id.clone();
        self.mark_open_attachment_resolved(&attachment_id, verdict, None);
        Some(Command::SubmitVerdict { attachment_id, verdict, choice: None, note })
    }

    fn revise_spec_attachment(&mut self) -> Option<Command> {
        let att = self.active_unresolved_attachment()?;
        let BoardAttachmentKind::SpecDraft { spec_id, issue, .. } = &att.payload else {
            return None;
        };
        if spec_id.trim().is_empty() {
            self.notice = Some(Notice::warning("this spec_draft has no stored spec revision"));
            return None;
        }
        let (attachment_id, spec_id, issue) = (att.id.clone(), spec_id.clone(), issue.clone());
        self.mark_open_attachment_resolved(&attachment_id, BoardVerdict::Revise, None);
        Some(Command::ReviseSpec { attachment_id, spec_id, issue })
    }

    fn react_active_thread(&mut self, reaction: BoardReaction, event_kind: EngagementEventKind) -> Option<Command> {
        let (thread_id, board_id) = self.active_thread()?;
        self.immediate_engagement.push(BoardEngagement::on_thread(event_kind, &thread_id, &board_id, self.now));
        if reaction == BoardReaction::Dismiss {
            self.leave_feed(&thread_id);
        }
        Some(Command::ReactThread { thread_id, reaction })
    }

    /// Sets a reminder on the thread the prompt asks about, and takes it out of the feed.
    fn remind(&mut self, when: BoardRemindWhen) -> Option<Command> {
        let Prompt::Reminding { thread_id, board_id } = std::mem::replace(&mut self.prompt, Prompt::None) else {
            return None;
        };
        self.immediate_engagement.push(BoardEngagement::on_thread(
            EngagementEventKind::ReminderSet,
            &thread_id,
            &board_id,
            self.now,
        ));
        self.leave_feed(&thread_id);
        Some(Command::RemindThread { thread_id, when })
    }

    /// Returns the ID and the board of the open thread, or else of the selected one.
    fn active_thread(&self) -> Option<(String, String)> {
        if let Some(detail) = &self.open_thread {
            return Some((detail.id.clone(), detail.board_id.clone()));
        }
        self.selected_item().map(|item| (item.id.clone(), item.board_id.clone()))
    }

    /// Takes a thread out of the feed, and closes it if it is open.
    fn leave_feed(&mut self, thread_id: &str) {
        self.feed.retain(|item| item.id != thread_id);
        if self.open_thread.as_ref().is_some_and(|open| open.id == thread_id) {
            self.open_thread = None;
        }
        self.selected = self.selected.min(self.feed.len().saturating_sub(1));
    }

    /// Shows why `command` failed, and opens again the attachment it was to resolve.
    pub(crate) fn command_failed(&mut self, command: &Command, message: String) {
        self.notice = Some(Notice::warning(message));
        let (Command::SubmitVerdict { attachment_id, .. } | Command::ReviseSpec { attachment_id, .. }) = command else {
            return;
        };
        if let Some(detail) = &mut self.open_thread
            && let Some(attachment) = detail.attachments.iter_mut().find(|found| found.id == *attachment_id)
        {
            attachment.verdict = None;
        }
    }

    fn mark_open_attachment_resolved(&mut self, attachment_id: &str, verdict: BoardVerdict, choice: Option<String>) {
        if let Some(detail) = &mut self.open_thread
            && let Some(att) = detail.attachments.iter_mut().find(|a| a.id == attachment_id)
        {
            att.verdict = Some(ResolvedVerdict {
                actor_id: operator_name(),
                verdict,
                choice,
                note: String::new(),
                resolved_at: self.now,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use egregore_contracts::DaemonPollingState;

    use std::time::Instant;

    use super::{Action, Command, DONE_FOR, Model, Notice, Phase, Prompt, Screen, Scroll, Snapshot, Update};
    use crate::board::{
        BoardAttachment, BoardAttachmentKind, BoardFeedItem, BoardReaction, BoardRemindWhen, BoardStatus,
        BoardThreadDetail, BoardUrgency, BoardVerdict, EngagementEventKind, Panel,
    };
    use crate::draft::Draft;
    use crate::log::LogLine;

    fn sample_feed_item(id: &str, status: BoardStatus) -> BoardFeedItem {
        BoardFeedItem {
            tags: Vec::new(),
            id: id.to_owned(),
            board_id: "acme-app".to_owned(),
            author_id: "servitor-1".to_owned(),
            title: "Need review".to_owned(),
            status,
            urgency: BoardUrgency::Blocking,
            reply_count: 1,
            unresolved_attachments: 1,
            last_activity_at: 100,
            score: 42.0,
            read_at: 0,
        }
    }

    fn thread(id: &str, last_activity_at: u64) -> BoardThreadDetail {
        BoardThreadDetail {
            tags: Vec::new(),
            id: id.to_owned(),
            board_id: "acme-app".to_owned(),
            author_id: "servitor-1".to_owned(),
            title: "Need review".to_owned(),
            body: String::new(),
            status: BoardStatus::Open,
            urgency: BoardUrgency::Normal,
            last_activity_at,
            messages: Vec::new(),
            attachments: Vec::new(),
        }
    }

    #[test]
    fn a_reminder_takes_the_thread_it_was_asked_for_out_of_the_feed_even_after_the_feed_moved() {
        // Setup
        let mut model = Model::new();
        let [first, second] = ["thr-1", "thr-2"].map(|id| sample_feed_item(id, BoardStatus::Open));
        model.update(snapshot(vec![first.clone(), second.clone()]));

        // Execute
        let asked = model.apply(Action::AskRemindWhen);
        model.update(snapshot(vec![second, first]));
        let command = model.apply(Action::Remind(BoardRemindWhen::TomorrowMorning));

        // Assert
        assert_eq!(asked, None);
        let when = BoardRemindWhen::TomorrowMorning;
        assert_eq!(command, Some(Command::RemindThread { thread_id: "thr-1".to_owned(), when }));
        assert_eq!(model.feed.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), ["thr-2"]);
        assert_eq!(model.prompt, Prompt::None);
        let events = model.take_immediate_engagement();
        let recorded: Vec<_> = events.iter().map(|event| (event.kind, event.thread_id.as_deref())).collect();
        assert_eq!(recorded, [(EngagementEventKind::ReminderSet, Some("thr-1"))]);
    }

    #[test]
    fn a_reminder_on_the_open_thread_closes_it_and_a_cancelled_one_changes_nothing() {
        // Setup
        let mut model = Model::new();
        model.update(snapshot(vec![sample_feed_item("thr-1", BoardStatus::Open)]));
        model.update(Update::ThreadLoaded(thread("thr-1", 100)));

        // Execute
        model.apply(Action::AskRemindWhen);
        model.apply(Action::Cancel);
        let cancelled = (model.prompt.clone(), model.feed.len(), model.open_thread.is_some());
        model.apply(Action::AskRemindWhen);
        model.apply(Action::Remind(BoardRemindWhen::InAnHour));

        // Assert
        assert_eq!(cancelled, (Prompt::None, 1, true));
        assert_eq!((model.feed.len(), model.open_thread.is_some()), (0, false));
    }

    #[test]
    fn a_board_without_threads_asks_for_no_reminder_time() {
        // Setup
        let mut model = Model::new();

        // Execute
        let command = model.apply(Action::AskRemindWhen);

        // Assert
        assert_eq!((command, model.prompt), (None, Prompt::None));
    }

    #[test]
    fn newer_activity_in_the_feed_reloads_the_open_thread_once() {
        // Setup
        let mut model = Model::new();
        model.update(Update::ThreadLoaded(thread("thr-1", 50)));
        let item = sample_feed_item("thr-1", BoardStatus::Open);

        // Execute
        let first = model.update(snapshot(vec![item.clone()]));
        let again = model.update(snapshot(vec![item]));

        // Assert
        assert_eq!(first, Some(Command::OpenThread { thread_id: "thr-1".to_owned() }));
        assert_eq!(again, None);
        assert_eq!(model.unread(), 0);
        let seen: Vec<EngagementEventKind> = model.take_immediate_engagement().into_iter().map(|e| e.kind).collect();
        assert_eq!(seen, [EngagementEventKind::ThreadOpened]);
    }

    #[test]
    fn scrolling_the_log_leaves_a_thread_open_on_the_board_where_it_was() {
        // Setup
        let mut model = Model::new();
        model.update(Update::ThreadLoaded(thread("thr-1", 50)));
        model.thread_overflow = 5;

        // Execute
        model.apply(Action::Scroll(Scroll::Up));

        // Assert
        assert_eq!((model.panel, model.thread_back), (Panel::Log, 0));
    }

    fn open_spec() -> Model {
        let mut model = Model::new();
        let mut detail = thread("thr-1", 50);
        let payload = BoardAttachmentKind::SpecDraft {
            spec_id: "spec-1".to_owned(),
            repo: "acme".to_owned(),
            issue: "42".to_owned(),
            episode: 1,
            revision: 1,
            commit_sha: String::new(),
            body: String::new(),
        };
        detail.attachments = vec![BoardAttachment { id: "att-1".to_owned(), payload, verdict: None }];
        model.update(Update::ThreadLoaded(detail));
        model
    }

    #[test]
    fn denying_a_spec_asks_for_the_reason_first() {
        // Setup
        let mut model = open_spec();

        // Execute
        let asked = model.apply(Action::Refuse);
        let silent = model.apply(Action::Submit);
        let warned = model.notice.take().map(|notice| notice.text);
        model.apply(Action::Refuse);
        for c in "AC2".chars() {
            model.apply(Action::Type(c));
        }
        let denied = model.apply(Action::Submit);

        // Assert
        assert_eq!((asked, silent), (None, None));
        assert_eq!(warned.as_deref(), Some("a denied spec needs a reason"));
        let verdict = Command::SubmitVerdict {
            attachment_id: "att-1".to_owned(),
            verdict: BoardVerdict::Refuse,
            choice: None,
            note: "AC2".to_owned(),
        };
        assert_eq!(denied, Some(verdict));
        assert_eq!(model.prompt, Prompt::None);
    }

    #[test]
    fn revising_a_spec_draft_asks_for_its_stored_revision() {
        // Setup
        let mut model = open_spec();

        // Execute
        let asked = model.apply(Action::Revise);

        // Assert
        let revise = Command::ReviseSpec {
            attachment_id: "att-1".to_owned(),
            spec_id: "spec-1".to_owned(),
            issue: "42".to_owned(),
        };
        assert_eq!(asked, Some(revise));
    }

    #[test]
    fn a_spec_whose_revision_failed_can_still_be_ruled_on() {
        // Setup
        let mut model = open_spec();
        let revise = model.apply(Action::Revise).expect("a command");

        // Execute
        let while_revising = model.apply(Action::Approve);
        model.command_failed(&revise, "the spec was not changed".to_owned());
        let afterwards = model.apply(Action::Approve);

        // Assert
        assert_eq!(while_revising, None);
        assert!(
            matches!(afterwards, Some(Command::SubmitVerdict { verdict: BoardVerdict::Approve, .. })),
            "{afterwards:?}"
        );
    }

    #[test]
    fn a_thread_scrolls_back_no_further_than_its_oldest_row() {
        // Setup
        let mut model = Model::new();
        model.panel = Panel::Board;
        model.update(Update::ThreadLoaded(thread("thr-1", 50)));
        model.thread_overflow = 2;

        // Execute
        let backs: Vec<usize> = [Scroll::Up, Scroll::Up, Scroll::Up, Scroll::Down]
            .into_iter()
            .map(|way| {
                model.apply(Action::Scroll(way));
                model.thread_back
            })
            .collect();

        // Assert
        assert_eq!(backs, [1, 2, 2, 1]);
    }

    #[test]
    fn sending_a_reply_shows_the_newest_replies_and_says_it_was_sent() {
        // Setup
        let mut model = Model::new();
        model.panel = Panel::Board;
        model.update(Update::ThreadLoaded(thread("thr-1", 50)));
        model.thread_back = 4;
        model.prompt = Prompt::Writing(Draft::from("on it"));

        // Execute
        let sent = model.apply(Action::Submit);

        // Assert
        assert_eq!(sent, Some(Command::ReplyThread { thread_id: "thr-1".to_owned(), body: "on it".to_owned() }));
        assert_eq!(model.thread_back, 0);
        assert_eq!(model.notice.map(|notice| notice.text).as_deref(), Some("reply sent"));
    }

    #[test]
    fn a_sent_note_goes_after_a_few_seconds_and_a_warning_stays() {
        // Setup
        let mut model = Model::new();
        model.notice = Some(Notice::done("reply sent"));
        let later = Instant::now() + DONE_FOR;

        // Execute
        let cleared_done = model.expire_notice(later);
        model.notice = Some(Notice::warning("no such file"));
        let cleared_warning = model.expire_notice(later + DONE_FOR);

        // Assert
        assert_eq!((cleared_done, cleared_warning), (true, false));
        assert_eq!(model.notice.map(|notice| notice.text).as_deref(), Some("no such file"));
    }

    fn snapshot(feed: Vec<BoardFeedItem>) -> Update {
        Update::Snapshot(Snapshot {
            feed,
            agents: super::Agents::default(),
            polling: DaemonPollingState::Paused,
            limits: super::UsageLimits::default(),
            now: 60,
            time: "2026-12-13T16:42:00-06:00".to_owned(),
        })
    }

    #[test]
    fn switching_to_board_records_impressions_and_opening_thread_marks_it_read() {
        // Setup
        let mut model = Model::new();
        model.phase = Phase::Running;
        model.update(snapshot(vec![sample_feed_item("thr-1", BoardStatus::Open)]));

        // Execute
        let before = model.unread();
        model.apply(Action::SwitchPanel(Panel::Board));
        let cmd = model.apply(Action::OpenSelectedThread);
        let after = model.unread();
        let immediate = model.take_immediate_engagement();

        // Assert
        assert_eq!(before, 1);
        assert_eq!(cmd, Some(Command::OpenThread { thread_id: "thr-1".to_owned() }));
        assert_eq!(after, 0);
        assert_eq!(immediate.len(), 1);
        assert_eq!(immediate[0].kind, EngagementEventKind::ThreadOpened);
    }

    #[test]
    fn poll_choice_and_file_request_verdicts_emit_commands() {
        // Setup
        let mut model = Model::new();
        model.update(Update::ThreadLoaded(BoardThreadDetail {
            tags: Vec::new(),
            id: "thr-1".to_owned(),
            board_id: "acme-app".to_owned(),
            author_id: "s".to_owned(),
            title: "Which?".to_owned(),
            body: "body".to_owned(),
            status: BoardStatus::Open,
            urgency: BoardUrgency::Urgent,
            last_activity_at: 0,
            messages: Vec::new(),
            attachments: vec![BoardAttachment {
                id: "att-1".to_owned(),
                payload: BoardAttachmentKind::Poll {
                    question: "Pick".to_owned(),
                    why_now: "now".to_owned(),
                    options: vec!["One".to_owned(), "Two".to_owned()],
                    recommendation: "One".to_owned(),
                },
                verdict: None,
            }],
        }));

        // Execute
        let cmd = model.apply(Action::ChooseOption(2));

        // Assert
        assert_eq!(
            cmd,
            Some(Command::SubmitVerdict {
                attachment_id: "att-1".to_owned(),
                verdict: BoardVerdict::Choice,
                choice: Some("Two".to_owned()),
                note: String::new(),
            })
        );
    }

    #[test]
    fn dismissing_thread_removes_it_from_feed_and_records_reaction() {
        // Setup
        let mut model = Model::new();
        model.panel = Panel::Board;
        model.update(snapshot(vec![sample_feed_item("thr-1", BoardStatus::Open)]));

        // Execute
        let cmd = model.apply(Action::DismissThread);

        // Assert
        assert_eq!(cmd, Some(Command::ReactThread { thread_id: "thr-1".to_owned(), reaction: BoardReaction::Dismiss }));
        assert!(model.feed.is_empty());
    }

    #[test]
    fn reply_writing_ignores_empty_and_sends_non_empty() {
        // Setup
        let mut model = Model::new();
        model.update(Update::ThreadLoaded(BoardThreadDetail {
            tags: Vec::new(),
            id: "thr-9".to_owned(),
            board_id: "b".to_owned(),
            author_id: "s".to_owned(),
            title: "Hi".to_owned(),
            body: String::new(),
            status: BoardStatus::Open,
            urgency: BoardUrgency::Normal,
            last_activity_at: 0,
            messages: Vec::new(),
            attachments: Vec::new(),
        }));
        model.apply(Action::WriteReply);

        // Execute
        let empty = model.apply(Action::Submit);
        model.apply(Action::WriteReply);
        for c in "ok".chars() {
            model.apply(Action::Type(c));
        }
        let sent = model.apply(Action::Submit);

        // Assert
        assert_eq!(empty, None);
        assert_eq!(sent, Some(Command::ReplyThread { thread_id: "thr-9".to_owned(), body: "ok".to_owned() }));
        assert_eq!(model.prompt, Prompt::None);
    }

    #[test]
    fn config_view_scrolls_and_reports_read_errors() {
        // Setup
        let mut model = Model::new();
        model.phase = Phase::Running;

        // Execute
        let asked = model.apply(Action::ShowConfig);
        model.config_read(Ok("[aeon]\nshow = \"daemon\"\n".to_owned()));
        for _ in 0..5 {
            model.apply(Action::Scroll(Scroll::Down));
        }
        model.config_read(Err("no such file".to_owned()));

        // Assert
        assert_eq!(asked, Some(Command::ReadConfig));
        assert_eq!(model.config_top, 1);
        assert_eq!(model.screen, Screen::Main);
        assert_eq!(model.notice.map(|notice| notice.text).as_deref(), Some("no such file"));
    }

    #[test]
    fn log_scrollback_holds_position_when_new_lines_arrive() {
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
}

//! What the interface knows and shows, and how each action of the operator's changes it.

use std::collections::VecDeque;
use std::time::Instant;

use egregore_contracts::graph::GraphSnapshot;
use egregore_contracts::{AgentCounts, DaemonPollingState, operator_name};

use crate::board::{
    BoardAttachment, BoardAttachmentKind, BoardEngagement, BoardFeedItem, BoardReaction, BoardThreadDetail,
    BoardVerdict, EngagementBuffer, EngagementEventKind, Panel, unread_count,
};
use crate::graph::{GraphDir, move_focus};
use crate::log::{LogLine, Tone};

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

/// The factory's agents, counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Agents {
    pub working: usize,
    pub waiting: usize,
}

impl Agents {
    /// Converts summary counts returned by `SwarmObserver::snapshot`.
    #[must_use]
    pub const fn from_counts(counts: &AgentCounts) -> Self {
        Self { working: counts.working, waiting: counts.waiting }
    }
}

/// What the daemon's feed reports every few seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub feed: Vec<BoardFeedItem>,
    pub agents: Agents,
    pub polling: DaemonPollingState,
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
    Aeon(String),
    ThreadLoaded(BoardThreadDetail),
    /// When the next pass starts, as local RFC 3339, or `None` when none is planned.
    NextPass(Option<String>),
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
    /// Records engagement events via `FeedViewer::record_engagement`.
    RecordEngagement(Vec<BoardEngagement>),
    Stop,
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
    SnoozeThread,
    ShowConfig,
    HideConfig,
    Scroll(Scroll),
    GraphMove(GraphDir),
    GraphNextProject,
    GraphPrevProject,
    GraphResetView,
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
    /// The operator writes a reply to the open thread.
    Writing(String),
    ConfirmStop,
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
    pub(crate) panel: Panel,
    pub(crate) agents: Agents,
    pub(crate) polling: DaemonPollingState,
    pub(crate) next_pass: Option<String>,
    pub(crate) prompt: Prompt,
    pub(crate) notice: Option<String>,
    pub(crate) screen: Screen,
    /// The machine config's lines, read each time the config view opens.
    pub(crate) config: Vec<String>,
    /// The config line at the top of the config view.
    pub(crate) config_top: usize,
    /// Log entries the operator has scrolled back past, newest first, or 0 to follow the log.
    pub(crate) log_back: usize,
    /// The aeon's terminal, named on the status line.
    pub(crate) aeon: String,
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
            panel: Panel::Log,
            agents: Agents::default(),
            polling: DaemonPollingState::Paused,
            next_pass: None,
            prompt: Prompt::None,
            notice: None,
            screen: Screen::Main,
            config: Vec::new(),
            config_top: 0,
            log_back: 0,
            aeon: String::new(),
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
        unread_count(&self.feed)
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

    pub(crate) fn update(&mut self, update: Update) {
        match update {
            Update::Log(line) => self.push_log(line),
            Update::NextPass(at) => self.next_pass = at,
            Update::Aeon(aeon) => self.aeon = aeon,
            Update::Graphs(graphs) => {
                self.graphs = graphs;
                if self.graph_project >= self.graphs.len() {
                    self.graph_project = self.graphs.len().saturating_sub(1);
                }
                if let Some(snap) = self.graphs.get(self.graph_project)
                    && self.graph_selected >= snap.nodes.len()
                {
                    self.graph_selected = snap.nodes.len().saturating_sub(1);
                }
            }
            Update::Snapshot(snapshot) => {
                self.feed = snapshot.feed;
                if self.selected >= self.feed.len() {
                    self.selected = self.feed.len().saturating_sub(1);
                }
                self.agents = snapshot.agents;
                self.polling = snapshot.polling;
                self.now = snapshot.now;
            }
            Update::ThreadLoaded(detail) => {
                self.mark_read(&detail.id);
                self.open_thread = Some(detail);
            }
        }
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

    fn active_unresolved_attachment(&self) -> Option<&BoardAttachment> {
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
                } else if self.panel == Panel::Board && self.open_thread.is_none() {
                    self.scroll_board(way);
                } else if self.panel == Panel::Graph {
                    self.cycle_graph_node(way);
                } else if self.panel == Panel::Log {
                    self.scroll_log(way);
                }
                None
            }
            Action::GraphMove(dir) => {
                if let Some(snap) = self.graphs.get(self.graph_project) {
                    if let Some(next) = move_focus(snap, self.graph_selected, dir) {
                        self.graph_selected = next;
                        if let Some(node) = snap.nodes.get(next) {
                            let target_x = node.column * 29;
                            let target_y = node.row * 5;
                            self.graph_scroll_x = target_x.saturating_sub(12);
                            self.graph_scroll_y = target_y.saturating_sub(4);
                        }
                    } else {
                        match dir {
                            GraphDir::Right => self.graph_scroll_x = self.graph_scroll_x.saturating_add(6),
                            GraphDir::Left => self.graph_scroll_x = self.graph_scroll_x.saturating_sub(6),
                            GraphDir::Down => self.graph_scroll_y = self.graph_scroll_y.saturating_add(2),
                            GraphDir::Up => self.graph_scroll_y = self.graph_scroll_y.saturating_sub(2),
                        }
                    }
                }
                None
            }
            Action::GraphNextProject => {
                if !self.graphs.is_empty() {
                    self.graph_project = (self.graph_project + 1) % self.graphs.len();
                    self.graph_selected = 0;
                    self.graph_scroll_x = 0;
                    self.graph_scroll_y = 0;
                }
                None
            }
            Action::GraphPrevProject => {
                if !self.graphs.is_empty() {
                    self.graph_project = (self.graph_project + self.graphs.len() - 1) % self.graphs.len();
                    self.graph_selected = 0;
                    self.graph_scroll_x = 0;
                    self.graph_scroll_y = 0;
                }
                None
            }
            Action::GraphResetView => {
                self.graph_selected = 0;
                self.graph_scroll_x = 0;
                self.graph_scroll_y = 0;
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
            Action::WriteReply => {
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
            Action::Submit => self.submit_reply(),
            Action::ChooseOption(number) => self.choose_poll_option(number),
            Action::Approve => self.judge_attachment(BoardVerdict::Approve),
            Action::Refuse => self.judge_attachment(BoardVerdict::Refuse),
            Action::Revise => self.revise_spec_attachment(),
            Action::DismissThread => {
                self.react_active_thread(BoardReaction::Dismiss, EngagementEventKind::ThreadDismissed)
            }
            Action::UpvoteThread => self.react_active_thread(BoardReaction::Upvote, EngagementEventKind::ReactionSet),
            Action::SnoozeThread => self.react_active_thread(BoardReaction::Snooze, EngagementEventKind::ThreadSnoozed),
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

    fn switch_panel(&mut self, target: Panel) -> Option<Command> {
        let was_board = self.panel == Panel::Board;
        self.panel = target;
        self.screen = Screen::Main;
        if target == Panel::Board {
            for item in &self.feed {
                self.engagement.push_high_frequency(BoardEngagement {
                    kind: EngagementEventKind::FeedImpression,
                    thread_id: Some(item.id.clone()),
                    board_id: Some(item.board_id.clone()),
                    dwell_ms: 0,
                    created_at: self.now,
                });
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
        let item = self.selected_item()?.clone();
        self.mark_read(&item.id);
        self.immediate_engagement.push(BoardEngagement {
            kind: EngagementEventKind::ThreadOpened,
            thread_id: Some(item.id.clone()),
            board_id: Some(item.board_id),
            dwell_ms: 0,
            created_at: self.now,
        });
        Some(Command::OpenThread { thread_id: item.id })
    }

    fn scroll_log(&mut self, way: Scroll) {
        let oldest = self.log.len().saturating_sub(1);
        self.log_back = match way {
            Scroll::Up => (self.log_back + 1).min(oldest),
            Scroll::Down => self.log_back.saturating_sub(1),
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
            self.engagement.push_high_frequency(BoardEngagement {
                kind: EngagementEventKind::ScrollSkip,
                thread_id: Some(skipped.id.clone()),
                board_id: Some(skipped.board_id.clone()),
                dwell_ms: 0,
                created_at: self.now,
            });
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

    fn submit_reply(&mut self) -> Option<Command> {
        let Prompt::Writing(text) = std::mem::replace(&mut self.prompt, Prompt::None) else {
            return None;
        };
        let thread = self.open_thread.as_ref()?;
        if text.trim().is_empty() {
            return None;
        }
        self.immediate_engagement.push(BoardEngagement {
            kind: EngagementEventKind::ReplySent,
            thread_id: Some(thread.id.clone()),
            board_id: Some(thread.board_id.clone()),
            dwell_ms: 0,
            created_at: self.now,
        });
        Some(Command::ReplyThread { thread_id: thread.id.clone(), body: text })
    }

    fn judge_attachment(&mut self, verdict: BoardVerdict) -> Option<Command> {
        let att = self.active_unresolved_attachment()?;
        let allowed = matches!(
            (&att.payload, verdict),
            (BoardAttachmentKind::FileRequest { .. }, BoardVerdict::Approve | BoardVerdict::Refuse)
                | (BoardAttachmentKind::SpecDraft { .. }, BoardVerdict::Approve)
                | (BoardAttachmentKind::Note { .. }, BoardVerdict::Ack)
        );
        if !allowed {
            return None;
        }
        let attachment_id = att.id.clone();
        self.mark_open_attachment_resolved(&attachment_id, verdict, None);
        Some(Command::SubmitVerdict { attachment_id, verdict, choice: None, note: String::new() })
    }

    fn revise_spec_attachment(&mut self) -> Option<Command> {
        let att = self.active_unresolved_attachment()?;
        let BoardAttachmentKind::SpecDraft { spec_id, issue, .. } = &att.payload else {
            return None;
        };
        if spec_id.trim().is_empty() {
            self.notice = Some("this spec_draft has no stored spec revision".to_owned());
            return None;
        }
        let (attachment_id, spec_id, issue) = (att.id.clone(), spec_id.clone(), issue.clone());
        self.mark_open_attachment_resolved(&attachment_id, BoardVerdict::Revise, None);
        Some(Command::ReviseSpec { attachment_id, spec_id, issue })
    }

    fn react_active_thread(&mut self, reaction: BoardReaction, event_kind: EngagementEventKind) -> Option<Command> {
        let (thread_id, board_id) = match &self.open_thread {
            Some(detail) => (detail.id.clone(), detail.board_id.clone()),
            None => {
                let item = self.selected_item()?;
                (item.id.clone(), item.board_id.clone())
            }
        };
        self.immediate_engagement.push(BoardEngagement {
            kind: event_kind,
            thread_id: Some(thread_id.clone()),
            board_id: Some(board_id),
            dwell_ms: 0,
            created_at: self.now,
        });
        if reaction == BoardReaction::Dismiss {
            self.feed.retain(|item| item.id != thread_id);
            if self.open_thread.as_ref().is_some_and(|d| d.id == thread_id) {
                self.open_thread = None;
            }
            if self.selected >= self.feed.len() {
                self.selected = self.feed.len().saturating_sub(1);
            }
        }
        Some(Command::ReactThread { thread_id, reaction })
    }

    fn mark_open_attachment_resolved(&mut self, attachment_id: &str, verdict: BoardVerdict, choice: Option<String>) {
        if let Some(detail) = &mut self.open_thread
            && let Some(att) = detail.attachments.iter_mut().find(|a| a.id == attachment_id)
        {
            att.verdict = Some(crate::board::ResolvedVerdict {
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

    use super::{Action, Command, Model, Phase, Prompt, Screen, Scroll, Snapshot, Update};
    use crate::board::{
        BoardAttachment, BoardAttachmentKind, BoardFeedItem, BoardReaction, BoardStatus, BoardThreadDetail,
        BoardUrgency, BoardVerdict, EngagementEventKind, Panel,
    };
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

    fn snapshot(feed: Vec<BoardFeedItem>) -> Update {
        Update::Snapshot(Snapshot {
            feed,
            agents: super::Agents::default(),
            polling: DaemonPollingState::Paused,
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
        assert_eq!(model.notice.as_deref(), Some("no such file"));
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

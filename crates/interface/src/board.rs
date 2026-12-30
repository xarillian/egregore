//! Message board data model, engagement batching buffer, and swappable slot widget for the TUI.

use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use egregore_style::palette::{BAUHAUS_RED, Mode, STUDIO_WHITE};
use egregore_style::text::TextStyles;

/// Flush interval for batched high-frequency attention events.
const ENGAGEMENT_FLUSH_INTERVAL: Duration = Duration::from_secs(3);
/// Maximum buffered high-frequency attention events before forcing a flush.
const ENGAGEMENT_FLUSH_LIMIT: usize = 64;

/// Active view inside the main panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Panel {
    #[default]
    Log,
    Board,
    Graph,
}

/// Urgency level displayed on a board thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardUrgency {
    Normal,
    Blocking,
    Urgent,
}

/// Status of a board thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardStatus {
    Open,
    Resolved,
    Archived,
}

/// Summary row shown in the `Panel::Board` feed list.
#[derive(Debug, Clone, PartialEq)]
pub struct BoardFeedItem {
    pub id: String,
    pub board_id: String,
    pub author_id: String,
    pub title: String,
    pub status: BoardStatus,
    pub urgency: BoardUrgency,
    pub reply_count: u32,
    pub unresolved_attachments: u32,
    pub tags: Vec<String>,
    pub last_activity_at: u64,
    pub score: f64,
    /// When the operator last read the thread, or 0 if they never have.
    pub read_at: u64,
}

impl BoardFeedItem {
    /// Checks whether the thread has activity the operator has not read.
    #[must_use]
    pub const fn is_unread(&self) -> bool {
        self.last_activity_at > self.read_at
    }

    /// Marks everything on the thread so far as read.
    pub(crate) fn mark_read(&mut self) {
        self.read_at = self.read_at.max(self.last_activity_at);
    }
}

/// Who wrote a reply: the operator or an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardSpeaker {
    Operator,
    Agent,
}

/// Nested reply displayed inside an expanded thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardMessage {
    pub id: String,
    pub parent_message_id: Option<String>,
    pub author_id: String,
    pub speaker: BoardSpeaker,
    pub body: String,
    pub created_at: u64,
}

/// File edit request inside a `FileRequest` attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardRequestedFile {
    pub path: String,
    pub reason: String,
    /// The change as diff lines, or `None` for a request that carries no content, which an approval cannot apply.
    pub diff: Option<Vec<String>>,
}

/// Typed structured attachment attached to a thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardAttachmentKind {
    FileRequest {
        files: Vec<BoardRequestedFile>,
    },
    SpecDraft {
        spec_id: String,
        repo: String,
        issue: String,
        episode: u64,
        revision: u32,
        commit_sha: String,
        body: String,
    },
    Poll {
        question: String,
        why_now: String,
        options: Vec<String>,
        recommendation: String,
    },
    Note {
        text: String,
        context: String,
    },
}

/// Verdict choices sent through `FeedViewer::submit_verdict`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardVerdict {
    Approve,
    Refuse,
    Revise,
    Choice,
    Ack,
}

/// Resolved verdict metadata displayed on an attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedVerdict {
    pub actor_id: String,
    pub verdict: BoardVerdict,
    pub choice: Option<String>,
    pub note: String,
    pub resolved_at: u64,
}

/// Attachment record on a thread with its optional verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardAttachment {
    pub id: String,
    pub payload: BoardAttachmentKind,
    pub verdict: Option<ResolvedVerdict>,
}

/// Full expanded thread fetched via `FeedViewer::get_thread`.
#[derive(Debug, Clone, PartialEq)]
pub struct BoardThreadDetail {
    pub id: String,
    pub board_id: String,
    pub author_id: String,
    pub title: String,
    pub body: String,
    pub status: BoardStatus,
    pub urgency: BoardUrgency,
    pub tags: Vec<String>,
    /// When anything last happened on the thread, so a newer feed row tells the interface to load it again.
    pub last_activity_at: u64,
    pub messages: Vec<BoardMessage>,
    pub attachments: Vec<BoardAttachment>,
}

/// Reaction emitted on a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardReaction {
    Upvote,
    Dismiss,
}

/// When the operator wants a thread back in the feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardRemindWhen {
    InAnHour,
    TomorrowMorning,
    WhenSomethingChanges,
}

/// Attention event kind emitted by `Panel::Board`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngagementEventKind {
    FeedImpression,
    ScrollSkip,
    DwellSample,
    ThreadOpened,
    ReplySent,
    ReactionSet,
    ThreadDismissed,
    ReminderSet,
}

/// Single engagement event buffered or sent immediately via `FeedViewer::record_engagement`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardEngagement {
    pub kind: EngagementEventKind,
    pub thread_id: Option<String>,
    pub board_id: Option<String>,
    pub dwell_ms: u64,
    pub created_at: u64,
}

impl BoardEngagement {
    /// Returns an event of `kind` on one thread, stamped `created_at` Unix seconds.
    pub(crate) fn on_thread(kind: EngagementEventKind, thread_id: &str, board_id: &str, created_at: u64) -> Self {
        Self {
            kind,
            thread_id: Some(thread_id.to_owned()),
            board_id: Some(board_id.to_owned()),
            dwell_ms: 0,
            created_at,
        }
    }
}

/// Batches high-frequency engagement events (flush every 3s or 64 events) and passes immediate ones right through.
#[derive(Debug)]
pub(crate) struct EngagementBuffer {
    pending: Vec<BoardEngagement>,
    last_flush: Instant,
}

impl EngagementBuffer {
    /// Creates an empty buffer stamped at the current instant.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self { pending: Vec::new(), last_flush: Instant::now() }
    }

    /// Pushes a high-frequency engagement event into the batch buffer.
    pub(crate) fn push_high_frequency(&mut self, event: BoardEngagement) {
        self.pending.push(event);
    }

    /// Returns `true` when the buffer has reached the size cap or elapsed flush interval.
    #[must_use]
    pub(crate) fn should_flush(&self, now: Instant) -> bool {
        !self.pending.is_empty()
            && (self.pending.len() >= ENGAGEMENT_FLUSH_LIMIT
                || now.saturating_duration_since(self.last_flush) >= ENGAGEMENT_FLUSH_INTERVAL)
    }

    /// Drains all buffered events and resets the flush timer.
    pub(crate) fn take_all(&mut self, now: Instant) -> Vec<BoardEngagement> {
        self.last_flush = now;
        std::mem::take(&mut self.pending)
    }
}

/// Counts shown by the default slot widget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotContext<'a> {
    pub unread_posts: usize,
    pub working_agents: usize,
    pub waiting_agents: usize,
    pub archons_active: usize,
    pub archons_total: usize,
    pub aeon: &'a str,
    pub mode: Mode,
}

/// Swappable widget drawn in the former queue composition slot.
pub trait SlotWidget: std::fmt::Debug + Send {
    /// Renders the widget into `rect` and returns an optional clickable link region opening `Panel::Board`.
    fn render(&self, rect: Rect, ctx: &SlotContext<'_>, buf: &mut Buffer) -> Option<Rect>;
}

/// Default slot widget showing a clickable board chip with the unread thread count, and swarm status.
#[derive(Debug, Default)]
pub struct BoardLinkWidget;

impl SlotWidget for BoardLinkWidget {
    fn render(&self, rect: Rect, ctx: &SlotContext<'_>, buf: &mut Buffer) -> Option<Rect> {
        if rect.width == 0 || rect.height == 0 {
            return None;
        }
        let TextStyles { bold, quiet, red, .. } = TextStyles::of(ctx.mode);
        let chip = Style::new().fg(STUDIO_WHITE.color()).bg(BAUHAUS_RED.color()).add_modifier(Modifier::BOLD);
        let count_style = if ctx.unread_posts > 0 { red.add_modifier(Modifier::BOLD) } else { bold };

        let (chip_end, _) = buf.set_stringn(rect.x, rect.y, " board ", usize::from(rect.width), chip);
        let count = format!(" {} unread", ctx.unread_posts);
        let (end_x, _) =
            buf.set_stringn(chip_end, rect.y, &count, usize::from(rect.right().saturating_sub(chip_end)), count_style);
        let link_rect = Rect::new(rect.x, rect.y, end_x.saturating_sub(rect.x).max(1), 1);

        let row_counts = rect.y + 2;
        if row_counts < rect.bottom() {
            let mut at = rect.x;
            for (count, word) in [(ctx.working_agents, "working"), (ctx.waiting_agents, "waiting")] {
                let c = count.to_string();
                at = buf.set_stringn(at, row_counts, &c, usize::from(rect.right().saturating_sub(at)), bold).0;
                at = buf
                    .set_stringn(at + 1, row_counts, word, usize::from(rect.right().saturating_sub(at + 1)), quiet)
                    .0
                    + 2;
            }
            if ctx.archons_total > 0 && at < rect.right() {
                let ratio = format!("{}/{}", ctx.archons_active, ctx.archons_total);
                at = buf.set_stringn(at, row_counts, &ratio, usize::from(rect.right().saturating_sub(at)), bold).0;
                buf.set_stringn(at + 1, row_counts, "archons", usize::from(rect.right().saturating_sub(at + 1)), quiet);
            }
        }

        let row_aeon = rect.y + 3;
        if row_aeon < rect.bottom() {
            let watching =
                if ctx.aeon.is_empty() { "no aeon found".to_owned() } else { "the aeon is watching".to_owned() };
            buf.set_stringn(rect.x, row_aeon, &watching, usize::from(rect.width), quiet);
        }

        Some(link_rect)
    }
}

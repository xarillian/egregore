#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Pure domain model for the `divining` board, nested threads, typed attachments, verdicts,
//! reactions, append-only attention log, and feed rank weights.

pub mod attachment;
pub mod attention;
pub mod events;
pub mod held;
pub mod ids;
pub mod mentions;
pub mod model;
mod persisted;
pub mod question;
pub mod reaction;
pub mod reminder;
pub mod spec;
pub mod tags;
pub mod weights;
pub mod wire;
mod work_reaction;

pub use attachment::{
    Attachment, AttachmentKind, AttachmentPayload, AttachmentVerdict, FileChange, MAX_REQUESTED_FILE_BYTES,
    RequestedFile, VerdictKind, validate_resolver_for_kind, validate_verdict_for_kind,
};
pub use attention::{EngagementEvent, EngagementKind, NewEngagementEvent};
pub use egregore_contracts::error::{Error, Result};
pub use events::{ThreadEvent, ThreadEventBody};
pub use held::{HeldAction, HeldAnswer, HeldState};
pub use ids::{AttachmentId, BoardId, Cursor, MessageId, Seq, ThreadId};
pub use mentions::mentions;
pub use model::{
    AuthorRole, Board, Message, NewAttachment, NewReply, NewThread, NewVerdict, ParentKind, ParentRef, ThreadDetail,
    ThreadFilter, ThreadStatus, ThreadSummary, Urgency,
};
pub use question::{Answer, NewQuestion, QUESTION_ID_PREFIX, Question};
pub use reaction::{ReactionKind, ReactionTarget};
pub use reminder::{RemindWhen, Reminder};
pub use spec::{NewSpec, SpecRecord};
pub use tags::{APPROVAL_TAG, MAX_AUTHOR_TAGS, board_tags, validate_author_tags};
pub use weights::{ActiveRankWeights, RankWeights};
pub use work_reaction::{WorkReaction, WorkReactionKind};

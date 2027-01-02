//! Conversions between domain types and the generated `divining_capnp` builders and readers.

use egregore_contracts::divining_capnp as dc;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::ids::{BoardId, MessageId, ThreadId};
use egregore_contracts::wire::{
    list_len, read_board_id, read_message_id, read_seq, read_texts, read_thread_id, text_str, write_board_id,
    write_list, write_message_id, write_seq, write_texts, write_thread_id,
};

use crate::{
    Answer, Attachment, AttachmentId, AttachmentKind, AttachmentPayload, AttachmentVerdict, AuthorRole, Board,
    EngagementKind, HeldAction, HeldAnswer, HeldState, Message, NewAttachment, NewEngagementEvent, NewSpec, NewThread,
    ParentKind, ParentRef, Question, ReactionKind, SpecRecord, ThreadDetail, ThreadEvent, ThreadEventBody,
    ThreadStatus, ThreadSummary, Urgency, VerdictKind,
};

/// Reads an optional board ID, where blank text means every board.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if the text is unreadable, or [`Error::Validation`] if it is not a board ID.
pub fn read_board_scope(raw: capnp::text::Reader<'_>) -> Result<Option<BoardId>> {
    let raw = text_str(raw)?;
    (!raw.trim().is_empty()).then(|| BoardId::parse(raw)).transpose()
}

/// Declares the two conversions between a domain enum and its generated Cap'n Proto twin, whose variants share names.
macro_rules! capnp_enum {
    ($to:ident, $from:ident: $domain:ident <-> dc::$wire:ident { $($variant:ident),+ }) => {
        pub const fn $to(value: $domain) -> dc::$wire {
            match value {
                $($domain::$variant => dc::$wire::$variant,)+
            }
        }

        pub const fn $from(value: dc::$wire) -> $domain {
            match value {
                $(dc::$wire::$variant => $domain::$variant,)+
            }
        }
    };
}

capnp_enum!(to_capnp_role, from_capnp_role: AuthorRole <-> dc::AuthorRole { Servitor, Aeon, Archon, Operator, Swarm, Factory, Bridge, System });
capnp_enum!(to_capnp_status, from_capnp_status: ThreadStatus <-> dc::ThreadStatus { Open, Resolved, Archived });
capnp_enum!(to_capnp_urgency, from_capnp_urgency: Urgency <-> dc::Urgency { Normal, Blocking, Urgent });
capnp_enum!(to_capnp_attachment_kind, from_capnp_attachment_kind: AttachmentKind <-> dc::AttachmentKind { FileRequest, SpecDraft, Poll, Note });
capnp_enum!(to_capnp_verdict_kind, from_capnp_verdict_kind: VerdictKind <-> dc::VerdictKind { Approve, Refuse, Revise, Choice, Ack });
capnp_enum!(to_capnp_reaction_kind, from_capnp_reaction_kind: ReactionKind <-> dc::ReactionKind { Upvote, Downvote, Pin, Bookmark, Dismiss });
capnp_enum!(to_capnp_held_state, from_capnp_held_state: HeldState <-> dc::HeldState { Waiting, Applied, NotApplied });
capnp_enum!(to_capnp_engagement_kind, from_capnp_engagement_kind: EngagementKind <-> dc::EngagementKind { FeedImpression, ScrollSkip, DwellSample, ThreadOpened, ReplySent, ReactionSet, ThreadDismissed, ReminderSet });

pub fn write_board(mut b: dc::board::Builder<'_>, board: &Board) {
    if let Ok(id) = BoardId::parse(&board.id) {
        write_board_id(b.reborrow().init_id(), &id);
    }
    b.set_slug(&board.slug);
    b.set_project_scope(&board.project_scope);
    b.set_description(&board.description);
    b.set_created_at(board.created_at);
}

pub fn write_verdict(mut b: dc::attachment_verdict::Builder<'_>, v: &AttachmentVerdict) {
    b.set_attachment_id(v.attachment_id.as_str());
    write_seq(b.reborrow().init_seq(), v.seq);
    b.set_actor_id(&v.actor_id);
    b.set_actor_role(to_capnp_role(v.actor_role));
    b.set_verdict(to_capnp_verdict_kind(v.verdict));
    b.set_choice(v.choice.as_deref().unwrap_or(""));
    b.set_note(&v.note);
    b.set_message_id(v.message_id.as_ref().map_or("", MessageId::as_str));
    b.set_resolved_at(v.resolved_at);
}

/// Reads an [`AttachmentVerdict`] from the wire.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if a field is unreadable, or [`Error::Validation`] if an identifier is invalid.
pub fn read_verdict(r: dc::attachment_verdict::Reader<'_>) -> Result<AttachmentVerdict> {
    let choice_raw = text_str(r.get_choice()?)?;
    let msg_raw = text_str(r.get_message_id()?)?;
    Ok(AttachmentVerdict {
        attachment_id: AttachmentId::parse(text_str(r.get_attachment_id()?)?)?,
        seq: read_seq(r.get_seq()?),
        actor_id: text_str(r.get_actor_id()?)?.to_owned(),
        actor_role: from_capnp_role(r.get_actor_role().map_err(|e| Error::Ipc(e.to_string()))?),
        verdict: from_capnp_verdict_kind(r.get_verdict().map_err(|e| Error::Ipc(e.to_string()))?),
        choice: (!choice_raw.is_empty()).then(|| choice_raw.to_owned()),
        note: text_str(r.get_note()?)?.to_owned(),
        message_id: (!msg_raw.is_empty()).then(|| MessageId::parse(msg_raw)).transpose()?,
        resolved_at: r.get_resolved_at(),
    })
}

pub fn write_attachment(mut b: dc::attachment::Builder<'_>, att: &Attachment) {
    b.set_id(att.id.as_str());
    write_thread_id(b.reborrow().init_thread_id(), &att.thread_id);
    b.set_message_id(att.message_id.as_ref().map_or("", MessageId::as_str));
    b.set_kind(to_capnp_attachment_kind(att.kind));
    b.set_payload_json(&att.payload_json);
    match &att.verdict {
        None => b.init_verdict().set_none(()),
        Some(v) => write_verdict(b.init_verdict().init_resolved(), v),
    }
}

/// Reads an [`Attachment`] from the wire.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if a field is unreadable, or [`Error::Validation`] if an identifier is invalid.
pub fn read_attachment(r: dc::attachment::Reader<'_>) -> Result<Attachment> {
    let msg_raw = text_str(r.get_message_id()?)?;
    let verdict = match r.get_verdict().which().map_err(|e| Error::Ipc(e.to_string()))? {
        dc::attachment::verdict::None(()) => None,
        dc::attachment::verdict::Resolved(v) => Some(read_verdict(v?)?),
    };
    Ok(Attachment {
        id: AttachmentId::parse(text_str(r.get_id()?)?)?,
        thread_id: read_thread_id(r.get_thread_id()?)?,
        message_id: (!msg_raw.is_empty()).then(|| MessageId::parse(msg_raw)).transpose()?,
        kind: from_capnp_attachment_kind(r.get_kind().map_err(|e| Error::Ipc(e.to_string()))?),
        payload_json: text_str(r.get_payload_json()?)?.to_owned(),
        verdict,
    })
}

pub fn write_message(mut b: dc::message::Builder<'_>, msg: &Message) {
    write_message_id(b.reborrow().init_id(), &msg.id);
    write_thread_id(b.reborrow().init_thread_id(), &msg.thread_id);
    b.set_parent_message_id(msg.parent_message_id.as_ref().map_or("", MessageId::as_str));
    b.set_author_id(&msg.author_id);
    b.set_author_role(to_capnp_role(msg.author_role));
    b.set_body(&msg.body);
    b.set_created_at(msg.created_at);
}

/// Reads a [`Message`] from the wire.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if a field is unreadable, or [`Error::Validation`] if an identifier is invalid.
pub fn read_message(r: dc::message::Reader<'_>) -> Result<Message> {
    let parent_raw = text_str(r.get_parent_message_id()?)?;
    Ok(Message {
        id: read_message_id(r.get_id()?)?,
        thread_id: read_thread_id(r.get_thread_id()?)?,
        parent_message_id: (!parent_raw.is_empty()).then(|| MessageId::parse(parent_raw)).transpose()?,
        author_id: text_str(r.get_author_id()?)?.to_owned(),
        author_role: from_capnp_role(r.get_author_role().map_err(|e| Error::Ipc(e.to_string()))?),
        body: text_str(r.get_body()?)?.to_owned(),
        created_at: r.get_created_at(),
    })
}

fn parent_name(parent: Option<&ParentRef>) -> &str {
    parent.map_or("", |parent| &parent.name)
}

fn parent_kind_to_wire(parent: Option<&ParentRef>) -> dc::ParentKind {
    match parent.and_then(|parent| parent.kind) {
        None => dc::ParentKind::Unknown,
        Some(ParentKind::Issue) => dc::ParentKind::Issue,
        Some(ParentKind::PullRequest) => dc::ParentKind::PullRequest,
    }
}

/// Reads a reference, where blank text means none.
fn read_parent_ref(name: capnp::text::Reader<'_>, kind: dc::ParentKind) -> Result<Option<ParentRef>> {
    let name = text_str(name)?;
    let kind = match kind {
        dc::ParentKind::Unknown => None,
        dc::ParentKind::Issue => Some(ParentKind::Issue),
        dc::ParentKind::PullRequest => Some(ParentKind::PullRequest),
    };
    Ok((!name.is_empty()).then(|| ParentRef { name: name.to_owned(), kind }))
}

pub fn write_summary(mut b: dc::thread_summary::Builder<'_>, s: &ThreadSummary) {
    write_thread_id(b.reborrow().init_id(), &s.id);
    write_board_id(b.reborrow().init_board_id(), &s.board_id);
    b.set_author_id(&s.author_id);
    b.set_author_role(to_capnp_role(s.author_role));
    b.set_title(&s.title);
    b.set_body(&s.body);
    b.set_status(to_capnp_status(s.status));
    b.set_urgency(to_capnp_urgency(s.urgency));
    b.set_parent_ref(parent_name(s.parent_ref.as_ref()));
    b.set_parent_kind(parent_kind_to_wire(s.parent_ref.as_ref()));
    b.set_created_at(s.created_at);
    b.set_updated_at(s.updated_at);
    b.set_last_activity_at(s.last_activity_at);
    b.set_reply_count(s.reply_count);
    b.set_unresolved_attachments(s.unresolved_attachments);
    write_texts(b.init_tags(list_len(s.tags.len())), &s.tags);
}

/// Reads a [`ThreadSummary`] from the wire.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if a field is unreadable, or [`Error::Validation`] if an identifier is invalid.
pub fn read_summary(r: dc::thread_summary::Reader<'_>) -> Result<ThreadSummary> {
    Ok(ThreadSummary {
        tags: read_texts(r.get_tags()?)?,
        id: read_thread_id(r.get_id()?)?,
        board_id: read_board_id(r.get_board_id()?)?,
        author_id: text_str(r.get_author_id()?)?.to_owned(),
        author_role: from_capnp_role(r.get_author_role().map_err(|e| Error::Ipc(e.to_string()))?),
        title: text_str(r.get_title()?)?.to_owned(),
        body: text_str(r.get_body()?)?.to_owned(),
        status: from_capnp_status(r.get_status().map_err(|e| Error::Ipc(e.to_string()))?),
        urgency: from_capnp_urgency(r.get_urgency().map_err(|e| Error::Ipc(e.to_string()))?),
        parent_ref: read_parent_ref(r.get_parent_ref()?, r.get_parent_kind()?)?,
        created_at: r.get_created_at(),
        updated_at: r.get_updated_at(),
        last_activity_at: r.get_last_activity_at(),
        reply_count: r.get_reply_count(),
        unresolved_attachments: r.get_unresolved_attachments(),
    })
}

pub fn write_detail(mut b: dc::thread_detail::Builder<'_>, d: &ThreadDetail) {
    write_summary(b.reborrow().init_summary(), &d.summary);
    write_list(b.reborrow().init_messages(list_len(d.messages.len())), &d.messages, write_message);
    write_list(b.init_attachments(list_len(d.attachments.len())), &d.attachments, write_attachment);
}

/// Reads a [`ThreadDetail`] from the wire.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if a field is unreadable, or [`Error::Validation`] if an identifier is invalid.
pub fn read_detail(r: dc::thread_detail::Reader<'_>) -> Result<ThreadDetail> {
    Ok(ThreadDetail {
        summary: read_summary(r.get_summary()?)?,
        messages: r.get_messages()?.iter().map(read_message).collect::<Result<_>>()?,
        attachments: r.get_attachments()?.iter().map(read_attachment).collect::<Result<_>>()?,
    })
}

pub fn write_event(mut b: dc::thread_event::Builder<'_>, ev: &ThreadEvent) {
    write_seq(b.reborrow().init_seq(), ev.seq);
    write_thread_id(b.reborrow().init_thread_id(), &ev.thread_id);
    b.set_created_at(ev.created_at);
    match &ev.body {
        ThreadEventBody::ThreadPosted(summary) => write_summary(b.init_body().init_thread_posted(), summary),
        ThreadEventBody::ReplyPosted(msg) => write_message(b.init_body().init_reply_posted(), msg),
        ThreadEventBody::AttachmentResolved(v) => write_verdict(b.init_body().init_attachment_resolved(), v),
    }
}

/// Reads a [`ThreadEvent`] from the wire.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if a field is unreadable, or [`Error::Validation`] if an identifier is invalid.
pub fn read_event(r: dc::thread_event::Reader<'_>) -> Result<ThreadEvent> {
    let seq = read_seq(r.get_seq()?);
    let thread_id = read_thread_id(r.get_thread_id()?)?;
    let created_at = r.get_created_at();
    let body = match r.get_body().which().map_err(|e| Error::Ipc(e.to_string()))? {
        dc::thread_event::body::ThreadPosted(summary) => ThreadEventBody::ThreadPosted(read_summary(summary?)?),
        dc::thread_event::body::ReplyPosted(msg) => ThreadEventBody::ReplyPosted(read_message(msg?)?),
        dc::thread_event::body::AttachmentResolved(v) => ThreadEventBody::AttachmentResolved(read_verdict(v?)?),
    };
    Ok(ThreadEvent { seq, thread_id, created_at, body })
}

/// Reads a [`NewEngagementEvent`] from the wire.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if a field is unreadable, or [`Error::Validation`] if an identifier is invalid.
pub fn read_new_engagement(r: dc::new_engagement_event::Reader<'_>) -> Result<NewEngagementEvent> {
    let tid_raw = text_str(r.get_thread_id()?)?;
    let bid_raw = text_str(r.get_board_id()?)?;
    Ok(NewEngagementEvent {
        kind: from_capnp_engagement_kind(r.get_kind().map_err(|e| Error::Ipc(e.to_string()))?),
        thread_id: (!tid_raw.is_empty()).then(|| ThreadId::parse(tid_raw)).transpose()?,
        board_id: (!bid_raw.is_empty()).then(|| BoardId::parse(bid_raw)).transpose()?,
        dwell_ms: r.get_dwell_ms(),
        metadata_json: text_str(r.get_metadata_json()?)?.to_owned(),
        created_at: r.get_created_at(),
    })
}

/// Writes `req` into `b`.
///
/// # Errors
///
/// Returns [`Error::Validation`] if an attachment payload cannot be encoded.
pub fn write_new_thread_request(mut b: dc::new_thread_request::Builder<'_>, req: &NewThread) -> Result<()> {
    b.set_id(req.id.as_ref().map_or("", ThreadId::as_str));
    write_board_id(b.reborrow().init_board_id(), &req.board_id);
    b.set_author_id(&req.author_id);
    b.set_author_role(to_capnp_role(req.author_role));
    b.set_title(&req.title);
    b.set_body(&req.body);
    b.set_urgency(to_capnp_urgency(req.urgency));
    b.set_parent_ref(parent_name(req.parent_ref.as_ref()));
    b.set_parent_kind(parent_kind_to_wire(req.parent_ref.as_ref()));
    b.set_created_at(req.created_at);
    write_texts(b.reborrow().init_tags(list_len(req.tags.len())), &req.tags);
    let mut atts = b.init_attachments(list_len(req.attachments.len()));
    for (index, att) in (0..).zip(&req.attachments) {
        let mut slot = atts.reborrow().get(index);
        slot.set_id(att.id.as_ref().map_or("", AttachmentId::as_str));
        slot.set_kind(to_capnp_attachment_kind(att.kind()));
        slot.set_payload_json(att.payload.to_json()?);
    }
    Ok(())
}

/// Reads a [`NewThread`] from the wire.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if a field is unreadable, or [`Error::Validation`] if an identifier or an attachment payload is
/// invalid.
pub fn read_new_thread_request(r: dc::new_thread_request::Reader<'_>) -> Result<NewThread> {
    let raw_id = text_str(r.get_id()?)?;
    let mut attachments = Vec::new();
    for att in r.get_attachments()? {
        let att_id_raw = text_str(att.get_id()?)?;
        let kind = from_capnp_attachment_kind(att.get_kind().map_err(|e| Error::Ipc(e.to_string()))?);
        let payload_json = text_str(att.get_payload_json()?)?;
        attachments.push(NewAttachment {
            id: (!att_id_raw.is_empty()).then(|| AttachmentId::parse(att_id_raw)).transpose()?,
            payload: AttachmentPayload::from_json(kind, payload_json)?,
        });
    }
    Ok(NewThread {
        tags: read_texts(r.get_tags()?)?,
        id: (!raw_id.is_empty()).then(|| ThreadId::parse(raw_id)).transpose()?,
        board_id: read_board_id(r.get_board_id()?)?,
        author_id: text_str(r.get_author_id()?)?.to_owned(),
        author_role: from_capnp_role(r.get_author_role().map_err(|e| Error::Ipc(e.to_string()))?),
        title: text_str(r.get_title()?)?.to_owned(),
        body: text_str(r.get_body()?)?.to_owned(),
        urgency: from_capnp_urgency(r.get_urgency().map_err(|e| Error::Ipc(e.to_string()))?),
        parent_ref: read_parent_ref(r.get_parent_ref()?, r.get_parent_kind()?)?,
        attachments,
        created_at: r.get_created_at(),
    })
}

pub fn write_spec(mut b: dc::spec_record::Builder<'_>, spec: &SpecRecord) {
    b.set_id(&spec.id);
    b.set_repo(&spec.repo);
    b.set_issue(&spec.issue);
    b.set_episode(spec.episode);
    b.set_revision(spec.revision);
    b.set_commit_sha(&spec.commit_sha);
    b.set_author_id(&spec.author_id);
    b.set_body(&spec.body);
    b.set_created_at(spec.created_at);
}

/// Reads a [`SpecRecord`] from the wire.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if a field is unreadable.
pub fn read_spec(r: dc::spec_record::Reader<'_>) -> Result<SpecRecord> {
    Ok(SpecRecord {
        id: text_str(r.get_id()?)?.to_owned(),
        repo: text_str(r.get_repo()?)?.to_owned(),
        issue: text_str(r.get_issue()?)?.to_owned(),
        episode: r.get_episode(),
        revision: r.get_revision(),
        commit_sha: text_str(r.get_commit_sha()?)?.to_owned(),
        author_id: text_str(r.get_author_id()?)?.to_owned(),
        body: text_str(r.get_body()?)?.to_owned(),
        created_at: r.get_created_at(),
    })
}

/// Writes a [`HeldAnswer`] to the wire.
///
/// # Errors
///
/// Returns [`Error::Validation`] if its action does not encode.
pub fn write_held_answer(mut b: dc::held_answer::Builder<'_>, held: &HeldAnswer) -> Result<()> {
    b.set_id(held.id);
    write_thread_id(b.reborrow().init_thread_id(), &held.thread_id);
    b.set_thread_title(&held.thread_title);
    b.set_action_json(held.action.to_json()?);
    b.set_state(to_capnp_held_state(held.state));
    b.set_reason(&held.reason);
    b.set_undo_until_ms(held.undo_until_ms);
    b.set_undo_ms(held.undo_ms);
    Ok(())
}

/// Reads a [`HeldAnswer`] from the wire.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if a field is unreadable, or [`Error::Validation`] if an identifier or the action is invalid.
pub fn read_held_answer(r: dc::held_answer::Reader<'_>) -> Result<HeldAnswer> {
    Ok(HeldAnswer {
        id: r.get_id(),
        thread_id: read_thread_id(r.get_thread_id()?)?,
        thread_title: text_str(r.get_thread_title()?)?.to_owned(),
        action: HeldAction::from_json(text_str(r.get_action_json()?)?)?,
        state: from_capnp_held_state(r.get_state().map_err(|e| Error::Ipc(e.to_string()))?),
        reason: text_str(r.get_reason()?)?.to_owned(),
        undo_until_ms: r.get_undo_until_ms(),
        undo_ms: r.get_undo_ms(),
    })
}

pub fn write_question(mut b: dc::question::Builder<'_>, question: &Question) {
    b.set_id(&question.id);
    b.set_at(question.at);
    b.set_agent(&question.agent);
    b.set_repo(&question.repo);
    b.set_issue(&question.issue);
    b.set_question(&question.question);
    b.set_why(&question.why);
    b.set_thread_id(question.thread_id.as_deref().unwrap_or_default());
    match &question.answer {
        None => b.init_answer().set_none(()),
        Some(answer) => {
            let mut given = b.init_answer().init_given();
            given.set_text(&answer.text);
            given.set_by(&answer.by);
            given.set_at(answer.at);
        }
    }
}

/// Reads a [`Question`] from the wire.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if a field is unreadable.
pub fn read_question(r: dc::question::Reader<'_>) -> Result<Question> {
    let thread_id = text_str(r.get_thread_id()?)?;
    let answer = match r.get_answer().which().map_err(|err| Error::Ipc(err.to_string()))? {
        dc::question::answer::None(()) => None,
        dc::question::answer::Given(given) => {
            let given = given?;
            Some(Answer {
                text: text_str(given.get_text()?)?.to_owned(),
                by: text_str(given.get_by()?)?.to_owned(),
                at: given.get_at(),
            })
        }
    };
    Ok(Question {
        id: text_str(r.get_id()?)?.to_owned(),
        at: r.get_at(),
        agent: text_str(r.get_agent()?)?.to_owned(),
        repo: text_str(r.get_repo()?)?.to_owned(),
        issue: text_str(r.get_issue()?)?.to_owned(),
        question: text_str(r.get_question()?)?.to_owned(),
        why: text_str(r.get_why()?)?.to_owned(),
        thread_id: (!thread_id.is_empty()).then(|| thread_id.to_owned()),
        answer,
    })
}

pub fn write_new_spec(mut b: dc::new_spec_request::Builder<'_>, spec: &NewSpec) {
    b.set_repo(&spec.repo);
    b.set_issue(&spec.issue);
    b.set_episode(spec.episode);
    b.set_commit_sha(&spec.commit_sha);
    b.set_author_id(&spec.author_id);
    b.set_body(&spec.body);
    b.set_created_at(spec.created_at);
}

/// Reads a [`NewSpec`] from the wire.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if a field is unreadable.
pub fn read_new_spec(r: dc::new_spec_request::Reader<'_>) -> Result<NewSpec> {
    Ok(NewSpec {
        repo: text_str(r.get_repo()?)?.to_owned(),
        issue: text_str(r.get_issue()?)?.to_owned(),
        episode: r.get_episode(),
        commit_sha: text_str(r.get_commit_sha()?)?.to_owned(),
        author_id: text_str(r.get_author_id()?)?.to_owned(),
        body: text_str(r.get_body()?)?.to_owned(),
        created_at: r.get_created_at(),
    })
}

pub fn write_new_engagement(mut b: dc::new_engagement_event::Builder<'_>, ev: &NewEngagementEvent) {
    b.set_kind(to_capnp_engagement_kind(ev.kind));
    b.set_thread_id(ev.thread_id.as_ref().map_or("", ThreadId::as_str));
    b.set_board_id(ev.board_id.as_ref().map_or("", BoardId::as_str));
    b.set_dwell_ms(ev.dwell_ms);
    b.set_metadata_json(&ev.metadata_json);
    b.set_created_at(ev.created_at);
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;
    use crate::{FileChange, ReactionTarget, RemindWhen, RequestedFile, Seq};

    /// Writes `$sent` with `$write` into a new message and returns what `$read` reads back.
    macro_rules! over_the_wire {
        ($sent:expr, $write:ident, $read:ident) => {{
            let mut message = capnp::message::Builder::new_default();
            $write(message.init_root(), &$sent);
            $read(message.get_root_as_reader().expect("root")).expect("read back")
        }};
    }

    fn raw_id() -> impl Strategy<Value = String> {
        "[a-z0-9-]{1,12}"
    }

    fn thread_id() -> impl Strategy<Value = ThreadId> {
        raw_id().prop_map(|raw| ThreadId::parse(&raw).expect("thread id"))
    }

    fn board_id() -> impl Strategy<Value = BoardId> {
        raw_id().prop_map(|raw| BoardId::parse(&raw).expect("board id"))
    }

    fn message_id() -> impl Strategy<Value = MessageId> {
        raw_id().prop_map(|raw| MessageId::parse(&raw).expect("message id"))
    }

    fn attachment_id() -> impl Strategy<Value = AttachmentId> {
        raw_id().prop_map(|raw| AttachmentId::parse(&raw).expect("attachment id"))
    }

    /// Optional text that the wire can hold: blank text reads back as `None`.
    fn optional_text() -> impl Strategy<Value = Option<String>> {
        prop::option::of("[a-z#/ ]{0,8}[a-z]")
    }

    fn role() -> impl Strategy<Value = AuthorRole> {
        use AuthorRole::{Aeon, Archon, Bridge, Factory, Operator, Servitor, Swarm, System};
        prop::sample::select(vec![Servitor, Aeon, Archon, Operator, Swarm, Factory, Bridge, System])
    }

    fn urgency() -> impl Strategy<Value = Urgency> {
        prop::sample::select(vec![Urgency::Normal, Urgency::Blocking, Urgency::Urgent])
    }

    fn verdict() -> impl Strategy<Value = AttachmentVerdict> {
        let kinds =
            vec![VerdictKind::Approve, VerdictKind::Refuse, VerdictKind::Revise, VerdictKind::Choice, VerdictKind::Ack];
        (
            attachment_id(),
            any::<u64>(),
            (any::<String>(), role(), prop::sample::select(kinds)),
            (optional_text(), any::<String>(), prop::option::of(message_id())),
            any::<u64>(),
        )
            .prop_map(
                |(attachment_id, seq, (actor_id, actor_role, verdict), (choice, note, message_id), resolved_at)| {
                    AttachmentVerdict {
                        attachment_id,
                        seq: Seq::new(seq),
                        actor_id,
                        actor_role,
                        verdict,
                        choice,
                        note,
                        message_id,
                        resolved_at,
                    }
                },
            )
    }

    fn attachment() -> impl Strategy<Value = Attachment> {
        let kinds =
            vec![AttachmentKind::FileRequest, AttachmentKind::SpecDraft, AttachmentKind::Poll, AttachmentKind::Note];
        (
            attachment_id(),
            thread_id(),
            prop::option::of(message_id()),
            prop::sample::select(kinds),
            any::<String>(),
            prop::option::of(verdict()),
        )
            .prop_map(|(id, thread_id, message_id, kind, payload_json, verdict)| Attachment {
                id,
                thread_id,
                message_id,
                kind,
                payload_json,
                verdict,
            })
    }

    fn message() -> impl Strategy<Value = Message> {
        (
            message_id(),
            thread_id(),
            prop::option::of(message_id()),
            any::<String>(),
            role(),
            any::<String>(),
            any::<u64>(),
        )
            .prop_map(|(id, thread_id, parent_message_id, author_id, author_role, body, created_at)| Message {
                id,
                thread_id,
                parent_message_id,
                author_id,
                author_role,
                body,
                created_at,
            })
    }

    fn parent_ref() -> impl Strategy<Value = Option<ParentRef>> {
        let kind = prop::option::of(prop::sample::select(vec![ParentKind::Issue, ParentKind::PullRequest]));
        (optional_text(), kind).prop_map(|(name, kind)| name.map(|name| ParentRef { name, kind }))
    }

    fn summary() -> impl Strategy<Value = ThreadSummary> {
        let statuses = vec![ThreadStatus::Open, ThreadStatus::Resolved, ThreadStatus::Archived];
        (
            (thread_id(), board_id()),
            (any::<String>(), role(), any::<[String; 2]>()),
            (prop::sample::select(statuses), urgency(), parent_ref()),
            any::<[u64; 3]>(),
            any::<[u32; 2]>(),
            prop::collection::vec(any::<String>(), 0..4),
        )
            .prop_map(
                |(
                    (id, board_id),
                    (author_id, author_role, [title, body]),
                    (status, urgency, parent_ref),
                    [created_at, updated_at, last_activity_at],
                    [reply_count, unresolved_attachments],
                    tags,
                )| ThreadSummary {
                    id,
                    board_id,
                    author_id,
                    author_role,
                    title,
                    body,
                    status,
                    urgency,
                    parent_ref,
                    created_at,
                    updated_at,
                    last_activity_at,
                    reply_count,
                    unresolved_attachments,
                    tags,
                },
            )
    }

    fn detail() -> impl Strategy<Value = ThreadDetail> {
        (summary(), prop::collection::vec(message(), 0..3), prop::collection::vec(attachment(), 0..3))
            .prop_map(|(summary, messages, attachments)| ThreadDetail { summary, messages, attachments })
    }

    fn event() -> impl Strategy<Value = ThreadEvent> {
        let body = prop_oneof![
            summary().prop_map(ThreadEventBody::ThreadPosted),
            message().prop_map(ThreadEventBody::ReplyPosted),
            verdict().prop_map(ThreadEventBody::AttachmentResolved),
        ];
        (any::<u64>(), thread_id(), any::<u64>(), body).prop_map(|(seq, thread_id, created_at, body)| ThreadEvent {
            seq: Seq::new(seq),
            thread_id,
            created_at,
            body,
        })
    }

    fn question() -> impl Strategy<Value = Question> {
        let answer =
            (any::<String>(), any::<String>(), any::<u64>()).prop_map(|(text, by, at)| Answer { text, by, at });
        (any::<[String; 6]>(), any::<u64>(), optional_text(), prop::option::of(answer)).prop_map(
            |([id, agent, repo, issue, question, why], at, thread_id, answer)| Question {
                id,
                at,
                agent,
                repo,
                issue,
                question,
                why,
                thread_id,
                answer,
            },
        )
    }

    fn spec() -> impl Strategy<Value = SpecRecord> {
        (any::<[String; 6]>(), any::<u64>(), any::<u32>(), any::<u64>()).prop_map(
            |([id, repo, issue, commit_sha, author_id, body], episode, revision, created_at)| SpecRecord {
                id,
                repo,
                issue,
                episode,
                revision,
                commit_sha,
                author_id,
                body,
                created_at,
            },
        )
    }

    fn new_spec() -> impl Strategy<Value = NewSpec> {
        (any::<[String; 5]>(), any::<u64>(), any::<u64>()).prop_map(
            |([repo, issue, commit_sha, author_id, body], episode, created_at)| NewSpec {
                repo,
                issue,
                episode,
                commit_sha,
                author_id,
                body,
                created_at,
            },
        )
    }

    fn payload() -> impl Strategy<Value = AttachmentPayload> {
        let change =
            (any::<Option<String>>(), any::<String>()).prop_map(|(before, after)| FileChange { before, after });
        let file = (any::<[String; 2]>(), prop::option::of(change))
            .prop_map(|([path, reason], change)| RequestedFile { path, reason, change });
        prop_oneof![
            prop::collection::vec(file, 0..3)
                .prop_map(|files| AttachmentPayload::FileRequest { files, fingerprint: None }),
            (any::<[String; 5]>(), any::<u64>(), any::<u32>()).prop_map(
                |([repo, issue, spec_id, spec_path, commit_sha], episode, revision)| AttachmentPayload::SpecDraft {
                    repo,
                    issue,
                    episode,
                    spec_id,
                    revision,
                    spec_path,
                    commit_sha,
                }
            ),
            (any::<[String; 3]>(), prop::collection::vec(any::<String>(), 0..3)).prop_map(
                |([question, why_now, recommendation], options)| AttachmentPayload::Poll {
                    question,
                    why_now,
                    options,
                    recommendation,
                }
            ),
            any::<[String; 2]>().prop_map(|[text, context]| AttachmentPayload::Note { text, context }),
        ]
    }

    fn new_thread() -> impl Strategy<Value = NewThread> {
        let attachment =
            (prop::option::of(attachment_id()), payload()).prop_map(|(id, payload)| NewAttachment { id, payload });
        (
            (prop::option::of(thread_id()), board_id()),
            (any::<String>(), role(), any::<[String; 2]>()),
            (urgency(), parent_ref()),
            prop::collection::vec(attachment, 0..3),
            prop::collection::vec(any::<String>(), 0..3),
            any::<u64>(),
        )
            .prop_map(
                |(
                    (id, board_id),
                    (author_id, author_role, [title, body]),
                    (urgency, parent_ref),
                    attachments,
                    tags,
                    created_at,
                )| {
                    NewThread {
                        id,
                        board_id,
                        author_id,
                        author_role,
                        title,
                        body,
                        urgency,
                        parent_ref,
                        attachments,
                        tags,
                        created_at,
                    }
                },
            )
    }

    fn held_action() -> impl Strategy<Value = HeldAction> {
        let kinds =
            vec![VerdictKind::Approve, VerdictKind::Refuse, VerdictKind::Revise, VerdictKind::Choice, VerdictKind::Ack];
        let reactions = vec![ReactionKind::Pin, ReactionKind::Dismiss];
        let whens = vec![RemindWhen::InAnHour, RemindWhen::TomorrowMorning, RemindWhen::WhenSomethingChanges];
        let target =
            prop_oneof![thread_id().prop_map(ReactionTarget::Thread), message_id().prop_map(ReactionTarget::Message),];
        prop_oneof![
            (thread_id(), prop::option::of(message_id()), any::<String>()).prop_map(
                |(thread_id, parent_message_id, body)| HeldAction::Reply { thread_id, parent_message_id, body }
            ),
            (attachment_id(), prop::sample::select(kinds), any::<Option<String>>(), any::<String>()).prop_map(
                |(attachment_id, verdict, choice, note)| HeldAction::Verdict { attachment_id, verdict, choice, note }
            ),
            (attachment_id(), any::<String>(), any::<String>())
                .prop_map(|(attachment_id, body, note)| HeldAction::Revision { attachment_id, body, note }),
            (target, prop::sample::select(reactions))
                .prop_map(|(target, reaction)| HeldAction::Reaction { target, reaction }),
            (thread_id(), prop::sample::select(whens))
                .prop_map(|(thread_id, when)| HeldAction::Reminder { thread_id, when }),
        ]
    }

    fn held_answer() -> impl Strategy<Value = HeldAnswer> {
        let states = vec![HeldState::Waiting, HeldState::Applied, HeldState::NotApplied];
        (
            any::<u64>(),
            thread_id(),
            any::<[String; 2]>(),
            held_action(),
            prop::sample::select(states),
            any::<[u64; 2]>(),
        )
            .prop_map(|(id, thread_id, [thread_title, reason], action, state, [undo_until_ms, undo_ms])| {
                HeldAnswer { id, thread_id, thread_title, action, state, reason, undo_until_ms, undo_ms }
            })
    }

    fn engagement() -> impl Strategy<Value = NewEngagementEvent> {
        use EngagementKind::{
            DwellSample, FeedImpression, ReactionSet, ReminderSet, ReplySent, ScrollSkip, ThreadDismissed, ThreadOpened,
        };
        let kinds = vec![
            FeedImpression,
            ScrollSkip,
            DwellSample,
            ThreadOpened,
            ReplySent,
            ReactionSet,
            ThreadDismissed,
            ReminderSet,
        ];
        (
            prop::sample::select(kinds),
            prop::option::of(thread_id()),
            prop::option::of(board_id()),
            any::<u64>(),
            any::<String>(),
            any::<u64>(),
        )
            .prop_map(|(kind, thread_id, board_id, dwell_ms, metadata_json, created_at)| NewEngagementEvent {
                kind,
                thread_id,
                board_id,
                dwell_ms,
                metadata_json,
                created_at,
            })
    }

    proptest! {
        #[test]
        fn a_thread_detail_survives_the_wire(sent in detail()) {
            // Setup / Execute
            let received = over_the_wire!(sent, write_detail, read_detail);

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_thread_event_of_every_body_survives_the_wire(sent in event()) {
            // Setup / Execute
            let received = over_the_wire!(sent, write_event, read_event);

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_held_answer_survives_the_wire(sent in held_answer()) {
            // Setup
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_held_answer(message.init_root(), &sent).expect("write");
            let received = read_held_answer(message.get_root_as_reader().expect("root")).expect("read back");

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_question_survives_the_wire(sent in question()) {
            // Setup / Execute
            let received = over_the_wire!(sent, write_question, read_question);

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_spec_survives_the_wire(sent in spec()) {
            // Setup / Execute
            let received = over_the_wire!(sent, write_spec, read_spec);

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_new_spec_survives_the_wire(sent in new_spec()) {
            // Setup / Execute
            let received = over_the_wire!(sent, write_new_spec, read_new_spec);

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_new_thread_survives_the_wire(sent in new_thread()) {
            // Setup
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_new_thread_request(message.init_root(), &sent).expect("write");
            let received = read_new_thread_request(message.get_root_as_reader().expect("root")).expect("read back");

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_new_engagement_event_survives_the_wire(sent in engagement()) {
            // Setup / Execute
            let received = over_the_wire!(sent, write_new_engagement, read_new_engagement);

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_board_is_written_field_by_field(
            id in raw_id(),
            [slug, project_scope, description] in any::<[String; 3]>(),
            created_at in any::<u64>(),
        ) {
            // Setup
            let board = Board { id, slug, project_scope, description, created_at };
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_board(message.init_root(), &board);
            let written: dc::board::Reader<'_> = message.get_root_as_reader().expect("root");

            // Assert
            let written_id = read_board_id(written.get_id().expect("id")).expect("board id");
            prop_assert_eq!(written_id.as_str(), board.id);
            prop_assert_eq!(text_str(written.get_slug().expect("slug")).expect("text"), board.slug);
            prop_assert_eq!(text_str(written.get_project_scope().expect("scope")).expect("text"), board.project_scope);
            prop_assert_eq!(text_str(written.get_description().expect("description")).expect("text"), board.description);
            prop_assert_eq!(written.get_created_at(), board.created_at);
        }
    }

    #[test]
    fn every_reaction_kind_survives_the_wire() {
        // Setup
        use ReactionKind::{Bookmark, Dismiss, Downvote, Pin, Upvote};
        let kinds = [Upvote, Downvote, Pin, Bookmark, Dismiss];

        // Execute
        let received = kinds.map(|kind| from_capnp_reaction_kind(to_capnp_reaction_kind(kind)));

        // Assert
        assert_eq!(received, kinds);
    }

    #[test]
    fn a_blank_board_scope_means_every_board_and_an_invalid_one_is_refused() {
        // Setup
        let scopes = ["", "  ", "egregore", "two words"];

        // Execute
        let [empty, blank, named, invalid] = scopes.map(|raw| read_board_scope(capnp::text::Reader::from(raw)));

        // Assert
        assert_eq!(empty.expect("empty"), None);
        assert_eq!(blank.expect("blank"), None);
        assert_eq!(named.expect("named"), Some(BoardId::parse("egregore").expect("board id")));
        assert!(invalid.is_err());
    }
}

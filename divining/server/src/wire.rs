//! Conversions between `egregore-divining-domain` types and generated `divining_capnp` builders/readers.

use egregore_contracts::divining_capnp as dc;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::ids::{BoardId, MessageId, ThreadId};
use egregore_contracts::wire::{
    read_board_id, read_message_id, read_seq, read_thread_id, write_board_id, write_message_id, write_seq,
    write_thread_id,
};
use egregore_divining_domain::{
    Attachment, AttachmentId, AttachmentKind, AttachmentPayload, AttachmentVerdict, AuthorRole, Board, EngagementEvent,
    EngagementKind, Message, NewAttachment, NewEngagementEvent, NewSpec, NewThread, ProposalStatus, RankWeights,
    ReactionKind, SpecRecord, ThreadDetail, ThreadEvent, ThreadEventBody, ThreadStatus, ThreadSummary, Urgency,
    VerdictKind, WeightProposal,
};
use egregore_divining_rank::RankedThread;

pub(crate) fn capnp_err(err: &Error) -> capnp::Error {
    capnp::Error::failed(err.to_string())
}

pub(crate) fn text_str(reader: capnp::text::Reader<'_>) -> Result<&str> {
    reader.to_str().map_err(|err| Error::Ipc(err.to_string()))
}

pub(crate) fn to_capnp_role(role: AuthorRole) -> dc::AuthorRole {
    match role {
        AuthorRole::Servitor => dc::AuthorRole::Servitor,
        AuthorRole::Aeon => dc::AuthorRole::Aeon,
        AuthorRole::Operator => dc::AuthorRole::Operator,
        AuthorRole::Swarm => dc::AuthorRole::Swarm,
        AuthorRole::Factory => dc::AuthorRole::Factory,
        AuthorRole::Bridge => dc::AuthorRole::Bridge,
        AuthorRole::System => dc::AuthorRole::System,
    }
}

pub(crate) fn from_capnp_role(role: dc::AuthorRole) -> AuthorRole {
    match role {
        dc::AuthorRole::Servitor => AuthorRole::Servitor,
        dc::AuthorRole::Aeon => AuthorRole::Aeon,
        dc::AuthorRole::Operator => AuthorRole::Operator,
        dc::AuthorRole::Swarm => AuthorRole::Swarm,
        dc::AuthorRole::Factory => AuthorRole::Factory,
        dc::AuthorRole::Bridge => AuthorRole::Bridge,
        dc::AuthorRole::System => AuthorRole::System,
    }
}

pub(crate) fn to_capnp_status(status: ThreadStatus) -> dc::ThreadStatus {
    match status {
        ThreadStatus::Open => dc::ThreadStatus::Open,
        ThreadStatus::Resolved => dc::ThreadStatus::Resolved,
        ThreadStatus::Archived => dc::ThreadStatus::Archived,
    }
}

pub(crate) fn from_capnp_status(status: dc::ThreadStatus) -> ThreadStatus {
    match status {
        dc::ThreadStatus::Open => ThreadStatus::Open,
        dc::ThreadStatus::Resolved => ThreadStatus::Resolved,
        dc::ThreadStatus::Archived => ThreadStatus::Archived,
    }
}

pub(crate) fn to_capnp_urgency(urgency: Urgency) -> dc::Urgency {
    match urgency {
        Urgency::Normal => dc::Urgency::Normal,
        Urgency::Blocking => dc::Urgency::Blocking,
        Urgency::Urgent => dc::Urgency::Urgent,
    }
}

pub(crate) fn from_capnp_urgency(urgency: dc::Urgency) -> Urgency {
    match urgency {
        dc::Urgency::Normal => Urgency::Normal,
        dc::Urgency::Blocking => Urgency::Blocking,
        dc::Urgency::Urgent => Urgency::Urgent,
    }
}

pub(crate) fn to_capnp_attachment_kind(kind: AttachmentKind) -> dc::AttachmentKind {
    match kind {
        AttachmentKind::FileRequest => dc::AttachmentKind::FileRequest,
        AttachmentKind::SpecDraft => dc::AttachmentKind::SpecDraft,
        AttachmentKind::Poll => dc::AttachmentKind::Poll,
        AttachmentKind::Note => dc::AttachmentKind::Note,
    }
}

pub(crate) fn from_capnp_attachment_kind(kind: dc::AttachmentKind) -> AttachmentKind {
    match kind {
        dc::AttachmentKind::FileRequest => AttachmentKind::FileRequest,
        dc::AttachmentKind::SpecDraft => AttachmentKind::SpecDraft,
        dc::AttachmentKind::Poll => AttachmentKind::Poll,
        dc::AttachmentKind::Note => AttachmentKind::Note,
    }
}

pub(crate) fn to_capnp_verdict_kind(kind: VerdictKind) -> dc::VerdictKind {
    match kind {
        VerdictKind::Approve => dc::VerdictKind::Approve,
        VerdictKind::Refuse => dc::VerdictKind::Refuse,
        VerdictKind::Revise => dc::VerdictKind::Revise,
        VerdictKind::Choice => dc::VerdictKind::Choice,
        VerdictKind::Ack => dc::VerdictKind::Ack,
    }
}

pub(crate) fn from_capnp_verdict_kind(kind: dc::VerdictKind) -> VerdictKind {
    match kind {
        dc::VerdictKind::Approve => VerdictKind::Approve,
        dc::VerdictKind::Refuse => VerdictKind::Refuse,
        dc::VerdictKind::Revise => VerdictKind::Revise,
        dc::VerdictKind::Choice => VerdictKind::Choice,
        dc::VerdictKind::Ack => VerdictKind::Ack,
    }
}

pub(crate) fn from_capnp_reaction_kind(kind: dc::ReactionKind) -> ReactionKind {
    match kind {
        dc::ReactionKind::Upvote => ReactionKind::Upvote,
        dc::ReactionKind::Downvote => ReactionKind::Downvote,
        dc::ReactionKind::Pin => ReactionKind::Pin,
        dc::ReactionKind::Bookmark => ReactionKind::Bookmark,
        dc::ReactionKind::Dismiss => ReactionKind::Dismiss,
        dc::ReactionKind::Snooze => ReactionKind::Snooze,
    }
}

pub(crate) fn to_capnp_engagement_kind(kind: EngagementKind) -> dc::EngagementKind {
    match kind {
        EngagementKind::FeedImpression => dc::EngagementKind::FeedImpression,
        EngagementKind::ScrollSkip => dc::EngagementKind::ScrollSkip,
        EngagementKind::DwellSample => dc::EngagementKind::DwellSample,
        EngagementKind::ThreadOpened => dc::EngagementKind::ThreadOpened,
        EngagementKind::ReplySent => dc::EngagementKind::ReplySent,
        EngagementKind::ReactionSet => dc::EngagementKind::ReactionSet,
        EngagementKind::ThreadDismissed => dc::EngagementKind::ThreadDismissed,
        EngagementKind::ThreadSnoozed => dc::EngagementKind::ThreadSnoozed,
    }
}

pub(crate) fn from_capnp_engagement_kind(kind: dc::EngagementKind) -> EngagementKind {
    match kind {
        dc::EngagementKind::FeedImpression => EngagementKind::FeedImpression,
        dc::EngagementKind::ScrollSkip => EngagementKind::ScrollSkip,
        dc::EngagementKind::DwellSample => EngagementKind::DwellSample,
        dc::EngagementKind::ThreadOpened => EngagementKind::ThreadOpened,
        dc::EngagementKind::ReplySent => EngagementKind::ReplySent,
        dc::EngagementKind::ReactionSet => EngagementKind::ReactionSet,
        dc::EngagementKind::ThreadDismissed => EngagementKind::ThreadDismissed,
        dc::EngagementKind::ThreadSnoozed => EngagementKind::ThreadSnoozed,
    }
}

pub(crate) fn to_capnp_proposal_status(status: ProposalStatus) -> dc::ProposalStatus {
    match status {
        ProposalStatus::Pending => dc::ProposalStatus::Pending,
        ProposalStatus::Approved => dc::ProposalStatus::Approved,
        ProposalStatus::Rejected => dc::ProposalStatus::Rejected,
    }
}

pub(crate) fn from_capnp_proposal_status(status: dc::ProposalStatus) -> ProposalStatus {
    match status {
        dc::ProposalStatus::Pending => ProposalStatus::Pending,
        dc::ProposalStatus::Approved => ProposalStatus::Approved,
        dc::ProposalStatus::Rejected => ProposalStatus::Rejected,
    }
}

pub(crate) fn write_board(mut b: dc::board::Builder<'_>, board: &Board) {
    if let Ok(id) = BoardId::parse(&board.id) {
        write_board_id(b.reborrow().init_id(), &id);
    }
    b.set_slug(&board.slug);
    b.set_project_scope(&board.project_scope);
    b.set_description(&board.description);
    b.set_created_at(board.created_at);
}

pub(crate) fn write_verdict(mut b: dc::attachment_verdict::Builder<'_>, v: &AttachmentVerdict) {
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

pub(crate) fn read_verdict(r: dc::attachment_verdict::Reader<'_>) -> Result<AttachmentVerdict> {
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

pub(crate) fn write_attachment(mut b: dc::attachment::Builder<'_>, att: &Attachment) {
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

pub(crate) fn read_attachment(r: dc::attachment::Reader<'_>) -> Result<Attachment> {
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

pub(crate) fn write_message(mut b: dc::message::Builder<'_>, msg: &Message) {
    write_message_id(b.reborrow().init_id(), &msg.id);
    write_thread_id(b.reborrow().init_thread_id(), &msg.thread_id);
    b.set_parent_message_id(msg.parent_message_id.as_ref().map_or("", MessageId::as_str));
    b.set_author_id(&msg.author_id);
    b.set_author_role(to_capnp_role(msg.author_role));
    b.set_body(&msg.body);
    b.set_created_at(msg.created_at);
}

pub(crate) fn read_message(r: dc::message::Reader<'_>) -> Result<Message> {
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

pub(crate) fn write_summary(mut b: dc::thread_summary::Builder<'_>, s: &ThreadSummary) {
    write_thread_id(b.reborrow().init_id(), &s.id);
    write_board_id(b.reborrow().init_board_id(), &s.board_id);
    b.set_author_id(&s.author_id);
    b.set_author_role(to_capnp_role(s.author_role));
    b.set_title(&s.title);
    b.set_body(&s.body);
    b.set_status(to_capnp_status(s.status));
    b.set_urgency(to_capnp_urgency(s.urgency));
    b.set_parent_ref(s.parent_ref.as_deref().unwrap_or(""));
    b.set_created_at(s.created_at);
    b.set_updated_at(s.updated_at);
    b.set_last_activity_at(s.last_activity_at);
    b.set_reply_count(s.reply_count);
    b.set_unresolved_attachments(s.unresolved_attachments);
    write_tags(b.init_tags(list_len(&s.tags)), &s.tags);
}

pub(crate) fn read_summary(r: dc::thread_summary::Reader<'_>) -> Result<ThreadSummary> {
    let parent_raw = text_str(r.get_parent_ref()?)?;
    Ok(ThreadSummary {
        tags: read_tags(r.get_tags()?)?,
        id: read_thread_id(r.get_id()?)?,
        board_id: read_board_id(r.get_board_id()?)?,
        author_id: text_str(r.get_author_id()?)?.to_owned(),
        author_role: from_capnp_role(r.get_author_role().map_err(|e| Error::Ipc(e.to_string()))?),
        title: text_str(r.get_title()?)?.to_owned(),
        body: text_str(r.get_body()?)?.to_owned(),
        status: from_capnp_status(r.get_status().map_err(|e| Error::Ipc(e.to_string()))?),
        urgency: from_capnp_urgency(r.get_urgency().map_err(|e| Error::Ipc(e.to_string()))?),
        parent_ref: (!parent_raw.is_empty()).then(|| parent_raw.to_owned()),
        created_at: r.get_created_at(),
        updated_at: r.get_updated_at(),
        last_activity_at: r.get_last_activity_at(),
        reply_count: r.get_reply_count(),
        unresolved_attachments: r.get_unresolved_attachments(),
    })
}

/// Returns the length of `items` as a Cap'n Proto list length.
fn list_len<T>(items: &[T]) -> u32 {
    u32::try_from(items.len()).unwrap_or(u32::MAX)
}

pub(crate) fn write_tags(mut list: capnp::text_list::Builder<'_>, tags: &[String]) {
    for (index, tag) in (0..).zip(tags) {
        list.set(index, tag);
    }
}

pub(crate) fn read_tags(list: capnp::text_list::Reader<'_>) -> Result<Vec<String>> {
    list.iter().map(|tag| Ok(text_str(tag?)?.to_owned())).collect()
}

pub(crate) fn write_detail(mut b: dc::thread_detail::Builder<'_>, d: &ThreadDetail) {
    write_summary(b.reborrow().init_summary(), &d.summary);
    let msg_len = u32::try_from(d.messages.len()).unwrap_or(u32::MAX);
    let mut msgs = b.reborrow().init_messages(msg_len);
    for (idx, msg) in d.messages.iter().enumerate() {
        if let Ok(i) = u32::try_from(idx) {
            write_message(msgs.reborrow().get(i), msg);
        }
    }
    let att_len = u32::try_from(d.attachments.len()).unwrap_or(u32::MAX);
    let mut atts = b.init_attachments(att_len);
    for (idx, att) in d.attachments.iter().enumerate() {
        if let Ok(i) = u32::try_from(idx) {
            write_attachment(atts.reborrow().get(i), att);
        }
    }
}

pub(crate) fn read_detail(r: dc::thread_detail::Reader<'_>) -> Result<ThreadDetail> {
    let summary = read_summary(r.get_summary()?)?;
    let mut messages = Vec::new();
    for msg in r.get_messages()? {
        messages.push(read_message(msg)?);
    }
    let mut attachments = Vec::new();
    for att in r.get_attachments()? {
        attachments.push(read_attachment(att)?);
    }
    Ok(ThreadDetail { summary, messages, attachments })
}

pub(crate) fn write_ranked(mut b: dc::ranked_thread::Builder<'_>, r: &RankedThread) {
    write_summary(b.reborrow().init_summary(), &r.summary);
    b.set_score(r.score);
    b.set_read_at(r.read_at.unwrap_or(0));
    let len = u32::try_from(r.reasons.len()).unwrap_or(u32::MAX);
    let mut reasons = b.init_reasons(len);
    for (idx, reason) in r.reasons.iter().enumerate() {
        if let Ok(i) = u32::try_from(idx) {
            reasons.set(i, reason);
        }
    }
}

pub(crate) fn read_ranked(r: dc::ranked_thread::Reader<'_>) -> Result<RankedThread> {
    let summary = read_summary(r.get_summary()?)?;
    let score = r.get_score();
    let mut reasons = Vec::new();
    for item in r.get_reasons()? {
        reasons.push(text_str(item?)?.to_owned());
    }
    let read_at = Some(r.get_read_at()).filter(|at| *at > 0);
    Ok(RankedThread { summary, score, reasons, read_at })
}

pub(crate) fn write_event(mut b: dc::thread_event::Builder<'_>, ev: &ThreadEvent) {
    write_seq(b.reborrow().init_seq(), ev.seq);
    write_thread_id(b.reborrow().init_thread_id(), &ev.thread_id);
    b.set_created_at(ev.created_at);
    match &ev.body {
        ThreadEventBody::ThreadPosted(summary) => write_summary(b.init_body().init_thread_posted(), summary),
        ThreadEventBody::ReplyPosted(msg) => write_message(b.init_body().init_reply_posted(), msg),
        ThreadEventBody::AttachmentResolved(v) => write_verdict(b.init_body().init_attachment_resolved(), v),
    }
}

pub(crate) fn read_event(r: dc::thread_event::Reader<'_>) -> Result<ThreadEvent> {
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

pub(crate) fn write_weights(mut b: dc::rank_weights::Builder<'_>, w: &RankWeights) {
    b.set_urgency_blocking(w.urgency_blocking);
    b.set_urgency_urgent(w.urgency_urgent);
    b.set_unresolved_attachment(w.unresolved_attachment);
    b.set_author_affinity(w.author_affinity);
    b.set_board_affinity(w.board_affinity);
    b.set_reply_velocity(w.reply_velocity);
    b.set_unresolved_mention(w.unresolved_mention);
    b.set_recency_weight(w.recency_weight);
    b.set_recency_half_life_secs(w.recency_half_life_secs);
    b.set_open_boost(w.open_boost);
    b.set_skip_penalty(w.skip_penalty);
    b.set_pin_boost(w.pin_boost);
    b.set_dismiss_penalty(w.dismiss_penalty);
    b.set_snooze_penalty(w.snooze_penalty);
}

pub(crate) fn read_weights(r: dc::rank_weights::Reader<'_>) -> RankWeights {
    RankWeights {
        urgency_blocking: r.get_urgency_blocking(),
        urgency_urgent: r.get_urgency_urgent(),
        unresolved_attachment: r.get_unresolved_attachment(),
        author_affinity: r.get_author_affinity(),
        board_affinity: r.get_board_affinity(),
        reply_velocity: r.get_reply_velocity(),
        unresolved_mention: r.get_unresolved_mention(),
        recency_weight: r.get_recency_weight(),
        recency_half_life_secs: r.get_recency_half_life_secs(),
        open_boost: r.get_open_boost(),
        skip_penalty: r.get_skip_penalty(),
        pin_boost: r.get_pin_boost(),
        dismiss_penalty: r.get_dismiss_penalty(),
        snooze_penalty: r.get_snooze_penalty(),
    }
}

pub(crate) fn write_proposal(mut b: dc::weight_proposal::Builder<'_>, p: &WeightProposal) {
    b.set_id(&p.id);
    b.set_proposer_id(&p.proposer_id);
    write_weights(b.reborrow().init_weights(), &p.weights);
    b.set_rationale(&p.rationale);
    write_seq(b.reborrow().init_based_on_seq(), p.based_on_seq);
    b.set_status(to_capnp_proposal_status(p.status));
    b.set_created_at(p.created_at);
    b.set_has_resolved_at(p.resolved_at.is_some());
    b.set_resolved_at(p.resolved_at.unwrap_or(0));
}

pub(crate) fn read_proposal(r: dc::weight_proposal::Reader<'_>) -> Result<WeightProposal> {
    Ok(WeightProposal {
        id: text_str(r.get_id()?)?.to_owned(),
        proposer_id: text_str(r.get_proposer_id()?)?.to_owned(),
        weights: read_weights(r.get_weights()?),
        rationale: text_str(r.get_rationale()?)?.to_owned(),
        based_on_seq: read_seq(r.get_based_on_seq()?),
        status: from_capnp_proposal_status(r.get_status().map_err(|e| Error::Ipc(e.to_string()))?),
        created_at: r.get_created_at(),
        resolved_at: r.get_has_resolved_at().then_some(r.get_resolved_at()),
    })
}

pub(crate) fn write_engagement(mut b: dc::engagement_event::Builder<'_>, ev: &EngagementEvent) {
    write_seq(b.reborrow().init_seq(), ev.seq);
    b.set_kind(to_capnp_engagement_kind(ev.kind));
    b.set_thread_id(ev.thread_id.as_ref().map_or("", ThreadId::as_str));
    b.set_board_id(ev.board_id.as_ref().map_or("", BoardId::as_str));
    b.set_dwell_ms(ev.dwell_ms);
    b.set_metadata_json(&ev.metadata_json);
    b.set_created_at(ev.created_at);
}

#[cfg(test)]
pub(crate) fn read_engagement(r: dc::engagement_event::Reader<'_>) -> Result<EngagementEvent> {
    let tid_raw = text_str(r.get_thread_id()?)?;
    let bid_raw = text_str(r.get_board_id()?)?;
    Ok(EngagementEvent {
        seq: read_seq(r.get_seq()?),
        kind: from_capnp_engagement_kind(r.get_kind().map_err(|e| Error::Ipc(e.to_string()))?),
        thread_id: (!tid_raw.is_empty()).then(|| ThreadId::parse(tid_raw)).transpose()?,
        board_id: (!bid_raw.is_empty()).then(|| BoardId::parse(bid_raw)).transpose()?,
        dwell_ms: r.get_dwell_ms(),
        metadata_json: text_str(r.get_metadata_json()?)?.to_owned(),
        created_at: r.get_created_at(),
    })
}

pub(crate) fn read_new_engagement(r: dc::new_engagement_event::Reader<'_>) -> Result<NewEngagementEvent> {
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

pub(crate) fn write_new_thread_request(mut b: dc::new_thread_request::Builder<'_>, req: &NewThread) -> Result<()> {
    b.set_id(req.id.as_ref().map_or("", ThreadId::as_str));
    write_board_id(b.reborrow().init_board_id(), &req.board_id);
    b.set_author_id(&req.author_id);
    b.set_author_role(to_capnp_role(req.author_role));
    b.set_title(&req.title);
    b.set_body(&req.body);
    b.set_urgency(to_capnp_urgency(req.urgency));
    b.set_parent_ref(req.parent_ref.as_deref().unwrap_or(""));
    b.set_created_at(req.created_at);
    write_tags(b.reborrow().init_tags(list_len(&req.tags)), &req.tags);
    let len = u32::try_from(req.attachments.len()).unwrap_or(u32::MAX);
    let mut atts = b.init_attachments(len);
    for (idx, att) in req.attachments.iter().enumerate() {
        if let Ok(i) = u32::try_from(idx) {
            let mut slot = atts.reborrow().get(i);
            slot.set_id(att.id.as_ref().map_or("", AttachmentId::as_str));
            slot.set_kind(to_capnp_attachment_kind(att.kind()));
            slot.set_payload_json(att.payload.to_json()?);
        }
    }
    Ok(())
}

pub(crate) fn read_new_thread_request(r: dc::new_thread_request::Reader<'_>) -> Result<NewThread> {
    let raw_id = text_str(r.get_id()?)?;
    let parent_raw = text_str(r.get_parent_ref()?)?;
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
        tags: read_tags(r.get_tags()?)?,
        id: (!raw_id.is_empty()).then(|| ThreadId::parse(raw_id)).transpose()?,
        board_id: read_board_id(r.get_board_id()?)?,
        author_id: text_str(r.get_author_id()?)?.to_owned(),
        author_role: from_capnp_role(r.get_author_role().map_err(|e| Error::Ipc(e.to_string()))?),
        title: text_str(r.get_title()?)?.to_owned(),
        body: text_str(r.get_body()?)?.to_owned(),
        urgency: from_capnp_urgency(r.get_urgency().map_err(|e| Error::Ipc(e.to_string()))?),
        parent_ref: (!parent_raw.is_empty()).then(|| parent_raw.to_owned()),
        attachments,
        created_at: r.get_created_at(),
    })
}

pub(crate) fn write_spec(mut b: dc::spec_record::Builder<'_>, spec: &SpecRecord) {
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

pub(crate) fn read_spec(r: dc::spec_record::Reader<'_>) -> Result<SpecRecord> {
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

pub(crate) fn write_new_spec(mut b: dc::new_spec_request::Builder<'_>, spec: &NewSpec) {
    b.set_repo(&spec.repo);
    b.set_issue(&spec.issue);
    b.set_episode(spec.episode);
    b.set_commit_sha(&spec.commit_sha);
    b.set_author_id(&spec.author_id);
    b.set_body(&spec.body);
    b.set_created_at(spec.created_at);
}

pub(crate) fn read_new_spec(r: dc::new_spec_request::Reader<'_>) -> Result<NewSpec> {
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

pub(crate) fn to_capnp_reaction_kind(kind: ReactionKind) -> dc::ReactionKind {
    match kind {
        ReactionKind::Upvote => dc::ReactionKind::Upvote,
        ReactionKind::Downvote => dc::ReactionKind::Downvote,
        ReactionKind::Pin => dc::ReactionKind::Pin,
        ReactionKind::Bookmark => dc::ReactionKind::Bookmark,
        ReactionKind::Dismiss => dc::ReactionKind::Dismiss,
        ReactionKind::Snooze => dc::ReactionKind::Snooze,
    }
}

pub(crate) fn write_new_engagement(mut b: dc::new_engagement_event::Builder<'_>, ev: &NewEngagementEvent) {
    b.set_kind(to_capnp_engagement_kind(ev.kind));
    b.set_thread_id(ev.thread_id.as_ref().map_or("", ThreadId::as_str));
    b.set_board_id(ev.board_id.as_ref().map_or("", BoardId::as_str));
    b.set_dwell_ms(ev.dwell_ms);
    b.set_metadata_json(&ev.metadata_json);
    b.set_created_at(ev.created_at);
}

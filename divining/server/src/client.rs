//! Ergonomic async Cap'n Proto client helpers over `divining_capnp::divining_service::Client`.

use std::rc::Rc;

use egregore_contracts::divining_capnp as dc;
use egregore_contracts::error::Result;
use egregore_contracts::ids::{BoardId, Cursor, ThreadId};
use egregore_contracts::wire::{write_cursor, write_seq, write_thread_id};
use egregore_divining_domain::{
    AttachmentId, AttachmentVerdict, AuthorRole, Message, NewEngagementEvent, NewReply, NewSpec, NewThread, NewVerdict,
    ProposalDecision, ReactionKind, ReactionTarget, Seq, SpecRecord, ThreadDetail, ThreadEvent, ThreadFilter,
    ThreadSummary, WeightProposal,
};
use egregore_divining_rank::RankedThread;
use tokio::sync::mpsc;

use crate::wire::{
    read_detail, read_event, read_message, read_proposal, read_ranked, read_spec, read_summary, read_verdict,
    to_capnp_reaction_kind, to_capnp_role, to_capnp_verdict_kind, write_new_engagement, write_new_spec,
    write_new_thread_request, write_tags,
};

/// Requests a `BoardPoster` capability and posts a new thread.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] or [`egregore_contracts::Error::Validation`] if the RPC fails or returns invalid data.
pub async fn rpc_post_thread(service: &dc::divining_service::Client, request: &NewThread) -> Result<ThreadDetail> {
    let mut poster_req = service.board_poster_request();
    poster_req.get().set_allow_verdicts(true);
    let poster = poster_req.send().promise.await?.get()?.get_poster()?;

    let mut req = poster.post_thread_request();
    write_new_thread_request(req.get().init_request(), request)?;
    let resp = req.send().promise.await?;
    read_detail(resp.get()?.get_thread()?)
}

/// Requests a `BoardPoster` capability and replaces the tags `actor_id` gave `thread_id`. Through an agent's socket the
/// actor is the agent, whatever `actor_id` says.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] if the RPC fails, including when the actor did not start the thread.
pub async fn rpc_set_tags(
    service: &dc::divining_service::Client,
    thread_id: &ThreadId,
    actor_id: &str,
    tags: &[String],
) -> Result<ThreadSummary> {
    let poster = service.board_poster_request().send().promise.await?.get()?.get_poster()?;
    let mut req = poster.set_tags_request();
    write_thread_id(req.get().init_thread_id(), thread_id);
    req.get().set_actor_id(actor_id);
    write_tags(req.get().init_tags(u32::try_from(tags.len()).unwrap_or(u32::MAX)), tags);
    let resp = req.send().promise.await?;
    read_summary(resp.get()?.get_thread()?)
}

/// Requests a `BoardReader` capability and lists threads.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] or [`egregore_contracts::Error::Validation`] if the RPC fails or returns invalid data.
pub async fn rpc_list_threads(
    service: &dc::divining_service::Client,
    board_id: Option<&BoardId>,
    filter: ThreadFilter,
) -> Result<Vec<ThreadSummary>> {
    let reader = service.board_reader_request().send().promise.await?.get()?.get_reader()?;
    let mut req = reader.list_threads_request();
    req.get().set_board_id(board_id.map_or("", BoardId::as_str));
    req.get().set_include_resolved(filter == ThreadFilter::All);
    let resp = req.send().promise.await?;
    let mut out = Vec::new();
    for item in resp.get()?.get_threads()? {
        out.push(read_summary(item)?);
    }
    Ok(out)
}

/// Requests a `FeedViewer` capability and fetches the ranked feed.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] or [`egregore_contracts::Error::Validation`] if the RPC fails or returns invalid data.
pub async fn rpc_ranked_feed(
    service: &dc::divining_service::Client,
    board_id: Option<&BoardId>,
    filter: ThreadFilter,
    now_epoch_secs: u64,
) -> Result<Vec<RankedThread>> {
    let reader = service.board_reader_request().send().promise.await?.get()?.get_reader()?;
    let mut req = reader.ranked_feed_request();
    req.get().set_board_id(board_id.map_or("", BoardId::as_str));
    req.get().set_include_resolved(filter == ThreadFilter::All);
    req.get().set_now_epoch_secs(now_epoch_secs);
    let resp = req.send().promise.await?;
    let mut out = Vec::new();
    for item in resp.get()?.get_threads()? {
        out.push(read_ranked(item)?);
    }
    Ok(out)
}

/// Requests a `BoardReader` capability and fetches one thread in full.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] or [`egregore_contracts::Error::Validation`] if the RPC fails or the thread is missing.
pub async fn rpc_get_thread(service: &dc::divining_service::Client, thread_id: &ThreadId) -> Result<ThreadDetail> {
    let reader = service.board_reader_request().send().promise.await?.get()?.get_reader()?;
    let mut req = reader.get_thread_request();
    write_thread_id(req.get().init_thread_id(), thread_id);
    let resp = req.send().promise.await?;
    read_detail(resp.get()?.get_thread()?)
}

/// Requests a `BoardReader` capability and searches threads.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] or [`egregore_contracts::Error::Validation`] if the RPC fails or returns invalid data.
pub async fn rpc_search_threads(
    service: &dc::divining_service::Client,
    query: &str,
    limit: u32,
) -> Result<Vec<ThreadSummary>> {
    let reader = service.board_reader_request().send().promise.await?.get()?.get_reader()?;
    let mut req = reader.search_threads_request();
    req.get().set_query(query);
    req.get().set_limit(limit);
    let resp = req.send().promise.await?;
    let mut out = Vec::new();
    for item in resp.get()?.get_threads()? {
        out.push(read_summary(item)?);
    }
    Ok(out)
}

/// Requests a `BoardPoster` capability and posts a reply.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] or [`egregore_contracts::Error::Validation`] if the RPC fails or returns invalid data.
pub async fn rpc_reply(service: &dc::divining_service::Client, reply: &NewReply) -> Result<Message> {
    let mut poster_req = service.board_poster_request();
    poster_req.get().set_allow_verdicts(false);
    let poster = poster_req.send().promise.await?.get()?.get_poster()?;

    let mut req = poster.reply_request();
    write_thread_id(req.get().init_thread_id(), &reply.thread_id);
    req.get().set_parent_message_id(reply.parent_message_id.as_ref().map_or("", |id| id.as_str()));
    req.get().set_author_id(&reply.author_id);
    req.get().set_author_role(to_capnp_role(reply.author_role));
    req.get().set_body(&reply.body);
    req.get().set_created_at(reply.created_at);
    let resp = req.send().promise.await?;
    read_message(resp.get()?.get_message()?)
}

/// Requests a `BoardPoster` capability with verdict permission and submits a verdict.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] or [`egregore_contracts::Error::Validation`] if the RPC fails or returns invalid data.
pub async fn rpc_submit_verdict(
    service: &dc::divining_service::Client,
    verdict: &NewVerdict,
) -> Result<AttachmentVerdict> {
    let mut poster_req = service.board_poster_request();
    poster_req.get().set_allow_verdicts(true);
    let poster = poster_req.send().promise.await?.get()?.get_poster()?;

    let mut req = poster.submit_verdict_request();
    req.get().set_attachment_id(verdict.attachment_id.as_str());
    req.get().set_actor_id(&verdict.actor_id);
    req.get().set_actor_role(to_capnp_role(verdict.actor_role));
    req.get().set_verdict(to_capnp_verdict_kind(verdict.verdict));
    req.get().set_choice(verdict.choice.as_deref().unwrap_or(""));
    req.get().set_note(&verdict.note);
    req.get().set_resolved_at(verdict.resolved_at);
    let resp = req.send().promise.await?;
    read_verdict(resp.get()?.get_resolved()?)
}

/// Requests a `BoardPoster` capability and saves a new factory issue spec revision.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] or [`egregore_contracts::Error::Validation`] if the RPC fails.
pub async fn rpc_save_spec(service: &dc::divining_service::Client, spec: &NewSpec) -> Result<SpecRecord> {
    let mut poster_req = service.board_poster_request();
    poster_req.get().set_allow_verdicts(false);
    let poster = poster_req.send().promise.await?.get()?.get_poster()?;

    let mut req = poster.save_spec_request();
    write_new_spec(req.get().init_request(), spec);
    let resp = req.send().promise.await?;
    read_spec(resp.get()?.get_spec()?)
}

/// Requests a `FeedViewer` capability and fetches a spec revision by ID.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] or [`egregore_contracts::Error::Validation`] if the RPC fails.
pub async fn rpc_get_spec(service: &dc::divining_service::Client, spec_id: &str) -> Result<Option<SpecRecord>> {
    let viewer = service.feed_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let mut req = viewer.get_spec_request();
    req.get().set_spec_id(spec_id);
    let resp = req.send().promise.await?;
    let res = resp.get()?;
    if res.get_found() { Ok(Some(read_spec(res.get_spec()?)?)) } else { Ok(None) }
}

/// Requests a `BoardReader` capability and fetches the latest spec revision for `(repo, issue)`.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] or [`egregore_contracts::Error::Validation`] if the RPC fails.
pub async fn rpc_latest_spec(
    service: &dc::divining_service::Client,
    repo: &str,
    issue: &str,
    episode: Option<u64>,
) -> Result<Option<SpecRecord>> {
    let reader = service.board_reader_request().send().promise.await?.get()?.get_reader()?;
    let mut req = reader.latest_spec_request();
    req.get().set_repo(repo);
    req.get().set_issue(issue);
    req.get().set_has_episode(episode.is_some());
    req.get().set_episode(episode.unwrap_or(0));
    let resp = req.send().promise.await?;
    let res = resp.get()?;
    if res.get_found() { Ok(Some(read_spec(res.get_spec()?)?)) } else { Ok(None) }
}

/// Requests a `FeedViewer` capability, saves a revised spec, and records a `revise` verdict.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] or [`egregore_contracts::Error::Validation`] if the RPC fails.
pub async fn rpc_revise_spec(
    service: &dc::divining_service::Client,
    attachment_id: &AttachmentId,
    actor_id: &str,
    actor_role: AuthorRole,
    body: &str,
    note: &str,
    resolved_at: u64,
) -> Result<(SpecRecord, AttachmentVerdict)> {
    let viewer = service.feed_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let mut req = viewer.revise_spec_request();
    req.get().set_attachment_id(attachment_id.as_str());
    req.get().set_actor_id(actor_id);
    req.get().set_actor_role(to_capnp_role(actor_role));
    req.get().set_body(body);
    req.get().set_note(note);
    req.get().set_resolved_at(resolved_at);
    let resp = req.send().promise.await?;
    let res = resp.get()?;
    Ok((read_spec(res.get_spec()?)?, read_verdict(res.get_resolved()?)?))
}

/// Requests a `FeedViewer` capability and records a reaction on a thread or message.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] if the RPC fails.
pub async fn rpc_set_reaction(
    service: &dc::divining_service::Client,
    target: &ReactionTarget,
    actor_id: &str,
    kind: ReactionKind,
    created_at: u64,
) -> Result<()> {
    let viewer = service.feed_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let mut req = viewer.set_reaction_request();
    match target {
        ReactionTarget::Thread(tid) => {
            req.get().set_thread_id(tid.as_str());
            req.get().set_message_id("");
        }
        ReactionTarget::Message(mid) => {
            req.get().set_thread_id("");
            req.get().set_message_id(mid.as_str());
        }
    }
    req.get().set_actor_id(actor_id);
    req.get().set_kind(to_capnp_reaction_kind(kind));
    req.get().set_created_at(created_at);
    req.send().promise.await?;
    Ok(())
}

/// Requests a `FeedViewer` capability and appends a batch of engagement events.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] if the RPC fails.
pub async fn rpc_record_engagement(
    service: &dc::divining_service::Client,
    events: &[NewEngagementEvent],
) -> Result<Seq> {
    let viewer = service.feed_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let mut req = viewer.record_engagement_request();
    let len = u32::try_from(events.len()).unwrap_or(u32::MAX);
    let mut list = req.get().init_events(len);
    for (idx, ev) in events.iter().enumerate() {
        if let Ok(i) = u32::try_from(idx) {
            write_new_engagement(list.reborrow().get(i), ev);
        }
    }
    let resp = req.send().promise.await?;
    Ok(egregore_contracts::wire::read_seq(resp.get()?.get_last_seq()?))
}

/// Requests a `FeedViewer` capability and lists all rank weight proposals.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] or [`egregore_contracts::Error::Validation`] if the RPC fails.
pub async fn rpc_list_proposals(service: &dc::divining_service::Client) -> Result<Vec<WeightProposal>> {
    let viewer = service.feed_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let resp = viewer.list_proposals_request().send().promise.await?;
    let mut out = Vec::new();
    for item in resp.get()?.get_proposals()? {
        out.push(read_proposal(item)?);
    }
    Ok(out)
}

/// Requests a `FeedViewer` capability and approves or rejects a pending weight proposal.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] or [`egregore_contracts::Error::Validation`] if the RPC fails.
pub async fn rpc_resolve_proposal(
    service: &dc::divining_service::Client,
    proposal_id: &str,
    decision: ProposalDecision,
    resolved_at: u64,
) -> Result<WeightProposal> {
    let viewer = service.feed_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let mut req = viewer.resolve_proposal_request();
    req.get().set_proposal_id(proposal_id);
    req.get().set_approve(decision == ProposalDecision::Approve);
    req.get().set_resolved_at(resolved_at);
    let resp = req.send().promise.await?;
    read_proposal(resp.get()?.get_proposal()?)
}

/// Subscribes through `subscription` from `cursor` and forwards every replayed and live event into `events`.
/// Replay finishes before this returns. Live delivery stops once `events` is closed.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] if the subscription or a replayed delivery fails.
pub async fn rpc_subscribe_since(
    subscription: &dc::thread_subscription::Client,
    cursor: Cursor,
    events: mpsc::UnboundedSender<ThreadEvent>,
) -> Result<()> {
    let mut req = subscription.subscribe_since_request();
    write_cursor(req.get().init_cursor(), cursor);
    req.get().set_sink(capnp_rpc::new_client(ChannelSink { events }));
    req.send().promise.await?;
    Ok(())
}

/// Records that `consumer` has handled every thread event up to `seq`.
///
/// # Errors
///
/// Returns [`egregore_contracts::Error::Ipc`] if the RPC fails.
pub async fn rpc_ack_events(subscription: &dc::thread_subscription::Client, consumer: &str, seq: Seq) -> Result<()> {
    let mut req = subscription.ack_verdicts_request();
    req.get().set_consumer(consumer);
    write_seq(req.get().init_seq(), seq);
    req.send().promise.await?;
    Ok(())
}

/// Forwards each event a subscription delivers into a channel.
struct ChannelSink {
    events: mpsc::UnboundedSender<ThreadEvent>,
}

impl dc::thread_event_sink::Server for ChannelSink {
    async fn on_event(
        self: Rc<Self>,
        params: dc::thread_event_sink::OnEventParams,
        mut results: dc::thread_event_sink::OnEventResults,
    ) -> capnp::Result<()> {
        let event = read_event(params.get()?.get_event()?).map_err(|err| capnp::Error::failed(err.to_string()))?;
        let seq = event.seq;
        self.events
            .send(event)
            .map_err(|_closed| capnp::Error::disconnected("the event receiver is gone".to_owned()))?;
        results.get().init_ack().set_acked_seq(seq.value());
        Ok(())
    }
}

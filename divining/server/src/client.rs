//! Ergonomic async Cap'n Proto client helpers over `divining_capnp::divining_service::Client`.

use egregore_contracts::divining_capnp as dc;
use egregore_contracts::error::Result;
use egregore_contracts::ids::{BoardId, ThreadId};
use egregore_contracts::wire::write_thread_id;
use egregore_divining_domain::{
    AttachmentVerdict, Message, NewReply, NewThread, NewVerdict, ThreadDetail, ThreadFilter, ThreadSummary,
};
use egregore_divining_rank::RankedThread;

use crate::wire::{
    read_detail, read_message, read_ranked, read_summary, read_verdict, to_capnp_role, to_capnp_verdict_kind,
    write_new_thread_request,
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
    let viewer = service.feed_viewer_request().send().promise.await?.get()?.get_viewer()?;
    let mut req = viewer.ranked_feed_request();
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

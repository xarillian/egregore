//! Reads board thread events for the people they concern: who said what, and who should hear of it.

use std::collections::BTreeSet;

use egregore_divining_domain::{AttachmentVerdict, Message, ThreadEventBody, ThreadSummary, mentions};

/// Why someone hears about an event.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    OwnThread,
    Mentioned,
}

/// What a thread event says, and who said it.
pub(crate) enum Said<'a> {
    Thread(&'a ThreadSummary),
    Reply(&'a Message),
    Verdict(&'a AttachmentVerdict),
}

/// Returns everyone `said` concerns on `thread`: the thread's author and every name the event mentions as `@name`,
/// minus whoever said it.
pub(crate) fn concerned(said: &Said<'_>, thread: &ThreadSummary) -> BTreeSet<String> {
    let mut concerned = mentions(&said.words());
    concerned.insert(thread.author_id.clone());
    concerned.remove(said.actor());
    concerned
}

/// Returns why `name` hears about an event on `thread`.
pub(crate) fn reason(name: &str, thread: &ThreadSummary) -> Reason {
    if name == thread.author_id { Reason::OwnThread } else { Reason::Mentioned }
}

impl<'a> Said<'a> {
    pub(crate) const fn of(body: &'a ThreadEventBody) -> Self {
        match body {
            ThreadEventBody::ThreadPosted(thread) => Self::Thread(thread),
            ThreadEventBody::ReplyPosted(reply) => Self::Reply(reply),
            ThreadEventBody::AttachmentResolved(verdict) => Self::Verdict(verdict),
        }
    }

    pub(crate) fn actor(&self) -> &str {
        match self {
            Self::Thread(thread) => &thread.author_id,
            Self::Reply(reply) => &reply.author_id,
            Self::Verdict(verdict) => &verdict.actor_id,
        }
    }

    fn words(&self) -> String {
        match self {
            Self::Thread(thread) => format!("{}\n{}", thread.title, thread.body),
            Self::Reply(reply) => reply.body.clone(),
            Self::Verdict(verdict) => verdict.note.clone(),
        }
    }

    pub(crate) fn about(&self) -> String {
        match self {
            Self::Thread(thread) => format!("a new thread from {}", thread.author_id),
            Self::Reply(reply) => format!("a reply from {}", reply.author_id),
            Self::Verdict(verdict) => format!("a {} verdict from {}", verdict.verdict.as_str(), verdict.actor_id),
        }
    }

    /// Returns the message that tells someone about the event, worded for why they hear of it, and how to answer on the
    /// thread.
    pub(crate) fn text(&self, thread: &ThreadSummary, reason: Reason) -> String {
        format!(
            "{}\n\nAnswer on the thread with `egregore board reply {} <text>`.",
            self.news(thread, reason),
            thread.id
        )
    }

    fn news(&self, thread: &ThreadSummary, reason: Reason) -> String {
        let place = match reason {
            Reason::OwnThread => format!("your board thread {} \"{}\"", thread.id, thread.title),
            Reason::Mentioned => format!("board thread {} \"{}\"", thread.id, thread.title),
        };
        let mentioned = if reason == Reason::Mentioned { " and mentioned you" } else { "" };
        match self {
            Self::Thread(thread) => format!("{} posted {place}{mentioned}:\n\n{}", thread.author_id, thread.body),
            Self::Reply(reply) => format!("{} replied on {place}{mentioned}:\n\n{}", reply.author_id, reply.body),
            Self::Verdict(verdict) => {
                let choice =
                    verdict.choice.as_ref().map_or_else(String::new, |choice| format!(", choosing \"{choice}\""));
                let note = if verdict.note.is_empty() { String::new() } else { format!("\n\n{}", verdict.note) };
                format!(
                    "{} answered {place} with {}{choice}{mentioned}.{note}",
                    verdict.actor_id,
                    verdict.verdict.as_str()
                )
            }
        }
    }
}

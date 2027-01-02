//! Reads from `divining` what servitors wait on and what agents have yet to hear, for the daemon's pass.

use std::collections::BTreeSet;

use egregore_contracts::ids::{BoardId, MessageId, ThreadId};
use egregore_divining_domain::{
    Answer, AttachmentPayload, AttachmentVerdict, AuthorRole, Message, NewAttachment, NewReply, NewThread, NewVerdict,
    ParentRef, Question, ThreadDetail, ThreadEvent, ThreadEventBody, ThreadFilter, ThreadStatus, ThreadSummary,
    Urgency, VerdictKind, mentions,
};
use egregore_divining_store::DiviningStore;
use egregore_factory_rules::adversarial_review::{ClaimedChange, SKIP_REVIEW};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{
    AgentWork, AnswerFrom, AskedQuestion, BlockingRequest, BoardStore, HoldPost, IssueAnswer, IssueQuestion, Letter,
    LintHold, Mention, OpenIssueQuestion, OpenRequest, RepoId, RequestKind, ReviewAnswer, ReviewInquiry, SpecOnBoard,
    StallAnswer, StallQuestion,
};

use crate::divining_adapter::{DiviningSpecStore, spec_board};

/// The `subscription_checkpoints` consumer earlier releases told agents the news through. It no longer moves. News up
/// to its checkpoint was told then, so agents that outlive an upgrade do not hear it twice.
const EARLIER_RELAY: &str = "swarm";

/// The name the daemon and the triage commands post under.
const FACTORY: &str = "factory";

/// The answers an issue question offers.
const START: &str = "Start it";
const SEND_BACK: &str = "Send it back";

/// The answers a stall question offers, with [`SEND_BACK`] in place of [`LEAVE`] for an issue.
const START_AGENT: &str = "Start a new agent";
const LEAVE: &str = "Leave it to me";

impl BoardStore for DiviningSpecStore {
    fn open_requests(&self) -> Result<Vec<OpenRequest>> {
        self.with_store(|store| {
            let mut open = open_approvals(store)?;
            open.extend(store.questions()?.into_iter().filter(|question| question.answer.is_none()).map(open_question));
            open.sort_by_key(|request| request.asked_at);
            Ok(open)
        })
    }

    fn post_lint_hold(&self, hold: &LintHold, at: u64) -> Result<HoldPost> {
        self.with_store(|store| {
            let thread = lint_hold_thread(hold, at)?;
            let Some(earlier) = open_of_factory(store, &thread.board_id, &thread.title)?.into_iter().next() else {
                return store.post_thread(&thread).map(|_| HoldPost::Posted);
            };
            if names_head(store, &earlier, &hold.head_sha)? {
                return Ok(HoldPost::ThreadAlreadyOpen);
            }
            store.add_reply(&factory_reply(earlier.id, thread.body, at)).map(|_| HoldPost::Posted)
        })
    }

    fn ask_about_issue(&self, question: &IssueQuestion, at: u64) -> Result<String> {
        self.with_store(|store| {
            let posted = store.post_thread(&issue_question_thread(question, at)?)?;
            Ok(posted.summary.id.to_string())
        })
    }

    fn open_issue_questions(&self) -> Result<Vec<OpenIssueQuestion>> {
        self.with_store(|store| {
            let waiting = threads_that_wait(store)?;
            Ok(waiting.iter().filter_map(open_issue_question).collect())
        })
    }

    fn issue_answer(&self, thread: &str) -> Result<IssueAnswer> {
        self.with_store(|store| {
            Ok(store.get_thread(&ThreadId::parse(thread)?)?.map_or(IssueAnswer::Withdrawn, |thread| answer_on(&thread)))
        })
    }

    fn ask_about_stall(&self, question: &StallQuestion, at: u64) -> Result<String> {
        self.with_store(|store| ask_or_reuse(store, &stall_question_thread(question, at)?))
    }

    fn stall_answer(&self, thread: &str) -> Result<StallAnswer> {
        self.with_store(|store| {
            let gone = StallAnswer::HandBack { note: String::new(), at: 0 };
            Ok(store.get_thread(&ThreadId::parse(thread)?)?.map_or(gone, |thread| stall_answer_on(&thread)))
        })
    }

    fn ask_about_review(&self, inquiry: &ReviewInquiry, at: u64) -> Result<String> {
        self.with_store(|store| ask_or_reuse(store, &review_question_thread(inquiry, at)?))
    }

    fn review_answer(&self, thread: &str) -> Result<ReviewAnswer> {
        self.with_store(|store| {
            let asked = store.get_thread(&ThreadId::parse(thread)?)?;
            Ok(asked.map_or(ReviewAnswer::Withdrawn, |thread| review_answer_on(&thread)))
        })
    }

    fn withdraw_question(&self, thread: &str, why: &str, at: u64) -> Result<()> {
        self.with_store(|store| {
            let Some(thread) = store.get_thread(&ThreadId::parse(thread)?)? else { return Ok(()) };
            for unanswered in thread.attachments.iter().filter(|attachment| attachment.verdict.is_none()) {
                store.submit_verdict(&NewVerdict {
                    attachment_id: unanswered.id.clone(),
                    actor_id: FACTORY.to_owned(),
                    actor_role: AuthorRole::Factory,
                    verdict: VerdictKind::Ack,
                    choice: None,
                    note: why.to_owned(),
                    message_id: None,
                    resolved_at: at,
                })?;
            }
            Ok(())
        })
    }

    fn specs_on_board(&self) -> Result<Vec<SpecOnBoard>> {
        self.with_store(|store| {
            let waiting = threads_that_wait(store)?;
            Ok(waiting.iter().filter_map(spec_on_board).collect())
        })
    }

    fn withdraw_spec(&self, thread: &str, why: &str, at: u64) -> Result<()> {
        let last_word = factory_reply(ThreadId::parse(thread)?, why.to_owned(), at);
        self.with_store(|store| store.resolve_with_reply(&last_word))
    }

    fn letters_to(&self, agent: &str) -> Result<Vec<Letter>> {
        self.with_store(|store| {
            let mut letters: Vec<Letter> = store
                .questions()?
                .iter()
                .filter(|question| question.agent == agent)
                .filter_map(|question| Some(answer_letter(question, question.answer.as_ref()?)))
                .collect();
            let events = store.answers_to(agent, store.subscription_checkpoint(EARLIER_RELAY)?)?;
            for event in &events {
                if !awaits_writing(store, event, &events)? {
                    letters.extend(event_letter(event));
                }
            }
            Ok(letters)
        })
    }

    fn record_blocking_requests(&self, requests: &[BlockingRequest], read_at: u64) -> Result<()> {
        self.with_store(|store| {
            let mut blocking = BTreeSet::new();
            for request in requests {
                blocking.extend(threads_of(store, request)?);
            }
            store.record_blocking_threads(&blocking, read_at)
        })
    }

    fn mentions(&self) -> Result<Vec<Mention>> {
        self.with_store(|store| {
            let mut mentions = Vec::new();
            for event in store.operator_replies_naming_agents()? {
                mentions.extend(mention_in(store, &event)?);
            }
            Ok(mentions)
        })
    }

    fn post_mention_notice(&self, thread: &str, answered: &str, text: &str, at: u64) -> Result<()> {
        let notice = NewReply {
            parent_message_id: Some(MessageId::parse(answered)?),
            ..factory_reply(ThreadId::parse(thread)?, text.to_owned(), at)
        };
        self.with_store(|store| store.add_reply(&notice).map(drop))
    }
}

/// Returns the mention in the reply `event` posts, or `None` when the reply names no one.
fn mention_in(store: &DiviningStore, event: &ThreadEvent) -> Result<Option<Mention>> {
    let ThreadEventBody::ReplyPosted(reply) = &event.body else { return Ok(None) };
    let names = mentions(&reply.body);
    if names.is_empty() {
        return Ok(None);
    }
    let thread = store.get_thread_summary(&event.thread_id)?;
    Ok(thread.zip(event_letter(event)).map(|(thread, letter)| Mention {
        letter: Letter { text: mention_text(&event.thread_id, reply), ..letter },
        message: reply.id.to_string(),
        names,
        board: thread.board_id.to_string(),
        parent_ref: thread.parent_ref.map(|parent| parent.name),
    }))
}

/// Says when a servitor may reply, because the board refuses its reply on a thread that it did not start.
fn mention_text(thread: &ThreadId, reply: &Message) -> String {
    format!(
        "{} ({}) mentioned you on thread {thread}:\n\n{}\n\nTo reply, run `egregore divine reply {thread} <text>`. A servitor \
         can reply only on a thread that it started.",
        reply.author_id,
        reply.author_role.as_str(),
        reply.body
    )
}

/// Returns the threads that put `request` before the operator.
fn threads_of(store: &DiviningStore, request: &BlockingRequest) -> Result<Vec<ThreadId>> {
    match request {
        BlockingRequest::Question(id) => {
            store.expect_question(id)?.thread_id.iter().map(|thread| ThreadId::parse(thread)).collect()
        }
        BlockingRequest::Thread(thread) => Ok(vec![ThreadId::parse(thread)?]),
        BlockingRequest::Spec { repo, issue } => store.threads_with_spec(&repo.to_string(), &issue.to_string()),
        BlockingRequest::LintHold { repo, pull_request } => {
            let open = open_of_factory(store, &spec_board(repo)?, &lint_hold_title(repo, *pull_request))?;
            Ok(open.into_iter().map(|thread| thread.id).collect())
        }
    }
}

fn lint_hold_title(repo: &RepoId, pr_number: u64) -> String {
    format!("Lints hold {repo} pull request #{pr_number}")
}

/// Returns the open threads on `board` that the factory posted with `title`.
fn open_of_factory(store: &DiviningStore, board: &BoardId, title: &str) -> Result<Vec<ThreadSummary>> {
    let mut open = store.list_threads(Some(board), ThreadFilter::OpenOnly)?;
    open.retain(|thread| thread.author_role == AuthorRole::Factory && thread.title == title);
    Ok(open)
}

/// A poll with which the factory holds work until the operator answers.
struct FactoryPoll<'a> {
    repo: &'a RepoId,
    parent: ParentRef,
    title: String,
    body: String,
    question: String,
    options: [&'a str; 2],
}

impl FactoryPoll<'_> {
    fn into_thread(self, at: u64) -> Result<NewThread> {
        Ok(NewThread {
            tags: Vec::new(),
            id: None,
            board_id: spec_board(self.repo)?,
            author_id: FACTORY.to_owned(),
            author_role: AuthorRole::Factory,
            title: self.title,
            body: self.body,
            urgency: Urgency::Blocking,
            parent_ref: Some(self.parent),
            attachments: vec![NewAttachment {
                id: None,
                payload: AttachmentPayload::Poll {
                    question: self.question,
                    why_now: String::new(),
                    options: self.options.map(str::to_owned).to_vec(),
                    recommendation: String::new(),
                },
            }],
            created_at: at,
        })
    }
}

/// Builds the board thread that asks the operator whether to start an issue.
fn issue_question_thread(question: &IssueQuestion, at: u64) -> Result<NewThread> {
    let IssueQuestion { repo, issue_id, title, reasons } = question;
    let reasons: String = reasons.iter().map(|reason| format!("- {reason}\n")).collect();
    let poll = FactoryPoll {
        repo,
        parent: ParentRef::issue(repo, issue_id),
        title: format!("Start {repo} {issue_id}? {title}"),
        body: format!("Issue triage is not sure enough to start this issue by itself:\n\n{reasons}"),
        question: format!("Start {issue_id}?"),
        options: [START, SEND_BACK],
    };
    poll.into_thread(at)
}

/// Posts the question in `thread` and returns where it stands, or the open thread of the factory that already asks it.
fn ask_or_reuse(store: &DiviningStore, thread: &NewThread) -> Result<String> {
    let open = open_of_factory(store, &thread.board_id, &thread.title)?;
    match open.iter().find(|earlier| earlier.unresolved_attachments > 0) {
        Some(earlier) => Ok(earlier.id.to_string()),
        None => Ok(store.post_thread(thread)?.summary.id.to_string()),
    }
}

/// Builds the board thread that asks the operator how a review goes on.
fn review_question_thread(inquiry: &ReviewInquiry, at: u64) -> Result<NewThread> {
    let ClaimedChange { repo, issue, .. } = &inquiry.id.change;
    let poll = FactoryPoll {
        repo,
        parent: ParentRef::issue(repo, issue),
        title: inquiry.title.clone(),
        body: inquiry.body.clone(),
        question: "How does this review go on?".to_owned(),
        options: [inquiry.case.first_option(), SKIP_REVIEW],
    };
    poll.into_thread(at)
}

/// Returns what the operator answered on the review question in `thread`. Only [`SKIP_REVIEW`] skips.
fn review_answer_on(thread: &ThreadDetail) -> ReviewAnswer {
    match thread.attachments.iter().find_map(|attachment| attachment.verdict.as_ref()) {
        None if thread.summary.status == ThreadStatus::Open => ReviewAnswer::Unanswered,
        Some(verdict) if verdict.actor_role == AuthorRole::Operator => {
            if verdict.choice.as_deref() == Some(SKIP_REVIEW) { ReviewAnswer::Skip } else { ReviewAnswer::GoOn }
        }
        None | Some(_) => ReviewAnswer::Withdrawn,
    }
}

/// Builds the board thread that asks the operator what becomes of a stalled agent's work.
fn stall_question_thread(question: &StallQuestion, at: u64) -> Result<NewThread> {
    let StallQuestion { repo, work, title, body } = question;
    let (parent, hand_back) = match work {
        AgentWork::Spec(issue) | AgentWork::Implement(issue) | AgentWork::Review(issue) => {
            (ParentRef::issue(repo, issue), SEND_BACK)
        }
        AgentWork::Repair { pr_number } => (ParentRef::pull_request(repo, *pr_number), LEAVE),
    };
    let poll = FactoryPoll {
        repo,
        parent,
        title: title.clone(),
        body: body.clone(),
        question: "How does this work go on?".to_owned(),
        options: [START_AGENT, hand_back],
    };
    poll.into_thread(at)
}

/// Reads the open threads with an attachment that has no verdict, on every board.
fn threads_that_wait(store: &DiviningStore) -> Result<Vec<ThreadDetail>> {
    let mut waiting = Vec::new();
    for summary in store.list_threads(None, ThreadFilter::OpenOnly)? {
        if summary.unresolved_attachments > 0 {
            waiting.extend(store.get_thread(&summary.id)?);
        }
    }
    Ok(waiting)
}

/// Returns the issue question of the factory that `thread` asks, or `None` when it asks none or its poll has a verdict.
fn open_issue_question(thread: &ThreadDetail) -> Option<OpenIssueQuestion> {
    if thread.summary.author_role != AuthorRole::Factory {
        return None;
    }
    let [poll] = thread.attachments.as_slice() else { return None };
    let AttachmentPayload::Poll { question, options, .. } = poll.decode_payload().ok()? else { return None };
    if poll.verdict.is_some() || options != [START, SEND_BACK] {
        return None;
    }
    let parent = &thread.summary.parent_ref.as_ref()?.name;
    let (repo, issue) = match question.strip_prefix("Start ").and_then(|rest| rest.strip_suffix('?')) {
        Some(issue) if !issue.is_empty() => (parent.strip_suffix(issue)?, issue.to_owned()),
        _ => {
            let (repo, number) = parent.rsplit_once('#')?;
            (repo, format!("#{number}"))
        }
    };
    if repo.is_empty() {
        return None;
    }
    Some(OpenIssueQuestion { thread: thread.summary.id.to_string(), repo: repo.to_owned(), issue })
}

/// Returns the spec that `thread` puts before the operator, or `None` when it carries none or the spec has a verdict.
fn spec_on_board(thread: &ThreadDetail) -> Option<SpecOnBoard> {
    thread.attachments.iter().filter(|attachment| attachment.verdict.is_none()).find_map(|attachment| {
        let AttachmentPayload::SpecDraft { repo, issue, episode, .. } = attachment.decode_payload().ok()? else {
            return None;
        };
        Some(SpecOnBoard { thread: thread.summary.id.to_string(), repo, issue, episode })
    })
}

/// Builds a reply in egregore's name. The role is not `System`, which only the answer to an approved file change has.
fn factory_reply(thread_id: ThreadId, body: String, at: u64) -> NewReply {
    NewReply {
        id: None,
        thread_id,
        parent_message_id: None,
        author_id: FACTORY.to_owned(),
        author_role: AuthorRole::Factory,
        body,
        created_at: at,
    }
}

/// Returns what the operator answered on `thread`. Only [`START`] starts the issue, so an acknowledgement or an answer in
/// the operator's own words sends it back with what they wrote. Another author's verdict withdraws the question.
fn answer_on(thread: &ThreadDetail) -> IssueAnswer {
    let verdict = thread.attachments.iter().find_map(|attachment| attachment.verdict.as_ref());
    match verdict {
        None if thread.summary.status == ThreadStatus::Open => IssueAnswer::Unanswered,
        Some(verdict) if verdict.actor_role == AuthorRole::Operator => match verdict.choice.as_deref() {
            Some(START) => IssueAnswer::Start,
            choice @ (Some(_) | None) => {
                let own_words = choice.filter(|choice| *choice != SEND_BACK);
                IssueAnswer::SendBack { note: written_with(verdict, own_words) }
            }
        },
        Some(_) | None => IssueAnswer::Withdrawn,
    }
}

/// Returns what the operator answered on the stall question in `thread`. Only [`START_AGENT`] starts an agent. Every other
/// verdict, and a thread that closed without one, hands the work back with what the operator wrote.
fn stall_answer_on(thread: &ThreadDetail) -> StallAnswer {
    let verdict = thread.attachments.iter().find_map(|attachment| attachment.verdict.as_ref());
    match verdict {
        None if thread.summary.status == ThreadStatus::Open => StallAnswer::Unanswered,
        Some(verdict) if verdict.actor_role == AuthorRole::Operator => match verdict.choice.as_deref() {
            Some(START_AGENT) => StallAnswer::StartAgent { note: verdict.note.trim().to_owned() },
            choice => StallAnswer::HandBack {
                note: written_with(verdict, choice.filter(|choice| ![SEND_BACK, LEAVE].contains(choice))),
                at: verdict.resolved_at,
            },
        },
        Some(verdict) => StallAnswer::HandBack { note: String::new(), at: verdict.resolved_at },
        None => StallAnswer::HandBack { note: String::new(), at: thread.summary.last_activity_at },
    }
}

/// Joins the operator's `own_words` for an answer with the note on their `verdict`.
fn written_with(verdict: &AttachmentVerdict, own_words: Option<&str>) -> String {
    format!("{} {}", own_words.unwrap_or(""), verdict.note).trim().to_owned()
}

/// Returns whether the factory already told the operator of the hold on `head_sha`, in `thread` or a reply on it.
fn names_head(store: &DiviningStore, thread: &ThreadSummary, head_sha: &str) -> Result<bool> {
    let replied = store.get_thread(&thread.id)?.is_some_and(|thread| {
        let mut told = thread.messages.iter().filter(|reply| reply.author_role == AuthorRole::Factory);
        told.any(|reply| reply.body.contains(head_sha))
    });
    Ok(replied || thread.body.contains(head_sha))
}

/// Builds the board thread that tells the operator lints hold `hold`'s pull request.
fn lint_hold_thread(hold: &LintHold, at: u64) -> Result<NewThread> {
    let LintHold { repo, pr_number, url, head_sha, description, report } = hold;
    let quoted = report.as_ref().map_or_else(String::new, |report| format!("\n\n{report}"));
    Ok(NewThread {
        tags: Vec::new(),
        id: None,
        board_id: spec_board(repo)?,
        author_id: FACTORY.to_owned(),
        author_role: AuthorRole::Factory,
        title: lint_hold_title(repo, *pr_number),
        body: format!(
            "{description}\n\n{url} at {head_sha}\n\nApproving the head commit on the forge releases it.{quoted}"
        ),
        urgency: Urgency::Blocking,
        parent_ref: Some(ParentRef::pull_request(repo, *pr_number)),
        attachments: Vec::new(),
        created_at: at,
    })
}

fn open_approvals(store: &DiviningStore) -> Result<Vec<OpenRequest>> {
    let mut open = Vec::new();
    for thread in store.list_threads(None, ThreadFilter::OpenOnly)? {
        if thread.author_role == AuthorRole::Servitor && asks_for_files(store, &thread.id)? {
            open.push(OpenRequest {
                id: thread.id.to_string(),
                agent: thread.author_id,
                asked_at: thread.created_at,
                kind: RequestKind::Approval { title: thread.title },
            });
        }
    }
    Ok(open)
}

fn asks_for_files(store: &DiviningStore, thread: &ThreadId) -> Result<bool> {
    let Some(thread) = store.get_thread(thread)? else { return Ok(false) };
    for attachment in &thread.attachments {
        if matches!(attachment.decode_payload()?, AttachmentPayload::FileRequest { .. }) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn open_question(question: Question) -> OpenRequest {
    let with = if question.thread_id.is_some() { AnswerFrom::Operator } else { AnswerFrom::Aeon };
    OpenRequest {
        id: question.id,
        agent: question.agent,
        asked_at: question.at,
        kind: RequestKind::Question(AskedQuestion {
            repo: question.repo,
            issue: question.issue,
            question: question.question,
            why: question.why,
            with,
        }),
    }
}

/// Returns whether `event` approves a file change the daemon has not yet answered for. The servitor hears of it with
/// that answer, since until then the file still holds its old content.
fn awaits_writing(store: &DiviningStore, event: &ThreadEvent, events: &[ThreadEvent]) -> Result<bool> {
    let ThreadEventBody::AttachmentResolved(verdict) = &event.body else { return Ok(false) };
    let answered = events.iter().filter(|later| later.seq > event.seq && later.thread_id == event.thread_id).any(
        |later| matches!(&later.body, ThreadEventBody::ReplyPosted(reply) if reply.author_role == AuthorRole::System),
    );
    Ok(verdict.verdict == VerdictKind::Approve && !answered && asks_for_files(store, &event.thread_id)?)
}

fn answer_letter(question: &Question, answer: &Answer) -> Letter {
    let (id, by) = (&question.id, &answer.by);
    Letter {
        id: format!("{id} answer"),
        subject: id.clone(),
        about: format!("the answer from {by}"),
        text: format!("{by} answered question {id} ({}):\n\n{}", question.question, answer.text),
        addressees: BTreeSet::new(),
    }
}

/// Returns the news in `event`, or `None` for a new thread, which no one waits on.
fn event_letter(event: &ThreadEvent) -> Option<Letter> {
    let thread = &event.thread_id;
    let (about, text) = match &event.body {
        ThreadEventBody::ThreadPosted(_) => return None,
        ThreadEventBody::ReplyPosted(reply) => (
            format!("a reply from {}", reply.author_id),
            format!(
                "{} ({}) replied on thread {thread}:\n\n{}\n\nReply with `egregore divine reply {thread} <text>`.",
                reply.author_id,
                reply.author_role.as_str(),
                reply.body
            ),
        ),
        ThreadEventBody::AttachmentResolved(verdict) => {
            (format!("verdict {} from {}", verdict.verdict.as_str(), verdict.actor_id), verdict_text(thread, verdict))
        }
    };
    Some(Letter {
        id: format!("event {}", event.seq),
        subject: thread.to_string(),
        about,
        text,
        addressees: BTreeSet::new(),
    })
}

fn verdict_text(thread: &ThreadId, verdict: &AttachmentVerdict) -> String {
    let choice = verdict.choice.as_ref().map_or_else(String::new, |choice| format!(", choosing \"{choice}\""));
    let note = if verdict.note.is_empty() { String::new() } else { format!("\n\n{}", verdict.note) };
    format!(
        "{} ({}) answered thread {thread} with {}{choice}.{note}\n\nReply with `egregore divine reply {thread} <text>`.",
        verdict.actor_id,
        verdict.actor_role.as_str(),
        verdict.verdict.as_str()
    )
}

#[cfg(test)]
mod tests {
    use egregore_contracts::time::UndoTime;
    use egregore_divining_domain::{
        AttachmentPayload, AuthorRole, BoardId, HeldAction, NewAttachment, NewQuestion, NewReply, NewThread,
        NewVerdict, ParentKind, ParentRef, ReactionKind, ReactionTarget, RemindWhen, RequestedFile, ThreadDetail,
        ThreadFilter, ThreadId, ThreadStatus, Urgency, VerdictKind,
    };
    use egregore_factory_rules::adversarial_review::{ClaimedChange, ReviewCase, ReviewId};
    use egregore_factory_rules::ports::{
        AgentWork, BlockingRequest, BoardStore as _, IssueAnswer, IssueId, IssueQuestion, LintHold, NewStoredSpec,
        OpenIssueQuestion, RepoId, ReviewAnswer, ReviewInquiry, SpecReview, SpecStore as _, StallAnswer, StallQuestion,
    };

    use crate::divining_adapter::DiviningSpecStore;

    const SERVITOR: &str = "42-ldthmrgp";

    fn thread(author: &str, role: AuthorRole, payload: AttachmentPayload) -> NewThread {
        NewThread {
            tags: Vec::new(),
            id: None,
            board_id: BoardId::parse("general").expect("board"),
            author_id: author.to_owned(),
            author_role: role,
            title: "Bump the lockfile".to_owned(),
            body: String::new(),
            urgency: Urgency::Normal,
            parent_ref: None,
            attachments: vec![NewAttachment { id: None, payload }],
            created_at: 100,
        }
    }

    fn approval() -> NewThread {
        let file = RequestedFile { path: "Cargo.lock".to_owned(), reason: "ureq 3".to_owned(), change: None };
        thread(SERVITOR, AuthorRole::Servitor, AttachmentPayload::FileRequest { files: vec![file], fingerprint: None })
    }

    fn rule(specs: &DiviningSpecStore, on: &ThreadDetail, verdict: VerdictKind, note: &str) {
        let attachment = on.attachments[0].id.clone();
        let verdict = NewVerdict { note: note.to_owned(), ..NewVerdict::by_operator(attachment, verdict, 200) };
        specs.with_store(|store| store.submit_verdict(&verdict)).expect("verdict");
    }

    fn reply(specs: &DiviningSpecStore, on: &ThreadDetail, author: &str, role: AuthorRole, body: &str) {
        let reply = NewReply {
            id: None,
            thread_id: on.summary.id.clone(),
            parent_message_id: None,
            author_id: author.to_owned(),
            author_role: role,
            body: body.to_owned(),
            created_at: 210,
        };
        specs.with_store(|store| store.add_reply(&reply)).expect("reply");
    }

    fn news(specs: &DiviningSpecStore, agent: &str) -> Vec<String> {
        specs.letters_to(agent).expect("letters").into_iter().map(|letter| letter.about).collect()
    }

    fn hold(pr_number: u64, head_sha: &str) -> LintHold {
        LintHold {
            repo: RepoId::parse("acme/app").expect("repo"),
            pr_number,
            url: format!("https://forge.example/acme/app/pull/{pr_number}"),
            head_sha: head_sha.to_owned(),
            description: "Held for the operator: comments".to_owned(),
            report: Some("Judge the comments.".to_owned()),
        }
    }

    /// Asks whether to start acme/app#`number` and returns the thread.
    fn ask(specs: &DiviningSpecStore, number: u64) -> String {
        let question = IssueQuestion {
            repo: RepoId::parse("acme/app").expect("repo"),
            issue_id: IssueId::GitHub(number),
            title: "Add the flag".to_owned(),
            reasons: vec!["scope: 0.60 on the answers that start the issue.".to_owned()],
        };
        specs.ask_about_issue(&question, 100).expect("ask")
    }

    fn answer(specs: &DiviningSpecStore, thread: &str, role: AuthorRole, choice: &str, note: &str) {
        let id = ThreadId::parse(thread).expect("thread");
        let poll =
            specs.with_store(|store| store.get_thread(&id)).expect("read").expect("posted").attachments[0].id.clone();
        let verdict = NewVerdict {
            actor_role: role,
            choice: Some(choice.to_owned()),
            note: note.to_owned(),
            ..NewVerdict::by_operator(poll, VerdictKind::Choice, 200)
        };
        specs.with_store(|store| store.submit_verdict(&verdict)).expect("verdict");
    }

    #[test]
    fn an_issue_question_is_open_until_the_operator_picks_an_answer() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let started = ask(&specs, 7);
        let sent_back = ask(&specs, 8);
        let waiting = ask(&specs, 9);
        specs.post_lint_hold(&hold(7, "abc1234"), 100).expect("a factory thread that asks nothing");

        // Execute
        answer(&specs, &started, AuthorRole::Operator, "Start it", "");
        answer(&specs, &sent_back, AuthorRole::Operator, "Send it back", "Name the flag.");
        let answers = [&started, &sent_back, &waiting].map(|thread| specs.issue_answer(thread).expect("answer"));

        // Assert
        let returned = IssueAnswer::SendBack { note: "Name the flag.".to_owned() };
        assert_eq!(answers, [IssueAnswer::Start, returned, IssueAnswer::Unanswered]);
        let open = OpenIssueQuestion { thread: waiting, repo: "acme/app".to_owned(), issue: "#9".to_owned() };
        assert_eq!(specs.open_issue_questions().expect("open questions"), [open]);
    }

    #[test]
    fn a_linear_issue_question_is_read_back_with_its_repository_and_key() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let question = IssueQuestion {
            repo: RepoId::parse("acme/app").expect("repo"),
            issue_id: IssueId::Linear("OPS-7".to_owned()),
            title: "Add the flag".to_owned(),
            reasons: vec!["scope: unclear.".to_owned()],
        };

        // Execute
        let thread = specs.ask_about_issue(&question, 100).expect("ask");
        let open = specs.open_issue_questions().expect("open questions");

        // Assert
        assert_eq!(open, [OpenIssueQuestion { thread, repo: "acme/app".to_owned(), issue: "OPS-7".to_owned() }]);
    }

    /// Asks what becomes of `work`, whose agent stalled, and returns the thread.
    fn ask_about_stall(specs: &DiviningSpecStore, work: AgentWork) -> String {
        let question = StallQuestion {
            repo: RepoId::parse("acme/app").expect("repo"),
            title: format!("Stalled agent on {work:?}"),
            work,
            body: "The agent stalled 2 times.".to_owned(),
        };
        specs.ask_about_stall(&question, 100).expect("ask")
    }

    #[test]
    fn a_stall_question_starts_an_agent_only_on_that_answer_and_hands_the_work_back_on_every_other() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let [started, sent_back, own_words, by_agent, waiting] =
            [1, 2, 3, 4, 5].map(|number| ask_about_stall(&specs, AgentWork::Implement(IssueId::GitHub(number))));
        let left = ask_about_stall(&specs, AgentWork::Repair { pr_number: 6 });
        let withdrawn = ask_about_stall(&specs, AgentWork::Spec(IssueId::GitHub(7)));
        let closed = ask_about_stall(&specs, AgentWork::Spec(IssueId::GitHub(8)));

        // Execute
        answer(&specs, &started, AuthorRole::Operator, "Start a new agent", "Skip the slow test.");
        answer(&specs, &sent_back, AuthorRole::Operator, "Send it back", "Name the flag.");
        answer(&specs, &own_words, AuthorRole::Operator, "Drop the flag", "It is not needed.");
        answer(&specs, &by_agent, AuthorRole::Aeon, "Start a new agent", "Go on.");
        answer(&specs, &left, AuthorRole::Operator, "Leave it to me", "");
        specs.withdraw_question(&withdrawn, "The work moved on.", 200).expect("withdraw");
        specs.withdraw_spec(&closed, "Closed by hand.", 200).expect("close");
        let answers = [&started, &sent_back, &own_words, &by_agent, &left, &withdrawn, &closed, &waiting]
            .map(|thread| specs.stall_answer(thread).expect("answer"));

        // Assert
        let hand_back = |note: &str| StallAnswer::HandBack { note: note.to_owned(), at: 200 };
        assert_eq!(
            answers,
            [
                StallAnswer::StartAgent { note: "Skip the slow test.".to_owned() },
                hand_back("Name the flag."),
                hand_back("Drop the flag It is not needed."),
                hand_back(""),
                hand_back(""),
                hand_back(""),
                hand_back(""),
                StallAnswer::Unanswered,
            ]
        );
        assert_eq!(specs.open_issue_questions().expect("issue questions"), [], "a stall question is none");
    }

    /// Asks how review 1 of the change for acme/app#`number` goes on and returns the thread.
    fn ask_about_review(specs: &DiviningSpecStore, number: u64) -> String {
        let change = ClaimedChange {
            repo: RepoId::parse("acme/app").expect("repo"),
            issue: IssueId::GitHub(number),
            episode: 0,
        };
        let inquiry = ReviewInquiry {
            id: ReviewId { change, number: 1 },
            case: ReviewCase::Stalled,
            title: format!("Review 1 of acme/app#{number} cannot go on"),
            body: "The reviewer stalled.".to_owned(),
        };
        specs.ask_about_review(&inquiry, 100).expect("ask")
    }

    #[test]
    fn only_the_skip_option_of_the_operator_skips_a_review() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let [skipped, restarted, own_words, acknowledged, by_aeon, withdrawn, waiting] =
            [1, 2, 3, 4, 5, 6, 7].map(|number| ask_about_review(&specs, number));
        let posted = specs.with_store(|store| store.get_thread(&ThreadId::parse(&acknowledged)?));

        // Execute
        answer(&specs, &skipped, AuthorRole::Operator, "Skip the review", "");
        answer(&specs, &restarted, AuthorRole::Operator, "Start a new reviewer", "");
        answer(&specs, &own_words, AuthorRole::Operator, "Do not skip the review", "Wait for it.");
        rule(&specs, &posted.expect("read").expect("posted"), VerdictKind::Ack, "Skip the review");
        answer(&specs, &by_aeon, AuthorRole::Aeon, "Skip the review", "");
        specs.withdraw_question(&withdrawn, "The reviewer goes on.", 200).expect("withdraw");
        let threads = [&skipped, &restarted, &own_words, &acknowledged, &by_aeon, &withdrawn, &waiting];
        let answers = threads.map(|thread| specs.review_answer(thread).expect("answer"));

        // Assert
        let expected = [
            ReviewAnswer::Skip,
            ReviewAnswer::GoOn,
            ReviewAnswer::GoOn,
            ReviewAnswer::GoOn,
            ReviewAnswer::Withdrawn,
            ReviewAnswer::Withdrawn,
            ReviewAnswer::Unanswered,
        ];
        assert_eq!(answers, expected);
        assert_eq!(specs.open_issue_questions().expect("issue questions"), [], "a review question is none");
    }

    #[test]
    fn a_stall_asked_about_twice_keeps_one_open_thread_and_a_later_stall_after_an_answer_gets_its_own() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let work = AgentWork::Implement(IssueId::GitHub(7));

        // Execute
        let first = ask_about_stall(&specs, work.clone());
        let repeated = ask_about_stall(&specs, work.clone());
        answer(&specs, &first, AuthorRole::Operator, "Start a new agent", "");
        let later = ask_about_stall(&specs, work);

        // Assert
        assert_eq!(repeated, first);
        assert_ne!(later, first);
    }

    #[test]
    fn another_poll_of_the_factory_and_an_agents_poll_with_the_same_options_are_no_issue_questions() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let poll = |author: &str, role: AuthorRole, options: [&str; 2]| NewThread {
            parent_ref: Some(ParentRef::issue("acme/app", "#7")),
            ..thread(
                author,
                role,
                AttachmentPayload::Poll {
                    question: "Start #7?".to_owned(),
                    why_now: String::new(),
                    options: options.map(str::to_owned).to_vec(),
                    recommendation: String::new(),
                },
            )
        };
        let polls = [
            poll("factory", AuthorRole::Factory, ["Now", "Later"]),
            poll(SERVITOR, AuthorRole::Servitor, ["Start it", "Send it back"]),
        ];

        // Execute
        for poll in &polls {
            specs.with_store(|store| store.post_thread(poll)).expect("posted");
        }

        // Assert
        assert_eq!(specs.open_issue_questions().expect("open questions"), []);
    }

    #[test]
    fn an_issue_question_acknowledged_or_answered_in_other_words_sends_the_issue_back_with_them() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let acknowledged = ask(&specs, 7);
        let in_other_words = ask(&specs, 8);
        let posted = specs.with_store(|store| store.get_thread(&ThreadId::parse(&acknowledged)?));

        // Execute
        rule(&specs, &posted.expect("read").expect("posted"), VerdictKind::Ack, "Not now.");
        answer(&specs, &in_other_words, AuthorRole::Operator, "Split it first", "It is two issues.");
        let answers = [&acknowledged, &in_other_words].map(|thread| specs.issue_answer(thread).expect("answer"));

        // Assert
        let sent_back = |note: &str| IssueAnswer::SendBack { note: note.to_owned() };
        assert_eq!(answers, [sent_back("Not now."), sent_back("Split it first It is two issues.")]);
    }

    #[test]
    fn an_issue_question_withdrawn_or_answered_by_an_agent_has_no_answer() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let withdrawn = ask(&specs, 7);
        let by_agent = ask(&specs, 8);

        // Execute
        specs.withdraw_question(&withdrawn, "The issue changed.", 200).expect("withdraw");
        specs.withdraw_question(&withdrawn, "The issue changed.", 300).expect("a second withdrawal does nothing");
        answer(&specs, &by_agent, AuthorRole::Servitor, "Start it", "");

        // Assert
        for thread in [withdrawn, by_agent] {
            assert_eq!(specs.issue_answer(&thread).expect("answer"), IssueAnswer::Withdrawn);
        }
        assert_eq!(specs.open_issue_questions().expect("open questions"), []);
    }

    #[test]
    fn a_pull_request_lints_still_hold_on_a_new_head_keeps_its_one_open_thread() {
        // Setup
        let specs = DiviningSpecStore::in_memory();

        // Execute
        specs.post_lint_hold(&hold(7, "abc1234"), 100).expect("first head");
        specs.post_lint_hold(&hold(7, "def5678"), 200).expect("next head");
        specs.post_lint_hold(&hold(8, "abc1234"), 300).expect("another pull request");
        let titles: Vec<String> = specs
            .with_store(|store| store.list_threads(None, ThreadFilter::OpenOnly))
            .expect("threads")
            .into_iter()
            .map(|thread| thread.title)
            .collect();

        // Assert
        assert_eq!(titles.len(), 2, "{titles:?}");
        for pr in ["#7", "#8"] {
            assert!(titles.iter().any(|title| title.ends_with(pr)), "{titles:?}");
        }
    }

    #[test]
    fn a_lint_hold_names_a_pull_request_and_an_issue_question_with_the_same_number_names_an_issue() {
        // Setup
        let specs = DiviningSpecStore::in_memory();

        // Execute
        specs.post_lint_hold(&hold(7, "abc1234"), 100).expect("lint hold");
        let question = ask(&specs, 7);

        // Assert
        let threads = specs.with_store(|store| store.list_threads(None, ThreadFilter::OpenOnly)).expect("threads");
        let (asked, held): (Vec<_>, Vec<_>) = threads.into_iter().partition(|thread| thread.id.as_str() == question);
        let reference = |kind| Some(ParentRef { name: "acme/app#7".to_owned(), kind: Some(kind) });
        assert_eq!((asked.len(), held.len()), (1, 1));
        assert_eq!(asked[0].parent_ref, reference(ParentKind::Issue));
        assert_eq!(held[0].parent_ref, reference(ParentKind::PullRequest));
    }

    /// Returns the open threads that no reminder hides at `now`.
    fn unhidden(specs: &DiviningSpecStore, now: u64) -> Vec<String> {
        let snapshots = specs.with_store(|store| store.load_rank_snapshots(None, ThreadFilter::OpenOnly, 0, now));
        let shown = snapshots.expect("snapshots").into_iter().filter(|snapshot| snapshot.reminder.is_none());
        shown.map(|snapshot| snapshot.summary.id.to_string()).collect()
    }

    #[test]
    fn each_kind_of_request_that_starts_to_hold_work_brings_its_own_thread_back() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let repo = RepoId::parse("acme/app").expect("repo");
        let issue = IssueId::GitHub(42);
        let note = AttachmentPayload::Note { text: "Forks?".to_owned(), context: String::new() };
        let asked = specs
            .with_store(|store| {
                store.ask(&NewQuestion {
                    at: 100,
                    agent: SERVITOR.to_owned(),
                    repo: repo.to_string(),
                    issue: issue.to_string(),
                    question: "Forks?".to_owned(),
                    why: "Unsaid.".to_owned(),
                })
            })
            .expect("ask");
        let raised = NewThread {
            parent_ref: Some(ParentRef { name: asked.id.clone(), kind: None }),
            ..thread("aeon", AuthorRole::Aeon, note)
        };
        let question = specs.with_store(|store| store.post_thread(&raised)).expect("question").summary.id;
        let files = specs.with_store(|store| store.post_thread(&approval())).expect("files").summary.id;
        let stored = specs
            .save_spec(&NewStoredSpec {
                repo: repo.clone(),
                issue: issue.clone(),
                episode: 0,
                commit_sha: String::new(),
                author_id: "aeon".to_owned(),
                body: "# Spec".to_owned(),
                created_at: 100,
            })
            .expect("save spec");
        specs.send_spec_to_operator(&stored, "aeon", "It changes the ledger.", 100).expect("send spec");
        specs.post_lint_hold(&hold(7, "abc1234"), 100).expect("lint hold");
        let open = specs.with_store(|store| store.list_threads(None, ThreadFilter::OpenOnly)).expect("open");
        let titled = |start: &str| open.iter().find(|thread| thread.title.starts_with(start)).expect(start).id.clone();
        let (spec, lints) = (titled("Spec for"), titled("Lints hold"));
        for thread in [&question, &files, &spec, &lints] {
            let action = HeldAction::Reminder { thread_id: thread.clone(), when: RemindWhen::WhenSomethingChanges };
            let undo = UndoTime { from_ms: 200_000, length_ms: 1 };
            specs.with_store(|store| store.hold(&action, undo)).expect("remind");
        }
        let requests = [
            (BlockingRequest::Question(asked.id), question),
            (BlockingRequest::Thread(files.to_string()), files),
            (BlockingRequest::Spec { repo: repo.clone(), issue }, spec),
            (BlockingRequest::LintHold { repo: repo.clone(), pull_request: 7 }, lints),
        ];
        let elsewhere = BlockingRequest::LintHold { repo, pull_request: 8 };
        specs.record_blocking_requests(&[elsewhere], 300).expect("nothing blocks");
        let hidden = unhidden(&specs, 300);

        // Execute
        let mut returned = Vec::new();
        for (request, _) in &requests {
            let before = unhidden(&specs, 300);
            specs.record_blocking_requests(std::slice::from_ref(request), 300).expect("blocks");
            returned.extend(unhidden(&specs, 300).into_iter().filter(|thread| !before.contains(thread)));
        }

        // Assert
        assert_eq!(hidden, Vec::<String>::new());
        assert_eq!(returned, requests.map(|(_, thread)| thread.to_string()));
    }

    #[test]
    fn a_hold_on_a_later_head_is_news_on_a_dismissed_thread_and_names_the_head_it_is_about() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        specs.post_lint_hold(&hold(7, "abc1234"), 100).expect("first head");
        let feed = |specs: &DiviningSpecStore| {
            specs
                .with_store(|store| store.load_rank_snapshots(None, ThreadFilter::OpenOnly, 0, 300))
                .expect("feed")
                .remove(0)
        };
        let held = ReactionTarget::Thread(feed(&specs).summary.id);
        specs.with_store(|store| store.add_reaction(&held, "austin", ReactionKind::Dismiss, 150)).expect("dismiss");

        // Execute
        let later = LintHold { report: Some("Judge the names.".to_owned()), ..hold(7, "def5678") };
        specs.post_lint_hold(&later, 200).expect("later head");
        specs.post_lint_hold(&later, 300).expect("the same head after a crash");

        // Assert
        let thread = feed(&specs);
        assert_eq!((thread.dismissed_at, thread.summary.last_activity_at), (Some(150), 200));
        let detail = specs.with_store(|store| store.get_thread(&thread.summary.id)).expect("read").expect("thread");
        let [news] = detail.messages.as_slice() else { panic!("expected one reply: {:?}", detail.messages) };
        assert!(news.body.contains("def5678") && news.body.contains("Judge the names."), "{}", news.body);
    }

    #[test]
    fn an_aeon_that_sent_a_spec_to_the_operator_hears_that_it_was_withdrawn() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let submitted = NewStoredSpec {
            repo: RepoId::parse("acme/app").expect("repo"),
            issue: IssueId::GitHub(7),
            episode: 1,
            commit_sha: "abc1234".to_owned(),
            author_id: "spec-#7".to_owned(),
            body: "1. Add the flag.".to_owned(),
            created_at: 90,
        };
        let spec = specs.save_spec(&submitted).expect("saved");
        specs.send_spec_to_operator(&spec, "aeon", "The aeon approved this spec.", 100).expect("sent");
        let on_board = specs.specs_on_board().expect("specs").remove(0);

        // Execute
        specs.withdraw_spec(&on_board.thread, "The issue closed.", 200).expect("withdrawn");

        // Assert
        let letters = specs.letters_to("aeon").expect("letters");
        assert!(matches!(letters.as_slice(), [news] if news.text.contains("The issue closed.")), "{letters:?}");
    }

    #[test]
    fn a_withdrawn_spec_leaves_the_board_with_the_reason_and_without_a_verdict() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let submitted = |number| NewStoredSpec {
            repo: RepoId::parse("acme/app").expect("repo"),
            issue: IssueId::GitHub(number),
            episode: 1,
            commit_sha: "abc1234".to_owned(),
            author_id: "spec-#7".to_owned(),
            body: "1. Add the flag.".to_owned(),
            created_at: 90,
        };
        let [ended, waiting] = [7, 8].map(|number| specs.save_spec(&submitted(number)).expect("saved"));
        for spec in [&ended, &waiting] {
            specs.send_spec_to_operator(spec, "factory", "No aeon is configured to review it.", 100).expect("sent");
        }
        let on_board = specs.specs_on_board().expect("specs");
        let of_ended = on_board.iter().find(|spec| spec.issue == "#7").expect("on the board").clone();

        // Execute
        specs.withdraw_spec(&of_ended.thread, "The issue closed.", 200).expect("withdrawn");
        specs.withdraw_spec(&of_ended.thread, "The issue closed.", 300).expect("a second withdrawal does nothing");

        // Assert
        assert_eq!((of_ended.repo.as_str(), of_ended.episode), ("acme/app", 1));
        let left: Vec<String> = specs.specs_on_board().expect("specs").into_iter().map(|spec| spec.issue).collect();
        assert_eq!(left, ["#8"]);
        let id = ThreadId::parse(&of_ended.thread).expect("thread");
        let thread = specs.with_store(|store| store.get_thread(&id)).expect("read").expect("thread");
        assert_eq!(thread.summary.status, ThreadStatus::Resolved);
        assert_eq!(thread.messages.iter().map(|said| said.body.as_str()).collect::<Vec<_>>(), ["The issue closed."]);
        assert!(!matches!(specs.spec_review(&ended).expect("review"), SpecReview::Ruled(_)));
    }

    #[test]
    fn a_servitor_waits_on_its_approval_until_a_verdict() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let asked = specs.with_store(|store| store.post_thread(&approval())).expect("post");
        let open = specs.open_requests().expect("open");

        // Execute
        rule(&specs, &asked, VerdictKind::Refuse, "Pin it instead.");

        // Assert
        assert_eq!(open.iter().map(ToString::to_string).collect::<Vec<_>>(), ["approval thr-1: Bump the lockfile"]);
        assert!(specs.open_requests().expect("open").is_empty());
        let letters = specs.letters_to(SERVITOR).expect("letters");
        assert_eq!(letters.len(), 1);
        assert!(letters[0].text.contains("refuse") && letters[0].text.contains("Pin it instead."), "{letters:?}");
    }

    #[test]
    fn a_servitor_hears_of_an_approval_once_the_daemon_has_written_the_file() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let asked = specs.with_store(|store| store.post_thread(&approval())).expect("post");

        // Execute
        rule(&specs, &asked, VerdictKind::Approve, "");
        let before = news(&specs, SERVITOR);
        reply(&specs, &asked, "egregore", AuthorRole::System, "Wrote the approved `Cargo.lock`.");
        let after = news(&specs, SERVITOR);

        // Assert
        assert!(before.is_empty(), "{before:?}");
        assert_eq!(
            after,
            [
                format!("verdict approve from {}", egregore_contracts::operator_name()),
                "a reply from egregore".to_owned()
            ]
        );
    }

    #[test]
    fn a_mention_notice_is_not_the_daemons_answer_to_an_approval_and_is_news_to_no_one() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let asked = specs.with_store(|store| store.post_thread(&approval())).expect("post");
        rule(&specs, &asked, VerdictKind::Approve, "");
        reply(&specs, &asked, "austin", AuthorRole::Operator, "@pr-7 rebase this");
        let mentions = specs.mentions().expect("mentions");
        let [mention] = mentions.as_slice() else { panic!("expected one mention: {mentions:?}") };

        // Execute
        specs
            .post_mention_notice(
                &mention.letter.subject,
                &mention.message,
                "#7 is closed. No agent received this.",
                220,
            )
            .expect("notice");

        // Assert
        let detail = specs.with_store(|store| store.get_thread(&asked.summary.id)).expect("read").expect("thread");
        let posted: Vec<_> = detail.messages.iter().map(|message| message.body.as_str()).collect();
        assert!(posted.contains(&"#7 is closed. No agent received this."), "{posted:?}");
        assert_eq!(news(&specs, SERVITOR), ["a reply from austin"]);
    }

    #[test]
    fn a_reply_of_the_operator_is_a_mention_with_the_board_and_the_subject_of_its_thread() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let about = NewThread { parent_ref: Some(ParentRef::issue("acme/app", "#12")), ..approval() };
        let asked = specs.with_store(|store| store.post_thread(&about)).expect("post");

        // Execute
        reply(&specs, &asked, SERVITOR, AuthorRole::Servitor, "@aeon help");
        reply(&specs, &asked, "austin", AuthorRole::Operator, "@aeon and @issue-528, look");
        let mentions = specs.mentions().expect("mentions");

        // Assert
        let [mention] = mentions.as_slice() else { panic!("expected one mention: {mentions:?}") };
        assert_eq!(mention.names.iter().collect::<Vec<_>>(), ["aeon", "issue-528"]);
        assert_eq!((&*mention.board, mention.parent_ref.as_deref()), ("general", Some("acme/app#12")));
        let text = &mention.letter.text;
        assert!(
            text.contains("@aeon and @issue-528, look")
                && text.contains("A servitor can reply only on a thread that it started."),
            "{text}"
        );
    }

    #[test]
    fn an_answer_about_one_file_leaves_the_servitor_waiting_for_another() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let written = specs.with_store(|store| store.post_thread(&approval())).expect("post");
        let unwritten = specs.with_store(|store| store.post_thread(&approval())).expect("post");
        rule(&specs, &unwritten, VerdictKind::Approve, "");
        rule(&specs, &written, VerdictKind::Approve, "");

        // Execute
        reply(&specs, &written, "egregore", AuthorRole::System, "Wrote the approved `Cargo.lock`.");

        // Assert
        let letters = specs.letters_to(SERVITOR).expect("letters");
        assert!(!letters.is_empty());
        assert!(letters.iter().all(|letter| letter.subject == written.summary.id.to_string()), "{letters:?}");
    }

    #[test]
    fn only_a_servitors_file_request_counts_as_an_open_approval() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let file = RequestedFile { path: "Cargo.lock".to_owned(), reason: "ureq 3".to_owned(), change: None };
        let from_aeon =
            thread("aeon", AuthorRole::Aeon, AttachmentPayload::FileRequest { files: vec![file], fingerprint: None });
        let note = AttachmentPayload::Note { text: "The lockfile is stale.".to_owned(), context: String::new() };
        let not_files = thread(SERVITOR, AuthorRole::Servitor, note);

        // Execute
        for posted in [from_aeon, not_files] {
            specs.with_store(|store| store.post_thread(&posted)).expect("post");
        }

        // Assert
        assert!(specs.open_requests().expect("open").is_empty());
    }

    #[test]
    fn a_name_in_a_reply_brings_the_news_to_no_one_else() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let asked = specs.with_store(|store| store.post_thread(&approval())).expect("post");

        // Execute
        reply(&specs, &asked, "aeon", AuthorRole::Aeon, "@7-qrstvwxz has the same change.");

        // Assert
        assert_eq!(news(&specs, SERVITOR), ["a reply from aeon"]);
        assert!(news(&specs, "7-qrstvwxz").is_empty());
        assert!(news(&specs, "aeon").is_empty(), "an author hears nothing of their own words");
    }

    #[test]
    fn an_answer_reaches_the_servitor_that_asked() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let asked = NewQuestion {
            at: 100,
            agent: SERVITOR.to_owned(),
            repo: "acme/app".to_owned(),
            issue: "#42".to_owned(),
            question: "Which pull requests count as external?".to_owned(),
            why: "The criterion does not say.".to_owned(),
        };
        let question = specs.with_store(|store| store.ask(&asked)).expect("ask");
        let open = specs.open_requests().expect("open");

        // Execute
        specs.with_store(|store| store.answer_question(&question.id, "aeon", "Forks.", 160)).expect("answer");

        // Assert
        assert_eq!(open.iter().map(|request| request.agent.as_str()).collect::<Vec<_>>(), [SERVITOR]);
        assert!(specs.open_requests().expect("open").is_empty());
        let letters = specs.letters_to(SERVITOR).expect("letters");
        assert_eq!(letters[0].id, "q-1 answer");
        assert!(letters[0].text.contains("Forks.") && letters[0].text.contains("external"), "{letters:?}");
    }

    #[test]
    fn news_the_earlier_relay_told_is_not_told_again() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let asked = specs.with_store(|store| store.post_thread(&approval())).expect("post");
        reply(&specs, &asked, "aeon", AuthorRole::Aeon, "Told before the upgrade.");
        let told =
            specs.with_store(|store| Ok(store.answers_to(SERVITOR, egregore_contracts::ids::Cursor::START)?[0].seq));
        specs
            .with_store(|store| store.ack_subscription(super::EARLIER_RELAY, told.expect("seq"), 220))
            .expect("checkpoint");

        // Execute
        reply(&specs, &asked, "aeon", AuthorRole::Aeon, "Said since.");

        // Assert
        let letters = specs.letters_to(SERVITOR).expect("letters");
        assert_eq!(letters.len(), 1);
        assert!(letters[0].text.contains("Said since."), "{letters:?}");
    }

    #[test]
    fn board_letters_carry_socket_pinned_author_role_and_reply_command() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let asked = specs.with_store(|store| store.post_thread(&approval())).expect("post");

        // Execute
        reply(&specs, &asked, "xarillian", AuthorRole::Operator, "Please explain the change.");
        rule(&specs, &asked, VerdictKind::Refuse, "Not needed.");

        // Assert
        let letters = specs.letters_to(SERVITOR).expect("letters");
        assert_eq!(letters.len(), 2);
        assert!(letters[0].text.contains("xarillian (operator) replied on thread thr-1:"), "{:?}", letters[0].text);
        assert!(letters[0].text.contains("egregore divine reply thr-1 <text>"), "{:?}", letters[0].text);
        assert!(letters[1].text.contains("(operator) answered thread thr-1 with refuse"), "{:?}", letters[1].text);
        assert!(letters[1].text.contains("egregore divine reply thr-1 <text>"), "{:?}", letters[1].text);
    }
}

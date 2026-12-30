//! Reads from `divining` what servitors wait on and what agents have yet to hear, for the daemon's pass.

use std::collections::BTreeSet;

use egregore_contracts::ids::ThreadId;
use egregore_divining_domain::{
    Answer, AttachmentPayload, AttachmentVerdict, AuthorRole, Message, NewReply, NewThread, Question, ThreadEvent,
    ThreadEventBody, ThreadFilter, Urgency, VerdictKind, mentions,
};
use egregore_divining_store::DiviningStore;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{
    AnswerFrom, AskedQuestion, BoardStore, HoldPost, Letter, LintHold, Mention, OpenRequest, RequestKind,
};

use crate::divining_adapter::{DiviningSpecStore, spec_board};

/// The `subscription_checkpoints` consumer earlier releases told agents the news through. It no longer moves. News up
/// to its checkpoint was told then, so agents that outlive an upgrade do not hear it twice.
const EARLIER_RELAY: &str = "swarm";

/// The author of what the daemon posts for the factory.
const FACTORY: &str = "factory";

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
            let open = store.list_threads(Some(&thread.board_id), ThreadFilter::OpenOnly)?;
            if open.iter().any(|earlier| earlier.author_role == thread.author_role && earlier.title == thread.title) {
                return Ok(HoldPost::ThreadAlreadyOpen);
            }
            store.post_thread(&thread).map(|_| HoldPost::Posted)
        })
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
            for letter in &mut letters {
                letter.addressees.insert(agent.to_owned());
            }
            Ok(letters)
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

    fn post_mention_notice(&self, thread: &str, text: &str, at: u64) -> Result<()> {
        let notice = NewReply {
            id: None,
            thread_id: ThreadId::parse(thread)?,
            parent_message_id: None,
            author_id: FACTORY.to_owned(),
            // The daemon answers an approved file change as `System`, and `awaits_writing` looks for that role.
            author_role: AuthorRole::Factory,
            body: text.to_owned(),
            created_at: at,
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
        names,
        board: thread.board_id.to_string(),
        parent_ref: thread.parent_ref,
    }))
}

/// Says who may reply, because the board refuses a servitor's reply on a thread it did not start.
fn mention_text(thread: &ThreadId, reply: &Message) -> String {
    format!(
        "{} ({}) mentioned you on thread {thread}:\n\n{}\n\nThe aeon and the agent that started the thread can reply with \
         `egregore divine reply {thread} <text>`.",
        reply.author_id,
        reply.author_role.as_str(),
        reply.body
    )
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
        title: format!("Lints hold {repo} pull request #{pr_number}"),
        body: format!(
            "{description}\n\n{url} at {head_sha}\n\nApproving the head commit on the forge releases it.{quoted}"
        ),
        urgency: Urgency::Blocking,
        parent_ref: Some(format!("{repo}#{pr_number}")),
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
    use egregore_divining_domain::{
        AttachmentPayload, AuthorRole, BoardId, NewAttachment, NewQuestion, NewReply, NewThread, NewVerdict,
        RequestedFile, ThreadDetail, ThreadFilter, Urgency, VerdictKind,
    };
    use egregore_factory_rules::ports::{BoardStore as _, LintHold, RepoId};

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
        thread(SERVITOR, AuthorRole::Servitor, AttachmentPayload::FileRequest { files: vec![file] })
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

        // Execute
        specs
            .post_mention_notice(asked.summary.id.as_str(), "#7 is closed. No agent received this.", 220)
            .expect("notice");

        // Assert
        assert_eq!(news(&specs, SERVITOR), Vec::<String>::new());
    }

    #[test]
    fn a_reply_of_the_operator_is_a_mention_with_the_board_and_the_subject_of_its_thread() {
        // Setup
        let specs = DiviningSpecStore::in_memory();
        let about = NewThread { parent_ref: Some("acme/app#12".to_owned()), ..approval() };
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
            text.contains("@aeon and @issue-528, look") && text.contains("the agent that started the thread"),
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
        let from_aeon = thread("aeon", AuthorRole::Aeon, AttachmentPayload::FileRequest { files: vec![file] });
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

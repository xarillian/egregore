use std::cell::RefCell;
use std::rc::Rc as StdRc;

use capnp::capability::Rc;
use egregore_contracts::divining_capnp as dc;
use egregore_contracts::ids::{BoardId, Cursor, MessageId, ThreadId};
use egregore_contracts::wire::work::work_reaction_from_wire;
use egregore_contracts::wire::{
    list_len, read_cursor, read_seq, read_texts, read_thread_id, text_str, write_list, write_seq,
};
use egregore_divining_domain::wire::{
    from_capnp_reaction_kind, from_capnp_role, from_capnp_verdict_kind, read_new_engagement, read_new_spec,
    read_new_thread_request, write_detail, write_event, write_held_answer, write_message, write_question, write_spec,
    write_summary, write_verdict,
};
use egregore_divining_domain::{
    Answer, AttachmentId, AttachmentVerdict, AuthorRole, EngagementKind, HeldAction, HeldAnswer, HeldState, Message,
    NewEngagementEvent, NewQuestion, NewReply, NewSpec, NewThread, NewVerdict, ParentRef, Question, ReactionKind,
    ReactionTarget, Reminder, Seq, SpecRecord, ThreadDetail, ThreadEvent, ThreadEventBody, ThreadFilter, ThreadStatus,
    ThreadSummary, Urgency, VerdictKind,
};
use egregore_divining_rank::wire::write_ranked;
use egregore_divining_rank::{FlagState, RankedThread};
use tokio::sync::mpsc;
use tokio::task::LocalSet;

use super::*;

/// Answers `divining.sock` with fixed values, and records each request.
#[derive(Clone, Default)]
struct FakeBoard {
    asked: StdRc<RefCell<Vec<String>>>,
}

impl FakeBoard {
    fn client(&self) -> dc::divining_service::Client {
        capnp_rpc::new_client(self.clone())
    }

    fn record(&self, request: String) {
        self.asked.borrow_mut().push(request);
    }
}

fn thread_id() -> ThreadId {
    ThreadId::parse("thr-1").expect("thread id")
}

fn board_id() -> BoardId {
    BoardId::parse("egregore").expect("board id")
}

fn attachment_id() -> AttachmentId {
    AttachmentId::parse("att-1").expect("attachment id")
}

fn summary() -> ThreadSummary {
    ThreadSummary {
        id: thread_id(),
        board_id: board_id(),
        author_id: "servitor-1".to_owned(),
        author_role: AuthorRole::Servitor,
        title: "Title".to_owned(),
        body: "Body".to_owned(),
        status: ThreadStatus::Resolved,
        urgency: Urgency::Blocking,
        parent_ref: Some(ParentRef::issue("acme/app", "#1")),
        created_at: 1,
        updated_at: 2,
        last_activity_at: 3,
        reply_count: 4,
        unresolved_attachments: 5,
        tags: vec!["ui".to_owned()],
    }
}

fn message() -> Message {
    Message {
        id: MessageId::parse("msg-1").expect("message id"),
        thread_id: thread_id(),
        parent_message_id: None,
        author_id: "operator".to_owned(),
        author_role: AuthorRole::Operator,
        body: "Reply".to_owned(),
        created_at: 6,
    }
}

fn detail() -> ThreadDetail {
    ThreadDetail { summary: summary(), messages: vec![message()], attachments: Vec::new() }
}

fn ranked() -> RankedThread {
    RankedThread {
        summary: summary(),
        score: 2.5,
        reasons: vec!["urgent".to_owned()],
        read_at: Some(7),
        pinned: FlagState::Present,
        dismissed_at: Some(8),
        reminder: Some(Reminder { due_at: Some(9) }),
    }
}

fn verdict() -> AttachmentVerdict {
    AttachmentVerdict {
        attachment_id: attachment_id(),
        seq: Seq::new(8),
        actor_id: "operator".to_owned(),
        actor_role: AuthorRole::Operator,
        verdict: VerdictKind::Revise,
        choice: None,
        note: "again".to_owned(),
        message_id: None,
        resolved_at: 9,
    }
}

fn spec() -> SpecRecord {
    SpecRecord {
        id: "spec-1".to_owned(),
        repo: "acme/app".to_owned(),
        issue: "#7".to_owned(),
        episode: 1,
        revision: 2,
        commit_sha: "abc".to_owned(),
        author_id: "servitor-1".to_owned(),
        body: "# Spec".to_owned(),
        created_at: 10,
    }
}

fn question() -> Question {
    Question {
        id: "q-1".to_owned(),
        at: 11,
        agent: "servitor-1".to_owned(),
        repo: "acme/app".to_owned(),
        issue: "#7".to_owned(),
        question: "Forks or clones?".to_owned(),
        why: "Both fit.".to_owned(),
        thread_id: Some("thr-1".to_owned()),
        answer: Some(Answer { text: "Forks.".to_owned(), by: "aeon".to_owned(), at: 12 }),
    }
}

fn held() -> HeldAnswer {
    HeldAnswer {
        id: 3,
        thread_id: thread_id(),
        thread_title: "Title".to_owned(),
        action: HeldAction::Reply { thread_id: thread_id(), parent_message_id: None, body: "Yes".to_owned() },
        state: HeldState::Waiting,
        reason: String::new(),
        undo_until_ms: 8_000,
        undo_ms: 8_000,
    }
}

fn event() -> ThreadEvent {
    ThreadEvent {
        seq: Seq::new(16),
        thread_id: thread_id(),
        created_at: 17,
        body: ThreadEventBody::ReplyPosted(message()),
    }
}

impl dc::divining_service::Server for FakeBoard {
    async fn board_reader(
        self: Rc<Self>,
        _params: dc::divining_service::BoardReaderParams,
        mut results: dc::divining_service::BoardReaderResults,
    ) -> capnp::Result<()> {
        results.get().set_reader(capnp_rpc::new_client(self.as_ref().clone()));
        Ok(())
    }

    async fn board_poster(
        self: Rc<Self>,
        params: dc::divining_service::BoardPosterParams,
        mut results: dc::divining_service::BoardPosterResults,
    ) -> capnp::Result<()> {
        self.record(format!("poster allow_verdicts={}", params.get()?.get_allow_verdicts()));
        results.get().set_poster(capnp_rpc::new_client(self.as_ref().clone()));
        Ok(())
    }

    async fn feed_viewer(
        self: Rc<Self>,
        _params: dc::divining_service::FeedViewerParams,
        mut results: dc::divining_service::FeedViewerResults,
    ) -> capnp::Result<()> {
        results.get().set_viewer(capnp_rpc::new_client(self.as_ref().clone()));
        Ok(())
    }

    async fn question_desk(
        self: Rc<Self>,
        _params: dc::divining_service::QuestionDeskParams,
        mut results: dc::divining_service::QuestionDeskResults,
    ) -> capnp::Result<()> {
        results.get().set_desk(capnp_rpc::new_client(self.as_ref().clone()));
        Ok(())
    }
}

impl dc::board_poster::Server for FakeBoard {
    async fn post_thread(
        self: Rc<Self>,
        params: dc::board_poster::PostThreadParams,
        mut results: dc::board_poster::PostThreadResults,
    ) -> capnp::Result<()> {
        let request = read_new_thread_request(params.get()?.get_request()?)?;
        self.record(format!("post_thread {request:?}"));
        write_detail(results.get().init_thread(), &detail());
        Ok(())
    }

    async fn set_tags(
        self: Rc<Self>,
        params: dc::board_poster::SetTagsParams,
        mut results: dc::board_poster::SetTagsResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let thread = read_thread_id(asked.get_thread_id()?)?;
        let actor = text_str(asked.get_actor_id()?)?;
        self.record(format!("set_tags {thread} {actor} {:?}", read_texts(asked.get_tags()?)?));
        write_summary(results.get().init_thread(), &summary());
        Ok(())
    }

    async fn reply(
        self: Rc<Self>,
        params: dc::board_poster::ReplyParams,
        mut results: dc::board_poster::ReplyResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let thread = read_thread_id(asked.get_thread_id()?)?;
        let parent = text_str(asked.get_parent_message_id()?)?;
        let author = text_str(asked.get_author_id()?)?;
        let role = from_capnp_role(asked.get_author_role()?);
        let body = text_str(asked.get_body()?)?;
        self.record(format!("reply {thread} [{parent}] {author} {role:?} {body} {}", asked.get_created_at()));
        write_message(results.get().init_message(), &message());
        Ok(())
    }

    async fn submit_verdict(
        self: Rc<Self>,
        params: dc::board_poster::SubmitVerdictParams,
        mut results: dc::board_poster::SubmitVerdictResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let attachment = text_str(asked.get_attachment_id()?)?;
        let actor = text_str(asked.get_actor_id()?)?;
        let role = from_capnp_role(asked.get_actor_role()?);
        let kind = from_capnp_verdict_kind(asked.get_verdict()?);
        let (choice, note) = (text_str(asked.get_choice()?)?, text_str(asked.get_note()?)?);
        let at = asked.get_resolved_at();
        self.record(format!("verdict {attachment} {actor} {role:?} {kind:?} [{choice}] {note} {at}"));
        write_verdict(results.get().init_resolved(), &verdict());
        Ok(())
    }

    async fn save_spec(
        self: Rc<Self>,
        params: dc::board_poster::SaveSpecParams,
        mut results: dc::board_poster::SaveSpecResults,
    ) -> capnp::Result<()> {
        let request = read_new_spec(params.get()?.get_request()?)?;
        self.record(format!("save_spec {request:?}"));
        write_spec(results.get().init_spec(), &spec());
        Ok(())
    }
}

impl dc::board_reader::Server for FakeBoard {
    async fn list_threads(
        self: Rc<Self>,
        params: dc::board_reader::ListThreadsParams,
        mut results: dc::board_reader::ListThreadsResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let board = text_str(asked.get_board_id()?)?;
        self.record(format!("list_threads [{board}] resolved={}", asked.get_include_resolved()));
        write_list(results.get().init_threads(list_len(1)), &[summary()], write_summary);
        Ok(())
    }

    async fn ranked_feed(
        self: Rc<Self>,
        params: dc::board_reader::RankedFeedParams,
        mut results: dc::board_reader::RankedFeedResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let board = text_str(asked.get_board_id()?)?;
        let (resolved, now) = (asked.get_include_resolved(), asked.get_now_epoch_secs());
        self.record(format!("ranked_feed [{board}] resolved={resolved} at {now}"));
        write_list(results.get().init_threads(list_len(1)), &[ranked()], write_ranked);
        Ok(())
    }

    async fn get_thread(
        self: Rc<Self>,
        params: dc::board_reader::GetThreadParams,
        mut results: dc::board_reader::GetThreadResults,
    ) -> capnp::Result<()> {
        self.record(format!("get_thread {}", read_thread_id(params.get()?.get_thread_id()?)?));
        write_detail(results.get().init_thread(), &detail());
        Ok(())
    }

    async fn search_threads(
        self: Rc<Self>,
        params: dc::board_reader::SearchThreadsParams,
        mut results: dc::board_reader::SearchThreadsResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        self.record(format!("search {} limit {}", text_str(asked.get_query()?)?, asked.get_limit()));
        write_list(results.get().init_threads(list_len(1)), &[summary()], write_summary);
        Ok(())
    }

    async fn latest_spec(
        self: Rc<Self>,
        params: dc::board_reader::LatestSpecParams,
        mut results: dc::board_reader::LatestSpecResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let (repo, issue) = (text_str(asked.get_repo()?)?, text_str(asked.get_issue()?)?);
        let episode = asked.get_has_episode().then_some(asked.get_episode());
        self.record(format!("latest_spec {repo} {issue} {episode:?}"));
        if issue == "#7" {
            let mut found = results.get();
            found.set_found(true);
            write_spec(found.init_spec(), &spec());
        }
        Ok(())
    }
}

impl dc::feed_viewer::Server for FakeBoard {
    async fn get_spec(
        self: Rc<Self>,
        params: dc::feed_viewer::GetSpecParams,
        mut results: dc::feed_viewer::GetSpecResults,
    ) -> capnp::Result<()> {
        let id = text_str(params.get()?.get_spec_id()?)?;
        self.record(format!("get_spec {id}"));
        if id == "spec-1" {
            let mut found = results.get();
            found.set_found(true);
            write_spec(found.init_spec(), &spec());
        }
        Ok(())
    }

    async fn revise_spec(
        self: Rc<Self>,
        params: dc::feed_viewer::ReviseSpecParams,
        mut results: dc::feed_viewer::ReviseSpecResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let attachment = text_str(asked.get_attachment_id()?)?;
        let actor = text_str(asked.get_actor_id()?)?;
        let role = from_capnp_role(asked.get_actor_role()?);
        let (body, note) = (text_str(asked.get_body()?)?, text_str(asked.get_note()?)?);
        self.record(format!("revise {attachment} {actor} {role:?} {body} {note} {}", asked.get_resolved_at()));
        write_spec(results.get().init_spec(), &spec());
        write_verdict(results.get().init_resolved(), &verdict());
        Ok(())
    }

    async fn set_reaction(
        self: Rc<Self>,
        params: dc::feed_viewer::SetReactionParams,
        _results: dc::feed_viewer::SetReactionResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let (thread, message) = (text_str(asked.get_thread_id()?)?, text_str(asked.get_message_id()?)?);
        let actor = text_str(asked.get_actor_id()?)?;
        let kind = from_capnp_reaction_kind(asked.get_kind()?);
        self.record(format!("react [{thread}] [{message}] {actor} {kind:?} {}", asked.get_created_at()));
        Ok(())
    }

    async fn hold(
        self: Rc<Self>,
        params: dc::feed_viewer::HoldParams,
        mut results: dc::feed_viewer::HoldResults,
    ) -> capnp::Result<()> {
        self.record_hold(text_str(params.get()?.get_action_json()?)?)?;
        results.get().set_id(3);
        Ok(())
    }

    async fn undo(
        self: Rc<Self>,
        params: dc::feed_viewer::UndoParams,
        _results: dc::feed_viewer::UndoResults,
    ) -> capnp::Result<()> {
        self.record(format!("undo {}", params.get()?.get_id()));
        Ok(())
    }

    async fn send_again(
        self: Rc<Self>,
        params: dc::feed_viewer::SendAgainParams,
        _results: dc::feed_viewer::SendAgainResults,
    ) -> capnp::Result<()> {
        self.record(format!("send again {}", params.get()?.get_id()));
        Ok(())
    }

    async fn waiting_answers(
        self: Rc<Self>,
        _params: dc::feed_viewer::WaitingAnswersParams,
        mut results: dc::feed_viewer::WaitingAnswersResults,
    ) -> capnp::Result<()> {
        write_held_answer(results.get().init_answers(1).get(0), &held())?;
        Ok(())
    }

    async fn remove_reaction(
        self: Rc<Self>,
        params: dc::feed_viewer::RemoveReactionParams,
        _results: dc::feed_viewer::RemoveReactionResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let thread = read_thread_id(asked.get_thread_id()?)?;
        self.record(format!("remove reaction {thread} {:?}", from_capnp_reaction_kind(asked.get_kind()?)));
        Ok(())
    }

    async fn react_to_work(
        self: Rc<Self>,
        params: dc::feed_viewer::ReactToWorkParams,
        mut results: dc::feed_viewer::ReactToWorkResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let (work, revision) = (text_str(asked.get_work()?)?, text_str(asked.get_revision()?)?);
        self.record(format!("react to {work} at {revision} {:?}", work_reaction_from_wire(asked.get_kind()?)));
        results.get().set_id(5);
        Ok(())
    }

    async fn undo_work_reaction(
        self: Rc<Self>,
        params: dc::feed_viewer::UndoWorkReactionParams,
        _results: dc::feed_viewer::UndoWorkReactionResults,
    ) -> capnp::Result<()> {
        self.record(format!("undo work reaction {}", params.get()?.get_id()));
        Ok(())
    }

    async fn remove_work_reaction(
        self: Rc<Self>,
        params: dc::feed_viewer::RemoveWorkReactionParams,
        _results: dc::feed_viewer::RemoveWorkReactionResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let kind = work_reaction_from_wire(asked.get_kind()?);
        self.record(format!("remove work reaction {} {kind:?}", text_str(asked.get_work()?)?));
        Ok(())
    }

    async fn remove_reminder(
        self: Rc<Self>,
        params: dc::feed_viewer::RemoveReminderParams,
        _results: dc::feed_viewer::RemoveReminderResults,
    ) -> capnp::Result<()> {
        let thread = read_thread_id(params.get()?.get_thread_id()?)?;
        self.record(format!("remove reminder {thread}"));
        Ok(())
    }

    async fn record_engagement(
        self: Rc<Self>,
        params: dc::feed_viewer::RecordEngagementParams,
        mut results: dc::feed_viewer::RecordEngagementResults,
    ) -> capnp::Result<()> {
        for event in params.get()?.get_events()? {
            self.record(format!("engagement {:?}", read_new_engagement(event)?));
        }
        write_seq(results.get().init_last_seq(), Seq::new(18));
        Ok(())
    }
}

impl FakeBoard {
    fn record_hold(&self, action: &str) -> capnp::Result<()> {
        self.record(format!("hold {:?}", HeldAction::from_json(action)?));
        Ok(())
    }
}

impl dc::question_desk::Server for FakeBoard {
    async fn ask(
        self: Rc<Self>,
        params: dc::question_desk::AskParams,
        mut results: dc::question_desk::AskResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let (repo, issue) = (text_str(asked.get_repo()?)?, text_str(asked.get_issue()?)?);
        let (text, why) = (text_str(asked.get_question()?)?, text_str(asked.get_why()?)?);
        self.record(format!("ask {repo} {issue} {text} {why} {}", asked.get_at()));
        write_question(results.get().init_question(), &question());
        Ok(())
    }

    async fn answer(
        self: Rc<Self>,
        params: dc::question_desk::AnswerParams,
        mut results: dc::question_desk::AnswerResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let (id, actor) = (text_str(asked.get_id()?)?, text_str(asked.get_actor_id()?)?);
        self.record(format!("answer {id} {actor} {} {}", text_str(asked.get_text()?)?, asked.get_at()));
        write_question(results.get().init_question(), &question());
        Ok(())
    }

    async fn list(
        self: Rc<Self>,
        _params: dc::question_desk::ListParams,
        mut results: dc::question_desk::ListResults,
    ) -> capnp::Result<()> {
        write_list(results.get().init_questions(list_len(1)), &[question()], write_question);
        Ok(())
    }
}

impl dc::thread_subscription::Server for FakeBoard {
    async fn subscribe_since(
        self: Rc<Self>,
        params: dc::thread_subscription::SubscribeSinceParams,
        _results: dc::thread_subscription::SubscribeSinceResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let after = read_cursor(asked.get_cursor()?).after_seq();
        let mut delivery = asked.get_sink()?.on_event_request();
        write_event(delivery.get().init_event(), &event());
        let delivered = delivery.send().promise.await?;
        let acked = delivered.get()?.get_ack()?.get_acked_seq();
        self.record(format!("subscribe after {after} acked {acked}"));
        Ok(())
    }

    async fn ack_verdicts(
        self: Rc<Self>,
        params: dc::thread_subscription::AckVerdictsParams,
        _results: dc::thread_subscription::AckVerdictsResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let consumer = text_str(asked.get_consumer()?)?;
        self.record(format!("ack {consumer} {}", read_seq(asked.get_seq()?)));
        Ok(())
    }
}

#[tokio::test]
async fn posting_calls_ask_for_the_poster_they_need_and_send_the_request() {
    // Setup
    let board = FakeBoard::default();
    let service = board.client();
    let thread = NewThread {
        id: None,
        board_id: board_id(),
        author_id: "operator".to_owned(),
        author_role: AuthorRole::Operator,
        title: "Title".to_owned(),
        body: "Body".to_owned(),
        urgency: Urgency::Urgent,
        parent_ref: None,
        attachments: Vec::new(),
        tags: vec!["ui".to_owned()],
        created_at: 20,
    };
    let top = NewReply {
        id: None,
        thread_id: thread_id(),
        parent_message_id: None,
        author_id: "operator".to_owned(),
        author_role: AuthorRole::Operator,
        body: "Top".to_owned(),
        created_at: 21,
    };
    let nested = NewReply { parent_message_id: Some(message().id), body: "Nested".to_owned(), ..top.clone() };
    let chosen = NewVerdict {
        attachment_id: attachment_id(),
        actor_id: "operator".to_owned(),
        actor_role: AuthorRole::Operator,
        verdict: VerdictKind::Choice,
        choice: Some("forks".to_owned()),
        note: "note".to_owned(),
        message_id: None,
        resolved_at: 22,
    };
    let approved = NewVerdict { verdict: VerdictKind::Approve, choice: None, ..chosen.clone() };
    let new_spec = NewSpec {
        repo: "acme/app".to_owned(),
        issue: "#7".to_owned(),
        episode: 1,
        commit_sha: "abc".to_owned(),
        author_id: "operator".to_owned(),
        body: "# Spec".to_owned(),
        created_at: 23,
    };

    // Execute
    let (posted, tagged, replies, verdicts, saved) = LocalSet::new()
        .run_until(async {
            (
                rpc_post_thread(&service, &thread).await.expect("post"),
                rpc_set_tags(&service, &thread_id(), "operator", &["a".to_owned(), "b".to_owned()]).await.expect("tag"),
                [rpc_reply(&service, &top).await.expect("top"), rpc_reply(&service, &nested).await.expect("nested")],
                [
                    rpc_submit_verdict(&service, &chosen).await.expect("choice"),
                    rpc_submit_verdict(&service, &approved).await.expect("approve"),
                ],
                rpc_save_spec(&service, &new_spec).await.expect("save"),
            )
        })
        .await;

    // Assert
    assert_eq!(posted, detail());
    assert_eq!(tagged, summary());
    assert_eq!(replies, [message(), message()]);
    assert_eq!(verdicts, [verdict(), verdict()]);
    assert_eq!(saved, spec());
    assert_eq!(
        *board.asked.borrow(),
        [
            "poster allow_verdicts=true".to_owned(),
            format!("post_thread {thread:?}"),
            "poster allow_verdicts=false".to_owned(),
            "set_tags thr-1 operator [\"a\", \"b\"]".to_owned(),
            "poster allow_verdicts=false".to_owned(),
            "reply thr-1 [] operator Operator Top 21".to_owned(),
            "poster allow_verdicts=false".to_owned(),
            "reply thr-1 [msg-1] operator Operator Nested 21".to_owned(),
            "poster allow_verdicts=true".to_owned(),
            "verdict att-1 operator Operator Choice [forks] note 22".to_owned(),
            "poster allow_verdicts=true".to_owned(),
            "verdict att-1 operator Operator Approve [] note 22".to_owned(),
            "poster allow_verdicts=false".to_owned(),
            format!("save_spec {new_spec:?}"),
        ]
    );
}

#[tokio::test]
async fn reading_calls_send_their_scope_and_return_what_the_daemon_answers() {
    // Setup
    let board = FakeBoard::default();
    let service = board.client();
    let scope = board_id();

    // Execute
    let (listed, feed, thread, found) = LocalSet::new()
        .run_until(async {
            (
                [
                    rpc_list_threads(&service, Some(&scope), ThreadFilter::All).await.expect("scoped"),
                    rpc_list_threads(&service, None, ThreadFilter::OpenOnly).await.expect("every board"),
                ],
                [
                    rpc_ranked_feed(&service, Some(&scope), ThreadFilter::All, 30).await.expect("scoped"),
                    rpc_ranked_feed(&service, None, ThreadFilter::OpenOnly, 31).await.expect("every board"),
                ],
                rpc_get_thread(&service, &thread_id()).await.expect("thread"),
                rpc_search_threads(&service, "fork", 32).await.expect("search"),
            )
        })
        .await;

    // Assert
    assert_eq!(listed, [vec![summary()], vec![summary()]]);
    assert_eq!(feed, [vec![ranked()], vec![ranked()]]);
    assert_eq!(thread, detail());
    assert_eq!(found, [summary()]);
    assert_eq!(
        *board.asked.borrow(),
        [
            "list_threads [egregore] resolved=true",
            "list_threads [] resolved=false",
            "ranked_feed [egregore] resolved=true at 30",
            "ranked_feed [] resolved=false at 31",
            "get_thread thr-1",
            "search fork limit 32",
        ]
    );
}

#[tokio::test]
async fn spec_calls_return_the_spec_only_when_the_daemon_finds_one() {
    // Setup
    let board = FakeBoard::default();
    let service = board.client();

    // Execute
    let (by_id, latest, revised) = LocalSet::new()
        .run_until(async {
            (
                [
                    rpc_get_spec(&service, "spec-1").await.expect("known"),
                    rpc_get_spec(&service, "spec-9").await.expect("unknown"),
                ],
                [
                    rpc_latest_spec(&service, "acme/app", "#7", Some(1)).await.expect("known"),
                    rpc_latest_spec(&service, "acme/app", "#8", None).await.expect("unknown"),
                ],
                rpc_revise_spec(&service, &attachment_id(), "operator", AuthorRole::Operator, "# New", "why", 33)
                    .await
                    .expect("revise"),
            )
        })
        .await;

    // Assert
    assert_eq!(by_id, [Some(spec()), None]);
    assert_eq!(latest, [Some(spec()), None]);
    assert_eq!(revised, (spec(), verdict()));
    assert_eq!(
        *board.asked.borrow(),
        [
            "get_spec spec-1",
            "get_spec spec-9",
            "latest_spec acme/app #7 Some(1)",
            "latest_spec acme/app #8 None",
            "revise att-1 operator Operator # New why 33",
        ]
    );
}

#[tokio::test]
async fn feed_calls_send_reactions_and_engagement() {
    // Setup
    let board = FakeBoard::default();
    let service = board.client();
    let opened = NewEngagementEvent {
        kind: EngagementKind::ThreadOpened,
        thread_id: Some(thread_id()),
        board_id: Some(board_id()),
        dwell_ms: 40,
        metadata_json: "{}".to_owned(),
        created_at: 41,
    };
    let skipped = NewEngagementEvent { kind: EngagementKind::ScrollSkip, thread_id: None, ..opened.clone() };
    let events = [opened.clone(), skipped.clone()];

    // Execute
    let last_seq = LocalSet::new()
        .run_until(async {
            let on_thread = ReactionTarget::Thread(thread_id());
            rpc_set_reaction(&service, &on_thread, "operator", ReactionKind::Pin, 42).await.expect("thread");
            let on_message = ReactionTarget::Message(message().id);
            rpc_set_reaction(&service, &on_message, "operator", ReactionKind::Upvote, 43).await.expect("message");
            rpc_remove_reaction(&service, &thread_id(), ReactionKind::Pin).await.expect("remove");
            rpc_remove_reminder(&service, &thread_id()).await.expect("end");
            rpc_record_engagement(&service, &events).await.expect("record")
        })
        .await;

    // Assert
    assert_eq!(last_seq, Seq::new(18));
    assert_eq!(
        *board.asked.borrow(),
        [
            "react [thr-1] [] operator Pin 42".to_owned(),
            "react [] [msg-1] operator Upvote 43".to_owned(),
            "remove reaction thr-1 Pin".to_owned(),
            "remove reminder thr-1".to_owned(),
            format!("engagement {opened:?}"),
            format!("engagement {skipped:?}"),
        ]
    );
}

#[tokio::test]
async fn work_reaction_calls_name_the_item_or_the_reaction_and_return_its_id() {
    // Setup
    let board = FakeBoard::default();
    let service = board.client();
    let work = "issue:acme/app#4";

    // Execute
    let id = LocalSet::new()
        .run_until(async {
            let id = rpc_react_to_work(&service, work, "900", WorkReactionKind::Dismiss).await.expect("react");
            rpc_undo_work_reaction(&service, id).await.expect("undo");
            rpc_remove_work_reaction(&service, work, WorkReactionKind::Pin).await.expect("remove");
            id
        })
        .await;

    // Assert
    assert_eq!(id, 5);
    assert_eq!(
        *board.asked.borrow(),
        [
            "react to issue:acme/app#4 at 900 Dismiss",
            "undo work reaction 5",
            "remove work reaction issue:acme/app#4 Pin"
        ]
    );
}

#[tokio::test]
async fn held_answer_calls_send_the_action_or_its_id_and_return_what_the_daemon_holds() {
    // Setup
    let board = FakeBoard::default();
    let service = board.client();
    let action = held().action;

    // Execute
    let (id, listed) = LocalSet::new()
        .run_until(async {
            let id = rpc_hold(&service, &action).await.expect("hold");
            rpc_undo(&service, id).await.expect("undo");
            rpc_send_again(&service, id).await.expect("send again");
            (id, rpc_waiting_answers(&service).await.expect("list"))
        })
        .await;

    // Assert
    assert_eq!(id, 3);
    assert_eq!(listed, [held()]);
    assert_eq!(*board.asked.borrow(), [format!("hold {action:?}"), "undo 3".to_owned(), "send again 3".to_owned()]);
}

#[tokio::test]
async fn question_calls_ask_answer_and_list() {
    // Setup
    let board = FakeBoard::default();
    let service = board.client();
    let asked = NewQuestion {
        at: 50,
        agent: "servitor-1".to_owned(),
        repo: "acme/app".to_owned(),
        issue: "#7".to_owned(),
        question: "Forks?".to_owned(),
        why: "blocked".to_owned(),
    };
    let answer = Answer { text: "Yes.".to_owned(), by: "aeon".to_owned(), at: 51 };

    // Execute
    let (opened, answered, listed) = LocalSet::new()
        .run_until(async {
            (
                rpc_ask(&service, &asked).await.expect("ask"),
                rpc_answer_question(&service, "q-1", &answer).await.expect("answer"),
                rpc_questions(&service).await.expect("list"),
            )
        })
        .await;

    // Assert
    assert_eq!(opened, question());
    assert_eq!(answered, question());
    assert_eq!(listed, [question()]);
    assert_eq!(*board.asked.borrow(), ["ask acme/app #7 Forks? blocked 50", "answer q-1 aeon Yes. 51"]);
}

#[tokio::test]
async fn a_subscription_forwards_each_event_and_acknowledges_it() {
    // Setup
    let board = FakeBoard::default();
    let subscription: dc::thread_subscription::Client = capnp_rpc::new_client(board.clone());
    let (events, mut received) = mpsc::unbounded_channel();

    // Execute
    LocalSet::new()
        .run_until(async {
            rpc_subscribe_since(&subscription, Cursor::after(Seq::new(52)), events).await.expect("subscribe");
            rpc_ack_events(&subscription, "bridge", Seq::new(53)).await.expect("ack");
        })
        .await;

    // Assert
    assert_eq!(received.try_recv().expect("event"), event());
    assert_eq!(*board.asked.borrow(), ["subscribe after 52 acked 16", "ack bridge 53"]);
}

#[tokio::test]
async fn a_subscription_fails_once_nobody_receives_its_events() {
    // Setup
    let subscription: dc::thread_subscription::Client = capnp_rpc::new_client(FakeBoard::default());
    let (events, received) = mpsc::unbounded_channel();
    drop(received);

    // Execute
    let outcome =
        LocalSet::new().run_until(rpc_subscribe_since(&subscription, Cursor::after(Seq::new(0)), events)).await;

    // Assert
    let refusal = outcome.expect_err("no receiver").to_string();
    assert!(refusal.contains("the event receiver is gone"), "{refusal}");
}

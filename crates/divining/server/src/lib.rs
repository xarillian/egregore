#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Cap'n Proto RPC server implementing attenuated capabilities for `divining`.

mod capabilities;
mod held;
mod worker;

pub use capabilities::{
    AgentDesks, BoardIdentity, ThreadScope, VerdictPermission, board_poster_client, board_reader_client,
    feed_viewer_client, service_client, spawn_agent_uds_server, spawn_divining_uds_server, thread_subscription_client,
};
pub use held::{HeldAnswers, HeldFailure};
pub use worker::{StoreHandle, compute_ranked_feed};

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeSet;
    use std::fs;
    use std::rc::Rc as StdRc;

    use capnp::capability::Rc;
    use egregore_client::{
        rpc_answer_question, rpc_ask, rpc_get_spec, rpc_get_thread, rpc_latest_spec, rpc_list_threads, rpc_post_thread,
        rpc_questions, rpc_ranked_feed, rpc_record_engagement, rpc_reply, rpc_revise_spec, rpc_save_spec,
        rpc_search_threads, rpc_set_reaction, rpc_set_tags, rpc_submit_verdict,
    };
    use egregore_contracts::divining_capnp as dc;
    use egregore_contracts::factory_capnp::issue_desk;
    use egregore_contracts::ids::{BoardId, Cursor, ThreadId};
    use egregore_contracts::wire::write_cursor;
    use egregore_divining_domain::wire::{read_event, write_new_thread_request};
    use egregore_divining_domain::{
        Answer, AttachmentPayload, AuthorRole, EngagementKind, NewAttachment, NewEngagementEvent, NewQuestion,
        NewReply, NewSpec, NewThread, NewVerdict, ParentRef, ReactionKind, ReactionTarget, RequestedFile, ThreadEvent,
        ThreadFilter, Urgency, VerdictKind,
    };
    use egregore_divining_store::DiviningStore;
    use egregore_ipc::rpc::{connect_duplex, connect_uds};
    use egregore_test_support::temp_socket_dir;
    use tokio::task::LocalSet;

    use super::{
        AgentDesks, BoardIdentity, HeldAnswers, StoreHandle, ThreadScope, VerdictPermission, board_poster_client,
        service_client, spawn_agent_uds_server, spawn_divining_uds_server, thread_subscription_client,
    };

    /// Holds nothing: a test of what the board does never opens it.
    fn unopened(handle: &StoreHandle) -> HeldAnswers {
        HeldAnswers::new(handle.clone(), || std::time::Duration::ZERO, |_| {})
    }

    /// Answers every block with a fixed issue.
    struct FixedDesk;

    impl issue_desk::Server for FixedDesk {
        async fn block_spec(
            self: Rc<Self>,
            _params: issue_desk::BlockSpecParams,
            mut results: issue_desk::BlockSpecResults,
        ) -> capnp::Result<()> {
            results.get().set_issue("#7");
            Ok(())
        }
    }

    /// Blocks an issue through the desk `service` grants, and returns the issue the desk names.
    async fn block_through(service: &dc::divining_service::Client) -> capnp::Result<String> {
        let desk = service.issue_desk_request().send().promise.await?.get()?.get_desk()?;
        Ok(desk.block_spec_request().send().promise.await?.get()?.get_issue()?.to_string()?)
    }

    fn new_spec() -> NewSpec {
        NewSpec {
            repo: "acme/app".to_owned(),
            issue: "#7".to_owned(),
            episode: 0,
            body: "# Spec".to_owned(),
            author_id: "operator".to_owned(),
            commit_sha: "abc".to_owned(),
            created_at: 10_040,
        }
    }

    #[tokio::test]
    async fn an_agent_socket_grants_the_desk_it_was_given_and_names_a_missing_one() {
        // Setup
        let dir = temp_socket_dir("div-desk");
        let (with, without) = (dir.join("with.sock"), dir.join("without.sock"));
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));

        // Execute
        let (granted, refused) = LocalSet::new()
            .run_until(async {
                let servitor = BoardIdentity::servitor("ldthmrgp".to_owned());
                let desks = AgentDesks { issue: Some(capnp_rpc::new_client(FixedDesk)), ..AgentDesks::default() };
                let desked = spawn_agent_uds_server(&with, handle.clone(), servitor, desks).expect("serve");
                let aeon = BoardIdentity::aeon("aeon".to_owned());
                let deskless = spawn_agent_uds_server(&without, handle, aeon, AgentDesks::default()).expect("serve");
                let (service, task) = connect_uds::<dc::divining_service::Client>(&with).await.expect("connect");
                let granted = block_through(&service).await;
                let (other, other_task) = connect_uds::<dc::divining_service::Client>(&without).await.expect("connect");
                let refused = block_through(&other).await;
                task.abort();
                other_task.abort();
                desked.shutdown().await;
                deskless.shutdown().await;
                (granted, refused)
            })
            .await;

        // Assert
        assert_eq!(granted.expect("desk"), "#7");
        let refusal = refused.expect_err("no desk").to_string();
        assert!(refusal.contains("IssueDesk") && refusal.contains("env -u EGREGORE_BOARD_SOCKET"), "{refusal}");
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn a_servitor_cannot_save_a_spec_through_its_poster_but_the_operator_can() {
        // Setup
        let dir = temp_socket_dir("div-save-spec");
        let sock = dir.join("ldthmrgp.sock");
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));

        // Execute
        let (refused, saved) = LocalSet::new()
            .run_until(async {
                let servitor = BoardIdentity::servitor("ldthmrgp".to_owned());
                let server =
                    spawn_agent_uds_server(&sock, handle.clone(), servitor, AgentDesks::default()).expect("serve");
                let (service, task) = connect_uds::<dc::divining_service::Client>(&sock).await.expect("connect");
                let refused = rpc_save_spec(&service, &new_spec()).await;
                let saved = rpc_save_spec(&service_client(handle.clone(), unopened(&handle)), &new_spec()).await;
                task.abort();
                server.shutdown().await;
                (refused, saved)
            })
            .await;

        // Assert
        assert!(refused.is_err_and(|err| err.to_string().contains("egregore spec submit")));
        assert_eq!(saved.expect("operator saves").revision, 1, "the refused spec left no revision");
        drop(fs::remove_dir_all(&dir));
    }

    struct RecordingSink {
        events: StdRc<RefCell<Vec<ThreadEvent>>>,
    }

    impl dc::thread_event_sink::Server for RecordingSink {
        async fn on_event(
            self: Rc<Self>,
            params: dc::thread_event_sink::OnEventParams,
            mut results: dc::thread_event_sink::OnEventResults,
        ) -> capnp::Result<()> {
            let ev = read_event(params.get()?.get_event()?).map_err(|e| capnp::Error::failed(e.to_string()))?;
            let seq = ev.seq;
            self.events.borrow_mut().push(ev);
            results.get().init_ack().set_acked_seq(seq.value());
            Ok(())
        }
    }

    /// Takes each event only once `open` lets it.
    struct GatedSink {
        seen: StdRc<RefCell<Vec<u64>>>,
        open: StdRc<tokio::sync::Semaphore>,
    }

    impl dc::thread_event_sink::Server for GatedSink {
        async fn on_event(
            self: Rc<Self>,
            params: dc::thread_event_sink::OnEventParams,
            _results: dc::thread_event_sink::OnEventResults,
        ) -> capnp::Result<()> {
            let event = read_event(params.get()?.get_event()?).map_err(|e| capnp::Error::failed(e.to_string()))?;
            let _permit = self.open.acquire().await.map_err(|e| capnp::Error::failed(e.to_string()))?;
            self.seen.borrow_mut().push(event.seq.value());
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_subscriber_that_falls_behind_still_gets_every_event_once() {
        // Setup
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let seen = StdRc::new(RefCell::new(Vec::new()));
        let open = StdRc::new(tokio::sync::Semaphore::new(0));
        let sink: dc::thread_event_sink::Client =
            capnp_rpc::new_client(GatedSink { seen: StdRc::clone(&seen), open: StdRc::clone(&open) });
        let reply = |thread: &ThreadId| egregore_divining_domain::NewReply {
            id: None,
            thread_id: thread.clone(),
            parent_message_id: None,
            author_id: "servitor-1".to_owned(),
            author_role: AuthorRole::Servitor,
            body: "more".to_owned(),
            created_at: 10_001,
        };

        // Execute
        LocalSet::new()
            .run_until(async {
                let thread = handle.post_thread(sample_new_thread("general", "Busy")).await.expect("post").summary.id;
                let subscription = thread_subscription_client(handle.clone(), ThreadScope::All);
                let mut request = subscription.subscribe_since_request();
                write_cursor(request.get().init_cursor(), Cursor::new(1));
                request.get().set_sink(sink);
                request.send().promise.await.expect("subscribe");
                for _ in 0..300 {
                    handle.add_reply(reply(&thread)).await.expect("reply");
                }
                open.add_permits(1);
                let all_seen = async {
                    while seen.borrow().len() < 300 {
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    }
                };
                drop(tokio::time::timeout(std::time::Duration::from_secs(5), all_seen).await);
            })
            .await;

        // Assert
        assert_eq!(*seen.borrow(), (2..=301).collect::<Vec<u64>>());
    }

    fn sample_new_thread(board: &str, title: &str) -> NewThread {
        NewThread {
            tags: Vec::new(),
            id: None,
            board_id: BoardId::parse(board).expect("board"),
            author_id: "servitor-1".to_owned(),
            author_role: AuthorRole::Servitor,
            title: title.to_owned(),
            body: "Needs review".to_owned(),
            urgency: Urgency::Urgent,
            parent_ref: Some(ParentRef::issue("acme/app", "#1")),
            attachments: vec![NewAttachment {
                id: None,
                payload: AttachmentPayload::FileRequest {
                    files: vec![RequestedFile {
                        path: "src/lib.rs".to_owned(),
                        reason: "refactor".to_owned(),
                        change: None,
                    }],
                    fingerprint: None,
                },
            }],
            created_at: 10_000,
        }
    }

    #[tokio::test]
    async fn uds_round_trip_posts_lists_reads_and_ranks_threads() {
        // Setup
        let dir = temp_socket_dir("div-uds");
        let sock = dir.join("divining.sock");
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let local = LocalSet::new();

        // Execute
        let (posted, listed, fetched, ranked) = local
            .run_until(async {
                let server = spawn_divining_uds_server(&sock, handle.clone(), unopened(&handle)).expect("spawn server");
                let (service, task) = connect_uds::<dc::divining_service::Client>(&sock).await.expect("connect");

                let posted =
                    rpc_post_thread(&service, &sample_new_thread("acme", "Need approval")).await.expect("post");
                let listed =
                    rpc_list_threads(&service, Some(&BoardId::parse("acme").expect("board")), ThreadFilter::OpenOnly)
                        .await
                        .expect("list");
                let fetched = rpc_get_thread(&service, &posted.summary.id).await.expect("get");
                let ranked = rpc_ranked_feed(&service, None, ThreadFilter::OpenOnly, 10_010).await.expect("ranked");

                drop(service);
                task.abort();
                drop(task.await);
                server.shutdown().await;
                (posted, listed, fetched, ranked)
            })
            .await;

        // Assert
        assert_eq!(listed.len(), 1);
        assert_eq!(fetched.summary.id, posted.summary.id);
        assert_eq!(ranked.len(), 1);
        assert!(ranked[0].score > 75.0);
        assert!(!sock.exists());
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn a_servitor_acts_under_its_own_name_and_sees_only_what_it_started() {
        // Setup
        let dir = temp_socket_dir("div-agent");
        let sock = dir.join("421-ldthmrgp.sock");
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let mut other = sample_new_thread("acme", "Someone else's question");
        other.author_id = "7-qrstvwxz".to_owned();
        let other = handle.post_thread(other).await.expect("other thread");
        let local = LocalSet::new();

        // Execute
        let (posted, listed, refused) = local
            .run_until(async {
                let server = spawn_agent_uds_server(
                    &sock,
                    handle.clone(),
                    BoardIdentity::servitor("421-ldthmrgp".to_owned()),
                    AgentDesks::default(),
                )
                .expect("serve");
                let (service, task) = connect_uds::<dc::divining_service::Client>(&sock).await.expect("connect");
                let mut spoofed = sample_new_thread("acme", "May I edit the lockfile?");
                spoofed.author_id = "operator".to_owned();
                spoofed.author_role = AuthorRole::Operator;
                let posted = rpc_post_thread(&service, &spoofed).await.expect("post");
                let listed: Vec<String> = rpc_list_threads(&service, None, ThreadFilter::OpenOnly)
                    .await
                    .expect("list")
                    .iter()
                    .map(|thread| thread.title.clone())
                    .collect();
                let mut plain = sample_new_thread("acme", "Hello, everyone");
                plain.attachments.clear();
                let reply = |thread_id: &ThreadId| NewReply {
                    id: None,
                    thread_id: thread_id.clone(),
                    parent_message_id: None,
                    author_id: "operator".to_owned(),
                    author_role: AuthorRole::Operator,
                    body: "Answered".to_owned(),
                    created_at: 10_100,
                };
                rpc_reply(&service, &reply(&posted.summary.id)).await.expect("reply on its own thread");
                let approval = NewVerdict::by_operator(posted.attachments[0].id.clone(), VerdictKind::Approve, 10_050);
                let refused = [
                    ("a verdict", rpc_submit_verdict(&service, &approval).await.is_err()),
                    ("a plain post", rpc_post_thread(&service, &plain).await.is_err()),
                    ("a reply elsewhere", rpc_reply(&service, &reply(&other.summary.id)).await.is_err()),
                    ("another's thread", rpc_get_thread(&service, &other.summary.id).await.is_err()),
                    ("every thread's events", service.thread_subscription_request().send().promise.await.is_err()),
                ];
                drop(service);
                task.abort();
                drop(task.await);
                server.shutdown().await;
                (posted, listed, refused)
            })
            .await;

        // Assert
        assert_eq!(
            (posted.summary.author_id.as_str(), posted.summary.author_role),
            ("421-ldthmrgp", AuthorRole::Servitor)
        );
        assert_eq!(listed, ["May I edit the lockfile?"]);
        assert!(refused.iter().all(|(_, refused)| *refused), "{refused:?}");
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn a_servitor_asks_and_the_aeon_answers() {
        // Setup
        let dir = temp_socket_dir("div-questions");
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let asked = NewQuestion {
            at: 10_000,
            agent: "operator".to_owned(),
            repo: "acme/app".to_owned(),
            issue: "#421".to_owned(),
            question: "Which pull requests count as external?".to_owned(),
            why: "The criterion does not say.".to_owned(),
        };
        let answer = |text: &str| Answer { text: text.to_owned(), by: "operator".to_owned(), at: 10_060 };
        let local = LocalSet::new();

        // Execute
        let (own, seen_by_other, self_answer, aeon_ask, answered) = local
            .run_until(async {
                let mut servers = Vec::new();
                let mut clients = Vec::new();
                for identity in [
                    BoardIdentity::servitor("421-ldthmrgp".to_owned()),
                    BoardIdentity::servitor("7-qrstvwxz".to_owned()),
                    BoardIdentity::aeon("aeon".to_owned()),
                ] {
                    let sock = dir.join(format!("{}.sock", servers.len()));
                    servers.push(
                        spawn_agent_uds_server(&sock, handle.clone(), identity, AgentDesks::default()).expect("serve"),
                    );
                    clients.push(connect_uds::<dc::divining_service::Client>(&sock).await.expect("connect"));
                }
                let [(asker, _), (other, _), (aeon, _)] = clients.as_slice() else { panic!("three sockets") };
                let own = rpc_ask(asker, &asked).await.expect("ask");
                let seen_by_other = rpc_questions(other).await.expect("list");
                let self_answer = rpc_answer_question(asker, &own.id, &answer("All of them.")).await;
                let aeon_ask = rpc_ask(aeon, &asked).await;
                rpc_answer_question(aeon, &own.id, &answer("Those from forks.")).await.expect("answer");
                let answered = rpc_questions(asker).await.expect("own questions");
                for (_, task) in &clients {
                    task.abort();
                }
                drop(clients);
                for server in servers {
                    server.shutdown().await;
                }
                (own, seen_by_other, self_answer, aeon_ask, answered)
            })
            .await;

        // Assert
        assert_eq!(own.agent, "421-ldthmrgp", "a question carries its socket's name");
        assert!(seen_by_other.is_empty(), "{seen_by_other:?}");
        assert!(self_answer.is_err() && aeon_ask.is_err());
        let given = answered.first().and_then(|question| question.answer.as_ref()).expect("answer");
        assert_eq!((given.text.as_str(), given.by.as_str()), ("Those from forks.", "aeon"));
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn the_store_handle_returns_the_questions_about_an_issue() {
        // Setup
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let asked = handle
            .ask(NewQuestion {
                at: 100,
                agent: "42-ldthmrgp".to_owned(),
                repo: "acme/app".to_owned(),
                issue: "#42".to_owned(),
                question: "Which pull requests count as external?".to_owned(),
                why: "The criterion names them without defining them.".to_owned(),
            })
            .await
            .expect("ask");

        // Execute
        let about = handle.questions_about("acme/app".to_owned(), "#42".to_owned()).await.expect("questions");

        // Assert
        assert_eq!(about, [asked]);
    }

    #[tokio::test]
    async fn the_aeon_cannot_approve_a_file_request_or_a_spec_by_claiming_the_operator_role() {
        // Setup
        let dir = temp_socket_dir("div-aeon-verdict");
        let sock = dir.join("aeon.sock");
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let mut asked = sample_new_thread("acme", "May I edit CI?");
        let draft = AttachmentPayload::SpecDraft {
            repo: "acme/app".to_owned(),
            issue: "#7".to_owned(),
            episode: 1,
            spec_id: "spec-1".to_owned(),
            revision: 1,
            spec_path: String::new(),
            commit_sha: String::new(),
        };
        asked.attachments.push(NewAttachment { id: None, payload: draft });
        let asked = handle.post_thread(asked).await.expect("request");
        let local = LocalSet::new();

        // Execute
        let refused = local
            .run_until(async {
                let server = spawn_agent_uds_server(
                    &sock,
                    handle.clone(),
                    BoardIdentity::aeon("aeon".to_owned()),
                    AgentDesks::default(),
                )
                .expect("serve");
                let (service, task) = connect_uds::<dc::divining_service::Client>(&sock).await.expect("connect");
                let mut refused = Vec::new();
                for attachment in &asked.attachments {
                    let verdict = NewVerdict::by_operator(attachment.id.clone(), VerdictKind::Approve, 10_050);
                    refused.push(rpc_submit_verdict(&service, &verdict).await);
                }
                drop(service);
                task.abort();
                drop(task.await);
                server.shutdown().await;
                refused
            })
            .await;

        // Assert
        assert_eq!(refused.len(), 2);
        for refused in refused {
            assert!(refused.is_err_and(|err| err.to_string().contains("only the operator")));
        }
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn an_agent_retags_only_its_own_threads_whoever_it_claims_to_be() {
        // Setup
        let dir = temp_socket_dir("div-tags");
        let sock = dir.join("421-ldthmrgp.sock");
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let mut mine = sample_new_thread("acme", "Mine");
        mine.author_id = "421-ldthmrgp".to_owned();
        let mine = handle.post_thread(mine).await.expect("mine");
        let theirs = handle.post_thread(sample_new_thread("acme", "Theirs")).await.expect("theirs");
        let local = LocalSet::new();

        // Execute
        let (retagged, refused) = local
            .run_until(async {
                let identity = BoardIdentity::servitor("421-ldthmrgp".to_owned());
                let server =
                    spawn_agent_uds_server(&sock, handle.clone(), identity, AgentDesks::default()).expect("serve");
                let (service, task) = connect_uds::<dc::divining_service::Client>(&sock).await.expect("connect");
                let tags = ["ci".to_owned()];
                let retagged = rpc_set_tags(&service, &mine.summary.id, "anyone", &tags).await;
                let refused = rpc_set_tags(&service, &theirs.summary.id, "servitor-1", &tags).await;
                drop(service);
                task.abort();
                drop(task.await);
                server.shutdown().await;
                (retagged, refused)
            })
            .await;

        // Assert
        assert_eq!(retagged.expect("own thread").tags, ["approval", "ci"]);
        assert!(refused.is_err(), "the socket acts as its agent, not as the name it sends");
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn the_ranked_feed_says_when_the_operator_last_read_each_thread() {
        // Setup
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let read = handle.post_thread(sample_new_thread("acme", "Read")).await.expect("read thread");
        handle.post_thread(sample_new_thread("acme", "Unread")).await.expect("unread thread");
        let reply = NewReply {
            id: None,
            thread_id: read.summary.id.clone(),
            parent_message_id: None,
            author_id: "xarillian".to_owned(),
            author_role: AuthorRole::Operator,
            body: "Seen".to_owned(),
            created_at: 10_100,
        };
        handle.add_reply(reply).await.expect("reply");

        // Execute
        let feed = handle.ranked_feed(None, ThreadFilter::OpenOnly, 10_200).await.expect("feed");

        // Assert
        let reads: Vec<(&str, Option<u64>)> =
            feed.iter().map(|thread| (thread.summary.title.as_str(), thread.read_at)).collect();
        assert!(reads.contains(&("Read", Some(10_100))), "{reads:?}");
        assert!(reads.contains(&("Unread", None)), "{reads:?}");
    }

    #[tokio::test]
    async fn a_ranked_thread_says_whether_it_is_pinned_and_when_it_was_dismissed() {
        // Setup
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let mut threads = Vec::new();
        for title in ["Dismissed", "Plain", "Pinned"] {
            threads.push(handle.post_thread(sample_new_thread("acme", title)).await.expect("thread").summary.id);
        }
        for (thread, kind, at) in
            [(&threads[0], ReactionKind::Dismiss, 10_100), (&threads[2], ReactionKind::Pin, 10_110)]
        {
            let target = ReactionTarget::Thread(thread.clone());
            handle.add_reaction(target, "xarillian".to_owned(), kind, at).await.expect("react");
        }

        // Execute
        let feed = handle.ranked_feed(None, ThreadFilter::OpenOnly, 10_200).await.expect("feed");

        // Assert
        let marks: Vec<(&str, bool, Option<u64>)> = feed
            .iter()
            .map(|thread| (thread.summary.title.as_str(), thread.pinned.is_present(), thread.dismissed_at))
            .collect();
        assert_eq!(marks, [("Pinned", true, None), ("Plain", false, None), ("Dismissed", false, Some(10_100))]);
    }

    #[tokio::test]
    async fn scoped_poster_denies_other_boards_and_verdicts() {
        // Setup
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let local = LocalSet::new();

        // Execute
        let (wrong_board_err, verdict_err, ok_author) = local
            .run_until(async {
                let root = board_poster_client(
                    handle,
                    Some("servitor-a".to_owned()),
                    Some(BoardId::parse("board-a").expect("board")),
                    VerdictPermission::Denied,
                );
                let (poster, ct, st) = connect_duplex::<dc::board_poster::Client>(root.client, 8192);

                let mut bad_req = poster.post_thread_request();
                write_new_thread_request(bad_req.get().init_request(), &sample_new_thread("board-b", "Escape"))
                    .expect("encode");
                let wrong_board_err = bad_req.send().promise.await.is_err();

                let mut good_req = poster.post_thread_request();
                let mut t = sample_new_thread("board-a", "Allowed");
                t.author_id = "spoofed".to_owned();
                write_new_thread_request(good_req.get().init_request(), &t).expect("encode");
                let good_resp = good_req.send().promise.await.expect("good post");
                let ok_author = good_resp
                    .get()
                    .expect("results")
                    .get_thread()
                    .expect("thread")
                    .get_summary()
                    .expect("summary")
                    .get_author_id()
                    .expect("author")
                    .to_str()
                    .expect("utf8")
                    .to_owned();

                let mut v_req = poster.submit_verdict_request();
                v_req.get().set_attachment_id("any-att");
                v_req.get().set_actor_id("servitor-a");
                v_req.get().set_actor_role(dc::AuthorRole::Servitor);
                v_req.get().set_verdict(dc::VerdictKind::Approve);
                let verdict_err = v_req.send().promise.await.is_err();

                drop(poster);
                ct.abort();
                st.abort();
                drop(ct.await);
                drop(st.await);
                (wrong_board_err, verdict_err, ok_author)
            })
            .await;

        // Assert
        assert!(wrong_board_err);
        assert!(verdict_err);
        assert_eq!(ok_author, "servitor-a");
    }

    #[tokio::test]
    async fn subscription_replays_and_streams_only_scoped_threads() {
        // Setup
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let local = LocalSet::new();

        // Execute
        let received_ids = local
            .run_until(async {
                let t1 = handle.post_thread(sample_new_thread("b", "One")).await.expect("t1");
                let t2 = handle.post_thread(sample_new_thread("b", "Two")).await.expect("t2");
                let mut scope = BTreeSet::new();
                scope.insert(t1.summary.id.clone());

                handle
                    .add_reply(egregore_divining_domain::NewReply {
                        id: None,
                        thread_id: t1.summary.id.clone(),
                        parent_message_id: None,
                        author_id: "m".to_owned(),
                        author_role: AuthorRole::Operator,
                        body: "replayed".to_owned(),
                        created_at: 10_001,
                    })
                    .await
                    .expect("reply t1");
                handle
                    .add_reply(egregore_divining_domain::NewReply {
                        id: None,
                        thread_id: t2.summary.id.clone(),
                        parent_message_id: None,
                        author_id: "m".to_owned(),
                        author_role: AuthorRole::Operator,
                        body: "filtered".to_owned(),
                        created_at: 10_002,
                    })
                    .await
                    .expect("reply t2");

                let sub = thread_subscription_client(handle.clone(), ThreadScope::Threads(scope));
                let sink_events = StdRc::new(RefCell::new(Vec::new()));
                let sink: dc::thread_event_sink::Client =
                    capnp_rpc::new_client(RecordingSink { events: StdRc::clone(&sink_events) });

                let mut sub_req = sub.subscribe_since_request();
                write_cursor(sub_req.get().init_cursor(), Cursor::START);
                sub_req.get().set_sink(sink);
                sub_req.send().promise.await.expect("subscribe");

                handle
                    .add_reply(egregore_divining_domain::NewReply {
                        id: None,
                        thread_id: t1.summary.id.clone(),
                        parent_message_id: None,
                        author_id: "m".to_owned(),
                        author_role: AuthorRole::Operator,
                        body: "live".to_owned(),
                        created_at: 10_003,
                    })
                    .await
                    .expect("live reply");
                tokio::task::yield_now().await;
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;

                sink_events.borrow().iter().map(|e| e.thread_id.to_string()).collect::<Vec<_>>()
            })
            .await;

        // Assert
        assert_eq!(received_ids.len(), 3, "the post, the replayed reply, and the live reply");
        assert!(received_ids.iter().all(|id| id == "thr-1"));
    }

    /// A time past the first day of the epoch, so a learning pass is due.
    const LEARNING_DUE: u64 = 100_000;

    fn opened(thread: &ThreadId) -> NewEngagementEvent {
        NewEngagementEvent {
            kind: EngagementKind::ThreadOpened,
            thread_id: Some(thread.clone()),
            board_id: None,
            dwell_ms: 0,
            metadata_json: "{}".to_owned(),
            created_at: 10_060,
        }
    }

    #[tokio::test]
    async fn engagement_the_interface_records_changes_the_weights_the_feed_scores_with() {
        // Setup
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));

        // Execute
        let feed = LocalSet::new()
            .run_until(async {
                let service = service_client(handle.clone(), unopened(&handle));
                let thread = handle.post_thread(sample_new_thread("acme", "Opened often")).await.expect("post");
                let events = vec![opened(&thread.summary.id); 5];
                rpc_record_engagement(&service, &events).await.expect("record");
                handle.learn_from_attention(LEARNING_DUE).await.expect("learn").expect("new weights");
                rpc_ranked_feed(&service, None, ThreadFilter::OpenOnly, LEARNING_DUE).await.expect("feed")
            })
            .await;

        // Assert
        let reasons = &feed[0].reasons;
        assert!(reasons.contains(&"urgent (+82.5)".to_owned()), "{reasons:?}");
        assert!(reasons.contains(&"opens=5 (+11.0)".to_owned()), "{reasons:?}");
    }

    #[tokio::test]
    async fn a_thread_posted_after_a_learning_pass_takes_its_place_in_the_next_feed() {
        // Setup
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let normal = NewThread { urgency: Urgency::Normal, ..sample_new_thread("acme", "Older note") };

        // Execute
        let (posted, feed) = LocalSet::new()
            .run_until(async {
                let service = service_client(handle.clone(), unopened(&handle));
                let older = handle.post_thread(normal).await.expect("post older");
                let answered = handle.post_thread(sample_new_thread("acme", "Answered")).await.expect("post");
                let events = vec![opened(&answered.summary.id); 5];
                rpc_record_engagement(&service, &events).await.expect("record");
                handle.learn_from_attention(LEARNING_DUE).await.expect("learn").expect("new weights");
                let urgent = handle.post_thread(sample_new_thread("acme", "New and urgent")).await.expect("post new");
                let feed =
                    rpc_ranked_feed(&service, None, ThreadFilter::OpenOnly, LEARNING_DUE + 1).await.expect("feed");
                ((urgent.summary.id, older.summary.id), feed)
            })
            .await;

        // Assert
        let place = |id: &ThreadId| feed.iter().position(|ranked| &ranked.summary.id == id).expect("in the feed");
        let (urgent, older) = posted;
        assert!(place(&urgent) < place(&older), "{feed:?}");
        let reasons = &feed[place(&urgent)].reasons;
        assert!(reasons.contains(&"urgent (+82.5)".to_owned()), "{reasons:?}");
    }

    #[tokio::test]
    async fn client_helpers_cover_reactions_replies_search_and_specs() {
        // Setup
        let dir = temp_socket_dir("full-client");
        let sock = dir.join("divining.sock");
        let store = DiviningStore::open_in_memory().expect("store");
        let handle = StoreHandle::spawn(store);
        let local = LocalSet::new();

        // Execute
        let (search_len, reply_body, saved_rev, fetched_body, latest_body, revised_rev, verdict_ok) = local
            .run_until(async {
                let server = spawn_divining_uds_server(&sock, handle.clone(), unopened(&handle)).expect("spawn server");
                let (service, task) = connect_uds::<dc::divining_service::Client>(&sock).await.expect("connect");

                let posted =
                    rpc_post_thread(&service, &sample_new_thread("acme", "Alpha search target")).await.expect("post");
                let reply = rpc_reply(
                    &service,
                    &NewReply {
                        id: None,
                        thread_id: posted.summary.id.clone(),
                        parent_message_id: None,
                        author_id: "operator".to_owned(),
                        author_role: AuthorRole::Operator,
                        body: "Ack reply".to_owned(),
                        created_at: 10_020,
                    },
                )
                .await
                .expect("reply");
                rpc_set_reaction(
                    &service,
                    &egregore_divining_domain::ReactionTarget::Thread(posted.summary.id.clone()),
                    "operator",
                    egregore_divining_domain::ReactionKind::Pin,
                    10_025,
                )
                .await
                .expect("react");
                rpc_record_engagement(
                    &service,
                    &[egregore_divining_domain::NewEngagementEvent {
                        kind: egregore_divining_domain::EngagementKind::ThreadOpened,
                        thread_id: Some(posted.summary.id.clone()),
                        board_id: Some(BoardId::parse("acme").expect("board")),
                        dwell_ms: 400,
                        metadata_json: "{}".to_owned(),
                        created_at: 10_030,
                    }],
                )
                .await
                .expect("engagement");
                let hits = rpc_search_threads(&service, "Alpha", 10).await.expect("search");
                let saved = rpc_save_spec(
                    &service,
                    &egregore_divining_domain::NewSpec {
                        repo: "acme/app".to_owned(),
                        issue: "#7".to_owned(),
                        episode: 1,
                        body: "# Spec v1".to_owned(),
                        author_id: "servitor".to_owned(),
                        commit_sha: "abc".to_owned(),
                        created_at: 10_040,
                    },
                )
                .await
                .expect("save spec");
                let fetched_spec = rpc_get_spec(&service, &saved.id).await.expect("get spec");
                let latest = rpc_latest_spec(&service, "acme/app", "#7", Some(1)).await.expect("latest").expect("some");
                let spec_thread = rpc_post_thread(
                    &service,
                    &NewThread {
                        id: None,
                        board_id: BoardId::parse("acme").expect("board"),
                        author_id: "servitor".to_owned(),
                        author_role: AuthorRole::Servitor,
                        title: "Spec review".to_owned(),
                        body: "Review v1".to_owned(),
                        urgency: Urgency::Normal,
                        tags: Vec::new(),
                        parent_ref: Some(ParentRef::issue("acme/app", "#7")),
                        attachments: vec![NewAttachment {
                            id: None,
                            payload: AttachmentPayload::SpecDraft {
                                repo: "acme/app".to_owned(),
                                issue: "#7".to_owned(),
                                episode: 1,
                                spec_id: saved.id.as_str().to_owned(),
                                revision: 1,
                                spec_path: "spec.md".to_owned(),
                                commit_sha: "abc".to_owned(),
                            },
                        }],
                        created_at: 10_050,
                    },
                )
                .await
                .expect("spec thread");
                let (revised, _rev_verdict) = rpc_revise_spec(
                    &service,
                    &spec_thread.attachments[0].id,
                    "operator",
                    AuthorRole::Operator,
                    "# Spec v2",
                    "tighten",
                    10_060,
                )
                .await
                .expect("revise");

                let verdict = rpc_submit_verdict(
                    &service,
                    &NewVerdict {
                        attachment_id: posted.attachments[0].id.clone(),
                        actor_id: "operator".to_owned(),
                        actor_role: AuthorRole::Operator,
                        verdict: VerdictKind::Approve,
                        choice: None,
                        note: "ok".to_owned(),
                        message_id: None,
                        resolved_at: 10_090,
                    },
                )
                .await
                .expect("verdict");

                drop(service);
                task.abort();
                drop(task.await);
                server.shutdown().await;
                (
                    hits.len(),
                    reply.body,
                    saved.revision,
                    fetched_spec.map(|spec| spec.body),
                    latest.body,
                    revised.revision,
                    verdict.verdict == VerdictKind::Approve,
                )
            })
            .await;

        // Assert
        assert_eq!(search_len, 1);
        assert_eq!(reply_body, "Ack reply");
        assert_eq!(saved_rev, 1);
        assert_eq!(fetched_body.as_deref(), Some("# Spec v1"));
        assert_eq!(latest_body, "# Spec v1");
        assert_eq!(revised_rev, 2);
        assert!(verdict_ok);
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn divining_sock_pins_operator_provenance_and_archon_socket_pins_archon_role() {
        // Setup
        let dir = temp_socket_dir("div-provenance");
        let op_sock = dir.join("divining.sock");
        let agent_sock = dir.join("delvetown.sock");
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let local = LocalSet::new();

        // Execute
        let (op_thread, op_reply, agent_thread, agent_verdict_err) = local
            .run_until(async {
                let op_srv = spawn_divining_uds_server(&op_sock, handle.clone(), unopened(&handle)).expect("op server");
                let agent_srv = spawn_agent_uds_server(
                    &agent_sock,
                    handle,
                    BoardIdentity::archon("delvetown".to_owned(), VerdictPermission::Denied),
                    AgentDesks::default(),
                )
                .expect("agent server");
                let (op_svc, op_task) = connect_uds::<dc::divining_service::Client>(&op_sock).await.expect("op conn");
                let (agent_svc, agent_task) =
                    connect_uds::<dc::divining_service::Client>(&agent_sock).await.expect("agent conn");

                let mut forged_op = sample_new_thread("acme", "Operator post");
                forged_op.author_id = "impostor".to_owned();
                forged_op.author_role = AuthorRole::Servitor;
                let op_thread = rpc_post_thread(&op_svc, &forged_op).await.expect("op post");

                let op_reply = rpc_reply(
                    &op_svc,
                    &NewReply {
                        id: None,
                        thread_id: op_thread.summary.id.clone(),
                        parent_message_id: None,
                        author_id: "impostor".to_owned(),
                        author_role: AuthorRole::Servitor,
                        body: "Operator reply".to_owned(),
                        created_at: 10_020,
                    },
                )
                .await
                .expect("op reply");

                let mut forged_agent = sample_new_thread("acme", "Persistent update");
                forged_agent.attachments.clear();
                forged_agent.author_id = "operator".to_owned();
                forged_agent.author_role = AuthorRole::Operator;
                let agent_thread = rpc_post_thread(&agent_svc, &forged_agent).await.expect("agent post");

                let agent_verdict_err = rpc_submit_verdict(
                    &agent_svc,
                    &NewVerdict::by_operator(op_thread.attachments[0].id.clone(), VerdictKind::Approve, 10_030),
                )
                .await;

                drop(op_svc);
                drop(agent_svc);
                op_task.abort();
                agent_task.abort();
                drop(op_task.await);
                drop(agent_task.await);
                op_srv.shutdown().await;
                agent_srv.shutdown().await;
                (op_thread, op_reply, agent_thread, agent_verdict_err)
            })
            .await;

        // Assert
        let expected_op = egregore_contracts::operator_name();
        assert_eq!(
            (op_thread.summary.author_id.as_str(), op_thread.summary.author_role),
            (expected_op.as_str(), AuthorRole::Operator)
        );
        assert_eq!((op_reply.author_id.as_str(), op_reply.author_role), (expected_op.as_str(), AuthorRole::Operator));
        assert_eq!(
            (agent_thread.summary.author_id.as_str(), agent_thread.summary.author_role),
            ("delvetown", AuthorRole::Archon)
        );
        assert!(agent_verdict_err.is_err());
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn a_servitor_reader_sees_only_its_own_specs_through_get_spec_and_latest_spec() {
        // Setup
        let dir = temp_socket_dir("div-spec-scope");
        let servitor_sock = dir.join("servitor-a.sock");
        let aeon_sock = dir.join("aeon.sock");
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let own = handle
            .save_spec(egregore_divining_domain::NewSpec {
                repo: "acme/app".to_owned(),
                issue: "#1".to_owned(),
                episode: 1,
                body: "# Own spec".to_owned(),
                author_id: "servitor-a".to_owned(),
                commit_sha: "aaa".to_owned(),
                created_at: 10_000,
            })
            .await
            .expect("own spec");
        let other = handle
            .save_spec(egregore_divining_domain::NewSpec {
                repo: "other/secret".to_owned(),
                issue: "#99".to_owned(),
                episode: 1,
                body: "# Secret spec".to_owned(),
                author_id: "servitor-b".to_owned(),
                commit_sha: "bbb".to_owned(),
                created_at: 10_010,
            })
            .await
            .expect("other spec");
        let local = LocalSet::new();

        // Execute
        let (own_by_id, other_by_id, own_latest, other_latest, aeon_other_latest) = local
            .run_until(async {
                let s_srv = spawn_agent_uds_server(
                    &servitor_sock,
                    handle.clone(),
                    BoardIdentity::servitor("servitor-a".to_owned()),
                    AgentDesks::default(),
                )
                .expect("servitor server");
                let a_srv = spawn_agent_uds_server(
                    &aeon_sock,
                    handle.clone(),
                    BoardIdentity::aeon("aeon".to_owned()),
                    AgentDesks::default(),
                )
                .expect("aeon server");
                let (s_svc, s_task) = connect_uds::<dc::divining_service::Client>(&servitor_sock).await.expect("s");
                let (a_svc, a_task) = connect_uds::<dc::divining_service::Client>(&aeon_sock).await.expect("a");
                let s_reader = s_svc
                    .board_reader_request()
                    .send()
                    .promise
                    .await
                    .expect("reader")
                    .get()
                    .expect("get")
                    .get_reader()
                    .expect("reader");

                let mut own_req = s_reader.get_spec_request();
                own_req.get().set_spec_id(&own.id);
                let own_by_id = own_req.send().promise.await.expect("own get_spec").get().expect("g").get_found();

                let mut other_req = s_reader.get_spec_request();
                other_req.get().set_spec_id(&other.id);
                let other_by_id = other_req.send().promise.await.expect("other get_spec").get().expect("g").get_found();

                let own_latest = rpc_latest_spec(&s_svc, "acme/app", "#1", Some(1)).await.expect("own latest");
                let other_latest = rpc_latest_spec(&s_svc, "other/secret", "#99", Some(1)).await.expect("other latest");
                let aeon_other_latest =
                    rpc_latest_spec(&a_svc, "other/secret", "#99", Some(1)).await.expect("aeon latest");

                drop((s_reader, s_svc, a_svc));
                s_task.abort();
                a_task.abort();
                drop((s_task.await, a_task.await));
                s_srv.shutdown().await;
                a_srv.shutdown().await;
                (own_by_id, other_by_id, own_latest, other_latest, aeon_other_latest)
            })
            .await;

        // Assert
        assert!(own_by_id);
        assert!(!other_by_id, "servitor must not read another agent's spec by id");
        assert_eq!(own_latest.as_ref().map(|spec| spec.id.as_str()), Some(own.id.as_str()));
        assert!(other_latest.is_none(), "servitor must not read another project's latest spec");
        assert_eq!(aeon_other_latest.as_ref().map(|spec| spec.id.as_str()), Some(other.id.as_str()));
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn a_board_scoped_poster_refuses_set_tags_on_another_board() {
        // Setup
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let mut on_alpha = sample_new_thread("alpha", "On alpha");
        on_alpha.author_id = "agent-1".to_owned();
        let on_alpha = handle.post_thread(on_alpha).await.expect("alpha thread");
        let mut on_beta = sample_new_thread("beta", "On beta");
        on_beta.author_id = "agent-1".to_owned();
        let on_beta = handle.post_thread(on_beta).await.expect("beta thread");
        let local = LocalSet::new();

        // Execute
        let (alpha_res, beta_res) = local
            .run_until(async {
                let poster = board_poster_client(
                    handle.clone(),
                    Some("agent-1".to_owned()),
                    Some(BoardId::parse("alpha").expect("board")),
                    VerdictPermission::Denied,
                );
                let mut ok_req = poster.set_tags_request();
                ok_req.get().init_thread_id().set_value(on_alpha.summary.id.as_str());
                ok_req.get().set_actor_id("agent-1");
                ok_req.get().init_tags(1).set(0, "ci");
                let alpha_res = ok_req.send().promise.await;

                let mut denied_req = poster.set_tags_request();
                denied_req.get().init_thread_id().set_value(on_beta.summary.id.as_str());
                denied_req.get().set_actor_id("agent-1");
                denied_req.get().init_tags(1).set(0, "ci");
                let beta_res = denied_req.send().promise.await;

                (alpha_res, beta_res)
            })
            .await;

        // Assert
        assert!(alpha_res.is_ok());
        assert!(beta_res.is_err_and(|err| err.to_string().contains("scoped to board")));
    }
}

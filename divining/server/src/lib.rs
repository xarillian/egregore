#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Cap'n Proto RPC server implementing attenuated capabilities for `divining`.

mod capabilities;
mod client;
mod wire;
mod worker;

pub use capabilities::{
    BoardIdentity, ThreadScope, VerdictPermission, attention_log_reader_client, board_poster_client,
    board_reader_client, feed_viewer_client, rank_weight_proposer_client, service_client, spawn_agent_uds_server,
    spawn_divining_uds_server, thread_subscription_client,
};
pub use client::{
    rpc_ack_events, rpc_answer_question, rpc_ask, rpc_get_spec, rpc_get_thread, rpc_latest_spec, rpc_list_proposals,
    rpc_list_threads, rpc_post_thread, rpc_questions, rpc_ranked_feed, rpc_record_engagement, rpc_reply,
    rpc_resolve_proposal, rpc_revise_spec, rpc_save_spec, rpc_search_threads, rpc_set_reaction, rpc_set_tags,
    rpc_submit_verdict, rpc_subscribe_since,
};
pub use worker::{StoreHandle, compute_ranked_feed};

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeSet;
    use std::fs;
    use std::rc::Rc as StdRc;

    use capnp::capability::Rc;
    use egregore_contracts::divining_capnp as dc;
    use egregore_contracts::ids::{BoardId, Cursor, Seq, ThreadId};
    use egregore_contracts::wire::{read_seq, write_cursor, write_seq};
    use egregore_divining_domain::{
        Answer, AttachmentPayload, AuthorRole, NewAttachment, NewQuestion, NewReply, NewThread, NewVerdict,
        RankWeights, RequestedFile, ThreadEvent, ThreadFilter, Urgency, VerdictKind,
    };
    use egregore_divining_store::DiviningStore;
    use egregore_ipc::rpc::{connect_duplex, connect_uds};
    use egregore_test_support::temp_socket_dir;
    use tokio::task::LocalSet;

    use super::{
        BoardIdentity, StoreHandle, ThreadScope, VerdictPermission, attention_log_reader_client, board_poster_client,
        feed_viewer_client, rank_weight_proposer_client, rpc_answer_question, rpc_ask, rpc_get_thread,
        rpc_list_threads, rpc_post_thread, rpc_questions, rpc_ranked_feed, rpc_reply, rpc_set_tags, rpc_submit_verdict,
        spawn_agent_uds_server, spawn_divining_uds_server, thread_subscription_client,
    };
    use crate::wire::{
        read_engagement, read_event, read_proposal, read_rank_weights, write_new_thread_request, write_rank_weights,
    };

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
            parent_ref: Some("acme/app#1".to_owned()),
            attachments: vec![NewAttachment {
                id: None,
                payload: AttachmentPayload::FileRequest {
                    files: vec![RequestedFile {
                        path: "src/lib.rs".to_owned(),
                        reason: "refactor".to_owned(),
                        change: None,
                    }],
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
                let server = spawn_divining_uds_server(&sock, handle).expect("spawn server");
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
                let server =
                    spawn_agent_uds_server(&sock, handle.clone(), BoardIdentity::servitor("421-ldthmrgp".to_owned()))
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
                    servers.push(spawn_agent_uds_server(&sock, handle.clone(), identity).expect("serve"));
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
    async fn the_aeon_cannot_approve_a_file_request_by_claiming_the_operator_role() {
        // Setup
        let dir = temp_socket_dir("div-aeon-verdict");
        let sock = dir.join("aeon.sock");
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let asked = handle.post_thread(sample_new_thread("acme", "May I edit CI?")).await.expect("request");
        let local = LocalSet::new();

        // Execute
        let refused = local
            .run_until(async {
                let server = spawn_agent_uds_server(&sock, handle.clone(), BoardIdentity::aeon("aeon".to_owned()))
                    .expect("serve");
                let (service, task) = connect_uds::<dc::divining_service::Client>(&sock).await.expect("connect");
                let verdict = NewVerdict {
                    attachment_id: asked.attachments[0].id.clone(),
                    actor_id: "xarillian".to_owned(),
                    actor_role: AuthorRole::Operator,
                    verdict: VerdictKind::Approve,
                    choice: None,
                    note: String::new(),
                    message_id: None,
                    resolved_at: 10_050,
                };
                let refused = rpc_submit_verdict(&service, &verdict).await;
                drop(service);
                task.abort();
                drop(task.await);
                server.shutdown().await;
                refused
            })
            .await;

        // Assert
        assert!(refused.is_err_and(|err| err.to_string().contains("only the operator")));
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
                let server = spawn_agent_uds_server(&sock, handle.clone(), identity).expect("serve");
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

    #[tokio::test]
    async fn attention_reader_and_weight_proposer_respect_capability_boundaries() {
        // Setup
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let local = LocalSet::new();

        // Execute
        let (event_count, active_before, active_after, proposal_status) = local
            .run_until(async {
                let viewer = feed_viewer_client(handle.clone());
                let reader = attention_log_reader_client(handle.clone());
                let proposer = rank_weight_proposer_client(handle.clone());

                let mut rec = viewer.record_engagement_request();
                let mut ev = rec.get().init_events(1);
                ev.reborrow().get(0).set_kind(dc::EngagementKind::ThreadOpened);
                ev.reborrow().get(0).set_metadata_json("{}");
                ev.reborrow().get(0).set_created_at(500);
                let last_seq =
                    read_seq(rec.send().promise.await.expect("record").get().expect("r").get_last_seq().expect("s"));

                let mut read_req = reader.read_since_request();
                write_cursor(read_req.get().init_cursor(), Cursor::START);
                read_req.get().set_limit(10);
                let read_resp = read_req.send().promise.await.expect("read");
                let mut events = Vec::new();
                for item in read_resp.get().expect("r").get_events().expect("e") {
                    events.push(read_engagement(item).expect("ev"));
                }

                let mut ack = reader.ack_checkpoint_request();
                ack.get().set_consumer("oneironautics");
                write_seq(ack.get().init_seq(), last_seq);
                ack.send().promise.await.expect("ack");

                let mut prop_req = proposer.propose_weights_request();
                prop_req.get().set_proposer_id("oneironautics");
                write_rank_weights(
                    prop_req.get().init_weights(),
                    &RankWeights { urgency_urgent: 88.0, ..RankWeights::default() },
                );
                prop_req.get().set_rationale("test");
                write_seq(prop_req.get().init_based_on_seq(), last_seq);
                prop_req.get().set_created_at(600);
                let proposed = read_proposal(
                    prop_req.send().promise.await.expect("propose").get().expect("r").get_proposal().expect("p"),
                )
                .expect("proposal");

                let before = read_rank_weights(
                    proposer
                        .active_weights_request()
                        .send()
                        .promise
                        .await
                        .expect("w1")
                        .get()
                        .expect("r")
                        .get_weights()
                        .expect("w"),
                );

                let mut resolve = viewer.resolve_proposal_request();
                resolve.get().set_proposal_id(&proposed.id);
                resolve.get().set_approve(true);
                resolve.get().set_resolved_at(650);
                let resolved = read_proposal(
                    resolve.send().promise.await.expect("resolve").get().expect("r").get_proposal().expect("p"),
                )
                .expect("resolved");

                let after = read_rank_weights(
                    proposer
                        .active_weights_request()
                        .send()
                        .promise
                        .await
                        .expect("w2")
                        .get()
                        .expect("r")
                        .get_weights()
                        .expect("w"),
                );

                (events.len(), before.urgency_urgent, after.urgency_urgent, resolved.status)
            })
            .await;

        // Assert
        assert_eq!(event_count, 1);
        assert_eq!(active_before, 75.0);
        assert_eq!(active_after, 88.0);
        assert_eq!(proposal_status, egregore_divining_domain::ProposalStatus::Approved);
    }

    #[tokio::test]
    async fn client_helpers_cover_reactions_replies_search_proposals_and_specs() {
        // Setup
        let dir = temp_socket_dir("full-client");
        let sock = dir.join("divining.sock");
        let handle = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let local = LocalSet::new();

        // Execute
        let (
            search_len,
            reply_body,
            saved_rev,
            latest_body,
            revised_rev,
            proposals_before,
            proposals_after,
            verdict_ok,
        ) = local
            .run_until(async {
                let server = spawn_divining_uds_server(&sock, handle).expect("spawn server");
                let (service, task) = connect_uds::<dc::divining_service::Client>(&sock).await.expect("connect");

                let posted =
                    rpc_post_thread(&service, &sample_new_thread("acme", "Alpha search target")).await.expect("post");
                let reply = super::rpc_reply(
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
                super::rpc_set_reaction(
                    &service,
                    &egregore_divining_domain::ReactionTarget::Thread(posted.summary.id.clone()),
                    "operator",
                    egregore_divining_domain::ReactionKind::Pin,
                    10_025,
                )
                .await
                .expect("react");
                super::rpc_record_engagement(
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
                let hits = super::rpc_search_threads(&service, "Alpha", 10).await.expect("search");
                let saved = super::rpc_save_spec(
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
                let fetched_spec = super::rpc_get_spec(&service, &saved.id).await.expect("get spec");
                let latest =
                    super::rpc_latest_spec(&service, "acme/app", "#7", Some(1)).await.expect("latest").expect("some");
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
                        parent_ref: Some("acme/app#7".to_owned()),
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
                let (revised, _rev_verdict) = super::rpc_revise_spec(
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

                let proposer = service
                    .rank_weight_proposer_request()
                    .send()
                    .promise
                    .await
                    .expect("p")
                    .get()
                    .expect("g")
                    .get_proposer()
                    .expect("pr");
                let mut prop_req = proposer.propose_weights_request();
                prop_req.get().set_proposer_id("oneironautics");
                write_rank_weights(
                    prop_req.get().init_weights(),
                    &RankWeights { urgency_urgent: 91.0, ..RankWeights::default() },
                );
                prop_req.get().set_rationale("nudge");
                write_seq(prop_req.get().init_based_on_seq(), Seq::new(1));
                prop_req.get().set_created_at(10_070);
                let prop = read_proposal(
                    prop_req.send().promise.await.expect("prop").get().expect("r").get_proposal().expect("p"),
                )
                .expect("proposal");
                let proposals_before = super::rpc_list_proposals(&service).await.expect("list prop");
                let _resolved = super::rpc_resolve_proposal(
                    &service,
                    &prop.id,
                    egregore_divining_domain::ProposalDecision::Reject,
                    10_080,
                )
                .await
                .expect("reject");
                let proposals_after = super::rpc_list_proposals(&service).await.expect("list after");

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
                    fetched_spec.map(|s| s.body).unwrap_or(latest.body),
                    revised.revision,
                    proposals_before.len(),
                    proposals_after[0].status,
                    verdict.verdict == VerdictKind::Approve,
                )
            })
            .await;

        // Assert
        assert_eq!(search_len, 1);
        assert_eq!(reply_body, "Ack reply");
        assert_eq!(saved_rev, 1);
        assert_eq!(latest_body, "# Spec v1");
        assert_eq!(revised_rev, 2);
        assert_eq!(proposals_before, 1);
        assert_eq!(proposals_after, egregore_divining_domain::ProposalStatus::Rejected);
        assert!(verdict_ok);
        drop(fs::remove_dir_all(&dir));
    }
}

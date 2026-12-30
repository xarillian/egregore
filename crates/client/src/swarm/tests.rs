use std::cell::RefCell;
use std::rc::Rc as StdRc;

use capnp::capability::Rc;
use egregore_contracts::swarm_capnp as sc;
use egregore_contracts::wire::{list_len, text_str};
use egregore_contracts::{
    ActivityMark, AgentCounts, Cooldown, DaemonPollingState, HeldMessage, LogBlock, LogRecord, LogTone, PollingUndo,
    PressureSpan, TerminalActivity, TerminalInfo,
};
use egregore_swarm_core::wire::{
    from_capnp_closure, from_capnp_polling, read_mailbox_item_request, to_capnp_enqueue_outcome, to_capnp_polling,
    write_activity_mark, write_agent_counts, write_archon_activity, write_archon_alarm, write_archon_change,
    write_archon_summary, write_cooldown, write_held_message, write_log_record, write_polling_undo, write_terminal,
};
use egregore_swarm_core::{
    AgentAlarm, AlarmStatus, ArchonChangeKind, ArchonMail, ArchonSession, ArchonState, ArchonSummary, ArchonWake,
    AttachPreparation, BatchOutcome, ItemClosure, MailboxPriority, MuteAction, PeerRole, RpcEnqueueOutcome,
    RpcMailboxItemRequest, TriggerKind,
};
use tokio::task::LocalSet;

use super::*;

/// What a fake reports as limited: every agent and the aeon until a time, or nothing. A limited one also has a change of
/// the polling state to undo.
#[derive(Clone, Copy)]
enum Limits {
    Reached,
    Clear,
}

/// Answers `swarm.sock` with fixed values, and records each request.
#[derive(Clone)]
struct FakeSwarm {
    asked: StdRc<RefCell<Vec<String>>>,
    limits: Limits,
}

impl FakeSwarm {
    fn new(limits: Limits) -> Self {
        Self { asked: StdRc::default(), limits }
    }

    fn client(&self) -> sc::swarm_service::Client {
        capnp_rpc::new_client(self.clone())
    }

    fn record(&self, request: String) {
        self.asked.borrow_mut().push(request);
    }
}

fn terminal() -> TerminalInfo {
    TerminalInfo {
        address: "w1:p1".to_owned(),
        name: Some("aeon".to_owned()),
        cwd: "/work".into(),
        status_state: "working".to_owned(),
        labels: [("harness".to_owned(), "claude".to_owned())].into(),
        activity: TerminalActivity::default(),
    }
}

fn agent_counts() -> AgentCounts {
    AgentCounts { working: 2, waiting: 3, aeon: "w1:p1".to_owned(), stopping: 1, stopped: 2 }
}

fn polling_undo() -> PollingUndo {
    PollingUndo {
        id: 4,
        from: DaemonPollingState::Paused,
        to: DaemonPollingState::Polling,
        undo_until_ms: 9_000,
        undo_ms: 8_000,
    }
}

fn cooldown() -> Cooldown {
    Cooldown { harness: "claude".to_owned(), model: Some("opus".to_owned()), until: 90 }
}

fn log_record(seq: u64) -> LogRecord {
    LogRecord {
        seq,
        timestamp: "09:00".to_owned(),
        verb: "Launched".to_owned(),
        text: "an agent".to_owned(),
        sentences: vec!["Launched an agent.".to_owned()],
        tone: LogTone::Warning,
        block: LogBlock::PassStart,
        next_pass: Some("09:05".to_owned()),
    }
}

fn activity_mark() -> ActivityMark {
    ActivityMark {
        terminal: "w1:p1".to_owned(),
        state: "working".to_owned(),
        status_message: Some("reading".to_owned()),
        foreground: Some("cargo test".to_owned()),
        since: 40,
        pressure: vec![PressureSpan { from: 50, until: 70 }],
    }
}

fn held_message() -> HeldMessage {
    HeldMessage { terminal: "w1:p1".to_owned(), about: "CI repair".to_owned(), reason: "busy".to_owned() }
}

fn archon_summary() -> ArchonSummary {
    ArchonSummary {
        name: "herald".to_owned(),
        lifecycle: "resident".to_owned(),
        state: "sleeping".to_owned(),
        queued_waking: 1,
        queued_passive: 2,
        next_wake_at: Some(500),
        last_context_tokens: 9_000,
        wakes_today: 3,
        refused_wakes_today: 4,
        last_batch_outcome: "handled".to_owned(),
    }
}

fn activity() -> ArchonActivity {
    ArchonActivity {
        name: "herald".to_owned(),
        state: ArchonState::Sleeping,
        session: ArchonSession::Kept,
        next_wake_at: Some(500),
        mail: vec![ArchonMail {
            id: "item-1".to_owned(),
            title: "Title".to_owned(),
            body: "Body".to_owned(),
            from_role: Some(PeerRole::Operator),
            from_id: None,
            source: "operator".to_owned(),
            arrived_at: 30,
        }],
        wakes: vec![ArchonWake {
            fired_at: 20,
            trigger: TriggerKind::Schedule,
            outcome: BatchOutcome::Completed,
            tokens: 9_000,
        }],
    }
}

fn change() -> ArchonChange {
    ArchonChange {
        id: 4,
        kind: ArchonChangeKind::Wake,
        agent: "herald".to_owned(),
        undo_until_ms: 9_000,
        undo_ms: 8_000,
    }
}

fn alarm(id: &str) -> AgentAlarm {
    AgentAlarm {
        id: id.to_owned(),
        agent_name: "herald".to_owned(),
        fire_at: 700,
        reason: "check CI".to_owned(),
        created_by: "herald".to_owned(),
        status: AlarmStatus::Pending,
        created_at: 600,
    }
}

impl sc::swarm_service::Server for FakeSwarm {
    async fn observer(
        self: Rc<Self>,
        _params: sc::swarm_service::ObserverParams,
        mut results: sc::swarm_service::ObserverResults,
    ) -> capnp::Result<()> {
        results.get().set_observer(capnp_rpc::new_client(self.as_ref().clone()));
        Ok(())
    }

    async fn log_stream(
        self: Rc<Self>,
        _params: sc::swarm_service::LogStreamParams,
        mut results: sc::swarm_service::LogStreamResults,
    ) -> capnp::Result<()> {
        results.get().set_stream(capnp_rpc::new_client(self.as_ref().clone()));
        Ok(())
    }

    async fn daemon_control(
        self: Rc<Self>,
        _params: sc::swarm_service::DaemonControlParams,
        mut results: sc::swarm_service::DaemonControlResults,
    ) -> capnp::Result<()> {
        results.get().set_control(capnp_rpc::new_client(self.as_ref().clone()));
        Ok(())
    }

    async fn mailbox_ingress(
        self: Rc<Self>,
        _params: sc::swarm_service::MailboxIngressParams,
        mut results: sc::swarm_service::MailboxIngressResults,
    ) -> capnp::Result<()> {
        results.get().set_ingress(capnp_rpc::new_client(self.as_ref().clone()));
        Ok(())
    }

    async fn archon_control(
        self: Rc<Self>,
        _params: sc::swarm_service::ArchonControlParams,
        mut results: sc::swarm_service::ArchonControlResults,
    ) -> capnp::Result<()> {
        results.get().set_control(capnp_rpc::new_client(self.as_ref().clone()));
        Ok(())
    }
}

impl sc::swarm_observer::Server for FakeSwarm {
    async fn snapshot(
        self: Rc<Self>,
        _params: sc::swarm_observer::SnapshotParams,
        mut results: sc::swarm_observer::SnapshotResults,
    ) -> capnp::Result<()> {
        let mut snap = results.get().init_snapshot();
        snap.set_polling(to_capnp_polling(DaemonPollingState::Paused));
        write_agent_counts(snap.reborrow().init_agents(), &agent_counts());
        write_terminal(snap.reborrow().init_terminals(1).get(0), &terminal());
        write_cooldown(snap.reborrow().init_cooldowns(1).get(0), &cooldown());
        snap.set_now_epoch_secs(80);
        // Fill both times in either case, so a client that skips the flags is caught.
        let reached = matches!(self.limits, Limits::Reached);
        snap.set_has_no_agents_until(reached);
        snap.set_no_agents_until(100);
        snap.set_has_aeon_limit_until(reached);
        snap.set_aeon_limit_until(200);
        snap.set_has_memory_limit_since(reached);
        snap.set_memory_limit_since(70);
        Ok(())
    }

    async fn agent_activity(
        self: Rc<Self>,
        _params: sc::swarm_observer::AgentActivityParams,
        mut results: sc::swarm_observer::AgentActivityResults,
    ) -> capnp::Result<()> {
        write_activity_mark(results.get().init_marks(1).get(0), &activity_mark());
        Ok(())
    }

    async fn held_messages(
        self: Rc<Self>,
        params: sc::swarm_observer::HeldMessagesParams,
        mut results: sc::swarm_observer::HeldMessagesResults,
    ) -> capnp::Result<()> {
        self.record(format!("held_messages {}", text_str(params.get()?.get_repo()?)?));
        write_held_message(results.get().init_messages(1).get(0), &held_message(), 60);
        Ok(())
    }

    async fn is_harness_in_cooldown(
        self: Rc<Self>,
        params: sc::swarm_observer::IsHarnessInCooldownParams,
        mut results: sc::swarm_observer::IsHarnessInCooldownResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let harness = text_str(asked.get_harness()?)?;
        self.record(format!("harness {harness} at {}", asked.get_now_epoch_secs()));
        results.get().set_cooling(harness == "claude");
        Ok(())
    }

    async fn is_model_in_cooldown(
        self: Rc<Self>,
        params: sc::swarm_observer::IsModelInCooldownParams,
        mut results: sc::swarm_observer::IsModelInCooldownResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let (harness, model) = (text_str(asked.get_harness()?)?, text_str(asked.get_model()?)?);
        self.record(format!("model {harness} {model} at {}", asked.get_now_epoch_secs()));
        results.get().set_cooling(model == "opus");
        Ok(())
    }
}

impl sc::log_stream::Server for FakeSwarm {
    async fn recent(
        self: Rc<Self>,
        params: sc::log_stream::RecentParams,
        mut results: sc::log_stream::RecentResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        self.record(format!("recent after {} limit {}", asked.get_after_seq()?.get_after_seq(), asked.get_limit()));
        let mut out = results.get().init_records(2);
        write_log_record(out.reborrow().get(0), &log_record(8));
        write_log_record(out.get(1), &log_record(9));
        Ok(())
    }

    async fn subscribe(
        self: Rc<Self>,
        params: sc::log_stream::SubscribeParams,
        _results: sc::log_stream::SubscribeResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        self.record(format!("subscribe after {}", asked.get_after_seq()?.get_after_seq()));
        let mut delivery = asked.get_sink()?.on_record_request();
        write_log_record(delivery.get().init_record(), &log_record(10));
        delivery.send().promise.await?;
        Ok(())
    }
}

impl sc::daemon_control::Server for FakeSwarm {
    async fn polling_state(
        self: Rc<Self>,
        _params: sc::daemon_control::PollingStateParams,
        mut results: sc::daemon_control::PollingStateResults,
    ) -> capnp::Result<()> {
        results.get().set_state(to_capnp_polling(DaemonPollingState::Paused));
        Ok(())
    }

    async fn set_polling_state(
        self: Rc<Self>,
        params: sc::daemon_control::SetPollingStateParams,
        _results: sc::daemon_control::SetPollingStateResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let state = from_capnp_polling(asked.get_state()?);
        self.record(format!("set_polling_state {state:?} at {}", asked.get_updated_at()));
        Ok(())
    }

    async fn resume_agent(
        self: Rc<Self>,
        params: sc::daemon_control::ResumeAgentParams,
        _results: sc::daemon_control::ResumeAgentResults,
    ) -> capnp::Result<()> {
        let agent = text_str(params.get()?.get_agent()?)?;
        self.record(format!("resume_agent {agent}"));
        Ok(())
    }

    async fn end_cooldown(
        self: Rc<Self>,
        params: sc::daemon_control::EndCooldownParams,
        mut results: sc::daemon_control::EndCooldownResults,
    ) -> capnp::Result<()> {
        let harness = text_str(params.get()?.get_harness()?)?;
        self.record(format!("end_cooldown {harness}"));
        results.get().set_ended(harness == "claude");
        Ok(())
    }

    async fn request_shutdown(
        self: Rc<Self>,
        _params: sc::daemon_control::RequestShutdownParams,
        _results: sc::daemon_control::RequestShutdownResults,
    ) -> capnp::Result<()> {
        self.record("request_shutdown".to_owned());
        Ok(())
    }

    async fn change_polling(
        self: Rc<Self>,
        params: sc::daemon_control::ChangePollingParams,
        mut results: sc::daemon_control::ChangePollingResults,
    ) -> capnp::Result<()> {
        let state = from_capnp_polling(params.get()?.get_state()?);
        self.record(format!("change_polling {state:?}"));
        // Fill the id in either case, so a client that skips the flag is caught.
        results.get().set_changed(state != DaemonPollingState::Paused);
        results.get().set_id(4);
        Ok(())
    }

    async fn undo_polling(
        self: Rc<Self>,
        params: sc::daemon_control::UndoPollingParams,
        _results: sc::daemon_control::UndoPollingResults,
    ) -> capnp::Result<()> {
        self.record(format!("undo_polling {}", params.get()?.get_id()));
        Ok(())
    }

    async fn polling_undo(
        self: Rc<Self>,
        _params: sc::daemon_control::PollingUndoParams,
        mut results: sc::daemon_control::PollingUndoResults,
    ) -> capnp::Result<()> {
        let mut out = results.get();
        out.set_state(sc::PollingState::Stopped);
        out.set_found(matches!(self.limits, Limits::Reached));
        write_polling_undo(out.init_undo(), &polling_undo());
        Ok(())
    }
}

impl sc::mailbox_ingress::Server for FakeSwarm {
    async fn enqueue(
        self: Rc<Self>,
        params: sc::mailbox_ingress::EnqueueParams,
        mut results: sc::mailbox_ingress::EnqueueResults,
    ) -> capnp::Result<()> {
        let item = read_mailbox_item_request(params.get()?.get_item()?)?;
        self.record(format!("enqueue {item:?}"));
        results.get().set_outcome(to_capnp_enqueue_outcome(RpcEnqueueOutcome::Deduplicated));
        results.get().set_item_id("item-1");
        Ok(())
    }

    async fn close_item(
        self: Rc<Self>,
        params: sc::mailbox_ingress::CloseItemParams,
        _results: sc::mailbox_ingress::CloseItemResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let (agent, item) = (text_str(asked.get_agent()?)?, text_str(asked.get_item_id()?)?);
        let closure = from_capnp_closure(asked.get_closure()?);
        self.record(format!("close {agent} {item} {closure:?} {}", text_str(asked.get_reason()?)?));
        Ok(())
    }
}

impl sc::archon_control::Server for FakeSwarm {
    async fn list_archons(
        self: Rc<Self>,
        _params: sc::archon_control::ListArchonsParams,
        mut results: sc::archon_control::ListArchonsResults,
    ) -> capnp::Result<()> {
        write_archon_summary(results.get().init_archons(1).get(0), &archon_summary());
        Ok(())
    }

    async fn set_briefing(
        self: Rc<Self>,
        params: sc::archon_control::SetBriefingParams,
        _results: sc::archon_control::SetBriefingResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let (agent, key) = (text_str(asked.get_agent()?)?, text_str(asked.get_key()?)?);
        let expiry = asked.get_has_expires_at().then_some(asked.get_expires_at());
        self.record(format!("set_briefing {agent} {key} {} {expiry:?}", text_str(asked.get_body()?)?));
        Ok(())
    }

    async fn clear_briefing(
        self: Rc<Self>,
        params: sc::archon_control::ClearBriefingParams,
        _results: sc::archon_control::ClearBriefingResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let (agent, key) = (text_str(asked.get_agent()?)?, text_str(asked.get_key()?)?);
        self.record(format!("clear_briefing {agent} {key}"));
        Ok(())
    }

    async fn set_mute(
        self: Rc<Self>,
        params: sc::archon_control::SetMuteParams,
        _results: sc::archon_control::SetMuteResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let (agent, peer) = (text_str(asked.get_agent()?)?, text_str(asked.get_peer_id()?)?);
        let muted = asked.get_muted();
        self.record(format!("set_mute {agent} {peer} {muted} {}", text_str(asked.get_reason()?)?));
        Ok(())
    }

    async fn trigger_wake(
        self: Rc<Self>,
        params: sc::archon_control::TriggerWakeParams,
        _results: sc::archon_control::TriggerWakeResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let (agent, reason) = (text_str(asked.get_agent()?)?, text_str(asked.get_reason()?)?);
        self.record(format!("trigger_wake {agent} {reason}"));
        Ok(())
    }

    async fn prepare_attach(
        self: Rc<Self>,
        params: sc::archon_control::PrepareAttachParams,
        mut results: sc::archon_control::PrepareAttachResults,
    ) -> capnp::Result<()> {
        self.record(format!("prepare_attach {}", text_str(params.get()?.get_agent()?)?));
        results.get().set_session_id("session-1");
        results.get().set_harness("claude");
        results.get().set_model("opus");
        Ok(())
    }

    async fn complete_attach(
        self: Rc<Self>,
        params: sc::archon_control::CompleteAttachParams,
        _results: sc::archon_control::CompleteAttachResults,
    ) -> capnp::Result<()> {
        self.record(format!("complete_attach {}", text_str(params.get()?.get_agent()?)?));
        Ok(())
    }

    async fn schedule_alarm(
        self: Rc<Self>,
        params: sc::archon_control::ScheduleAlarmParams,
        mut results: sc::archon_control::ScheduleAlarmResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let (agent, reason) = (text_str(asked.get_agent()?)?, text_str(asked.get_reason()?)?);
        self.record(format!("schedule_alarm {agent} {} {reason}", asked.get_fire_at()));
        write_archon_alarm(results.get().init_alarm(), &alarm("alarm-1"));
        Ok(())
    }

    async fn cancel_alarm(
        self: Rc<Self>,
        params: sc::archon_control::CancelAlarmParams,
        mut results: sc::archon_control::CancelAlarmResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        let (agent, id) = (text_str(asked.get_agent()?)?, text_str(asked.get_alarm_id()?)?);
        self.record(format!("cancel_alarm {agent} {id}"));
        results.get().set_cancelled(id == "alarm-1");
        Ok(())
    }

    async fn list_alarms(
        self: Rc<Self>,
        params: sc::archon_control::ListAlarmsParams,
        mut results: sc::archon_control::ListAlarmsResults,
    ) -> capnp::Result<()> {
        self.record(format!("list_alarms {}", text_str(params.get()?.get_agent()?)?));
        let mut out = results.get().init_alarms(list_len(2));
        write_archon_alarm(out.reborrow().get(0), &alarm("alarm-1"));
        write_archon_alarm(out.get(1), &alarm("alarm-2"));
        Ok(())
    }

    async fn archon_activity(
        self: Rc<Self>,
        _params: sc::archon_control::ArchonActivityParams,
        mut results: sc::archon_control::ArchonActivityResults,
    ) -> capnp::Result<()> {
        write_archon_activity(results.get().init_archons(1).get(0), &activity());
        write_archon_change(results.get().init_changes(1).get(0), &change());
        Ok(())
    }

    async fn wake_archon(
        self: Rc<Self>,
        params: sc::archon_control::WakeArchonParams,
        mut results: sc::archon_control::WakeArchonResults,
    ) -> capnp::Result<()> {
        let agent = text_str(params.get()?.get_agent()?)?;
        self.record(format!("wake_archon {agent}"));
        if agent == "herald" {
            results.get().set_changed(true);
            results.get().set_id(4);
        }
        Ok(())
    }

    async fn message_archon(
        self: Rc<Self>,
        params: sc::archon_control::MessageArchonParams,
        mut results: sc::archon_control::MessageArchonResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        self.record(format!("message_archon {} {}", text_str(asked.get_agent()?)?, text_str(asked.get_text()?)?));
        results.get().set_id(5);
        Ok(())
    }

    async fn dismiss_mail(
        self: Rc<Self>,
        params: sc::archon_control::DismissMailParams,
        mut results: sc::archon_control::DismissMailResults,
    ) -> capnp::Result<()> {
        let asked = params.get()?;
        self.record(format!("dismiss_mail {} {}", text_str(asked.get_agent()?)?, text_str(asked.get_item_id()?)?));
        results.get().set_id(6);
        Ok(())
    }

    async fn undo_archon_change(
        self: Rc<Self>,
        params: sc::archon_control::UndoArchonChangeParams,
        _results: sc::archon_control::UndoArchonChangeResults,
    ) -> capnp::Result<()> {
        self.record(format!("undo_archon_change {}", params.get()?.get_id()));
        Ok(())
    }
}

/// Decodes each record a subscription delivers.
struct RecordingSink(StdRc<RefCell<Vec<LogRecord>>>);

impl sc::log_sink::Server for RecordingSink {
    async fn on_record(
        self: Rc<Self>,
        params: sc::log_sink::OnRecordParams,
        _results: sc::log_sink::OnRecordResults,
    ) -> capnp::Result<()> {
        let record = decode_log_record(params.get()?.get_record()?)?;
        self.0.borrow_mut().push(record);
        Ok(())
    }
}

#[tokio::test]
async fn a_snapshot_carries_each_limit_only_when_the_daemon_reports_one() {
    // Setup
    let reached = FakeSwarm::new(Limits::Reached).client();
    let clear = FakeSwarm::new(Limits::Clear).client();

    // Execute
    let (reached, clear) = LocalSet::new()
        .run_until(async {
            (rpc_swarm_snapshot(&reached).await.expect("reached"), rpc_swarm_snapshot(&clear).await.expect("clear"))
        })
        .await;

    // Assert
    let expected = SwarmSnapshot {
        polling: DaemonPollingState::Paused,
        agents: agent_counts(),
        terminals: vec![terminal()],
        now_epoch_secs: 80,
        cooldowns: vec![cooldown()],
        no_agents_until: Some(100),
        aeon_limit_until: Some(200),
        memory_limit_since: Some(70),
    };
    assert_eq!(reached, expected);
    let none = SwarmSnapshot { no_agents_until: None, aeon_limit_until: None, memory_limit_since: None, ..expected };
    assert_eq!(clear, none);
}

#[tokio::test]
async fn the_observer_calls_name_what_they_ask_about_and_return_what_the_daemon_answers() {
    // Setup
    let swarm = FakeSwarm::new(Limits::Clear);
    let service = swarm.client();

    // Execute
    let (marks, held, harnesses, models) = LocalSet::new()
        .run_until(async {
            (
                rpc_agent_activity(&service).await.expect("activity"),
                rpc_held_messages(&service, "acme/app").await.expect("held"),
                [
                    rpc_is_harness_in_cooldown(&service, "claude", 10).await.expect("claude"),
                    rpc_is_harness_in_cooldown(&service, "pi", 11).await.expect("pi"),
                ],
                [
                    rpc_is_model_in_cooldown(&service, "claude", "opus", 12).await.expect("opus"),
                    rpc_is_model_in_cooldown(&service, "claude", "haiku", 13).await.expect("haiku"),
                ],
            )
        })
        .await;

    // Assert
    assert_eq!(marks, [activity_mark()]);
    assert_eq!(held, [(held_message(), 60)]);
    assert_eq!(harnesses, [true, false]);
    assert_eq!(models, [true, false]);
    assert_eq!(
        *swarm.asked.borrow(),
        [
            "held_messages acme/app",
            "harness claude at 10",
            "harness pi at 11",
            "model claude opus at 12",
            "model claude haiku at 13",
        ]
    );
}

#[tokio::test]
async fn recent_and_live_log_records_are_decoded() {
    // Setup
    let swarm = FakeSwarm::new(Limits::Clear);
    let service = swarm.client();
    let delivered: StdRc<RefCell<Vec<LogRecord>>> = StdRc::default();

    // Execute
    let recent = LocalSet::new()
        .run_until(async {
            let recent = rpc_recent_logs(&service, 7, 25).await.expect("recent");
            let sink = capnp_rpc::new_client(RecordingSink(StdRc::clone(&delivered)));
            rpc_subscribe_logs(&service, 9, sink).await.expect("subscribe");
            recent
        })
        .await;

    // Assert
    assert_eq!(recent, [log_record(8), log_record(9)]);
    assert_eq!(*delivered.borrow(), [log_record(10)]);
    assert_eq!(*swarm.asked.borrow(), ["recent after 7 limit 25", "subscribe after 9"]);
}

#[tokio::test]
async fn the_daemon_control_calls_reach_the_daemon() {
    // Setup
    let swarm = FakeSwarm::new(Limits::Clear);
    let service = swarm.client();

    // Execute
    let state = LocalSet::new()
        .run_until(async {
            rpc_set_polling_state(&service, DaemonPollingState::Polling, 5).await.expect("poll");
            rpc_set_polling_state(&service, DaemonPollingState::Paused, 6).await.expect("pause");
            rpc_resume_agent(&service, "ldthmrgp").await.expect("resume");
            rpc_request_shutdown(&service).await.expect("shutdown");
            rpc_polling_state(&service).await.expect("state")
        })
        .await;

    // Assert
    assert_eq!(state, DaemonPollingState::Paused);
    assert_eq!(
        *swarm.asked.borrow(),
        [
            "set_polling_state Polling at 5",
            "set_polling_state Paused at 6",
            "resume_agent ldthmrgp",
            "request_shutdown"
        ]
    );
}

#[tokio::test]
async fn ending_a_cooldown_answers_whether_the_daemon_ended_one() {
    // Setup
    let swarm = FakeSwarm::new(Limits::Clear);
    let service = swarm.client();

    // Execute
    let ended = LocalSet::new()
        .run_until(async {
            [
                rpc_end_cooldown(&service, "claude").await.expect("claude"),
                rpc_end_cooldown(&service, "pi").await.expect("pi"),
            ]
        })
        .await;

    // Assert
    assert_eq!(ended, [true, false]);
    assert_eq!(*swarm.asked.borrow(), ["end_cooldown claude", "end_cooldown pi"]);
}

#[tokio::test]
async fn an_undoable_change_of_the_polling_state_answers_its_id_only_when_the_state_changed() {
    // Setup
    let swarm = FakeSwarm::new(Limits::Clear);
    let service = swarm.client();

    // Execute
    let ids = LocalSet::new()
        .run_until(async {
            let stopped = rpc_change_polling(&service, DaemonPollingState::Stopped).await.expect("stop");
            let paused = rpc_change_polling(&service, DaemonPollingState::Paused).await.expect("pause");
            rpc_undo_polling(&service, 4).await.expect("undo");
            [stopped, paused]
        })
        .await;

    // Assert
    assert_eq!(ids, [Some(4), None]);
    assert_eq!(*swarm.asked.borrow(), ["change_polling Stopped", "change_polling Paused", "undo_polling 4"]);
}

#[tokio::test]
async fn the_state_in_force_reads_with_the_change_to_undo_or_none() {
    // Setup
    let services = [Limits::Reached, Limits::Clear].map(|limits| FakeSwarm::new(limits).client());

    // Execute
    let undos = LocalSet::new()
        .run_until(async {
            let found = rpc_polling_undo(&services[0]).await.expect("found");
            (found, rpc_polling_undo(&services[1]).await.expect("none"))
        })
        .await;

    // Assert
    let stopped = DaemonPollingState::Stopped;
    assert_eq!(undos, ((stopped, Some(polling_undo())), (stopped, None)));
}

#[tokio::test]
async fn the_mailbox_calls_send_the_item_and_its_closure() {
    // Setup
    let swarm = FakeSwarm::new(Limits::Clear);
    let service = swarm.client();
    let item = RpcMailboxItemRequest {
        agent_name: "herald".to_owned(),
        source: "operator".to_owned(),
        dedupe_key: "key-1".to_owned(),
        priority: MailboxPriority::Passive,
        peer_id: Some("noisy".to_owned()),
        peer_role: Some(PeerRole::Servitor),
        thread_id: Some("thr-1".to_owned()),
        reply_channel: Some("board".to_owned()),
        title: "Title".to_owned(),
        body: "Body".to_owned(),
        payload_json: "{}".to_owned(),
        arrived_at: 30,
    };

    // Execute
    let enqueued = LocalSet::new()
        .run_until(async {
            let enqueued = rpc_enqueue_mailbox_item(&service, &item).await.expect("enqueue");
            rpc_close_mailbox_item(&service, "herald", "item-1", ItemClosure::Answered, "done").await.expect("answer");
            rpc_close_mailbox_item(&service, "herald", "item-2", ItemClosure::Dismissed, "stale")
                .await
                .expect("dismiss");
            enqueued
        })
        .await;

    // Assert
    assert_eq!(enqueued, (RpcEnqueueOutcome::Deduplicated, "item-1".to_owned()));
    assert_eq!(
        *swarm.asked.borrow(),
        [
            format!("enqueue {item:?}"),
            "close herald item-1 Answered done".to_owned(),
            "close herald item-2 Dismissed stale".to_owned(),
        ]
    );
}

#[tokio::test]
async fn the_archon_calls_name_the_agent_and_send_their_arguments() {
    // Setup
    let swarm = FakeSwarm::new(Limits::Clear);
    let service = swarm.client();

    // Execute
    let (archons, attach) = LocalSet::new()
        .run_until(async {
            let archons = rpc_list_archons(&service).await.expect("list");
            rpc_set_briefing(&service, "herald", "goal", "ship", Some(50)).await.expect("expiring");
            rpc_set_briefing(&service, "herald", "goal", "ship", None).await.expect("standing");
            rpc_clear_briefing(&service, "herald", "goal").await.expect("clear");
            rpc_set_mute(&service, "herald", "noisy", MuteAction::Mute, "spam").await.expect("mute");
            rpc_set_mute(&service, "herald", "noisy", MuteAction::Unmute, "fine").await.expect("unmute");
            rpc_trigger_wake(&service, "herald", "now").await.expect("wake");
            let attach = rpc_prepare_attach(&service, "herald").await.expect("prepare");
            rpc_complete_attach(&service, "herald").await.expect("complete");
            (archons, attach)
        })
        .await;

    // Assert
    assert_eq!(archons, [archon_summary()]);
    let expected = AttachPreparation {
        session_id: "session-1".to_owned(),
        harness: "claude".to_owned(),
        model: "opus".to_owned(),
    };
    assert_eq!(attach, expected);
    assert_eq!(
        *swarm.asked.borrow(),
        [
            "set_briefing herald goal ship Some(50)",
            "set_briefing herald goal ship None",
            "clear_briefing herald goal",
            "set_mute herald noisy true spam",
            "set_mute herald noisy false fine",
            "trigger_wake herald now",
            "prepare_attach herald",
            "complete_attach herald",
        ]
    );
}

#[tokio::test]
async fn the_alarm_calls_schedule_cancel_and_list() {
    // Setup
    let swarm = FakeSwarm::new(Limits::Clear);
    let service = swarm.client();

    // Execute
    let (scheduled, cancelled, listed) = LocalSet::new()
        .run_until(async {
            (
                rpc_schedule_alarm(&service, "herald", 700, "check CI").await.expect("schedule"),
                [
                    rpc_cancel_alarm(&service, "herald", "alarm-1").await.expect("pending"),
                    rpc_cancel_alarm(&service, "herald", "alarm-9").await.expect("unknown"),
                ],
                rpc_list_alarms(&service, "herald").await.expect("list"),
            )
        })
        .await;

    // Assert
    assert_eq!(scheduled, alarm("alarm-1"));
    assert_eq!(cancelled, [true, false]);
    assert_eq!(listed, [alarm("alarm-1"), alarm("alarm-2")]);
    assert_eq!(
        *swarm.asked.borrow(),
        [
            "schedule_alarm herald 700 check CI",
            "cancel_alarm herald alarm-1",
            "cancel_alarm herald alarm-9",
            "list_alarms herald",
        ]
    );
}

#[tokio::test]
async fn the_operators_archon_calls_send_their_arguments_and_answer_the_id_to_undo() {
    // Setup
    let swarm = FakeSwarm::new(Limits::Clear);
    let service = swarm.client();

    // Execute
    let (seen, woken, waits, ids) = LocalSet::new()
        .run_until(async {
            let seen = rpc_archon_activity(&service).await.expect("activity");
            let woken = rpc_wake_archon(&service, "herald").await.expect("wake");
            let waits = rpc_wake_archon(&service, "waiting").await.expect("wake again");
            let message = rpc_message_archon(&service, "herald", "Hello").await.expect("message");
            let dismissal = rpc_dismiss_mail(&service, "herald", "item-1").await.expect("dismiss");
            rpc_undo_archon_change(&service, 5).await.expect("undo");
            (seen, woken, waits, [message, dismissal])
        })
        .await;

    // Assert
    assert_eq!(seen, (vec![activity()], vec![change()]));
    assert_eq!((woken, waits, ids), (Some(4), None, [5, 6]));
    assert_eq!(
        *swarm.asked.borrow(),
        [
            "wake_archon herald",
            "wake_archon waiting",
            "message_archon herald Hello",
            "dismiss_mail herald item-1",
            "undo_archon_change 5"
        ]
    );
}

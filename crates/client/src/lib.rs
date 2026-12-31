#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! The client side of the daemon's `divining.sock`, `swarm.sock`, `factory.sock`, and `keys.sock`.
//!
//! This crate reaches no store and no server crate, so a program can call the daemon without linking SQLite. It
//! re-exports the types its functions name, so a caller needs no `divining` or `swarm` crate.

mod divining;
mod factory;
mod keys;
mod swarm;

pub use divining::{
    rpc_ack_events, rpc_answer_question, rpc_ask, rpc_get_spec, rpc_get_thread, rpc_hold, rpc_latest_spec,
    rpc_list_threads, rpc_post_thread, rpc_questions, rpc_ranked_feed, rpc_react_to_work, rpc_record_engagement,
    rpc_remove_reaction, rpc_remove_reminder, rpc_remove_work_reaction, rpc_reply, rpc_revise_spec, rpc_save_spec,
    rpc_search_threads, rpc_send_again, rpc_set_reaction, rpc_set_tags, rpc_submit_verdict, rpc_subscribe_since,
    rpc_undo, rpc_undo_work_reaction, rpc_waiting_answers,
};
pub use factory::{
    rpc_all_graph_snapshots, rpc_bring_back_removed, rpc_change_issue, rpc_change_pull_request,
    rpc_count_passing_pickup, rpc_graph_snapshot, rpc_issue_changes, rpc_issues_outside_queue, rpc_list_graph_projects,
    rpc_mention_names, rpc_merged_pull_requests, rpc_pickup_choices, rpc_pull_request_changes, rpc_query_metrics,
    rpc_send_issue_change_again, rpc_send_pull_request_change_again, rpc_start_issue, rpc_undo_issue_change,
    rpc_undo_pull_request_change, rpc_usage, rpc_work, rpc_work_for_operator, rpc_work_item,
};
pub use keys::{rpc_key_page, rpc_remove_key, rpc_save_key, rpc_skip_unlock, rpc_undo_key, rpc_unlock};
pub use swarm::{
    SwarmSnapshot, decode_log_record, rpc_agent_activity, rpc_archon_activity, rpc_cancel_alarm, rpc_change_polling,
    rpc_clear_briefing, rpc_close_mailbox_item, rpc_dismiss_mail, rpc_end_cooldown, rpc_enqueue_mailbox_item,
    rpc_held_messages, rpc_is_harness_in_cooldown, rpc_is_model_in_cooldown, rpc_list_alarms, rpc_list_archons,
    rpc_message_archon, rpc_open_terminal, rpc_polling_state, rpc_polling_undo, rpc_recent_logs, rpc_request_shutdown,
    rpc_resume_agent, rpc_schedule_alarm, rpc_set_briefing, rpc_set_mute, rpc_set_polling_state, rpc_subscribe_logs,
    rpc_swarm_snapshot, rpc_trigger_wake, rpc_undo_archon_change, rpc_undo_polling, rpc_wake_archon,
};

pub use egregore_contracts::graph::{
    EdgeCourse, GraphEdge, GraphHold, GraphNode, GraphProgress, GraphSnapshot, NodeMembership, NodePlacement,
};
pub use egregore_contracts::issue_control::{
    IssueActionKind, IssueChangeState, IssueOutsideQueue, IssueTriageGate, RecentIssueChange, SlotGate,
};
pub use egregore_contracts::keys::{
    KeyChange, KeyChangeKind, KeyLoss, KeyNeed, KeyPage, KeyRow, KeySource, KeyState, Password, PasswordManager,
    Unlocking,
};
pub use egregore_contracts::metrics::{MetricsAnswer, MetricsQuery, MetricsValue};
pub use egregore_contracts::pickup::PickupChoices;
pub use egregore_contracts::pull_request_control::{
    PullRequestAction, PullRequestChangeState, RecentPullRequestChange,
};
pub use egregore_contracts::usage::{AllowanceLimit, HarnessUsage, LimitWindow, RoleTokens};
pub use egregore_contracts::work::{
    Dismissal, LinesChanged, MentionKind, MentionName, MergedPullRequest, OperatorAsk, PullRequestHold, Step, WaitsOn,
    WorkAgent, WorkAnswer, WorkChange, WorkCondition, WorkForOperator, WorkIssue, WorkItem, WorkPullRequest,
    WorkQuestion, WorkReactionKind, WorkReactionUndo, WorkReactions, WorkSpec, WorkStepChange,
};
pub use egregore_contracts::{
    ActivityMark, AgentCounts, Cooldown, DaemonPollingState, Error, HeldMessage, LogBlock, LogRecord, LogTone,
    PollingUndo, PressureSpan, Result, SpecRuling, SpecVerdict, TerminalActivity, TerminalInfo, UsageLimit,
    divining_capnp, factory_capnp, keys_capnp, swarm_capnp,
};
pub use egregore_divining_domain::{
    Answer, Attachment, AttachmentId, AttachmentKind, AttachmentPayload, AttachmentVerdict, AuthorRole, BoardId,
    Cursor, EngagementKind, FileChange, HeldAction, HeldAnswer, HeldState, Message, MessageId, NewAttachment,
    NewEngagementEvent, NewQuestion, NewReply, NewSpec, NewThread, NewVerdict, ParentKind, ParentRef, Question,
    ReactionKind, ReactionTarget, RemindWhen, Reminder, RequestedFile, Seq, SpecRecord, ThreadDetail, ThreadEvent,
    ThreadEventBody, ThreadFilter, ThreadId, ThreadStatus, ThreadSummary, Urgency, VerdictKind,
};
pub use egregore_divining_rank::{FlagState, RankedThread};
pub use egregore_swarm_core::{
    AgentAlarm, AlarmStatus, ArchonActivity, ArchonChange, ArchonChangeKind, ArchonMail, ArchonState, ArchonSummary,
    ArchonWake, BatchOutcome, ItemClosure, MailboxPriority, MuteAction, PeerRole, RpcEnqueueOutcome,
    RpcMailboxItemRequest, TriggerKind,
};

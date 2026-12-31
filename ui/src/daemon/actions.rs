//! What mods have the daemon do. The reader thread sends each action once and never again: after a lost connection the
//! daemon may already have it. Changes of the board, changes of the daemon, the opening of an archon's terminal, metrics
//! queries, questions about a pickup filter, changes of issues, and the requests that can wait for a tracker or a forge
//! each have a queue and a socket of their own, so that Pause waits behind no slow one of the others.
use super::{
    Act, Failure,
    json::{
        self, archon_change_id, daemon_change_id, issue_change_id, pull_request_change_id, read_archon_change_id,
        read_daemon_change_id, read_issue_change_id, read_pull_request_change_id, read_work_reaction_id,
        work_reaction_id,
    },
    reader::Socket,
};
use crate::model::now_ms;
use capnp::capability::FromClientHook;
use egregore_client::{
    AttachmentId, DaemonPollingState, EngagementKind, HeldAction, IssueActionKind, IssueTriageGate, MessageId,
    MetricsQuery, NewEngagementEvent, PullRequestAction, ReactionKind, RemindWhen, Result, SlotGate, ThreadId,
    VerdictKind, WorkReactionKind, divining_capnp as dc, factory_capnp as fc, rpc_bring_back_removed, rpc_change_issue,
    rpc_change_polling, rpc_change_pull_request, rpc_count_passing_pickup, rpc_dismiss_mail, rpc_hold,
    rpc_issues_outside_queue, rpc_message_archon, rpc_open_terminal, rpc_pickup_choices, rpc_query_metrics,
    rpc_react_to_work, rpc_record_engagement, rpc_remove_reaction, rpc_remove_reminder, rpc_remove_work_reaction,
    rpc_send_again, rpc_send_issue_change_again, rpc_send_pull_request_change_again, rpc_start_issue, rpc_undo,
    rpc_undo_archon_change, rpc_undo_issue_change, rpc_undo_polling, rpc_undo_pull_request_change,
    rpc_undo_work_reaction, rpc_wake_archon, swarm_capnp as sc,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// One action, checked and ready to send.
pub(super) enum Action {
    Board(BoardAction),
    Daemon(DaemonAction),
    OpenTerminal(String),
    Metrics(MetricsQuery),
    Work(WorkRequest),
    Pickup(PickupQuestion),
}

/// What a mod asks of the factory about an issue or a held pull request.
pub(super) enum WorkRequest {
    Start(String, IssueTriageGate, SlotGate),
    Change(String, IssueActionKind),
    BringBackRemoved(String),
    Undo(u64),
    SendAgain(u64),
    FindOutsideQueue(String),
    ChangePullRequest(SeenWork, PullRequestAction),
    UndoPullRequest(u64),
    SendPullRequestAgain(u64),
}

/// The `options` argument of the `start` function.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StartOptions {
    skip: Vec<Skipped>,
}

/// What a start does not wait for.
#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Skipped {
    Triage,
    Slots,
}

pub(super) enum BoardAction {
    Hold(HeldAction),
    Undo(u64),
    SendAgain(u64),
    RemoveReaction(ThreadId, ReactionKind),
    RemoveReminder(ThreadId),
    ReactToWork(SeenWork, WorkReactionKind),
    UndoWorkReaction(u64),
    RemoveWorkReaction(String, WorkReactionKind),
    RecordEngagement(Vec<Engagement>),
}

/// The `work` argument of a function that takes an item of `workForOperator()` as the operator saw it. It can be the whole
/// item.
#[derive(Deserialize)]
pub(super) struct SeenWork {
    id: String,
    revision: String,
}

/// What the operator did with one thread.
pub(super) struct Engagement {
    thread: ThreadId,
    kind: EngagementKind,
}

pub(super) enum DaemonAction {
    Set(DaemonPollingState),
    Undo(u64),
    WakeArchon(String),
    MessageArchon(String, String),
    DismissMail(String, String),
    UndoArchonChange(u64),
}

/// What a mod asks the tracker of a project about its pickup filter.
pub(super) enum PickupQuestion {
    Choices {
        project: String,
    },
    /// `pickup` is the filter's table as JSON.
    CountPassing {
        project: String,
        pickup: String,
    },
}

/// One entry of the `events` argument of the `recordEngagement` function.
#[derive(Deserialize)]
struct EngagementArgument {
    thread: String,
    kind: String,
}

/// Where the answer to an action goes.
pub(super) type Answered = async_channel::Sender<std::result::Result<Value, String>>;
pub(super) type Queued<A> = (A, Answered);

/// The `answer` argument of the `answer` function.
#[derive(Deserialize)]
#[serde(tag = "verdict", rename_all = "lowercase")]
enum Answer {
    Approve { note: Option<String> },
    Refuse { note: Option<String> },
    Ack { note: Option<String> },
    Choice { choice: String, note: Option<String> },
    Revise { text: String, note: Option<String> },
}

impl TryFrom<Act> for Action {
    type Error = String;

    fn try_from(act: Act) -> std::result::Result<Self, String> {
        Ok(match act {
            Act::Reply { thread, body, parent } => Self::hold(HeldAction::Reply {
                thread_id: ThreadId::parse(&thread).map_err(reason_of)?,
                parent_message_id: parent.as_deref().map(MessageId::parse).transpose().map_err(reason_of)?,
                body,
            }),
            Act::Answer { attachment, answer } => Self::hold(verdict(&attachment, answer)?),
            Act::React { target, reaction } => Self::hold(HeldAction::Reaction {
                target: serde_json::from_value(target)
                    .map_err(|error| format!("target: give one of `thread` and `message` ({error})"))?,
                reaction: ReactionKind::parse(&reaction).map_err(reason_of)?,
            }),
            Act::RemoveReaction { thread, reaction } => Self::Board(BoardAction::RemoveReaction(
                ThreadId::parse(&thread).map_err(reason_of)?,
                ReactionKind::parse(&reaction).map_err(reason_of)?,
            )),
            Act::Remind { thread, when } => Self::hold(HeldAction::Reminder {
                thread_id: ThreadId::parse(&thread).map_err(reason_of)?,
                when: RemindWhen::parse(&when).map_err(reason_of)?,
            }),
            Act::RemoveReminder { thread } => {
                Self::Board(BoardAction::RemoveReminder(ThreadId::parse(&thread).map_err(reason_of)?))
            }
            Act::RecordEngagement { events } => Self::Board(BoardAction::RecordEngagement(engagements(events)?)),
            Act::ReactToWork { work, reaction } => {
                Self::Board(BoardAction::ReactToWork(seen_work(work)?, work_reaction(&reaction)?))
            }
            Act::RemoveWorkReaction { work, reaction } => {
                Self::Board(BoardAction::RemoveWorkReaction(work, work_reaction(&reaction)?))
            }
            Act::Undo { id } => {
                if let Some(change) = read_daemon_change_id(&id) {
                    Self::Daemon(DaemonAction::Undo(change))
                } else if let Some(change) = read_archon_change_id(&id) {
                    Self::Daemon(DaemonAction::UndoArchonChange(change))
                } else if let Some(reaction) = read_work_reaction_id(&id) {
                    Self::Board(BoardAction::UndoWorkReaction(reaction))
                } else if let Some(change) = read_issue_change_id(&id) {
                    Self::Work(WorkRequest::Undo(change))
                } else if let Some(change) = read_pull_request_change_id(&id) {
                    Self::Work(WorkRequest::UndoPullRequest(change))
                } else {
                    Self::Board(BoardAction::Undo(held_id(&id)?))
                }
            }
            Act::SendAgain { id } => {
                if let Some(change) = read_issue_change_id(&id) {
                    Self::Work(WorkRequest::SendAgain(change))
                } else if let Some(change) = read_pull_request_change_id(&id) {
                    Self::Work(WorkRequest::SendPullRequestAgain(change))
                } else {
                    Self::Board(BoardAction::SendAgain(held_id(&id)?))
                }
            }
            Act::SetDaemon { state } => Self::Daemon(DaemonAction::Set(daemon_state(&state)?)),
            Act::WakeArchon { name } => Self::Daemon(DaemonAction::WakeArchon(name)),
            Act::OpenArchonTerminal { name } => Self::OpenTerminal(name),
            Act::MessageArchon { name, text } => Self::Daemon(DaemonAction::MessageArchon(name, text)),
            Act::DismissMail { name, item } => Self::Daemon(DaemonAction::DismissMail(name, item)),
            Act::QueryMetrics { sql, since, project } => Self::Metrics(MetricsQuery { sql, since, project }),
            Act::StartIssue { id, options } => Self::Work(start(id, options)?),
            Act::ChangeIssue { id, action } => Self::Work(WorkRequest::Change(id, action)),
            Act::ChangePullRequest { work, action } => {
                Self::Work(WorkRequest::ChangePullRequest(seen_work(work)?, action))
            }
            Act::BringBackRemoved { project } => Self::Work(WorkRequest::BringBackRemoved(project)),
            Act::IssuesOutsideQueue { query } => Self::Work(WorkRequest::FindOutsideQueue(query)),
            Act::PickupChoices { project } => Self::Pickup(PickupQuestion::Choices { project }),
            Act::CountPassingPickup { project, pickup } => {
                Self::Pickup(PickupQuestion::CountPassing { project, pickup: pickup.to_string() })
            }
        })
    }
}

impl Action {
    fn hold(action: HeldAction) -> Self {
        Self::Board(BoardAction::Hold(action))
    }
}

/// Returns the start of the issue `id`. `options` is null when the mod gave none.
fn start(id: String, options: Value) -> std::result::Result<WorkRequest, String> {
    let options: Option<StartOptions> = serde_json::from_value(options).map_err(|error| format!("options: {error}"))?;
    let StartOptions { skip } = options.unwrap_or_default();
    let triage = if skip.contains(&Skipped::Triage) { IssueTriageGate::Skipped } else { IssueTriageGate::Respected };
    let slots = if skip.contains(&Skipped::Slots) { SlotGate::Skipped } else { SlotGate::Respected };
    Ok(WorkRequest::Start(id, triage, slots))
}

fn daemon_state(state: &str) -> std::result::Result<DaemonPollingState, String> {
    match state {
        "polling" => Ok(DaemonPollingState::Polling),
        "paused" => Ok(DaemonPollingState::Paused),
        "stopped" => Ok(DaemonPollingState::Stopped),
        _ => Err(format!("state: give `polling`, `paused`, or `stopped`, not `{state}`")),
    }
}

fn verdict(attachment: &str, answer: Value) -> std::result::Result<HeldAction, String> {
    let attachment_id = AttachmentId::parse(attachment).map_err(reason_of)?;
    let answer = serde_json::from_value(answer).map_err(|error| format!("answer: {error}"))?;
    let (verdict, choice, note) = match answer {
        Answer::Approve { note } => (VerdictKind::Approve, None, note),
        Answer::Refuse { note } => (VerdictKind::Refuse, None, note),
        Answer::Ack { note } => (VerdictKind::Ack, None, note),
        Answer::Choice { choice, note } => (VerdictKind::Choice, Some(choice), note),
        Answer::Revise { text, note } => {
            return Ok(HeldAction::Revision { attachment_id, body: text, note: note.unwrap_or_else(String::new) });
        }
    };
    Ok(HeldAction::Verdict { attachment_id, verdict, choice, note: note.unwrap_or_else(String::new) })
}

fn engagements(events: Value) -> std::result::Result<Vec<Engagement>, String> {
    let events: Vec<EngagementArgument> = serde_json::from_value(events).map_err(|error| format!("events: {error}"))?;
    events
        .iter()
        .map(|event| {
            Ok(Engagement {
                thread: ThreadId::parse(&event.thread).map_err(reason_of)?,
                kind: EngagementKind::parse(&event.kind).map_err(reason_of)?,
            })
        })
        .collect()
}

fn seen_work(work: Value) -> std::result::Result<SeenWork, String> {
    serde_json::from_value(work).map_err(|error| format!("work: {error}"))
}

fn work_reaction(reaction: &str) -> std::result::Result<WorkReactionKind, String> {
    WorkReactionKind::parse(reaction).ok_or_else(|| format!("reaction: give `pin` or `dismiss`, not `{reaction}`"))
}

fn held_id(id: &str) -> std::result::Result<u64, String> {
    id.parse().map_err(|_| format!("`{id}` is not the id of a held answer"))
}

impl BoardAction {
    /// Returns whether the action changes the reactions that `workForOperator()` gives, which the factory serves.
    pub(super) fn reacts_to_work(&self) -> bool {
        matches!(self, Self::ReactToWork(..) | Self::UndoWorkReaction(_) | Self::RemoveWorkReaction(..))
    }
}

impl WorkRequest {
    /// Returns whether the daemon may ask the tracker or the forge before it answers, as it does for an issue outside the
    /// queue and for the login that approves.
    pub(super) fn may_ask_tracker(&self) -> bool {
        matches!(
            self,
            Self::Start(..)
                | Self::Change(_, IssueActionKind::AddToQueue)
                | Self::ChangePullRequest(..)
                | Self::SendPullRequestAgain(_)
        )
    }

    /// Returns whether the request changes what the factory's functions give.
    pub(super) fn changes_work(&self) -> bool {
        !matches!(self, Self::FindOutsideQueue(_))
    }
}

/// Sends each queued action in turn, answers it, and passes it to `performed`, which tells the readers of what the action
/// changed to read again.
pub(super) async fn perform_actions<A, C: FromClientHook + Clone>(
    mut socket: Socket<C>,
    perform: impl AsyncFn(&C, &A) -> Result<Value>,
    mut queued: mpsc::UnboundedReceiver<Queued<A>>,
    performed: impl Fn(&A),
) {
    while let Some((action, answer)) = queued.recv().await {
        let done = socket.call(async |client| perform(&client, &action).await).await.map_err(rejection);
        // The copy that asked may be gone, which closes the channel. The daemon has the action either way.
        drop(answer.try_send(done));
        performed(&action);
    }
}

/// Returns what the action's function resolves with.
pub(super) async fn change_board(client: &dc::divining_service::Client, action: &BoardAction) -> Result<Value> {
    match action {
        BoardAction::Hold(held) => rpc_hold(client, held).await.map(with_id),
        BoardAction::Undo(id) => rpc_undo(client, *id).await.map(|()| Value::Null),
        BoardAction::SendAgain(id) => rpc_send_again(client, *id).await.map(|()| with_id(*id)),
        BoardAction::RemoveReaction(thread, reaction) => {
            rpc_remove_reaction(client, thread, *reaction).await.map(|()| Value::Null)
        }
        BoardAction::RemoveReminder(thread) => rpc_remove_reminder(client, thread).await.map(|()| Value::Null),
        BoardAction::ReactToWork(work, reaction) => {
            let id = rpc_react_to_work(client, &work.id, &work.revision, *reaction).await?;
            Ok(json!({ "id": work_reaction_id(id) }))
        }
        BoardAction::UndoWorkReaction(id) => rpc_undo_work_reaction(client, *id).await.map(|()| Value::Null),
        BoardAction::RemoveWorkReaction(work, reaction) => {
            rpc_remove_work_reaction(client, work, *reaction).await.map(|()| Value::Null)
        }
        BoardAction::RecordEngagement(engagements) => {
            record_engagement(client, engagements).await.map(|()| Value::Null)
        }
    }
}

/// Records each engagement at the current time. The daemon knows the board of its thread.
async fn record_engagement(client: &dc::divining_service::Client, engagements: &[Engagement]) -> Result<()> {
    let created_at = now_ms() / 1000;
    let events: Vec<_> = engagements
        .iter()
        .map(|Engagement { thread, kind }| NewEngagementEvent {
            kind: *kind,
            thread_id: Some(thread.clone()),
            board_id: None,
            dwell_ms: 0,
            metadata_json: "{}".to_owned(),
            created_at,
        })
        .collect();
    rpc_record_engagement(client, &events).await.map(drop)
}

/// Returns what the action's function resolves with.
pub(super) async fn change_daemon(client: &sc::swarm_service::Client, action: &DaemonAction) -> Result<Value> {
    match action {
        DaemonAction::Set(state) => {
            let id = rpc_change_polling(client, *state).await?;
            Ok(json!({ "id": id.map(daemon_change_id) }))
        }
        DaemonAction::Undo(id) => rpc_undo_polling(client, *id).await.map(|()| Value::Null),
        DaemonAction::WakeArchon(name) => Ok(json!(rpc_wake_archon(client, name).await?.map(archon_change_id))),
        DaemonAction::MessageArchon(name, text) => {
            Ok(json!(archon_change_id(rpc_message_archon(client, name, text).await?)))
        }
        DaemonAction::DismissMail(name, item) => {
            Ok(json!(archon_change_id(rpc_dismiss_mail(client, name, item).await?)))
        }
        DaemonAction::UndoArchonChange(id) => rpc_undo_archon_change(client, *id).await.map(|()| Value::Null),
    }
}

/// Returns what `openArchonTerminal` resolves with.
pub(super) async fn open_terminal(client: &sc::swarm_service::Client, archon: &String) -> Result<Value> {
    rpc_open_terminal(client, archon).await.map(Value::String)
}

/// Returns what `queryMetrics` resolves with.
pub(super) async fn query_metrics(client: &fc::factory_service::Client, query: &MetricsQuery) -> Result<Value> {
    rpc_query_metrics(client, query).await.map(json::metrics_answer)
}

/// Returns what the action's function resolves with.
pub(super) async fn change_work(client: &fc::factory_service::Client, request: &WorkRequest) -> Result<Value> {
    match request {
        WorkRequest::Start(id, triage, slots) => {
            rpc_start_issue(client, id, *triage, *slots).await.map(|change| json!(issue_change_id(change)))
        }
        WorkRequest::Change(id, action) => {
            rpc_change_issue(client, id, *action).await.map(|change| json!(issue_change_id(change)))
        }
        WorkRequest::BringBackRemoved(project) => {
            let changes = rpc_bring_back_removed(client, project).await?;
            Ok(changes.into_iter().map(issue_change_id).collect())
        }
        WorkRequest::Undo(change) => rpc_undo_issue_change(client, *change).await.map(|()| Value::Null),
        WorkRequest::SendAgain(change) => {
            rpc_send_issue_change_again(client, *change).await.map(|()| json!({ "id": issue_change_id(*change) }))
        }
        WorkRequest::FindOutsideQueue(query) => {
            rpc_issues_outside_queue(client, query).await.map(|issues| json::issues_outside_queue(&issues))
        }
        WorkRequest::ChangePullRequest(work, action) => {
            let change = rpc_change_pull_request(client, &work.id, &work.revision, *action).await?;
            Ok(json!(pull_request_change_id(change)))
        }
        WorkRequest::UndoPullRequest(change) => {
            rpc_undo_pull_request_change(client, *change).await.map(|()| Value::Null)
        }
        WorkRequest::SendPullRequestAgain(change) => {
            rpc_send_pull_request_change_again(client, *change).await?;
            Ok(json!({ "id": pull_request_change_id(*change) }))
        }
    }
}

/// Returns what `pickupChoices` or `countPassingPickup` resolves with.
pub(super) async fn ask_about_pickup(client: &fc::factory_service::Client, question: &PickupQuestion) -> Result<Value> {
    match question {
        PickupQuestion::Choices { project } => rpc_pickup_choices(client, project).await.map(json::pickup_choices),
        PickupQuestion::CountPassing { project, pickup } => {
            rpc_count_passing_pickup(client, project, pickup).await.map(Value::from)
        }
    }
}

fn with_id(id: u64) -> Value {
    json!({ "id": id.to_string() })
}

/// Returns why the daemon did not do what it was asked, in words for the operator.
pub(crate) fn rejection(failure: Failure) -> String {
    match failure {
        Failure::Refused(error) => reason(&error),
        Failure::Unanswered(error) => error,
    }
}

fn reason_of(error: egregore_client::Error) -> String {
    reason(&error.to_string())
}

fn reason(error: &str) -> String {
    egregore_contracts::Error::validation_reason(error).to_owned()
}

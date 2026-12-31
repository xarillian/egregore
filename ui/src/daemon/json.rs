//! The daemon's answers in the shapes `egregore.d.ts` declares. Times become milliseconds since the epoch.
use egregore_client::{
    AgentCounts, AllowanceLimit, ArchonActivity, ArchonChange, ArchonChangeKind, ArchonMail, ArchonWake, Attachment,
    AttachmentPayload, AttachmentVerdict, Cooldown, DaemonPollingState, Dismissal, EdgeCourse, GraphHold, GraphNode,
    GraphProgress, GraphSnapshot, HarnessUsage, HeldAnswer, HeldState, IssueActionKind, IssueChangeState,
    IssueOutsideQueue, LinesChanged, MentionName, MergedPullRequest, Message, MetricsAnswer, MetricsValue,
    NodeMembership, NodePlacement, OperatorAsk, ParentRef, PeerRole, PickupChoices, PollingUndo, PullRequestAction,
    PullRequestChangeState, PullRequestHold, RankedThread, RecentIssueChange, RecentPullRequestChange, RequestedFile,
    Result, RoleTokens, Step, ThreadDetail, ThreadSummary, WaitsOn, WorkAgent, WorkChange, WorkCondition,
    WorkForOperator, WorkIssue, WorkItem, WorkQuestion, WorkReactionUndo, WorkSpec, WorkStepChange,
};
use serde_json::{Value, json};
use std::collections::HashMap;

/// Returns what `daemon()` gives beside `running` and `error`. `undo_until` is already in milliseconds.
pub(super) fn daemon_state(state: DaemonPollingState, agents: &AgentCounts, undo: Option<&PollingUndo>) -> Value {
    json!({
        "polling": polling(state),
        "stopping": agents.stopping,
        "stopped": agents.stopped,
        "change": undo.map(daemon_change),
    })
}

fn daemon_change(undo: &PollingUndo) -> Value {
    json!({
        "id": daemon_change_id(undo.id),
        "from": polling(undo.from),
        "to": polling(undo.to),
        "undo_until": undo.undo_until_ms,
        "undo_ms": undo.undo_ms,
    })
}

const DAEMON_CHANGE: &str = "daemon-";

/// Returns the id by which mods undo the change `id` of the daemon. It never equals the id of a held answer.
pub(super) fn daemon_change_id(id: u64) -> String {
    format!("{DAEMON_CHANGE}{id}")
}

/// Returns the number in an id from [`daemon_change_id`], or `None` for any other id.
pub(super) fn read_daemon_change_id(id: &str) -> Option<u64> {
    id.strip_prefix(DAEMON_CHANGE)?.parse().ok()
}

/// Returns what `archons()` gives beside `running` and `error`.
pub(super) fn archons(archons: &[ArchonActivity], changes: &[ArchonChange]) -> Value {
    json!({
        "archons": archons.iter().map(archon).collect::<Vec<_>>(),
        "changes": changes.iter().map(archon_change).collect::<Vec<_>>(),
    })
}

fn archon(archon: &ArchonActivity) -> Value {
    json!({
        "name": archon.name,
        "state": archon.state.as_str(),
        "next_wake_at": archon.next_wake_at.map(millis),
        "mail": archon.mail.iter().map(archon_mail).collect::<Vec<_>>(),
        "wakes": archon.wakes.iter().map(archon_wake).collect::<Vec<_>>(),
    })
}

fn archon_mail(item: &ArchonMail) -> Value {
    json!({
        "id": item.id,
        "title": item.title,
        "body": item.body,
        "from_role": item.from_role.map(PeerRole::as_str),
        "from": item.from_id,
        "source": item.source,
        "arrived_at": millis(item.arrived_at),
    })
}

fn archon_wake(wake: &ArchonWake) -> Value {
    json!({
        "fired_at": millis(wake.fired_at),
        "trigger": wake.trigger.as_str(),
        "outcome": wake.outcome.as_str(),
        "tokens": wake.tokens,
    })
}

fn archon_change(change: &ArchonChange) -> Value {
    let kind = match change.kind {
        ArchonChangeKind::Wake => "wake",
        ArchonChangeKind::Message => "message",
        ArchonChangeKind::Dismiss => "dismiss",
    };
    json!({
        "id": archon_change_id(change.id),
        "kind": kind,
        "archon": change.agent,
        "undo_until": change.undo_until_ms,
        "undo_ms": change.undo_ms,
    })
}

const ARCHON_CHANGE: &str = "archon-";

/// Returns the id by which mods undo the change `id` of an archon. No held answer or change of the daemon has it.
pub(super) fn archon_change_id(id: u64) -> String {
    format!("{ARCHON_CHANGE}{id}")
}

/// Returns the number in an id from [`archon_change_id`], or `None` for any other id.
pub(super) fn read_archon_change_id(id: &str) -> Option<u64> {
    id.strip_prefix(ARCHON_CHANGE)?.parse().ok()
}

const WORK_REACTION: &str = "work-";

/// Returns the id by which mods undo the reaction `id` to work. It never equals the id of a held answer.
pub(super) fn work_reaction_id(id: u64) -> String {
    format!("{WORK_REACTION}{id}")
}

/// Returns the number in an id from [`work_reaction_id`], or `None` for any other id.
pub(super) fn read_work_reaction_id(id: &str) -> Option<u64> {
    id.strip_prefix(WORK_REACTION)?.parse().ok()
}

const ISSUE_CHANGE: &str = "issue-";

/// Returns the id by which mods undo the change `id` of an issue. No other change or held answer has it.
pub(super) fn issue_change_id(id: u64) -> String {
    format!("{ISSUE_CHANGE}{id}")
}

/// Returns the number in an id from [`issue_change_id`], or `None` for any other id.
pub(super) fn read_issue_change_id(id: &str) -> Option<u64> {
    id.strip_prefix(ISSUE_CHANGE)?.parse().ok()
}

const PULL_REQUEST_CHANGE: &str = "pull-request-";

/// Returns the id by which mods undo the change `id` of a held pull request. No other change or held answer has it.
pub(super) fn pull_request_change_id(id: u64) -> String {
    format!("{PULL_REQUEST_CHANGE}{id}")
}

/// Returns the number in an id from [`pull_request_change_id`], or `None` for any other id.
pub(super) fn read_pull_request_change_id(id: &str) -> Option<u64> {
    id.strip_prefix(PULL_REQUEST_CHANGE)?.parse().ok()
}

/// Returns the changes in the daemon's order. `undo_until` is already in milliseconds.
pub(super) fn pull_request_changes(changes: &[RecentPullRequestChange]) -> Value {
    changes.iter().map(pull_request_change).collect()
}

fn pull_request_change(change: &RecentPullRequestChange) -> Value {
    let (state, reason) = match &change.state {
        PullRequestChangeState::Waiting => ("waiting", None),
        PullRequestChangeState::Applying => ("applying", None),
        PullRequestChangeState::Applied => ("applied", None),
        PullRequestChangeState::NotApplied { reason } => ("not_applied", Some(reason)),
    };
    json!({
        "id": pull_request_change_id(change.id),
        "work": change.work,
        "project": change.project,
        "pull_request": change.pull_request,
        "issue": change.issue,
        "action": pull_request_function(change.action),
        "state": state,
        "reason": reason,
        "undo_until": change.undo_until_ms,
        "undo_ms": change.undo_ms,
    })
}

/// Returns the function by which mods take the action.
fn pull_request_function(action: PullRequestAction) -> &'static str {
    match action {
        PullRequestAction::Approve => "approvePullRequest",
        PullRequestAction::SendBack => "sendBackPullRequest",
    }
}

/// Returns the changes in the daemon's order. `undo_until` is already in milliseconds.
pub(super) fn issue_changes(changes: &[RecentIssueChange]) -> Value {
    changes.iter().map(issue_change).collect()
}

fn issue_change(change: &RecentIssueChange) -> Value {
    let state = match change.state {
        IssueChangeState::Waiting => "waiting",
        IssueChangeState::Applied => "applied",
        IssueChangeState::NotApplied => "not_applied",
    };
    json!({
        "id": issue_change_id(change.id),
        "work": change.work,
        "project": change.project,
        "issue": change.issue,
        "action": issue_function(change.action),
        "state": state,
        "undo_until": change.undo_until_ms,
        "undo_ms": change.undo_ms,
    })
}

/// Returns the function by which mods take the action.
fn issue_function(action: IssueActionKind) -> &'static str {
    match action {
        IssueActionKind::Start => "start",
        IssueActionKind::Pause => "pause",
        IssueActionKind::Resume => "resume",
        IssueActionKind::Hold => "hold",
        IssueActionKind::Release => "release",
        IssueActionKind::AddToQueue => "addToQueue",
        IssueActionKind::RemoveFromQueue => "removeFromQueue",
        IssueActionKind::BringBack => "bringBackRemoved",
    }
}

/// Returns what `issuesOutsideQueue` resolves with.
pub(super) fn issues_outside_queue(issues: &[IssueOutsideQueue]) -> Value {
    let outside = |issue: &IssueOutsideQueue| {
        json!({
            "id": issue.id,
            "project": issue.project,
            "issue": issue.issue,
            "title": issue.title,
            "is_removed": issue.is_removed,
        })
    };
    issues.iter().map(outside).collect()
}

fn polling(state: DaemonPollingState) -> Value {
    match state {
        DaemonPollingState::Polling => json!("polling"),
        DaemonPollingState::Paused => json!("paused"),
        DaemonPollingState::Stopped => json!("stopped"),
    }
}

/// Returns the feed in its ranked order. It leaves out each score and its reasons: both change with the clock, so every
/// read would differ from the one before.
pub(super) fn inbox(feed: &[RankedThread]) -> Value {
    feed.iter()
        .map(|ranked| {
            let mut thread = summary(&ranked.summary);
            thread["replies"] = json!(ranked.summary.reply_count);
            thread["read_at"] = json!(ranked.read_at.map(millis));
            thread["pinned"] = json!(ranked.pinned.is_present());
            thread["dismissed_at"] = json!(ranked.dismissed_at.map(millis));
            thread["reminder"] =
                ranked.reminder.map_or(Value::Null, |reminder| json!({ "due_at": reminder.due_at.map(millis) }));
            thread
        })
        .collect()
}

/// Returns one thread, taking the text of each spec draft from `specs` by spec id.
///
/// # Errors
///
/// Returns an error if a stored attachment does not decode.
pub(super) fn thread(detail: &ThreadDetail, specs: &HashMap<String, String>) -> Result<Value> {
    let mut thread = summary(&detail.summary);
    thread["messages"] = detail.messages.iter().map(message).collect();
    thread["attachments"] =
        detail.attachments.iter().map(|attached| attachment(attached, specs)).collect::<Result<Value>>()?;
    Ok(thread)
}

/// Returns what the daemon holds, in the order it gave. `undo_until` is already in milliseconds.
pub(super) fn waiting_answers(held: &[HeldAnswer]) -> Value {
    held.iter().map(waiting_answer).collect()
}

fn waiting_answer(held: &HeldAnswer) -> Value {
    json!({
        "id": held.id.to_string(),
        "thread": held.thread_id.as_str(),
        "title": held.thread_title,
        "attachment": held.action.attachment_id().map(|id| id.as_str()),
        "action": held.action.name(),
        "choice": held.action.choice(),
        "text": held.action.text(),
        "state": held.state.as_str(),
        "reason": (held.state == HeldState::NotApplied).then_some(&held.reason),
        "undo_until": held.undo_until_ms,
        "undo_ms": held.undo_ms,
    })
}

fn summary(thread: &ThreadSummary) -> Value {
    json!({
        "id": thread.id.as_str(),
        "board": thread.board_id.as_str(),
        "author": thread.author_id,
        "author_role": thread.author_role.as_str(),
        "title": thread.title,
        "body": thread.body,
        "status": thread.status.as_str(),
        "urgency": thread.urgency.as_str(),
        "parent_ref": thread.parent_ref.as_ref().map(|parent| &parent.name),
        "parent_kind": thread.parent_ref.as_ref().and_then(ParentRef::kind_name),
        "tags": thread.tags,
        "created_at": millis(thread.created_at),
        "updated_at": millis(thread.updated_at),
        "last_activity_at": millis(thread.last_activity_at),
        "unresolved_attachments": thread.unresolved_attachments,
    })
}

fn message(message: &Message) -> Value {
    json!({
        "id": message.id.as_str(),
        "parent": message.parent_message_id.as_ref().map(|id| id.as_str()),
        "author": message.author_id,
        "author_role": message.author_role.as_str(),
        "body": message.body,
        "created_at": millis(message.created_at),
    })
}

fn attachment(attachment: &Attachment, specs: &HashMap<String, String>) -> Result<Value> {
    let mut value = match attachment.decode_payload()? {
        AttachmentPayload::FileRequest { files, .. } => json!({ "files": files.iter().map(file).collect::<Value>() }),
        AttachmentPayload::SpecDraft { repo, issue, spec_id, revision, .. } => {
            json!({ "repo": repo, "issue": issue, "revision": revision, "text": specs.get(&spec_id) })
        }
        AttachmentPayload::Poll { question, why_now, options, recommendation } => {
            json!({ "question": question, "why_now": why_now, "options": options, "recommendation": recommendation })
        }
        AttachmentPayload::Note { text, context } => json!({ "text": text, "context": context }),
    };
    value["id"] = json!(attachment.id.as_str());
    value["message"] = json!(attachment.message_id.as_ref().map(|id| id.as_str()));
    value["kind"] = json!(attachment.kind.as_str());
    value["verdict"] = attachment.verdict.as_ref().map_or(Value::Null, verdict);
    Ok(value)
}

fn file(file: &RequestedFile) -> Value {
    let diff = file.change.as_ref().map(|change| change.diff());
    json!({ "path": file.path, "reason": file.reason, "diff": diff })
}

fn verdict(verdict: &AttachmentVerdict) -> Value {
    json!({
        "by": verdict.actor_id,
        "by_role": verdict.actor_role.as_str(),
        "verdict": verdict.verdict.as_str(),
        "choice": verdict.choice,
        "note": verdict.note,
        "at": millis(verdict.resolved_at),
    })
}

/// Returns the issues in the daemon's order. No value depends on the clock, or every read would differ from the one
/// before.
pub(super) fn work(issues: &[WorkIssue]) -> Value {
    issues.iter().map(work_issue).collect()
}

/// Returns an issue's fields with the rest of its item beside them.
pub(super) fn work_item(item: &WorkItem) -> Value {
    let mut value = work_issue(&item.issue);
    value["pull_request"] = item
        .pull_request
        .as_ref()
        .map_or(Value::Null, |pull_request| json!({ "number": pull_request.number, "url": pull_request.url }));
    value["agents"] = item.agents.iter().map(work_agent).collect();
    value["spec"] = item.spec.as_ref().map_or(Value::Null, work_spec);
    value["questions"] = item.questions.iter().map(work_question).collect();
    value["history"] = item.history.iter().map(work_change).collect();
    value["steps"] = item.steps.iter().map(work_step_change).collect();
    value
}

fn work_issue(issue: &WorkIssue) -> Value {
    json!({
        "id": issue.id,
        "project": issue.project,
        "issue": issue.issue,
        "unique_key": issue.unique_key,
        "title": issue.title,
        "priority": issue.priority,
        "step": step_name(issue.step),
        "conditions": issue.conditions.iter().map(condition).collect::<Value>(),
        "url": issue.url,
        "labels": issue.labels,
        "actions": issue.actions.iter().map(|action| issue_function(*action)).collect::<Value>(),
    })
}

fn step_name(step: Step) -> String {
    step.as_str().replace(' ', "_")
}

fn work_step_change(change: &WorkStepChange) -> Value {
    json!({
        "step": step_name(change.step),
        "at": millis(change.at),
        "waited_on": change.waited_on.map(WaitsOn::as_str),
    })
}

fn condition(condition: &WorkCondition) -> Value {
    json!({
        "name": condition.name,
        "reason": condition.reason,
        "waits_on": condition.waits_on.as_str(),
        "until": condition.until.map(millis),
    })
}

fn work_agent(agent: &WorkAgent) -> Value {
    json!({
        "name": agent.name,
        "terminal": agent.terminal,
        "stage": agent.stage,
        "harness": agent.harness,
        "model": agent.model,
    })
}

fn work_spec(spec: &WorkSpec) -> Value {
    json!({
        "revision": spec.revision,
        "author": spec.author,
        "text": spec.text,
        "created_at": millis(spec.created_at),
        "ruling": spec.ruling.as_ref().map(|ruling| json!({
            "verdict": ruling.verdict.as_str(),
            "by": ruling.by,
            "reason": ruling.reason,
            "at": millis(ruling.at),
        })),
    })
}

fn work_question(asked: &WorkQuestion) -> Value {
    let answer =
        asked.answer.as_ref().map(|answer| json!({ "by": answer.by, "text": answer.text, "at": millis(answer.at) }));
    json!({
        "id": asked.id,
        "agent": asked.agent,
        "question": asked.question,
        "why": asked.why,
        "thread": asked.thread,
        "asked_at": millis(asked.asked_at),
        "answer": answer,
    })
}

fn work_change(change: &WorkChange) -> Value {
    json!({
        "id": change.id,
        "at": millis(change.at),
        "subject": change.subject,
        "field": change.field,
        "old": change.old,
        "new": change.new,
        "reason": change.reason,
    })
}

/// Returns the merged pull requests in the daemon's order.
pub(super) fn merged<'a>(pull_requests: impl Iterator<Item = &'a MergedPullRequest>) -> Value {
    pull_requests
        .map(|merged| {
            json!({
                "project": merged.project,
                "number": merged.number,
                "title": merged.title,
                "url": merged.url,
                "merged_at": millis(merged.merged_at),
            })
        })
        .collect()
}

/// Returns what waits for the operator, in the daemon's order. `undo_until` is already in milliseconds.
pub(super) fn for_operator(work: &[WorkForOperator]) -> Value {
    work.iter().map(work_for_operator).collect()
}

fn work_for_operator(work: &WorkForOperator) -> Value {
    let (kind, hold, size) = match work.ask {
        OperatorAsk::HeldPullRequest { hold, size } => ("held_pull_request", Some(hold_name(hold)), size),
        OperatorAsk::UnderSpecifiedIssue => ("under_specified_issue", None, None),
    };
    json!({
        "id": work.id,
        "kind": kind,
        "project": work.project,
        "key": work.key,
        "title": work.title,
        "url": work.url,
        "hold": hold,
        "reasons": work.reasons,
        "size": size.map(|LinesChanged { added, removed }| json!({ "added": added, "removed": removed })),
        "revision": work.revision,
        "pinned": work.reactions.pinned,
        "dismissed": work.reactions.dismissal == Dismissal::Standing,
        "undo": work.reactions.undo.map(work_reaction_undo),
        "issue": work.issue,
    })
}

fn hold_name(hold: PullRequestHold) -> &'static str {
    match hold {
        PullRequestHold::ReviewTriage => "review_triage",
        PullRequestHold::AwaitsReapproval => "awaits_reapproval",
        PullRequestHold::Operator => "operator",
    }
}

fn work_reaction_undo(undo: WorkReactionUndo) -> Value {
    json!({
        "id": work_reaction_id(undo.id),
        "action": undo.kind.as_str(),
        "undo_until": undo.undo_until_ms,
        "undo_ms": undo.undo_ms,
    })
}

/// Returns one project's graph, with each edge naming its issues by key.
pub(super) fn graph(snapshot: &GraphSnapshot) -> Value {
    let key = |index: usize| snapshot.nodes.get(index).map(|node| &node.key);
    let edges = snapshot.edges.iter().map(|edge| {
        json!({ "from": key(edge.from_index), "to": key(edge.to_index), "cycle": edge.course == EdgeCourse::Cycle })
    });
    json!({
        "project": snapshot.project,
        "issues": snapshot.nodes.iter().map(graph_issue).collect::<Value>(),
        "edges": edges.collect::<Value>(),
    })
}

fn graph_issue(node: &GraphNode) -> Value {
    let progress = match node.progress {
        GraphProgress::NotStarted => "not_started",
        GraphProgress::Started => "started",
        GraphProgress::Finished => "finished",
    };
    let (kind, keys): (_, &[String]) = match &node.hold {
        GraphHold::Finished => ("finished", &[]),
        GraphHold::Free => ("free", &[]),
        GraphHold::WaitsOn(keys) => ("waits_on", keys),
        GraphHold::HeldOutside(keys) => ("held_outside", keys),
        GraphHold::InCycle(keys) => ("in_cycle", keys),
    };
    json!({
        "key": node.key,
        "title": node.title,
        "status": node.status,
        "progress": progress,
        "outside": node.membership == NodeMembership::Outside,
        "hold": { "kind": kind, "keys": keys },
        "holds_up": node.holds_up,
        "url": node.url,
        "column": node.column,
        "row": node.row,
        "loose": node.placement == NodePlacement::Loose,
    })
}

/// Returns the names in the daemon's order.
pub(super) fn mention_names(names: &[MentionName]) -> Value {
    names
        .iter()
        .map(|name| {
            json!({ "name": name.name, "kind": name.kind.as_str(), "about": name.about, "project": name.project })
        })
        .collect()
}

/// Returns the harnesses in the daemon's order.
pub(super) fn usage(harnesses: &[HarnessUsage]) -> Value {
    harnesses
        .iter()
        .map(|harness| {
            json!({
                "id": harness.id,
                "limits": harness.limits.iter().map(allowance_limit).collect::<Value>(),
                "cooldowns": harness.cooldowns.iter().map(cooldown).collect::<Value>(),
                "tokens": harness.tokens.iter().map(role_tokens).collect::<Value>(),
            })
        })
        .collect()
}

/// Returns what `queryMetrics` resolves with. JSON has no infinity, so an infinite number becomes null.
pub(super) fn metrics_answer(answer: MetricsAnswer) -> Value {
    let row = |row: Vec<MetricsValue>| row.into_iter().map(metrics_value).collect::<Value>();
    json!({
        "columns": answer.columns,
        "rows": answer.rows.into_iter().map(row).collect::<Value>(),
        "cut_short": answer.cut_short,
    })
}

/// Returns what `pickupChoices` resolves with.
pub(super) fn pickup_choices(choices: PickupChoices) -> Value {
    let PickupChoices { open, labels, creators, statuses } = choices;
    json!({ "open": open, "labels": labels, "creators": creators, "statuses": statuses })
}

fn metrics_value(value: MetricsValue) -> Value {
    match value {
        MetricsValue::Null => Value::Null,
        MetricsValue::Integer(number) => number.into(),
        MetricsValue::Real(number) => number.into(),
        MetricsValue::Text(text) => text.into(),
    }
}

fn allowance_limit(limit: &AllowanceLimit) -> Value {
    json!({
        "window": limit.window.as_str(),
        "group": limit.group,
        "used": limit.used_percent,
        "resets_at": limit.resets_at.map(millis),
    })
}

fn cooldown(cooldown: &Cooldown) -> Value {
    json!({ "model": cooldown.model, "until": millis(cooldown.until) })
}

fn role_tokens(tokens: &RoleTokens) -> Value {
    json!({ "role": tokens.role, "archon": tokens.archon, "output": tokens.output })
}

/// Returns the store's seconds as the milliseconds mods count in.
fn millis(secs: u64) -> u64 {
    secs.saturating_mul(1000)
}

#[cfg(test)]
mod tests;

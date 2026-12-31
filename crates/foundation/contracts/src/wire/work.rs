//! Conversions between the [`crate::work`] types and the generated `factory_capnp` builders and readers.

use crate::error::Result;
use crate::factory_capnp as fc;
use crate::spec_review::{SpecRuling, SpecVerdict};
use crate::wire::{list_len, read_optional, read_text, read_texts, write_list, write_texts};
use crate::work::{
    Dismissal, LinesChanged, MentionKind, MentionName, MergedPullRequest, OperatorAsk, PullRequestHold, Step, WaitsOn,
    WorkAgent, WorkAnswer, WorkChange, WorkCondition, WorkForOperator, WorkIssue, WorkItem, WorkPullRequest,
    WorkQuestion, WorkReactionKind, WorkReactionUndo, WorkReactions, WorkSpec, WorkStepChange,
};

/// Writes `issue` into `builder`.
pub fn write_issue(mut builder: fc::work_issue::Builder<'_>, issue: &WorkIssue) {
    builder.set_id(&issue.id);
    builder.set_project(&issue.project);
    builder.set_issue(&issue.issue);
    builder.set_unique_key(issue.unique_key);
    if let Some(title) = &issue.title {
        builder.set_has_title(true);
        builder.set_title(title);
    }
    if let Some(priority) = &issue.priority {
        builder.set_has_priority(true);
        builder.set_priority(priority);
    }
    builder.set_step(step_to_wire(issue.step));
    if let Some(url) = &issue.url {
        builder.set_has_url(true);
        builder.set_url(url);
    }
    write_texts(builder.reborrow().init_labels(list_len(issue.labels.len())), &issue.labels);
    let mut actions = builder.reborrow().init_actions(list_len(issue.actions.len()));
    for (index, action) in (0..).zip(&issue.actions) {
        actions.set(index, (*action).into());
    }
    let conditions = builder.init_conditions(list_len(issue.conditions.len()));
    write_list(conditions, &issue.conditions, write_condition);
}

const fn step_to_wire(step: Step) -> fc::WorkStep {
    match step {
        Step::Queued => fc::WorkStep::Queued,
        Step::Spec => fc::WorkStep::Spec,
        Step::SpecReview => fc::WorkStep::SpecReview,
        Step::Implementation => fc::WorkStep::Implementation,
        Step::PullRequest => fc::WorkStep::PullRequest,
        Step::Merged => fc::WorkStep::Merged,
    }
}

const fn step_from_wire(step: fc::WorkStep) -> Step {
    match step {
        fc::WorkStep::Queued => Step::Queued,
        fc::WorkStep::Spec => Step::Spec,
        fc::WorkStep::SpecReview => Step::SpecReview,
        fc::WorkStep::Implementation => Step::Implementation,
        fc::WorkStep::PullRequest => Step::PullRequest,
        fc::WorkStep::Merged => Step::Merged,
    }
}

const fn waiter_to_wire(waits_on: WaitsOn) -> fc::WorkWaiter {
    match waits_on {
        WaitsOn::Operator => fc::WorkWaiter::Operator,
        WaitsOn::Aeon => fc::WorkWaiter::Aeon,
        WaitsOn::Agent => fc::WorkWaiter::Agent,
        WaitsOn::Egregore => fc::WorkWaiter::Egregore,
    }
}

const fn waiter_from_wire(waiter: fc::WorkWaiter) -> WaitsOn {
    match waiter {
        fc::WorkWaiter::Operator => WaitsOn::Operator,
        fc::WorkWaiter::Aeon => WaitsOn::Aeon,
        fc::WorkWaiter::Agent => WaitsOn::Agent,
        fc::WorkWaiter::Egregore => WaitsOn::Egregore,
    }
}

fn write_condition(mut builder: fc::work_condition::Builder<'_>, condition: &WorkCondition) {
    builder.set_name(&condition.name);
    builder.set_reason(&condition.reason);
    builder.set_waits_on(waiter_to_wire(condition.waits_on));
    if let Some(until) = condition.until {
        builder.set_has_until(true);
        builder.set_until(until);
    }
}

/// Writes `item` into `builder`.
pub fn write_item(mut builder: fc::work_item::Builder<'_>, item: &WorkItem) {
    write_issue(builder.reborrow().init_issue(), &item.issue);
    if let Some(pull_request) = &item.pull_request {
        builder.set_has_pull_request(true);
        let mut written = builder.reborrow().init_pull_request();
        written.set_number(pull_request.number);
        written.set_url(&pull_request.url);
    }
    write_list(builder.reborrow().init_agents(list_len(item.agents.len())), &item.agents, write_agent);
    if let Some(spec) = &item.spec {
        builder.set_has_spec(true);
        write_spec(builder.reborrow().init_spec(), spec);
    }
    write_list(builder.reborrow().init_questions(list_len(item.questions.len())), &item.questions, write_question);
    write_list(builder.reborrow().init_history(list_len(item.history.len())), &item.history, write_change);
    write_list(builder.init_steps(list_len(item.steps.len())), &item.steps, write_step_change);
}

fn write_step_change(mut builder: fc::work_step_change::Builder<'_>, change: &WorkStepChange) {
    builder.set_step(step_to_wire(change.step));
    builder.set_at(change.at);
    if let Some(waited_on) = change.waited_on {
        builder.set_has_waited_on(true);
        builder.set_waited_on(waiter_to_wire(waited_on));
    }
}

fn write_agent(mut builder: fc::work_agent::Builder<'_>, agent: &WorkAgent) {
    builder.set_name(&agent.name);
    builder.set_terminal(&agent.terminal);
    builder.set_harness(&agent.harness);
    if let Some(stage) = &agent.stage {
        builder.set_has_stage(true);
        builder.set_stage(stage);
    }
    if let Some(model) = &agent.model {
        builder.set_has_model(true);
        builder.set_model(model);
    }
}

fn write_spec(mut builder: fc::work_spec::Builder<'_>, spec: &WorkSpec) {
    builder.set_revision(spec.revision);
    builder.set_author(&spec.author);
    builder.set_text(&spec.text);
    builder.set_created_at(spec.created_at);
    if let Some(ruling) = &spec.ruling {
        builder.set_has_ruling(true);
        write_ruling(builder.init_ruling(), ruling);
    }
}

fn write_ruling(mut builder: fc::work_ruling::Builder<'_>, ruling: &SpecRuling) {
    builder.set_verdict(ruling.verdict.as_str());
    builder.set_by(&ruling.by);
    builder.set_reason(&ruling.reason);
    builder.set_at(ruling.at);
}

fn write_question(mut builder: fc::work_question::Builder<'_>, question: &WorkQuestion) {
    builder.set_id(&question.id);
    builder.set_agent(&question.agent);
    builder.set_question(&question.question);
    builder.set_why(&question.why);
    builder.set_asked_at(question.asked_at);
    if let Some(thread) = &question.thread {
        builder.set_has_thread(true);
        builder.set_thread(thread);
    }
    if let Some(answer) = &question.answer {
        builder.set_has_answer(true);
        let mut written = builder.init_answer();
        written.set_by(&answer.by);
        written.set_text(&answer.text);
        written.set_at(answer.at);
    }
}

fn write_change(mut builder: fc::work_change::Builder<'_>, change: &WorkChange) {
    builder.set_id(change.id);
    builder.set_at(change.at);
    builder.set_subject(&change.subject);
    builder.set_field(&change.field);
    if let Some(old) = &change.old {
        builder.set_has_old(true);
        builder.set_old(old);
    }
    if let Some(new) = &change.new {
        builder.set_has_new(true);
        builder.set_new(new);
    }
    if let Some(reason) = &change.reason {
        builder.set_has_reason(true);
        builder.set_reason(reason);
    }
}

/// Reads a [`WorkIssue`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](crate::Error::Ipc) if a field is unreadable or holds a value outside the schema.
pub fn read_issue(reader: fc::work_issue::Reader<'_>) -> Result<WorkIssue> {
    Ok(WorkIssue {
        id: read_text(reader.get_id())?,
        project: read_text(reader.get_project())?,
        issue: read_text(reader.get_issue())?,
        unique_key: reader.get_unique_key(),
        title: read_optional(reader.get_has_title().then(|| reader.get_title()))?,
        priority: read_optional(reader.get_has_priority().then(|| reader.get_priority()))?,
        step: step_from_wire(reader.get_step()?),
        conditions: reader.get_conditions()?.iter().map(read_condition).collect::<Result<_>>()?,
        url: read_optional(reader.get_has_url().then(|| reader.get_url()))?,
        labels: read_texts(reader.get_labels()?)?,
        actions: reader.get_actions()?.iter().map(|action| Ok(action?.into())).collect::<Result<_>>()?,
    })
}

fn read_condition(reader: fc::work_condition::Reader<'_>) -> Result<WorkCondition> {
    Ok(WorkCondition {
        name: read_text(reader.get_name())?,
        reason: read_text(reader.get_reason())?,
        waits_on: waiter_from_wire(reader.get_waits_on()?),
        until: reader.get_has_until().then(|| reader.get_until()),
    })
}

/// Reads a [`WorkItem`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](crate::Error::Ipc) if a field is unreadable or holds a value outside the schema.
pub fn read_item(reader: fc::work_item::Reader<'_>) -> Result<WorkItem> {
    let pull_request = reader
        .get_has_pull_request()
        .then(|| -> Result<WorkPullRequest> {
            let read = reader.get_pull_request()?;
            Ok(WorkPullRequest { number: read.get_number(), url: read_text(read.get_url())? })
        })
        .transpose()?;
    Ok(WorkItem {
        issue: read_issue(reader.get_issue()?)?,
        pull_request,
        agents: reader.get_agents()?.iter().map(read_agent).collect::<Result<_>>()?,
        spec: reader.get_has_spec().then(|| read_spec(reader.get_spec()?)).transpose()?,
        questions: reader.get_questions()?.iter().map(read_question).collect::<Result<_>>()?,
        history: reader.get_history()?.iter().map(read_change).collect::<Result<_>>()?,
        steps: reader.get_steps()?.iter().map(read_step_change).collect::<Result<_>>()?,
    })
}

fn read_step_change(reader: fc::work_step_change::Reader<'_>) -> Result<WorkStepChange> {
    let waited_on = reader.get_has_waited_on().then(|| reader.get_waited_on()).transpose()?;
    Ok(WorkStepChange {
        step: step_from_wire(reader.get_step()?),
        at: reader.get_at(),
        waited_on: waited_on.map(waiter_from_wire),
    })
}

fn read_agent(reader: fc::work_agent::Reader<'_>) -> Result<WorkAgent> {
    Ok(WorkAgent {
        name: read_text(reader.get_name())?,
        terminal: read_text(reader.get_terminal())?,
        stage: read_optional(reader.get_has_stage().then(|| reader.get_stage()))?,
        harness: read_text(reader.get_harness())?,
        model: read_optional(reader.get_has_model().then(|| reader.get_model()))?,
    })
}

fn read_spec(reader: fc::work_spec::Reader<'_>) -> Result<WorkSpec> {
    Ok(WorkSpec {
        revision: reader.get_revision(),
        author: read_text(reader.get_author())?,
        text: read_text(reader.get_text())?,
        created_at: reader.get_created_at(),
        ruling: reader.get_has_ruling().then(|| read_ruling(reader.get_ruling()?)).transpose()?,
    })
}

fn read_ruling(reader: fc::work_ruling::Reader<'_>) -> Result<SpecRuling> {
    Ok(SpecRuling {
        verdict: SpecVerdict::parse(&read_text(reader.get_verdict())?)?,
        by: read_text(reader.get_by())?,
        reason: read_text(reader.get_reason())?,
        at: reader.get_at(),
    })
}

fn read_question(reader: fc::work_question::Reader<'_>) -> Result<WorkQuestion> {
    let answer = reader
        .get_has_answer()
        .then(|| -> Result<WorkAnswer> {
            let read = reader.get_answer()?;
            Ok(WorkAnswer { by: read_text(read.get_by())?, text: read_text(read.get_text())?, at: read.get_at() })
        })
        .transpose()?;
    Ok(WorkQuestion {
        id: read_text(reader.get_id())?,
        agent: read_text(reader.get_agent())?,
        question: read_text(reader.get_question())?,
        why: read_text(reader.get_why())?,
        thread: read_optional(reader.get_has_thread().then(|| reader.get_thread()))?,
        asked_at: reader.get_asked_at(),
        answer,
    })
}

fn read_change(reader: fc::work_change::Reader<'_>) -> Result<WorkChange> {
    Ok(WorkChange {
        id: reader.get_id(),
        at: reader.get_at(),
        subject: read_text(reader.get_subject())?,
        field: read_text(reader.get_field())?,
        old: read_optional(reader.get_has_old().then(|| reader.get_old()))?,
        new: read_optional(reader.get_has_new().then(|| reader.get_new()))?,
        reason: read_optional(reader.get_has_reason().then(|| reader.get_reason()))?,
    })
}

/// Writes `merged` into `builder`.
pub fn write_merged(mut builder: fc::merged_pull_request::Builder<'_>, merged: &MergedPullRequest) {
    builder.set_project(&merged.project);
    builder.set_number(merged.number);
    builder.set_title(&merged.title);
    builder.set_url(&merged.url);
    builder.set_merged_at(merged.merged_at);
}

/// Reads a [`MergedPullRequest`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](crate::Error::Ipc) if a field is unreadable.
pub fn read_merged(reader: fc::merged_pull_request::Reader<'_>) -> Result<MergedPullRequest> {
    Ok(MergedPullRequest {
        project: read_text(reader.get_project())?,
        number: reader.get_number(),
        title: read_text(reader.get_title())?,
        url: read_text(reader.get_url())?,
        merged_at: reader.get_merged_at(),
    })
}

/// Writes `name` into `builder`.
pub fn write_mention_name(mut builder: fc::mention_name::Builder<'_>, name: &MentionName) {
    builder.set_name(&name.name);
    builder.set_kind(match name.kind {
        MentionKind::Aeon => fc::MentionKind::Aeon,
        MentionKind::Agent => fc::MentionKind::Agent,
        MentionKind::Archon => fc::MentionKind::Archon,
    });
    builder.set_about(&name.about);
    if let Some(project) = &name.project {
        builder.set_has_project(true);
        builder.set_project(project);
    }
}

/// Reads a [`MentionName`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](crate::Error::Ipc) if a field is unreadable or holds a value outside the schema.
pub fn read_mention_name(reader: fc::mention_name::Reader<'_>) -> Result<MentionName> {
    let kind = match reader.get_kind()? {
        fc::MentionKind::Aeon => MentionKind::Aeon,
        fc::MentionKind::Agent => MentionKind::Agent,
        fc::MentionKind::Archon => MentionKind::Archon,
    };
    Ok(MentionName {
        name: read_text(reader.get_name())?,
        kind,
        about: read_text(reader.get_about())?,
        project: read_optional(reader.get_has_project().then(|| reader.get_project()))?,
    })
}

/// Writes `work` into `builder`.
pub fn write_work_for_operator(mut builder: fc::work_for_operator::Builder<'_>, work: &WorkForOperator) {
    builder.set_id(&work.id);
    builder.set_project(&work.project);
    builder.set_key(&work.key);
    builder.set_title(&work.title);
    if let Some(url) = &work.url {
        builder.set_has_url(true);
        builder.set_url(url);
    }
    match work.ask {
        OperatorAsk::HeldPullRequest { hold, size } => {
            let mut held = builder.reborrow().init_ask().init_held_pull_request();
            held.set_hold(hold_to_wire(hold));
            if let Some(size) = size {
                held.set_has_size(true);
                let mut written = held.init_size();
                written.set_added(size.added);
                written.set_removed(size.removed);
            }
        }
        OperatorAsk::UnderSpecifiedIssue => builder.reborrow().init_ask().set_under_specified_issue(()),
    }
    write_texts(builder.reborrow().init_reasons(list_len(work.reasons.len())), &work.reasons);
    builder.set_revision(&work.revision);
    builder.set_pinned(work.reactions.pinned);
    builder.set_dismissed(work.reactions.dismissal == Dismissal::Standing);
    if let Some(issue) = &work.issue {
        builder.set_has_issue(true);
        builder.set_issue(issue);
    }
    if let Some(undo) = work.reactions.undo {
        builder.set_has_undo(true);
        let mut written = builder.init_undo();
        written.set_id(undo.id);
        written.set_kind(work_reaction_to_wire(undo.kind));
        written.set_undo_until_ms(undo.undo_until_ms);
        written.set_undo_ms(undo.undo_ms);
    }
}

const fn hold_to_wire(hold: PullRequestHold) -> fc::PullRequestHold {
    match hold {
        PullRequestHold::ReviewTriage => fc::PullRequestHold::ReviewTriage,
        PullRequestHold::AwaitsReapproval => fc::PullRequestHold::AwaitsReapproval,
        PullRequestHold::Operator => fc::PullRequestHold::Operator,
    }
}

const fn hold_from_wire(hold: fc::PullRequestHold) -> PullRequestHold {
    match hold {
        fc::PullRequestHold::ReviewTriage => PullRequestHold::ReviewTriage,
        fc::PullRequestHold::AwaitsReapproval => PullRequestHold::AwaitsReapproval,
        fc::PullRequestHold::Operator => PullRequestHold::Operator,
    }
}

/// Returns the wire form of `kind`.
#[must_use]
pub const fn work_reaction_to_wire(kind: WorkReactionKind) -> fc::WorkReactionKind {
    match kind {
        WorkReactionKind::Pin => fc::WorkReactionKind::Pin,
        WorkReactionKind::Dismiss => fc::WorkReactionKind::Dismiss,
    }
}

/// Returns the reaction that `kind` stands for.
#[must_use]
pub const fn work_reaction_from_wire(kind: fc::WorkReactionKind) -> WorkReactionKind {
    match kind {
        fc::WorkReactionKind::Pin => WorkReactionKind::Pin,
        fc::WorkReactionKind::Dismiss => WorkReactionKind::Dismiss,
    }
}

/// Reads a [`WorkForOperator`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](crate::Error::Ipc) if a field is unreadable or holds a value outside the schema.
pub fn read_work_for_operator(reader: fc::work_for_operator::Reader<'_>) -> Result<WorkForOperator> {
    Ok(WorkForOperator {
        id: read_text(reader.get_id())?,
        project: read_text(reader.get_project())?,
        key: read_text(reader.get_key())?,
        title: read_text(reader.get_title())?,
        url: read_optional(reader.get_has_url().then(|| reader.get_url()))?,
        ask: read_ask(reader.get_ask())?,
        reasons: read_texts(reader.get_reasons()?)?,
        revision: read_text(reader.get_revision())?,
        reactions: WorkReactions {
            pinned: reader.get_pinned(),
            dismissal: if reader.get_dismissed() { Dismissal::Standing } else { Dismissal::None },
            undo: reader.get_has_undo().then(|| read_undo(reader.get_undo()?)).transpose()?,
        },
        issue: read_optional(reader.get_has_issue().then(|| reader.get_issue()))?,
    })
}

fn read_ask(reader: fc::work_for_operator::ask::Reader<'_>) -> Result<OperatorAsk> {
    match reader.which().map_err(capnp::Error::from)? {
        fc::work_for_operator::ask::HeldPullRequest(held) => {
            let held = held?;
            let read_size = || -> Result<LinesChanged> {
                let size = held.get_size()?;
                Ok(LinesChanged { added: size.get_added(), removed: size.get_removed() })
            };
            Ok(OperatorAsk::HeldPullRequest {
                hold: hold_from_wire(held.get_hold()?),
                size: held.get_has_size().then(read_size).transpose()?,
            })
        }
        fc::work_for_operator::ask::UnderSpecifiedIssue(()) => Ok(OperatorAsk::UnderSpecifiedIssue),
    }
}

fn read_undo(reader: fc::work_reaction_undo::Reader<'_>) -> Result<WorkReactionUndo> {
    Ok(WorkReactionUndo {
        id: reader.get_id(),
        kind: work_reaction_from_wire(reader.get_kind()?),
        undo_until_ms: reader.get_undo_until_ms(),
        undo_ms: reader.get_undo_ms(),
    })
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;
    use crate::issue_control::IssueActionKind;

    fn text() -> impl Strategy<Value = String> {
        any::<String>()
    }

    fn optional() -> impl Strategy<Value = Option<String>> {
        any::<Option<String>>()
    }

    fn waiter() -> impl Strategy<Value = WaitsOn> {
        prop::sample::select(vec![WaitsOn::Operator, WaitsOn::Aeon, WaitsOn::Agent, WaitsOn::Egregore])
    }

    fn step() -> impl Strategy<Value = Step> {
        prop::sample::select(vec![
            Step::Queued,
            Step::Spec,
            Step::SpecReview,
            Step::Implementation,
            Step::PullRequest,
            Step::Merged,
        ])
    }

    fn condition() -> impl Strategy<Value = WorkCondition> {
        (text(), text(), waiter(), any::<Option<u64>>()).prop_map(|(name, reason, waits_on, until)| WorkCondition {
            name,
            reason,
            waits_on,
            until,
        })
    }

    fn issue() -> impl Strategy<Value = WorkIssue> {
        (
            (text(), text(), text(), any::<bool>()),
            (optional(), optional(), optional()),
            step(),
            prop::collection::vec(condition(), 0..3),
            prop::collection::vec(text(), 0..3),
            prop::collection::vec(prop::sample::select(IssueActionKind::ALL.to_vec()), 0..3),
        )
            .prop_map(
                |((id, project, issue, unique_key), (title, priority, url), step, conditions, labels, actions)| {
                    WorkIssue {
                        id,
                        project,
                        issue,
                        unique_key,
                        title,
                        priority,
                        step,
                        conditions,
                        url,
                        labels,
                        actions,
                    }
                },
            )
    }

    fn agent() -> impl Strategy<Value = WorkAgent> {
        (text(), text(), optional(), text(), optional()).prop_map(|(name, terminal, stage, harness, model)| WorkAgent {
            name,
            terminal,
            stage,
            harness,
            model,
        })
    }

    fn spec() -> impl Strategy<Value = WorkSpec> {
        (any::<u32>(), text(), text(), any::<u64>(), prop::option::of(ruling())).prop_map(
            |(revision, author, text, created_at, ruling)| WorkSpec { revision, author, text, created_at, ruling },
        )
    }

    fn ruling() -> impl Strategy<Value = SpecRuling> {
        let verdict = prop_oneof![Just(SpecVerdict::Approved), Just(SpecVerdict::Denied)];
        (verdict, text(), text(), any::<u64>()).prop_map(|(verdict, by, reason, at)| SpecRuling {
            verdict,
            by,
            reason,
            at,
        })
    }

    fn question() -> impl Strategy<Value = WorkQuestion> {
        let answer = (text(), text(), any::<u64>()).prop_map(|(by, text, at)| WorkAnswer { by, text, at });
        (any::<[String; 4]>(), optional(), any::<u64>(), prop::option::of(answer)).prop_map(
            |([id, agent, question, why], thread, asked_at, answer)| WorkQuestion {
                id,
                agent,
                question,
                why,
                thread,
                asked_at,
                answer,
            },
        )
    }

    fn change() -> impl Strategy<Value = WorkChange> {
        (any::<(u64, u64)>(), text(), text(), optional(), optional(), optional()).prop_map(
            |((id, at), subject, field, old, new, reason)| WorkChange { id, at, subject, field, old, new, reason },
        )
    }

    fn step_change() -> impl Strategy<Value = WorkStepChange> {
        (step(), any::<u64>(), prop::option::of(waiter())).prop_map(|(step, at, waited_on)| WorkStepChange {
            step,
            at,
            waited_on,
        })
    }

    fn item() -> impl Strategy<Value = WorkItem> {
        let pull_request = (any::<u64>(), text()).prop_map(|(number, url)| WorkPullRequest { number, url });
        (
            issue(),
            prop::option::of(pull_request),
            prop::collection::vec(agent(), 0..3),
            prop::option::of(spec()),
            prop::collection::vec(question(), 0..3),
            prop::collection::vec(change(), 0..3),
            prop::collection::vec(step_change(), 0..3),
        )
            .prop_map(|(issue, pull_request, agents, spec, questions, history, steps)| WorkItem {
                issue,
                pull_request,
                agents,
                spec,
                questions,
                history,
                steps,
            })
    }

    fn merged() -> impl Strategy<Value = MergedPullRequest> {
        (text(), any::<u64>(), text(), text(), any::<u64>()).prop_map(|(project, number, title, url, merged_at)| {
            MergedPullRequest { project, number, title, url, merged_at }
        })
    }

    fn mention_name() -> impl Strategy<Value = MentionName> {
        let kinds = vec![MentionKind::Aeon, MentionKind::Agent, MentionKind::Archon];
        (text(), prop::sample::select(kinds), text(), optional()).prop_map(|(name, kind, about, project)| MentionName {
            name,
            kind,
            about,
            project,
        })
    }

    fn ask() -> impl Strategy<Value = OperatorAsk> {
        let hold = prop::sample::select(vec![
            PullRequestHold::ReviewTriage,
            PullRequestHold::AwaitsReapproval,
            PullRequestHold::Operator,
        ]);
        let size = any::<(u64, u64)>().prop_map(|(added, removed)| LinesChanged { added, removed });
        let held = (hold, prop::option::of(size)).prop_map(|(hold, size)| OperatorAsk::HeldPullRequest { hold, size });
        prop_oneof![held, Just(OperatorAsk::UnderSpecifiedIssue)]
    }

    fn reactions() -> impl Strategy<Value = WorkReactions> {
        let kind = prop::sample::select(vec![WorkReactionKind::Pin, WorkReactionKind::Dismiss]);
        let undo = (kind, any::<(u64, u64, u64)>()).prop_map(|(kind, (id, undo_until_ms, undo_ms))| WorkReactionUndo {
            id,
            kind,
            undo_until_ms,
            undo_ms,
        });
        let dismissal = prop::sample::select(vec![Dismissal::None, Dismissal::Standing]);
        (any::<bool>(), dismissal, prop::option::of(undo)).prop_map(|(pinned, dismissal, undo)| WorkReactions {
            pinned,
            dismissal,
            undo,
        })
    }

    fn work_for_operator() -> impl Strategy<Value = WorkForOperator> {
        (any::<[String; 5]>(), (optional(), optional()), ask(), prop::collection::vec(text(), 0..3), reactions())
            .prop_map(|([id, project, key, title, revision], (url, issue), ask, reasons, reactions)| WorkForOperator {
                id,
                project,
                key,
                title,
                url,
                ask,
                reasons,
                revision,
                reactions,
                issue,
            })
    }

    proptest! {
        #[test]
        fn a_mention_name_survives_the_wire(sent in mention_name()) {
            // Setup
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_mention_name(message.init_root(), &sent);
            let received = read_mention_name(message.get_root_as_reader().expect("root")).expect("mention name");

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn work_for_the_operator_survives_the_wire(sent in work_for_operator()) {
            // Setup
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_work_for_operator(message.init_root(), &sent);
            let received = read_work_for_operator(message.get_root_as_reader().expect("root")).expect("work");

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_merged_pull_request_survives_the_wire(sent in merged()) {
            // Setup
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_merged(message.init_root(), &sent);
            let received = read_merged(message.get_root_as_reader().expect("root")).expect("merged");

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn a_work_item_survives_the_wire(sent in item()) {
            // Setup
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_item(message.init_root(), &sent);
            let received = read_item(message.get_root_as_reader().expect("root")).expect("item");

            // Assert
            prop_assert_eq!(received, sent);
        }
    }
}

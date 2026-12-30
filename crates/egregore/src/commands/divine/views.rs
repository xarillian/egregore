//! Text and JSON output of threads and questions.

use std::io::{self, Write as _};
use std::process::ExitCode;

use egregore_contracts::error::{Error, Result};
use egregore_contracts::time::local_datetime;
use egregore_divining_domain::{
    Attachment, AttachmentPayload, FileChange, ParentKind, ParentRef, Question, Reminder, ThreadDetail, ThreadSummary,
};
use egregore_divining_rank::RankedThread;
use jiff::tz::TimeZone;
use serde::Serialize;

use crate::OutputFormat;

/// Prints a listing of `threads` and `questions`.
pub(super) fn print_listing(
    threads: &[ThreadSummary],
    questions: &[Question],
    format: OutputFormat,
) -> Result<ExitCode> {
    match format {
        OutputFormat::Json => print_json(&ListingView {
            threads: threads.iter().map(SummaryView::from_summary).collect(),
            questions: questions.iter().map(QuestionView::from_question).collect(),
        })?,
        OutputFormat::Text if threads.is_empty() && questions.is_empty() => {
            writeln!(io::stdout().lock(), "No threads or questions.")?;
        }
        OutputFormat::Text => {
            write_summaries(threads)?;
            let mut out = io::stdout().lock();
            for q in questions {
                writeln!(out, "{} [{}] {} {}: {}", q.id, question_state(q), q.agent, q.issue, q.question)?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Returns who `question` waits on, or `answered`.
fn question_state(question: &Question) -> &'static str {
    match (&question.answer, &question.thread_id) {
        (Some(_), _) => "answered",
        (None, Some(_)) => "with the operator",
        (None, None) => "with the aeon",
    }
}

pub(super) fn print_question(question: &Question, format: OutputFormat) -> Result<ExitCode> {
    match format {
        OutputFormat::Json => print_json(&QuestionView::from_question(question))?,
        OutputFormat::Text => {
            let mut out = io::stdout().lock();
            let q = question;
            writeln!(out, "{} [{}] {}", q.id, question_state(q), q.question)?;
            writeln!(out, "From: {} on {} {}", q.agent, q.repo, q.issue)?;
            writeln!(out, "Why: {}", q.why)?;
            if let Some(thread) = &q.thread_id {
                writeln!(out, "Thread: {thread}")?;
            }
            if let Some(answer) = &q.answer {
                writeln!(out, "Answer by {}: {}", answer.by, answer.text)?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Returns `tags` as `#tag` words.
pub(super) fn hashtags(tags: &[String]) -> String {
    tags.iter().map(|tag| format!("#{tag}")).collect::<Vec<_>>().join(" ")
}

pub(super) fn print_thread(detail: &ThreadDetail, format: OutputFormat) -> Result<()> {
    if matches!(format, OutputFormat::Json) {
        return print_json(&ThreadView::from_detail(detail));
    }
    let mut out = io::stdout().lock();
    let s = &detail.summary;
    writeln!(out, "{} [{}|{}] ({}) {}", s.id, s.board_id, s.status.as_str(), s.urgency.as_str(), s.title)?;
    writeln!(out, "Author: {} ({})", s.author_id, s.author_role.as_str())?;
    if !s.tags.is_empty() {
        writeln!(out, "Tags: {}", hashtags(&s.tags))?;
    }
    match &s.parent_ref {
        Some(ParentRef { name, kind: Some(kind) }) => writeln!(out, "Ref: {name} ({})", kind.as_str())?,
        Some(ParentRef { name, kind: None }) => writeln!(out, "Ref: {name}")?,
        None => {}
    }
    if !s.body.trim().is_empty() {
        writeln!(out, "Body: {}", s.body.trim())?;
    }
    for att in &detail.attachments {
        write_attachment(&mut out, att)?;
    }
    for msg in &detail.messages {
        writeln!(out, "Reply {} by {}: {}", msg.id, msg.author_id, msg.body)?;
    }
    Ok(())
}

fn write_attachment(out: &mut impl io::Write, att: &Attachment) -> Result<()> {
    if let Ok(AttachmentPayload::FileRequest { files, .. }) = att.decode_payload() {
        writeln!(out, "Attachment {} ({}):", att.id, att.kind.as_str())?;
        for file in files {
            writeln!(out, "  {}: {}", file.path, file.reason)?;
            let diff = file
                .change
                .as_ref()
                .map_or_else(|| vec!["carries no content, so an approval writes nothing".to_owned()], FileChange::diff);
            for line in diff {
                writeln!(out, "    {line}")?;
            }
        }
    } else {
        writeln!(out, "Attachment {} ({}): {}", att.id, att.kind.as_str(), att.payload_json)?;
    }
    if let Some(v) = &att.verdict {
        let choice = v.choice.as_deref().unwrap_or("");
        writeln!(out, "  Verdict: {} {choice} by {} ({})", v.verdict.as_str(), v.actor_id, v.note)?;
    }
    Ok(())
}

pub(super) fn print_summaries(threads: &[ThreadSummary], format: OutputFormat) -> Result<ExitCode> {
    match format {
        OutputFormat::Json => {
            let views: Vec<SummaryView> = threads.iter().map(SummaryView::from_summary).collect();
            print_json(&views)?;
        }
        OutputFormat::Text if threads.is_empty() => writeln!(io::stdout().lock(), "No threads.")?,
        OutputFormat::Text => write_summaries(threads)?,
    }
    Ok(ExitCode::SUCCESS)
}

fn write_summaries(threads: &[ThreadSummary]) -> Result<()> {
    let mut out = io::stdout().lock();
    for t in threads {
        writeln!(
            out,
            "{} [{}|{}] ({}) {} (replies={}, open_att={}) {}",
            t.id,
            t.board_id,
            t.status.as_str(),
            t.urgency.as_str(),
            t.title,
            t.reply_count,
            t.unresolved_attachments,
            hashtags(&t.tags)
        )?;
    }
    Ok(())
}

pub(super) fn print_ranked(ranked: &[RankedThread], format: OutputFormat) -> Result<ExitCode> {
    match format {
        OutputFormat::Json => {
            let views: Vec<RankedView> = ranked
                .iter()
                .map(|r| RankedView {
                    thread: SummaryView::from_summary(&r.summary),
                    score: r.score,
                    reasons: r.reasons.clone(),
                    reminder: r.reminder.map(|Reminder { due_at }| ReminderView { due_at }),
                })
                .collect();
            print_json(&views)?;
        }
        OutputFormat::Text => {
            let mut out = io::stdout().lock();
            if ranked.is_empty() {
                writeln!(out, "No threads.")?;
            }
            for r in ranked {
                let reminder =
                    r.reminder.map(|reminder| describe_reminder(reminder, &TimeZone::system())).transpose()?;
                writeln!(
                    out,
                    "{} [{:.1}] [{}|{}] {}{}",
                    r.summary.id,
                    r.score,
                    r.summary.board_id,
                    r.summary.status.as_str(),
                    r.summary.title,
                    reminder.unwrap_or_else(String::new)
                )?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Returns the words that mark a thread with `reminder`, with the time in `zone`.
fn describe_reminder(reminder: Reminder, zone: &TimeZone) -> Result<String> {
    let Some(due_at) = reminder.due_at else {
        return Ok(" (reminder: when something changes)".to_owned());
    };
    let due = local_datetime(due_at, zone)?;
    Ok(format!(" (reminder: {})", due.strftime("%Y-%m-%d %H:%M")))
}

pub(super) fn print_json(value: &impl Serialize) -> Result<()> {
    let encoded = serde_json::to_string(value).map_err(|err| Error::Validation(err.to_string()))?;
    writeln!(io::stdout().lock(), "{encoded}")?;
    Ok(())
}

#[derive(Serialize)]
struct ListingView {
    threads: Vec<SummaryView>,
    questions: Vec<QuestionView>,
}

#[derive(Serialize)]
struct QuestionView {
    id: String,
    at: u64,
    agent: String,
    repo: String,
    issue: String,
    question: String,
    why: String,
    thread_id: Option<String>,
    answer: Option<String>,
    answered_by: Option<String>,
    answered_at: Option<u64>,
}

impl QuestionView {
    fn from_question(q: &Question) -> Self {
        let answer = q.answer.as_ref();
        Self {
            id: q.id.clone(),
            at: q.at,
            agent: q.agent.clone(),
            repo: q.repo.clone(),
            issue: q.issue.clone(),
            question: q.question.clone(),
            why: q.why.clone(),
            thread_id: q.thread_id.clone(),
            answer: answer.map(|answer| answer.text.clone()),
            answered_by: answer.map(|answer| answer.by.clone()),
            answered_at: answer.map(|answer| answer.at),
        }
    }
}

#[derive(Serialize)]
struct SummaryView {
    id: String,
    board_id: String,
    author_id: String,
    author_role: &'static str,
    title: String,
    body: String,
    status: &'static str,
    urgency: &'static str,
    parent_ref: Option<String>,
    /// What `parent_ref` names, or `None` when that is not known.
    parent_kind: Option<&'static str>,
    reply_count: u32,
    unresolved_attachments: u32,
    tags: Vec<String>,
}

impl SummaryView {
    fn from_summary(s: &ThreadSummary) -> Self {
        Self {
            id: s.id.to_string(),
            board_id: s.board_id.to_string(),
            author_id: s.author_id.clone(),
            author_role: s.author_role.as_str(),
            title: s.title.clone(),
            body: s.body.clone(),
            status: s.status.as_str(),
            urgency: s.urgency.as_str(),
            parent_ref: s.parent_ref.as_ref().map(|parent| parent.name.clone()),
            parent_kind: s.parent_ref.as_ref().and_then(|parent| parent.kind).map(ParentKind::as_str),
            reply_count: s.reply_count,
            unresolved_attachments: s.unresolved_attachments,
            tags: s.tags.clone(),
        }
    }
}

#[derive(Serialize)]
struct RankedView {
    thread: SummaryView,
    score: f64,
    reasons: Vec<String>,
    /// The reminder that keeps the thread out of the Inbox.
    reminder: Option<ReminderView>,
}

#[derive(Serialize)]
struct ReminderView {
    /// When the thread returns (Unix epoch seconds), or `None` when it returns on a change.
    due_at: Option<u64>,
}

#[derive(Serialize)]
struct ThreadView {
    summary: SummaryView,
    messages: Vec<MessageView>,
    attachments: Vec<AttachmentView>,
}

impl ThreadView {
    fn from_detail(d: &ThreadDetail) -> Self {
        Self {
            summary: SummaryView::from_summary(&d.summary),
            messages: d
                .messages
                .iter()
                .map(|m| MessageView {
                    id: m.id.to_string(),
                    author_id: m.author_id.clone(),
                    body: m.body.clone(),
                    created_at: m.created_at,
                })
                .collect(),
            attachments: d
                .attachments
                .iter()
                .map(|a| AttachmentView {
                    id: a.id.to_string(),
                    kind: a.kind.as_str(),
                    payload_json: a.payload_json.clone(),
                    verdict: a.verdict.as_ref().map(|v| v.verdict.as_str().to_owned()),
                    choice: a.verdict.as_ref().and_then(|v| v.choice.clone()),
                    note: a.verdict.as_ref().map(|v| v.note.clone()),
                })
                .collect(),
        }
    }
}

#[derive(Serialize)]
struct MessageView {
    id: String,
    author_id: String,
    body: String,
    created_at: u64,
}

#[derive(Serialize)]
struct AttachmentView {
    id: String,
    kind: &'static str,
    payload_json: String,
    verdict: Option<String>,
    choice: Option<String>,
    note: Option<String>,
}

#[cfg(test)]
mod tests {
    use egregore_divining_domain::Reminder;
    use jiff::tz::TimeZone;

    use super::describe_reminder;

    #[test]
    fn a_reminder_reads_as_its_local_time_or_as_a_change() {
        // Setup
        let zone = TimeZone::posix("CST6").expect("zone");
        let reminders = [Some(1_798_556_400), None].map(|due_at| Reminder { due_at });

        // Execute
        let described = reminders.map(|reminder| describe_reminder(reminder, &zone).expect("described"));

        // Assert
        assert_eq!(described, [" (reminder: 2026-12-29 09:00)", " (reminder: when something changes)"]);
    }
}

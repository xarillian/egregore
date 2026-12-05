//! Agent friction reporting (`egregore snag report`) feeding self-repair and self-improvement loops.

use egregore_domain::error::Result;
use egregore_domain::labels::Priority;
use egregore_domain::ports::{IssueDraft, IssueId, IssueTracker, LedgerStore, SnagInput, SnagKind, SnagRecord};
use egregore_domain::triage::issue_rules::IssueType;

const SNAG_ISSUE_TEMPLATE: &str = include_str!("snag_issue_template.md");

/// Outcome of recording a snag locally and optionally filing a GitHub triage issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnagReportOutcome {
    pub record: SnagRecord,
    pub created_issue: Option<IssueId>,
}

/// Computes a stable 64-bit FNV-1a hex fingerprint normalized over kind, repo, and summary whitespace.
#[must_use]
pub fn snag_fingerprint(kind: SnagKind, repo: &str, summary: &str) -> String {
    let normalized_summary = summary.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
    let canonical = format!("{}:{}:{}", kind.as_str(), repo.trim().to_ascii_lowercase(), normalized_summary);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in canonical.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Deduplicates `input` in SQLite and opens a triaged issue on `tracker` the first time it appears.
///
/// # Errors
///
/// Returns an error if SQLite storage or remote issue creation fails.
pub fn report_snag(
    ledger: &dyn LedgerStore,
    tracker: Option<&dyn IssueTracker>,
    input: &SnagInput,
) -> Result<SnagReportOutcome> {
    let fingerprint = snag_fingerprint(input.kind, &input.repo, &input.summary);
    let mut record = ledger.upsert_snag(&fingerprint, input)?;
    let mut created_issue = None;

    if record.github_issue_number.is_none()
        && let Some(issue_tracker) = tracker
    {
        let title_prefix = match input.kind {
            SnagKind::Repair => "[self-repair]",
            SnagKind::Improvement => "[self-improvement]",
        };
        let short_summary = single_line_summary(&input.summary, 72);
        let title = format!("{title_prefix} {short_summary}");
        let body = render_snag_issue_body(&record);
        let (priority, issue_type) = match input.kind {
            SnagKind::Repair => (Priority::P1, IssueType::Bug),
            SnagKind::Improvement => (Priority::P2, IssueType::Enhancement),
        };
        let draft = IssueDraft {
            title,
            body,
            priority,
            issue_type: Some(issue_type),
            labels: vec![format!("snag:{}", input.kind.as_str())],
            ready_for_triage: true,
        };
        let issue_id = issue_tracker.create_issue(&draft)?;
        let num = issue_id.telemetry_number();
        if num > 0 {
            ledger.link_snag_issue(&fingerprint, num)?;
            record.github_issue_number = Some(num);
        }
        created_issue = Some(issue_id);
    }

    Ok(SnagReportOutcome { record, created_issue })
}

fn render_snag_issue_body(record: &SnagRecord) -> String {
    let hypothesis =
        record.hypothesis.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("No hypothesis provided yet.");
    SNAG_ISSUE_TEMPLATE
        .replace("{{summary}}", &record.summary)
        .replace("{{repo}}", &record.repo)
        .replace("{{model}}", &record.model)
        .replace("{{kind}}", record.kind.as_str())
        .replace("{{hypothesis}}", hypothesis)
        .replace("{{occurrences}}", &record.occurrences.to_string())
        .replace("{{fingerprint}}", &record.fingerprint)
}

fn single_line_summary(summary: &str, max_chars: usize) -> String {
    let joined = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = joined.chars().count();
    if count <= max_chars {
        joined
    } else {
        let prefix: String = joined.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{prefix}...")
    }
}

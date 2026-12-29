//! Agent friction reporting (`egregore report`) feeding self-repair and self-improvement loops.

use std::fmt;

use egregore_factory_rules::config::SnagPriorities;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::fingerprint::fnv1a_64;
use egregore_factory_rules::ports::{IssueDraft, IssueId, IssueTracker, LedgerStore, SnagInput, SnagKind, SnagRecord};
use egregore_factory_rules::template::fill;
use egregore_factory_rules::templates::FoundTemplate;
use egregore_factory_rules::text::one_line;
use egregore_factory_rules::triage::issue_rules::IssueType;

/// Where a snag's issue is filed.
#[derive(Clone, Copy)]
pub struct SnagDestination<'a> {
    pub tracker: &'a dyn IssueTracker,
    /// The priority of each kind of snag, as a position in the tracker's list.
    pub priorities: SnagPriorities,
    /// The `snag` template that the issue's body fills in.
    pub template: &'a FoundTemplate,
}

impl fmt::Debug for SnagDestination<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnagDestination").field("priorities", &self.priorities).finish_non_exhaustive()
    }
}

/// Outcome of recording a snag locally and optionally filing an issue for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnagReportOutcome {
    pub record: SnagRecord,
    pub created_issue: Option<IssueId>,
    /// The placeholders that the created issue shows as written, because egregore does not fill them in.
    pub unfilled_placeholders: Vec<String>,
}

/// Computes a stable 64-bit FNV-1a hex fingerprint normalized over kind, repo, and summary whitespace.
#[must_use]
pub fn snag_fingerprint(kind: SnagKind, repo: &str, summary: &str) -> String {
    let normalized_summary = one_line(summary).to_ascii_lowercase();
    let canonical = format!("{}:{}:{}", kind.as_str(), repo.trim().to_ascii_lowercase(), normalized_summary);
    format!("{:016x}", fnv1a_64(canonical.as_bytes()))
}

/// Deduplicates `input` in SQLite and opens an issue at `destination` the first time it appears.
///
/// The issue waits unqueued until someone writes its acceptance criteria and queues it for triage.
///
/// # Errors
///
/// Returns an error if SQLite storage or remote issue creation fails.
pub fn report_snag(
    ledger: &dyn LedgerStore,
    destination: Option<SnagDestination<'_>>,
    input: &SnagInput,
) -> Result<SnagReportOutcome> {
    let fingerprint = snag_fingerprint(input.kind, &input.repo, &input.summary);
    let mut record = ledger.upsert_snag(&fingerprint, input)?;
    let mut created_issue = None;
    let mut unfilled_placeholders = Vec::new();

    if record.github_issue_number.is_none()
        && let Some(SnagDestination { tracker, priorities, template }) = destination
    {
        let title_prefix = match input.kind {
            SnagKind::Repair => "[self-repair]",
            SnagKind::Improvement => "[self-improvement]",
        };
        let short_summary = single_line_summary(&input.summary, 72);
        let title = format!("{title_prefix} {short_summary}");
        let body = render_snag_issue_body(template.text(), &record);
        let (priority, issue_type) = match input.kind {
            SnagKind::Repair => (priorities.repair, IssueType::Bug),
            SnagKind::Improvement => (priorities.improvement, IssueType::Enhancement),
        };
        let draft = IssueDraft {
            title,
            body,
            priority,
            issue_type: Some(issue_type),
            labels: vec![format!("snag:{}", input.kind.as_str())],
            ready_for_triage: false,
        };
        let issue_id = tracker.create_issue(&draft)?;
        let num = issue_id.telemetry_number();
        if num > 0 {
            ledger.link_snag_issue(&fingerprint, num)?;
            record.github_issue_number = Some(num);
        }
        created_issue = Some(issue_id);
        unfilled_placeholders = template.unfilled_placeholders().into_iter().map(str::to_owned).collect();
    }

    Ok(SnagReportOutcome { record, created_issue, unfilled_placeholders })
}

fn render_snag_issue_body(template: &str, record: &SnagRecord) -> String {
    let hypothesis = suspected_cause(record.hypothesis.as_deref());
    fill(
        template,
        &[
            ("summary", &record.summary),
            ("repo", &record.repo),
            ("model", &record.model),
            ("kind", record.kind.as_str()),
            ("hypothesis", &hypothesis),
            ("occurrences", &record.occurrences.to_string()),
            ("fingerprint", &record.fingerprint),
        ],
    )
}

/// Labels a hypothesis as the reporter's unverified inference, so the maintainer never reads it as a finding.
fn suspected_cause(hypothesis: Option<&str>) -> String {
    match hypothesis.filter(|text| !text.trim().is_empty()) {
        Some(text) => format!("The reporting agent's inference, not verified:\n{text}"),
        None => "No hypothesis provided yet.".to_owned(),
    }
}

fn single_line_summary(summary: &str, max_chars: usize) -> String {
    let joined = one_line(summary);
    let count = joined.chars().count();
    if count <= max_chars {
        joined
    } else {
        let prefix: String = joined.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{prefix}...")
    }
}

#[cfg(test)]
mod tests {
    use egregore_factory_rules::ports::{SnagKind, SnagRecord};
    use egregore_factory_rules::templates::SNAG;

    use super::render_snag_issue_body;

    fn record(hypothesis: Option<&str>) -> SnagRecord {
        SnagRecord {
            fingerprint: "0123456789abcdef".into(),
            kind: SnagKind::Repair,
            repo: "acme/widgets".into(),
            model: "claude-sonnet".into(),
            summary: "cargo is not on PATH in daemon-launched shells".into(),
            hypothesis: hypothesis.map(str::to_owned),
            occurrences: 1,
            github_issue_number: None,
            updated_at: "2026-12-09T00:00:00Z".into(),
        }
    }

    #[test]
    fn snag_issue_holds_only_what_the_reporting_agent_saw_and_suspects() {
        // Setup
        let snag = SnagRecord { occurrences: 3, ..record(Some("rustup installs no proxies")) };

        // Execute
        let body = render_snag_issue_body(SNAG.shipped(), &snag);

        // Assert
        assert_eq!(
            body,
            "# Description
cargo is not on PATH in daemon-launched shells

Observed by the reporting agent, `claude-sonnet`, and filed before the maintainer reviewed it.

Source repository: `acme/widgets`
Kind: `repair`

# Suspected Cause
The reporting agent's inference, not verified:
rustup installs no proxies

# Reproduction & Context
- Occurrences recorded in ledger: `3`
- Fingerprint: `0123456789abcdef`
"
        );
    }

    #[test]
    fn snag_issue_without_a_hypothesis_says_so_without_calling_it_an_inference() {
        // Setup
        let snag = record(None);

        // Execute
        let body = render_snag_issue_body(SNAG.shipped(), &snag);

        // Assert
        assert!(body.contains("# Suspected Cause\nNo hypothesis provided yet."), "{body}");
        assert!(!body.contains("inference"), "{body}");
    }
}

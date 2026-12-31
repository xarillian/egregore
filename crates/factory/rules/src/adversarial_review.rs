//! The review of a change by another agent before its pull request opens: its reports, who reviews, and when the reviews
//! have ended.

use std::fmt;
use std::num::NonZeroU32;

use crate::config::{AdversarialReviewConfig, Reviewer, ReviewerPair};
use crate::daemon::DaemonConfig;
use crate::daemon::roles::PoolEntry;
use crate::error::{Error, Result};
use crate::fingerprint::fnv1a_64;
use crate::ports::{IssueId, RepoId};
use crate::text::one_line;

/// The largest report that a reviewer can submit, in bytes.
pub const MAX_REPORT_BYTES: usize = 64 * 1024;

/// The work of one claim of an issue. A new claim of the same issue is a new change with its own reviews.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ClaimedChange {
    pub repo: RepoId,
    pub issue: IssueId,
    pub episode: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReviewId {
    pub change: ClaimedChange,
    /// Starts at 1 in each change.
    pub number: u32,
}

impl fmt::Display for ReviewId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { change: ClaimedChange { repo, issue, episode }, number } = self;
        write!(f, "{repo} {issue} episode {episode} review {number}")
    }
}

/// An agent by the harness and the model it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentModel {
    pub harness: String,
    /// `None` when the harness picked its own model.
    pub model: Option<String>,
}

impl fmt::Display for AgentModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.model {
            Some(model) => write!(f, "{}/{model}", self.harness),
            None => f.write_str(&self.harness),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewState {
    /// The implementing agent asked for it, and no reviewer has started.
    Requested,
    Running,
    Reported,
    /// The operator skipped it, and with it every later review of the change.
    Skipped,
    /// The change no longer needs it.
    Withdrawn,
}

impl ReviewState {
    const ALL: [Self; 5] = [Self::Requested, Self::Running, Self::Reported, Self::Skipped, Self::Withdrawn];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::Running => "running",
            Self::Reported => "reported",
            Self::Skipped => "skipped",
            Self::Withdrawn => "withdrawn",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == text)
    }

    /// Returns whether the review still waits for its report.
    #[must_use]
    pub const fn is_open(self) -> bool {
        matches!(self, Self::Requested | Self::Running)
    }
}

/// The answer with which the operator skips a review and every later one of its change.
pub const SKIP_REVIEW: &str = "Skip the review";

/// Why a review cannot go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewCase {
    Stalled,
    ClosedWithoutReport,
    DidNotStart,
    UsageLimit,
    /// No reviewer that the settings name has a harness with slots.
    NoSlots,
}

impl ReviewCase {
    pub const ALL: [Self; 5] =
        [Self::Stalled, Self::ClosedWithoutReport, Self::DidNotStart, Self::UsageLimit, Self::NoSlots];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stalled => "stalled",
            Self::ClosedWithoutReport => "closed_without_report",
            Self::DidNotStart => "did_not_start",
            Self::UsageLimit => "usage_limit",
            Self::NoSlots => "no_slots",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|case| case.as_str() == text)
    }

    /// Returns the answer that lets the review go on. The other one is [`SKIP_REVIEW`].
    #[must_use]
    pub const fn first_option(self) -> &'static str {
        match self {
            Self::Stalled | Self::ClosedWithoutReport | Self::DidNotStart => "Start a new reviewer",
            Self::UsageLimit => "Wait for the reset",
            Self::NoSlots => "Keep waiting",
        }
    }

    /// Returns whether the review goes on by itself once the case is over.
    #[must_use]
    pub const fn ends_by_itself(self) -> bool {
        matches!(self, Self::UsageLimit | Self::NoSlots)
    }
}

/// The open question to the operator about a review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewQuestion {
    pub thread: String,
    pub case: ReviewCase,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeReview {
    pub id: ReviewId,
    pub branch: String,
    pub commit: String,
    /// The agent that asked for the review.
    pub author: AgentModel,
    /// `None` until a reviewer starts.
    pub reviewer: Option<AgentModel>,
    /// The terminal of the last reviewer that started.
    pub terminal: Option<String>,
    pub state: ReviewState,
    /// The passes in a row in which the reviewer did not start.
    pub failed_starts: u32,
    pub question: Option<ReviewQuestion>,
    /// The case that the operator let the review wait for, until another reviewer starts.
    pub answered_case: Option<ReviewCase>,
    /// When the implementing agent heard how the review ended (Unix epoch seconds).
    pub delivered_at: Option<u64>,
    /// When the reviewer's terminal was closed and its copy removed (Unix epoch seconds).
    pub closed_at: Option<u64>,
    pub findings: Vec<Finding>,
}

impl ChangeReview {
    /// Returns whether the implementing agent waits for this review.
    #[must_use]
    pub const fn holds_change(&self) -> bool {
        self.delivered_at.is_none()
    }

    fn unanswered(&self) -> impl Iterator<Item = FindingId> + '_ {
        self.findings.iter().filter(|finding| finding.answer.is_none()).map(|finding| finding.id)
    }
}

/// The ID of a finding, written `<review>.<number>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct FindingId {
    pub review: u32,
    pub number: u32,
}

impl FindingId {
    /// # Errors
    ///
    /// Returns [`Error::Validation`] for text that is not two numbers with a dot between them.
    pub fn parse(text: &str) -> Result<Self> {
        let numbers = text
            .split_once('.')
            .and_then(|(review, number)| Some(Self { review: review.parse().ok()?, number: number.parse().ok()? }));
        numbers.filter(|id| id.to_string() == text).ok_or_else(|| {
            Error::Validation(format!("`{text}` is not the ID of a finding: write it as the report does, such as 1.2"))
        })
    }
}

impl fmt::Display for FindingId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.review, self.number)
    }
}

/// A finding as the reviewer wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportedFinding {
    pub title: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub id: FindingId,
    pub reported: ReportedFinding,
    pub answer: Option<FindingAnswer>,
}

/// What the implementing agent decided about a finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindingAnswer {
    ActedOn,
    Declined { reason: String },
}

/// Reads a report, in which each `##` heading outside a code block starts a finding.
///
/// # Errors
///
/// Returns [`Error::Validation`] when the report is larger than [`MAX_REPORT_BYTES`], has text before its first finding or
/// no finding at all, or has a finding without a title or text, or with a title that [`check_quotable`] refuses.
pub fn parse_report(report: &str) -> Result<Vec<ReportedFinding>> {
    if report.len() > MAX_REPORT_BYTES {
        return Err(Error::Validation(format!("the report is larger than {} KiB", MAX_REPORT_BYTES / 1024)));
    }
    let mut findings: Vec<(&str, Vec<&str>)> = Vec::new();
    let mut fence = None;
    for line in report.lines().map(str::trim_end) {
        match (heading(line).filter(|_| fence.is_none()), findings.last_mut()) {
            (Some(title), _) => findings.push((title, Vec::new())),
            (None, Some((_, text))) => text.push(line),
            (None, None) if line.trim().is_empty() => {}
            (None, None) => {
                return Err(Error::Validation(format!(
                    "the report starts with \"{line}\": start each finding with a `##` heading and write nothing before the \
                     first one"
                )));
            }
        }
        fence = fence_after(fence, line);
    }
    if findings.is_empty() {
        return Err(Error::Validation(
            "the report has no finding: start each one with a `##` heading, or use --no-findings".to_owned(),
        ));
    }
    findings.into_iter().map(|(title, text)| reported_finding(title, &text)).collect()
}

fn heading(line: &str) -> Option<&str> {
    let title = line.strip_prefix("##")?;
    (title.is_empty() || title.starts_with(char::is_whitespace)).then(|| title.trim())
}

/// A code block's fence, by its character and length.
type Fence = (char, usize);

/// Returns the fence that is open after `line`, when `open` was open before it.
fn fence_after(open: Option<Fence>, line: &str) -> Option<Fence> {
    let line = line.trim_start();
    let written = line.chars().next().filter(|mark| ['`', '~'].contains(mark)).map(|mark| {
        let length = line.chars().take_while(|ch| *ch == mark).count();
        ((mark, length), line.chars().skip(length).collect::<String>())
    });
    let written = written.filter(|((_, length), _)| *length >= 3);
    match (open, written) {
        (Some((mark, length)), Some(((closing, closing_length), rest)))
            if mark == closing && closing_length >= length && rest.trim().is_empty() =>
        {
            None
        }
        // Backticks after the fence make the line inline code.
        (None, Some((fence, rest))) if fence.0 == '~' || !rest.contains('`') => Some(fence),
        (open, _) => open,
    }
}

fn reported_finding(title: &str, text: &[&str]) -> Result<ReportedFinding> {
    if title.is_empty() {
        return Err(Error::Validation("a finding has no title after its `##`".to_owned()));
    }
    check_quotable(title)?;
    let is_written = |line: &&str| !line.is_empty();
    let (Some(first), Some(last)) = (text.iter().position(is_written), text.iter().rposition(is_written)) else {
        return Err(Error::Validation(format!("the finding \"{title}\" does not say where the problem is")));
    };
    Ok(ReportedFinding { title: title.to_owned(), text: text[first..=last].join("\n") })
}

/// Writes `findings` as the report that [`parse_report`] reads.
#[must_use]
pub fn render_report(findings: &[ReportedFinding]) -> String {
    let sections: Vec<String> =
        findings.iter().map(|ReportedFinding { title, text }| format!("## {title}\n\n{text}")).collect();
    sections.join("\n\n")
}

/// Writes `findings` for the implementing agent, each under a heading with its ID.
#[must_use]
pub fn render_findings(findings: &[Finding]) -> String {
    let named: Vec<ReportedFinding> = findings
        .iter()
        .map(|Finding { id, reported, .. }| ReportedFinding {
            title: format!("{id} {}", reported.title),
            text: reported.text.clone(),
        })
        .collect();
    render_report(&named)
}

/// Checks text that egregore quotes in a pull request, where a login would notify its owner and a closing keyword would
/// close an issue.
///
/// # Errors
///
/// Returns [`Error::Validation`] when `text` mentions a login with `@`, or has a closing keyword before an issue reference.
pub fn check_quotable(text: &str) -> Result<()> {
    if mentions_login(text) {
        return Err(Error::Validation(format!(
            "\"{text}\" can end up in a pull request: write the name without its `@`"
        )));
    }
    if closes_issue(text) {
        return Err(Error::Validation(format!(
            "\"{text}\" can end up in a pull request and would close an issue there: write it without the closing keyword"
        )));
    }
    Ok(())
}

fn mentions_login(text: &str) -> bool {
    let around_signs = text.split('@').zip(text.split('@').skip(1));
    around_signs.into_iter().any(|(before, after)| {
        !before.ends_with(|ch: char| ch.is_ascii_alphanumeric() || ch == '_')
            && after.starts_with(|ch: char| ch.is_ascii_alphanumeric())
    })
}

fn closes_issue(text: &str) -> bool {
    const KEYWORDS: [&str; 9] =
        ["close", "closes", "closed", "fix", "fixes", "fixed", "resolve", "resolves", "resolved"];
    // Keep the scheme of a URL in one word, although a colon can end the keyword.
    let text = text.replace("://", "//");
    let words: Vec<&str> = text.split(|ch: char| ch.is_whitespace() || ch == ':').filter(|w| !w.is_empty()).collect();
    words.windows(2).any(|pair| {
        let keyword = pair[0].trim_matches(|ch: char| !ch.is_ascii_alphanumeric());
        KEYWORDS.iter().any(|closing| keyword.eq_ignore_ascii_case(closing)) && is_issue_reference(pair[1])
    })
}

/// Returns whether `word` is such as `#12`, `acme/app#12`, `OPS-7`, or the URL of an issue.
fn is_issue_reference(word: &str) -> bool {
    let is_number = |text: &str| text.starts_with(|ch: char| ch.is_ascii_digit());
    let word = word.trim_start_matches(|ch: char| !ch.is_ascii_alphanumeric() && ch != '#');
    let by_key = word.split_once('-').is_some_and(|(key, number)| {
        !key.is_empty() && key.chars().all(|ch| ch.is_ascii_alphanumeric()) && is_number(number)
    });
    let by_url = ["/issues/", "/issue/", "/work_items/"].iter().any(|path| word.contains(path));
    by_key || by_url || word.split_once('#').is_some_and(|(_, number)| is_number(number))
}

/// What a change needs before its pull request can open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewsState {
    AwaitsRequest {
        number: u32,
    },
    AwaitsReport {
        number: u32,
    },
    AwaitsAnswers {
        findings: Vec<FindingId>,
    },
    /// The reviews have ended and every finding has an answer.
    Ended,
}

impl fmt::Display for ReviewsState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AwaitsRequest { number } => write!(f, "review {number} was not requested"),
            Self::AwaitsReport { number } => write!(f, "review {number} has no report"),
            Self::AwaitsAnswers { findings } => {
                let ids: Vec<String> = findings.iter().map(ToString::to_string).collect();
                write!(f, "these findings have no answer: {}", ids.join(", "))
            }
            Self::Ended => f.write_str("the reviews have ended"),
        }
    }
}

/// Returns what a change with `reviews`, oldest first, still needs when it gets at most `limit` reports.
#[must_use]
pub fn reviews_state(reviews: &[ChangeReview], limit: NonZeroU32) -> ReviewsState {
    if let Some(open) = reviews.iter().find(|review| review.state.is_open()) {
        return ReviewsState::AwaitsReport { number: open.id.number };
    }
    let findings: Vec<FindingId> = reviews.iter().flat_map(ChangeReview::unanswered).collect();
    if !findings.is_empty() {
        return ReviewsState::AwaitsAnswers { findings };
    }
    next_review(reviews, limit).map_or(ReviewsState::Ended, |number| ReviewsState::AwaitsRequest { number })
}

/// Returns the number of the review that is due once every review in `reviews` has ended and every finding has an answer, or
/// `None` when the reviews of the change have ended.
#[must_use]
pub fn next_review(reviews: &[ChangeReview], limit: NonZeroU32) -> Option<u32> {
    let reports: Vec<&ChangeReview> = reports(reviews).collect();
    let is_skipped = reviews.iter().any(|review| review.state == ReviewState::Skipped);
    let found_nothing = reports.last().is_some_and(|review| review.findings.is_empty());
    let number = u32::try_from(reports.len()).unwrap_or(u32::MAX).saturating_add(1);
    (!is_skipped && !found_nothing && number <= limit.get()).then_some(number)
}

fn reports(reviews: &[ChangeReview]) -> impl Iterator<Item = &ChangeReview> {
    reviews.iter().filter(|review| review.state == ReviewState::Reported)
}

/// Returns the reviewers with slots that the settings allow for a change of `author`, the name of a harness.
#[must_use]
pub fn reviewers_of(settings: &AdversarialReviewConfig, machine: &DaemonConfig, author: &str) -> Vec<PoolEntry> {
    let pairs = match settings.reviewer_of(author) {
        Reviewer::Pair(pair) => vec![pair],
        Reviewer::Random if settings.random.is_empty() => {
            machine.harnesses.iter().map(|pool| ReviewerPair { harness: pool.name.clone(), model: None }).collect()
        }
        Reviewer::Random => settings.random.clone(),
    };
    pairs.iter().filter_map(|pair| machine.reviewer_entry(pair)).collect()
}

/// Returns what reviews the change of `author`, the name of a harness, in review `id`. The same settings always give the same
/// reviewer. `None` when no reviewer that the settings name has a harness with slots.
#[must_use]
pub fn choose_reviewer(
    settings: &AdversarialReviewConfig,
    machine: &DaemonConfig,
    author: &str,
    id: &ReviewId,
) -> Option<PoolEntry> {
    let mut entries = reviewers_of(settings, machine, author);
    let count = u64::try_from(entries.len()).ok()?;
    let picked = fnv1a_64(id.to_string().as_bytes()).checked_rem(count)?;
    Some(entries.swap_remove(usize::try_from(picked).ok()?))
}

/// Returns the `## Adversarial review` section of a pull request, or `None` when every finding was acted on and no review was
/// skipped.
#[must_use]
pub fn pull_request_section(reviews: &[ChangeReview]) -> Option<String> {
    let mut lines: Vec<String> = reviews.iter().flat_map(declined_findings).collect();
    lines.extend(
        reviews.iter().find(|review| review.state == ReviewState::Skipped).map(|skipped| skip_line(reviews, skipped)),
    );
    (!lines.is_empty()).then(|| format!("## Adversarial review\n\n{}", lines.join("\n")))
}

fn declined_findings(review: &ChangeReview) -> impl Iterator<Item = String> + '_ {
    review.findings.iter().filter_map(|Finding { id, reported, answer }| {
        let Some(FindingAnswer::Declined { reason }) = answer else { return None };
        let found_by = review.reviewer.as_ref().map_or_else(String::new, |by| format!(", found by {by}"));
        Some(format!("- Declined {id}, \"{}\"{found_by}: {}", quoted(&reported.title), quoted(reason)))
    })
}

/// Returns `text` on one line and without an HTML comment, which could pass for one of egregore's markers.
fn quoted(text: &str) -> String {
    one_line(text).replace("<!--", "&lt;!--")
}

fn skip_line(reviews: &[ChangeReview], skipped: &ChangeReview) -> String {
    let Some(last) = reports(reviews).last() else {
        return "- The operator skipped this review. No other agent reviewed this change.".to_owned();
    };
    format!(
        "- The operator skipped review {} and every later one. Review {} covered commit `{}`. No other agent reviewed the \
         commits after it.",
        skipped.id.number, last.id.number, last.commit
    )
}

#[cfg(test)]
mod tests;

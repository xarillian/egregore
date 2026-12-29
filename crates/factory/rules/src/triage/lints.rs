//! What the decision-model lints found in a change, the `Lints` commit status that carries it, and the report comment on
//! the pull request.

use std::collections::BTreeMap;

use crate::config::{ForgeKind, LintResult, LintThresholds};
use crate::error::{Error, Result};
use crate::ports::{
    ClassifierAnswer, CodeForge, ReportComment, STATUS_DESCRIPTION_MAX_CHARS, StatusState, StatusVerdict,
};
use crate::triage::classifiers::{Lint, sum_selected_probabilities};
use crate::triage::review_rules::SignOff;

/// Name of the commit status that carries the lints' verdict.
pub const LINTS: &str = "Lints";

/// Opens the report comment, before the head SHA the report is about.
pub const LINT_REPORT_MARKER: &str = "<!-- egregore:lints ";

/// Opens the description of a failed lint. CI repair starts for no other description.
const FAILED: &str = "Lints failed: ";

/// Opens the description of a held change.
const HELD: &str = "Held for the operator: ";

/// What one lint found in a change.
#[derive(Debug, Clone, PartialEq)]
pub struct LintVerdict {
    pub name: String,
    /// The model's top choice.
    pub answer: String,
    /// Summed probability of the lint's `merges_on` choices.
    pub confidence: f64,
    /// Lowest confidence that passes, or `None` when no threshold passes.
    pub passes_at: Option<f64>,
    pub result: LintResult,
    pub instructions: String,
}

impl LintVerdict {
    /// Returns the answer and confidence, such as `restates; passing choices 0.57, needs 0.80`.
    #[must_use]
    pub fn detail(&self) -> String {
        let detail = format!("{}; passing choices {:.2}", self.answer, self.confidence);
        match self.passes_at {
            Some(passes_at) if self.result != LintResult::Pass => format!("{detail}, needs {passes_at:.2}"),
            Some(_) | None => detail,
        }
    }
}

/// Judges each lint's answer against its own thresholds, or else `defaults`.
///
/// # Errors
///
/// Returns [`Error::Classifier`] when the model gave no answer for a lint.
pub fn score_lints<'a>(
    lints: impl IntoIterator<Item = (&'a String, &'a Lint)>,
    answers: &BTreeMap<String, ClassifierAnswer>,
    defaults: &LintThresholds,
) -> Result<Vec<LintVerdict>> {
    lints
        .into_iter()
        .map(|(name, lint)| {
            let answer = answers
                .get(name)
                .ok_or_else(|| Error::Classifier(format!("the model gave no answer for lint `{name}`")))?;
            let thresholds = lint.thresholds.as_ref().unwrap_or(defaults);
            let confidence = sum_selected_probabilities(Some(&answer.probabilities), &lint.rubric.merges_on);
            Ok(LintVerdict {
                name: name.clone(),
                answer: answer.choice.clone(),
                confidence,
                passes_at: thresholds.passes_at(),
                result: thresholds.judge(confidence),
                instructions: lint.rubric.instructions.clone(),
            })
        })
        .collect()
}

/// What the `Lints` status says about a head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LintStatus {
    Passed,
    Warned(Vec<String>),
    Failed(Vec<String>),
    Held(Vec<String>),
    /// No file of the change is left for any lint to judge.
    NothingApplies,
    Approved,
    /// The lints could not be judged, for the reason given.
    Unanswered(String),
    /// The change, of the size given, is more than the model judges in one request.
    TooLarge(String),
}

impl LintStatus {
    /// Returns the status `verdicts` add up to, naming the lints that got the worst result.
    #[must_use]
    pub fn of(verdicts: &[LintVerdict]) -> Self {
        let Some(worst) = worst_result(verdicts) else {
            return Self::NothingApplies;
        };
        let names = verdicts.iter().filter(|verdict| verdict.result == worst).map(|v| v.name.clone()).collect();
        match worst {
            LintResult::Pass => Self::Passed,
            LintResult::Warn => Self::Warned(names),
            LintResult::Hold => Self::Held(names),
            LintResult::Fail => Self::Failed(names),
        }
    }

    /// Returns the state the forge gets. A held or oversized change stays pending, since it waits for the maintainer.
    #[must_use]
    pub const fn state(&self) -> StatusState {
        match self {
            Self::Passed | Self::Warned(_) | Self::NothingApplies | Self::Approved => StatusState::Success,
            Self::Failed(_) | Self::Unanswered(_) => StatusState::Failure,
            Self::Held(_) | Self::TooLarge(_) => StatusState::Pending,
        }
    }

    /// Returns the status description, cut to the length a forge accepts. The cut may drop names but never the words
    /// that open the description, which say which kind of status it is.
    #[must_use]
    pub fn description(&self) -> String {
        let description = match self {
            Self::Passed => "Lints pass".to_owned(),
            Self::Warned(names) => format!("Lints pass with warnings: {}", names.join(", ")),
            Self::Failed(names) => format!("{FAILED}{}", names.join(", ")),
            Self::Held(names) => format!("{HELD}{}", names.join(", ")),
            Self::NothingApplies => "No lint applies to this change".to_owned(),
            Self::Approved => SignOff::ApprovedByMaintainer.verdict().to_owned(),
            Self::Unanswered(cause) => format!("The decision model could not answer: {}", one_line(cause)),
            Self::TooLarge(size) => format!("Too large for the decision model: {size}"),
        };
        description.chars().take(STATUS_DESCRIPTION_MAX_CHARS).collect()
    }
}

/// Returns the worst result of any verdict, or `None` when there are none.
#[must_use]
pub fn worst_result(verdicts: &[LintVerdict]) -> Option<LintResult> {
    verdicts.iter().map(|verdict| verdict.result).max()
}

/// Returns the report comments on pull request `number` that a trusted CI actor wrote, newest first.
///
/// # Errors
///
/// Returns an error when the forge cannot list the comments.
pub fn trusted_reports(
    forge: &dyn CodeForge,
    kind: ForgeKind,
    maintainer: &str,
    number: u64,
) -> Result<Vec<ReportComment>> {
    let mut comments = forge.report_comments(number, LINT_REPORT_MARKER)?;
    comments.retain(|comment| comment.is_from_triage(kind, maintainer));
    comments.reverse();
    Ok(comments)
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Returns whether `status`, read from a `Lints` status, says a lint failed, which CI repair hands to an agent.
#[must_use]
pub fn is_lint_failure(status: &StatusVerdict) -> bool {
    // GitLab names the state `failed` where GitHub and Forgejo name it `failure`.
    matches!(status.state.as_str(), "failure" | "failed") && status.description.starts_with(FAILED)
}

/// Returns whether `status`, read from a `Lints` status, holds the change for the operator.
#[must_use]
pub fn is_lint_hold(status: &StatusVerdict) -> bool {
    status.state == "pending" && status.description.starts_with(HELD)
}

/// Writes the report on `head_sha`: each lint that did not pass with its result, answer, confidence, threshold, and
/// instructions, or a line saying there is none.
#[must_use]
pub fn lint_report(head_sha: &str, verdicts: &[LintVerdict]) -> String {
    let heading = format!("{LINT_REPORT_MARKER}{head_sha} -->\n### Lints on {head_sha}");
    let findings: Vec<String> =
        verdicts.iter().filter(|verdict| verdict.result != LintResult::Pass).map(finding).collect();
    let body = match (findings.is_empty(), verdicts.is_empty()) {
        (false, _) => findings.join("\n\n"),
        (true, false) => "Every lint passes.".to_owned(),
        (true, true) => "No lint applies to this change.".to_owned(),
    };
    format!("{heading}\n\n{body}")
}

fn finding(verdict: &LintVerdict) -> String {
    let LintVerdict { name, answer, confidence, passes_at, result, instructions } = verdict;
    let threshold = passes_at.map_or_else(|| "no confidence passes".to_owned(), |at| format!("{at:.2} passes"));
    format!(
        "#### `{name}`: {}\n\n- Answer: `{answer}`\n- Confidence: {confidence:.2}\n- Threshold: {threshold}\n\n{}",
        result.as_str(),
        instructions.trim()
    )
}

/// Returns whether `body` is a lint report.
#[must_use]
pub fn is_lint_report(body: &str) -> bool {
    body.starts_with(LINT_REPORT_MARKER)
}

/// Returns what the lint report `body` says below its marker, when the marker names `head_sha`.
#[must_use]
pub fn report_on_head<'a>(body: &'a str, head_sha: &str) -> Option<&'a str> {
    let text = body.strip_prefix(LINT_REPORT_MARKER)?.strip_prefix(head_sha)?.strip_prefix(" -->")?;
    Some(text.trim())
}

#[cfg(test)]
mod tests {
    use crate::ports::StatusSource;
    use std::collections::BTreeMap;

    use proptest::prelude::*;

    use super::{
        LintStatus, LintVerdict, is_lint_failure, is_lint_hold, is_lint_report, lint_report, report_on_head,
        score_lints,
    };
    use crate::config::{LintResult, LintThresholds};
    use crate::ports::{ClassifierAnswer, StatusVerdict};
    use crate::triage::classifiers::Lint;

    fn verdict(name: &str, result: LintResult) -> LintVerdict {
        LintVerdict {
            name: name.to_owned(),
            answer: "restates".to_owned(),
            confidence: 0.57,
            passes_at: Some(0.8),
            result,
            instructions: "Does a comment restate the code?".to_owned(),
        }
    }

    /// Returns `status` as a forge reads it back.
    fn read_back(status: &LintStatus) -> StatusVerdict {
        let state = status.state().as_str().to_owned();
        StatusVerdict { state, description: status.description(), source: StatusSource::Forge(None) }
    }

    #[test]
    fn a_report_lists_each_lint_that_did_not_pass_and_reads_back_only_for_its_head() {
        // Setup
        let verdicts = [verdict("comments", LintResult::Fail), verdict("names", LintResult::Pass)];

        // Execute
        let report = lint_report("abc123", &verdicts);
        let text = report_on_head(&report, "abc123").expect("report on its head");

        // Assert
        for part in ["`comments`: fail", "`restates`", "0.57", "0.80", "Does a comment restate the code?"] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(!text.contains("names"), "{text}");
        assert_eq!(report_on_head(&report, "abc12"), None);
        assert_eq!(report_on_head(&report, "def456"), None);
    }

    #[test]
    fn an_unanswered_status_is_neither_a_failed_lint_nor_a_hold() {
        let status = read_back(&LintStatus::Unanswered("model\nunreachable".to_owned()));

        assert_eq!(status.description, "The decision model could not answer: model unreachable");
        assert!(!status.passed() && !is_lint_failure(&status) && !is_lint_hold(&status));
    }

    proptest! {
        #[test]
        fn any_set_of_results_writes_a_status_that_reads_back_as_the_worst_of_them(
            results in prop::collection::vec(
                (".{0,200}", prop::sample::select(vec![
                    LintResult::Pass, LintResult::Warn, LintResult::Hold, LintResult::Fail,
                ])),
                1..6,
            ),
        ) {
            // Setup
            let verdicts: Vec<LintVerdict> = results.iter().map(|(name, result)| verdict(name, *result)).collect();
            let worst = results.iter().map(|(_, result)| *result).max();

            // Execute
            let status = read_back(&LintStatus::of(&verdicts));
            let kind = (status.passed(), is_lint_hold(&status), is_lint_failure(&status));

            // Assert
            let expected = match worst {
                Some(LintResult::Hold) => (false, true, false),
                Some(LintResult::Fail) => (false, false, true),
                Some(LintResult::Pass | LintResult::Warn) | None => (true, false, false),
            };
            prop_assert_eq!(kind, expected);
            prop_assert!(status.description.chars().count() <= 140);
        }
    }

    #[test]
    fn each_lint_is_judged_by_its_own_thresholds_or_the_projects() {
        // Setup
        let rubric = "instructions: Restated?\ncriteria:\n  clean: No.\n  restates: Yes.\nmerges_on: [clean]\n";
        let lenient =
            format!("{rubric}thresholds:\n  - {{at_least: 0.5, result: pass}}\n  - {{at_least: 0, result: fail}}\n");
        let lints: BTreeMap<String, Lint> = [("lenient", lenient.as_str()), ("strict", rubric)]
            .into_iter()
            .map(|(name, raw)| (name.to_owned(), serde_yaml_ng::from_str(raw).expect("lint")))
            .collect();
        let answer = ClassifierAnswer {
            choice: "clean".to_owned(),
            probabilities: BTreeMap::from([("clean".to_owned(), 0.6), ("restates".to_owned(), 0.4)]),
        };
        let answers = BTreeMap::from([("lenient".to_owned(), answer.clone()), ("strict".to_owned(), answer)]);

        // Execute
        let verdicts = score_lints(&lints, &answers, &LintThresholds::default()).expect("every lint answered");

        // Assert
        let judged: Vec<(String, String, LintResult)> =
            verdicts.iter().map(|verdict| (verdict.name.clone(), verdict.detail(), verdict.result)).collect();
        assert_eq!(
            judged,
            [
                ("lenient".to_owned(), "clean; passing choices 0.60".to_owned(), LintResult::Pass),
                ("strict".to_owned(), "clean; passing choices 0.60, needs 0.80".to_owned(), LintResult::Fail),
            ]
        );
    }

    #[test]
    fn status_names_only_the_lints_that_got_the_worst_result() {
        let verdicts = [verdict("comments", LintResult::Fail), verdict("names", LintResult::Warn)];

        assert_eq!(LintStatus::of(&verdicts).description(), "Lints failed: comments");
    }

    #[test]
    fn a_change_too_large_to_judge_is_pending_without_being_a_hold() {
        let status = read_back(&LintStatus::TooLarge("9000 code lines".to_owned()));

        assert_eq!(status.state, "pending");
        assert!(!is_lint_hold(&status) && !is_lint_failure(&status));
    }

    #[test]
    fn a_comment_is_a_lint_report_only_when_the_marker_opens_it() {
        let report = lint_report("abc123", &[]);

        assert!(is_lint_report(&report));
        assert!(!is_lint_report(&format!("> {report}")));
    }
}

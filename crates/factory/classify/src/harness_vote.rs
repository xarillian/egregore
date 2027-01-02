//! Local coding-CLI classifier adapter implementing [`ClassifierBackend`] via multi-sample voting.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::Deserialize;

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    ClassificationRequest, ClassificationResponse, ClassifierAnswer, ClassifierBackend, ClassifierUsage,
};
use egregore_factory_rules::template::fill;

use crate::child::{self, Finished};

// One answer from a coding CLI takes well under a minute, so this only stops a hung process.
const SAMPLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Evaluates classifier rubrics using a local CLI agent (such as `claude -p`) with N-sample voting.
#[derive(Debug, Clone)]
pub struct HarnessClassifierAdapter {
    command: Vec<String>,
    samples: NonZeroUsize,
    model: String,
    timeout: Duration,
}

impl HarnessClassifierAdapter {
    /// Creates an adapter invoking `command` `samples` times per classification request.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `command` is empty.
    pub fn new(command: Vec<String>, samples: NonZeroUsize, model: impl Into<String>) -> Result<Self> {
        if command.is_empty() {
            return Err(Error::Config("harness classifier command must not be empty".to_owned()));
        }
        Ok(Self { command, samples, model: model.into(), timeout: SAMPLE_TIMEOUT })
    }

    /// Returns this adapter stopping any sample that takes longer than `timeout`.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn run_once(&self, prompt: &str) -> Result<BTreeMap<String, String>> {
        let (program, args) = self
            .command
            .split_first()
            .ok_or_else(|| Error::Config("harness classifier command is empty".to_owned()))?;

        let child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| Error::Classifier(format!("failed to spawn `{program}`: {err}")))?;
        let stdout = child::finish(child, prompt.to_owned(), self.timeout)
            .and_then(Finished::into_stdout)
            .map_err(|detail| Error::Classifier(format!("`{program}` {detail}")))?;
        parse_answers_from_output(&stdout)
    }
}

impl ClassifierBackend for HarnessClassifierAdapter {
    fn label(&self) -> &str {
        "Harness"
    }

    fn evaluate(&self, request: &ClassificationRequest) -> Result<ClassificationResponse> {
        let prompt = build_classification_prompt(request)?;
        let mut votes = empty_ballot(request);
        for sample in 1..=self.samples.get() {
            let answers = self
                .run_once(&prompt)
                .map_err(|err| Error::Classifier(format!("harness sample {sample}/{} failed: {err}", self.samples)))?;
            cast(&mut votes, &answers)?;
        }
        Ok(ClassificationResponse {
            model: format!("harness:{}", self.model),
            usage: ClassifierUsage { input_tokens: 0 },
            answers: tally(votes, self.samples)?,
        })
    }
}

/// Vote count of each choice, by question.
type Votes = BTreeMap<String, BTreeMap<String, usize>>;

/// Returns every choice of every question in `request` with no votes.
fn empty_ballot(request: &ClassificationRequest) -> Votes {
    request
        .questions
        .iter()
        .map(|(name, question)| (name.clone(), question.criteria.keys().map(|key| (key.clone(), 0)).collect()))
        .collect()
}

/// Counts one sample's `answers`, refusing an answer that is missing or names no criteria key of its question.
fn cast(votes: &mut Votes, answers: &BTreeMap<String, String>) -> Result<()> {
    for (question_name, counts) in votes {
        let chosen = answers
            .get(question_name)
            .ok_or_else(|| Error::Classifier(format!("harness output omitted answer for `{question_name}`")))?;
        let counter = counts.get_mut(chosen).ok_or_else(|| {
            Error::Classifier(format!(
                "harness chose `{chosen}` for `{question_name}`, which is not a valid criteria key"
            ))
        })?;
        *counter += 1;
    }
    Ok(())
}

/// Turns vote counts over `samples` runs into each question's top choice and choice probabilities.
fn tally(votes: Votes, samples: NonZeroUsize) -> Result<BTreeMap<String, ClassifierAnswer>> {
    let total = usize_to_f64(samples.get())?;
    votes
        .into_iter()
        .map(|(question_name, counts)| {
            let choice = most_voted(&counts);
            let probabilities = counts
                .into_iter()
                .map(|(choice_key, count)| Ok((choice_key, usize_to_f64(count)? / total)))
                .collect::<Result<_>>()?;
            Ok((question_name, ClassifierAnswer { choice, probabilities }))
        })
        .collect()
}

/// Returns the choice with the most votes, breaking ties toward the first key.
fn most_voted(counts: &BTreeMap<String, usize>) -> String {
    // max_by_key keeps the last of equal maxima, so walk the keys backwards.
    counts.iter().rev().max_by_key(|(_, count)| **count).map_or_else(String::new, |(key, _)| key.clone())
}

const CLASSIFY_PROMPT_TEMPLATE: &str = include_str!("prompts/classify_prompt.md");

fn build_classification_prompt(request: &ClassificationRequest) -> Result<String> {
    let state_json = serde_json::to_string_pretty(&request.state)
        .map_err(|err| Error::Classifier(format!("failed to serialize classifier state: {err}")))?;

    let mut questions = String::new();
    for (name, question) in &request.questions {
        questions.push_str(&format!("\n- Question `{name}`: {}\n  Allowed choices:\n", question.instructions));
        for (key, desc) in &question.criteria {
            questions.push_str(&format!("  - `{key}`: {desc}\n"));
        }
    }

    Ok(fill(CLASSIFY_PROMPT_TEMPLATE, &[("questions", questions.trim_end()), ("state_json", &state_json)]))
}

#[derive(Debug, Deserialize)]
struct DirectAnswersEnvelope {
    answers: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct ClaudeResultEnvelope {
    result: serde_json::Value,
}

fn parse_answers_from_output(stdout: &str) -> Result<BTreeMap<String, String>> {
    let trimmed = stdout.trim();
    if let Ok(direct) = serde_json::from_str::<DirectAnswersEnvelope>(trimmed) {
        return Ok(direct.answers);
    }

    if let Ok(claude_env) = serde_json::from_str::<ClaudeResultEnvelope>(trimmed) {
        if let Ok(direct) = serde_json::from_value::<DirectAnswersEnvelope>(claude_env.result.clone()) {
            return Ok(direct.answers);
        }
        if let Some(inner_text) = claude_env.result.as_str() {
            return extract_answers_from_text(inner_text);
        }
    }

    extract_answers_from_text(trimmed)
}

fn extract_answers_from_text(text: &str) -> Result<BTreeMap<String, String>> {
    for candidate in balanced_json_objects(text) {
        if let Ok(direct) = serde_json::from_str::<DirectAnswersEnvelope>(candidate) {
            return Ok(direct.answers);
        }
    }
    Err(Error::Classifier(format!(
        "could not parse `{{\"answers\": ...}}` JSON from harness output: {}",
        text.chars().take(200).collect::<String>()
    )))
}

fn balanced_json_objects(text: &str) -> Vec<&str> {
    let mut slices = Vec::new();
    let mut start: Option<usize> = None;
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;

    for (idx, ch) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        match ch {
            '"' if start.is_some() => in_string = true,
            '{' => {
                if depth == 0 {
                    start = Some(idx);
                }
                depth += 1;
            }
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0
                    && let Some(open_idx) = start.take()
                    && let Some(slice) = text.get(open_idx..=idx)
                {
                    slices.push(slice);
                }
            }
            _ => {}
        }
    }

    slices
}

fn usize_to_f64(value: usize) -> Result<f64> {
    let u = u32::try_from(value).map_err(|err| Error::Classifier(format!("sample count out of range: {err}")))?;
    Ok(f64::from(u))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::num::NonZeroUsize;

    use std::time::Duration;

    use super::{HarnessClassifierAdapter, Votes, cast, parse_answers_from_output, tally};

    fn shell(script: &str) -> HarnessClassifierAdapter {
        let command = ["sh", "-c", script].map(str::to_owned).to_vec();
        HarnessClassifierAdapter::new(command, NonZeroUsize::MIN, "claude").expect("harness")
    }

    #[test]
    fn a_command_that_fails_before_it_reads_the_prompt_reports_its_own_error() {
        // Setup
        let prompt = "x".repeat(1 << 20);

        // Execute
        let err = shell("echo 'not logged in' >&2; exit 3").run_once(&prompt).expect_err("exit 3").to_string();

        // Assert
        assert!(err.contains("exit status: 3") && err.contains("not logged in"), "{err}");
    }

    #[test]
    fn a_command_that_never_answers_is_stopped_at_the_time_limit() {
        // Setup
        let harness = shell("exec sleep 60").with_timeout(Duration::from_millis(50));

        // Execute
        let err = harness.run_once("prompt").expect_err("no answer").to_string();

        // Assert
        assert!(err.contains("gave no answer within 50ms") && err.contains("stopped it"), "{err}");
    }

    #[test]
    fn tally_picks_the_most_voted_choice_and_breaks_ties_toward_the_first_key() {
        // Setup
        let votes = Votes::from([
            ("scope".to_owned(), BTreeMap::from([("bounded".to_owned(), 1), ("unbounded".to_owned(), 3)])),
            ("tie".to_owned(), BTreeMap::from([("no".to_owned(), 2), ("yes".to_owned(), 2)])),
        ]);

        // Execute
        let answers = tally(votes, NonZeroUsize::new(4).expect("four samples")).expect("tally");

        // Assert
        assert_eq!(answers["scope"].choice, "unbounded");
        assert_eq!(
            answers["scope"].probabilities,
            BTreeMap::from([("bounded".to_owned(), 0.25), ("unbounded".to_owned(), 0.75)])
        );
        assert_eq!(answers["tie"].choice, "no");
    }

    #[test]
    fn a_sample_choosing_outside_the_criteria_is_refused_without_counting() {
        // Setup
        let mut votes = Votes::from([("scope".to_owned(), BTreeMap::from([("bounded".to_owned(), 0)]))]);
        let answers = BTreeMap::from([("scope".to_owned(), "sideways".to_owned())]);

        // Execute
        let outcome = cast(&mut votes, &answers);

        // Assert
        assert!(outcome.is_err());
        assert_eq!(votes["scope"]["bounded"], 0);
    }

    #[test]
    fn extracts_answers_from_raw_fenced_and_claude_json_outputs() {
        // Setup
        let raw = r#"{"answers":{"scope":"bounded","open_questions":"no"}}"#;
        let fenced = "Here is the verdict:\n```json\n{\"answers\":{\"scope\":\"unbounded\"}}\n```\n";
        let claude_envelope = r#"{"type":"result","result":"```json\n{\"answers\":{\"diff\":\"same_intent\"}}\n```"}"#;

        // Execute
        let parsed_raw = parse_answers_from_output(raw).expect("raw json");
        let parsed_fenced = parse_answers_from_output(fenced).expect("fenced json");
        let parsed_claude = parse_answers_from_output(claude_envelope).expect("claude envelope");

        // Assert
        assert_eq!(parsed_raw.get("scope").map(String::as_str), Some("bounded"));
        assert_eq!(parsed_fenced.get("scope").map(String::as_str), Some("unbounded"));
        assert_eq!(parsed_claude.get("diff").map(String::as_str), Some("same_intent"));
    }
}

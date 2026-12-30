//! `egregore config propose`: asks an agent that reads a project to propose answers to questions about its settings, for
//! Setup on the Config page.

use std::collections::BTreeSet;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use egregore_factory_rules::error::{Error, Result};
use egregore_swarm_runtime::git::checkout_root;

use crate::setup_agent::{ask_setup_agent, no_harness};
use crate::wiring::load_optional_daemon_config;

#[derive(Args)]
pub(crate) struct ProposeArgs {
    /// Folder in the project's git repository. The project does not have to be in the machine config.
    folder: PathBuf,
    /// The questions as JSON: `[{"id": "tracker", "question": "Where do its issues live?", "answers": ["GitHub"]}]`.
    #[arg(long, value_parser = parse_questions)]
    questions: Questions,
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`).
    #[arg(long)]
    config: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(transparent)]
struct Questions(Vec<Question>);

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Question {
    id: String,
    question: String,
    /// The only answers that a proposal may give.
    answers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Proposal {
    id: String,
    answer: String,
    reason: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Proposals<P> {
    proposals: Vec<P>,
}

fn parse_questions(json: &str) -> std::result::Result<Questions, String> {
    serde_json::from_str(json).map_err(|err| err.to_string())
}

pub(super) fn handle_propose(args: &ProposeArgs) -> Result<ExitCode> {
    let root = checkout_root(&args.folder)?;
    let config = load_optional_daemon_config(args.config.as_deref())?.ok_or_else(no_harness)?;
    let Questions(questions) = &args.questions;
    let answer = ask_setup_agent(&config, &root, &listed(questions))?;
    let proposals = proposals_in(&answer, questions).ok_or_else(|| {
        Error::Validation("the agent gave its proposals in a form that egregore cannot read".to_owned())
    })?;
    let json = serde_json::to_string(&Proposals { proposals })
        .map_err(|err| Error::Validation(format!("cannot write the proposals as JSON: {err}")))?;
    writeln!(io::stdout().lock(), "{json}")?;
    Ok(ExitCode::SUCCESS)
}

/// Returns `questions` as a Markdown list, each with its answers below it.
fn listed(questions: &[Question]) -> String {
    let item = |question: &Question| {
        let answers = question.answers.iter().map(|answer| format!("\n  - `{answer}`")).collect::<String>();
        format!("- `{}`: {}{answers}", question.id, question.question)
    };
    questions.iter().map(item).collect::<Vec<_>>().join("\n")
}

/// Returns the proposals of the last JSON object in `text` with a list of them, or `None` without one. Skips a list in
/// which no proposal can be read. Leaves out a proposal that cannot be read, one that answers no question of `questions`
/// with one of its answers, and every proposal after the first for one question.
fn proposals_in(text: &str, questions: &[Question]) -> Option<Vec<Proposal>> {
    let given = text.rmatch_indices('{').find_map(|(start, _)| {
        let (_, rest) = text.split_at(start);
        // A proposal that the agent wrote can have any form, such as an answer that is `null`.
        let mut values = serde_json::Deserializer::from_str(rest).into_iter::<Proposals<Value>>();
        let Proposals { proposals } = values.next()?.ok()?;
        let readable: Vec<Proposal> = proposals.iter().filter_map(|given| Proposal::deserialize(given).ok()).collect();
        (proposals.is_empty() || !readable.is_empty()).then_some(readable)
    })?;
    let is_offered = |proposal: &Proposal| {
        questions.iter().any(|question| question.id == proposal.id && question.answers.contains(&proposal.answer))
    };
    let mut answered = BTreeSet::new();
    let kept = given.into_iter().filter(|proposal| is_offered(proposal) && answered.insert(proposal.id.clone()));
    Some(kept.collect())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use proptest::prelude::*;

    use super::{Proposal, Proposals, Question, proposals_in};

    fn proposal(id: &str, answer: &str, reason: &str) -> Proposal {
        Proposal { id: id.to_owned(), answer: answer.to_owned(), reason: reason.to_owned() }
    }

    fn tracker() -> Question {
        Question {
            id: "tracker".to_owned(),
            question: "Where do its issues live?".to_owned(),
            answers: vec!["GitHub".to_owned(), "Linear".to_owned()],
        }
    }

    #[test]
    fn the_last_object_with_proposals_is_read_after_other_text() {
        // Setup
        let text = "The form is {\"proposals\": []}, and {this is prose.\n```json\n{\"proposals\": [{\"id\": \
                    \"tracker\", \"answer\": \"Linear\", \"reason\": \"The README links {ENG-1}.\"}]}\n```\n{}";

        // Execute
        let proposals = proposals_in(text, &[tracker()]);

        // Assert
        assert_eq!(proposals, Some(vec![proposal("tracker", "Linear", "The README links {ENG-1}.")]));
        assert_eq!(proposals_in("I found nothing.", &[tracker()]), None);
    }

    #[test]
    fn the_first_allowed_proposal_for_a_question_is_kept() {
        // Setup
        let given = [("tracker", "Jira"), ("spec", "Yes"), ("tracker", "GitHub"), ("tracker", "Linear")];
        let proposals = given.map(|(id, answer)| proposal(id, answer, "")).to_vec();
        let text = serde_json::to_string(&Proposals { proposals }).expect("json");

        // Execute
        let kept = proposals_in(&text, &[tracker()]);

        // Assert
        assert_eq!(kept, Some(vec![proposal("tracker", "GitHub", "")]));
    }

    #[test]
    fn a_malformed_proposal_leaves_the_others_and_is_an_error_only_alone() {
        // Setup
        let malformed = r#"{"id": "spec", "answer": null, "reason": "No evidence."}"#;
        let mixed = format!(
            r#"{{"proposals": [{malformed}, {{"id": "tracker", "answer": "GitHub", "reason": "The origin."}}]}}"#
        );
        let alone = format!(r#"{{"proposals": [{malformed}]}}"#);
        let last = format!("{mixed} I had written: {alone}");

        // Execute
        let [mixed, alone, last] = [mixed, alone, last].map(|text| proposals_in(&text, &[tracker()]));

        // Assert
        let readable = Some(vec![proposal("tracker", "GitHub", "The origin.")]);
        assert_eq!(mixed, readable);
        assert_eq!(alone, None);
        assert_eq!(last, readable);
    }

    /// Few names, so that proposals often name a question and an answer that exist.
    fn name() -> impl Strategy<Value = String> {
        "[a-c]"
    }

    fn questions() -> impl Strategy<Value = Vec<Question>> {
        let question = (name(), prop::collection::vec(name(), 0..3));
        let question = question.prop_map(|(id, answers)| Question { id, question: String::new(), answers });
        prop::collection::vec(question, 0..4)
    }

    /// Text around an object of proposals, or text alone.
    fn model_text() -> impl Strategy<Value = String> {
        let proposals = prop::collection::vec((name(), name(), any::<String>()), 0..6);
        let object = proposals.prop_map(|given| {
            let proposals = given.iter().map(|(id, answer, reason)| proposal(id, answer, reason)).collect();
            serde_json::to_string(&Proposals { proposals }).expect("json")
        });
        (any::<String>(), prop::option::of(object), any::<String>())
            .prop_map(|(before, object, after)| format!("{before}{}{after}", object.unwrap_or_default()))
    }

    proptest! {
        #[test]
        fn every_proposal_answers_an_asked_question_with_one_of_its_answers_and_no_question_has_two(
            text in model_text(),
            questions in questions(),
        ) {
            // Execute
            let proposals = proposals_in(&text, &questions).unwrap_or_default();

            // Assert
            for given in &proposals {
                prop_assert!(questions.iter().any(|asked| asked.id == given.id && asked.answers.contains(&given.answer)));
            }
            let answered: BTreeSet<&str> = proposals.iter().map(|given| given.id.as_str()).collect();
            prop_assert_eq!(answered.len(), proposals.len());
        }
    }
}

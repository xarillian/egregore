//! The questions servitors put to the aeon, worded for its session.

use std::collections::BTreeSet;

use crate::ports::{AnswerFrom, AskedQuestion, Letter, OpenRequest, RequestKind};
use crate::template::fill;

const QUESTION_MESSAGE: &str = include_str!("daemon/prompts/question_message.md").trim_ascii_end();

/// Returns the news that `request` waits on the aeon, or `None` when it waits on the operator. Each `remind_minutes`
/// that pass without an answer make it news again, or never when `remind_minutes` is `None`.
#[must_use]
pub fn question_letter(request: &OpenRequest, remind_minutes: Option<u64>, now_epoch_secs: u64) -> Option<Letter> {
    let RequestKind::Question(asked @ AskedQuestion { with: AnswerFrom::Aeon, .. }) = &request.kind else {
        return None;
    };
    let waited = now_epoch_secs.saturating_sub(request.asked_at) / 60;
    let reminder = remind_minutes.and_then(|every| waited.checked_div(every)).unwrap_or(0);
    let mut letter = Letter {
        id: request.id.clone(),
        subject: request.id.clone(),
        about: format!("a question from {}", request.agent),
        text: question_text(request, asked),
        addressees: BTreeSet::new(),
    };
    if reminder > 0 {
        letter.id = format!("{} reminder {reminder}", request.id);
        letter.about = format!("{}, unanswered for {waited} minutes", letter.about);
        letter.text = format!("Unanswered for {waited} minutes. {}", letter.text);
    }
    Some(letter)
}

fn question_text(request: &OpenRequest, asked: &AskedQuestion) -> String {
    let work = format!("{} {}", asked.repo, asked.issue);
    fill(
        QUESTION_MESSAGE,
        &[
            ("agent", &request.agent),
            ("work", work.trim_end()),
            ("question", &asked.question),
            ("why", &asked.why),
            ("id", &request.id),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(with: AnswerFrom) -> OpenRequest {
        OpenRequest {
            id: "q-3".to_owned(),
            agent: "42-ldthmrgp".to_owned(),
            asked_at: 600,
            kind: RequestKind::Question(AskedQuestion {
                repo: "acme/app".to_owned(),
                issue: "#42".to_owned(),
                question: "Which pull requests count as external?".to_owned(),
                why: "The criterion does not say.".to_owned(),
                with,
            }),
        }
    }

    #[test]
    fn a_question_is_news_again_after_each_stall_window_without_an_answer() {
        // Setup
        let question = asked(AnswerFrom::Aeon);

        // Execute
        let ids: Vec<String> = [600, 600 + 29 * 60, 600 + 30 * 60, 600 + 65 * 60]
            .into_iter()
            .filter_map(|now| question_letter(&question, Some(30), now))
            .map(|letter| letter.id)
            .collect();

        // Assert
        assert_eq!(ids, ["q-3", "q-3", "q-3 reminder 1", "q-3 reminder 2"]);
    }

    #[test]
    fn a_question_names_who_asks_and_how_to_answer() {
        // Setup
        let question = asked(AnswerFrom::Aeon);

        // Execute
        let letter = question_letter(&question, None, 90_000).expect("letter");

        // Assert
        assert_eq!((letter.id.as_str(), letter.about.as_str()), ("q-3", "a question from 42-ldthmrgp"));
        for part in ["42-ldthmrgp", "acme/app #42", "external?", "does not say", "egregore divine reply q-3"] {
            assert!(letter.text.contains(part), "{part} in {}", letter.text);
        }
    }

    #[test]
    fn a_question_the_operator_has_is_no_news_to_the_aeon() {
        // Setup
        let question = asked(AnswerFrom::Operator);

        // Execute
        let letter = question_letter(&question, Some(30), 90_000);

        // Assert
        assert_eq!(letter, None);
    }
}

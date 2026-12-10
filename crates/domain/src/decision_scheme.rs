//! The one scheme a pending decision is shown in: its parts, their labels, and their order.

/// Labels of a decision's parts, in the order every display shows them.
pub const QUESTION: &str = "Question";
pub const ISSUE: &str = "Issue";
pub const WHY_NOW: &str = "Why now";
pub const OPTIONS: &str = "Options";
pub const RECOMMENDATION: &str = "Recommendation";
pub const BACKGROUND: &str = "Background";

/// Pending decision as the maintainer reads it, wherever it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecisionScheme<'a> {
    pub question: &'a str,
    /// Issue in display form, such as `acme/app #12`.
    pub issue: &'a str,
    pub why: &'a str,
    pub options: &'a [String],
    pub recommendation: &'a str,
    pub background: &'a str,
}

/// Body of one labelled part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartBody<'a> {
    Text(&'a str),
    Numbered(&'a [String]),
}

/// One labelled part of a decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecisionPart<'a> {
    pub label: &'static str,
    pub body: PartBody<'a>,
}

impl<'a> DecisionScheme<'a> {
    /// Returns the decision's non-empty parts in scheme order. Rows asked before `why` existed have no Why now part.
    #[must_use]
    pub fn parts(&self) -> Vec<DecisionPart<'a>> {
        let texts = [(QUESTION, self.question), (ISSUE, self.issue), (WHY_NOW, self.why)];
        let mut parts: Vec<DecisionPart<'a>> =
            texts.into_iter().filter_map(|(label, text)| text_part(label, text)).collect();
        if !self.options.is_empty() {
            parts.push(DecisionPart { label: OPTIONS, body: PartBody::Numbered(self.options) });
        }
        parts.extend(text_part(RECOMMENDATION, self.recommendation));
        parts.extend(text_part(BACKGROUND, self.background));
        parts
    }

    /// Renders the parts as plain text lines, with options numbered one per line.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for part in self.parts() {
            match part.body {
                PartBody::Text(text) => lines.push(format!("{}: {text}", part.label)),
                PartBody::Numbered(items) => {
                    lines.push(format!("{}:", part.label));
                    lines.extend(items.iter().enumerate().map(|(index, item)| format!("  {}. {item}", index + 1)));
                }
            }
        }
        lines
    }
}

fn text_part<'a>(label: &'static str, text: &'a str) -> Option<DecisionPart<'a>> {
    let text = text.trim();
    (!text.is_empty()).then_some(DecisionPart { label, body: PartBody::Text(text) })
}

#[cfg(test)]
mod tests {
    use super::{DecisionScheme, PartBody};

    fn options() -> Vec<String> {
        vec!["Use SQLite".to_owned(), "Use JSON".to_owned()]
    }

    #[test]
    fn a_decision_reads_question_issue_why_options_recommendation_then_background() {
        let options = options();
        let scheme = DecisionScheme {
            question: "Where do answers live?",
            issue: "acme/app #12",
            why: "The pane needs a store",
            options: &options,
            recommendation: "Use SQLite",
            background: "The ledger is SQLite already.",
        };

        let lines = scheme.lines();

        assert_eq!(
            lines,
            [
                "Question: Where do answers live?",
                "Issue: acme/app #12",
                "Why now: The pane needs a store",
                "Options:",
                "  1. Use SQLite",
                "  2. Use JSON",
                "Recommendation: Use SQLite",
                "Background: The ledger is SQLite already.",
            ]
        );
    }

    #[test]
    fn empty_parts_are_left_out_rather_than_shown_blank() {
        let scheme = DecisionScheme {
            question: "Old question?",
            issue: "acme/app #3",
            why: "  ",
            options: &[],
            recommendation: "",
            background: "",
        };

        let labels: Vec<&str> = scheme.parts().iter().map(|part| part.label).collect();

        assert_eq!(labels, ["Question", "Issue"]);
        assert_eq!(scheme.parts()[0].body, PartBody::Text("Old question?"));
    }
}

//! What waits on the maintainer, read from the JSON that `egregore decision list` and `egregore spec pending` print,
//! which the Herdr decision panes read too.

use egregore_domain::daemon_log::MaintainerAsk;
use serde::Deserialize;

/// The three kinds of thing that wait on the maintainer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Decision,
    Approval,
    SpecReview,
}

impl Kind {
    pub(crate) const ALL: [Self; 3] = [Self::Decision, Self::Approval, Self::SpecReview];

    /// The kind's shape, which rides in every chip beside its colour.
    pub(crate) const fn glyph(self) -> &'static str {
        match self {
            Self::Decision => "■",
            Self::Approval => "▲",
            Self::SpecReview => "●",
        }
    }

    /// The kind's heading over its column in the queue.
    pub(crate) const fn heading(self) -> &'static str {
        match self {
            Self::Decision => "decisions",
            Self::Approval => "approvals",
            Self::SpecReview => "specs",
        }
    }

    /// The word on the kind's chip in the log.
    pub(crate) const fn singular(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Approval => "approval",
            Self::SpecReview => "spec",
        }
    }

    /// The noun on the kind's chip in the log and on the open item.
    pub(crate) const fn noun(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Approval => "approval",
            Self::SpecReview => "spec review",
        }
    }
}

impl From<MaintainerAsk> for Kind {
    fn from(ask: MaintainerAsk) -> Self {
        match ask {
            MaintainerAsk::Decision => Self::Decision,
            MaintainerAsk::Approval => Self::Approval,
            MaintainerAsk::SpecReview => Self::SpecReview,
        }
    }
}

impl From<Kind> for MaintainerAsk {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Decision => Self::Decision,
            Kind::Approval => Self::Approval,
            Kind::SpecReview => Self::SpecReview,
        }
    }
}

/// How the maintainer answers an item.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Answerable {
    /// A decision or approval, answered with `egregore decision answer <id>`.
    Decision(u64),
    /// A spec review, answered with `egregore spec review <issue>` in the project's checkout.
    Spec { repo: String, issue: String },
}

/// One thing that waits on the maintainer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Item {
    pub(crate) kind: Kind,
    pub(crate) answer: Answerable,
    /// The repository, as `owner/name`.
    pub(crate) repo: String,
    /// The issue, such as `#423` or `ENG-12`.
    pub(crate) issue: String,
    pub(crate) title: String,
    /// When it started waiting, in Unix seconds, if the listing said.
    pub(crate) since: Option<u64>,
    /// The terminal that asked, or the spec agent.
    pub(crate) asker: String,
    pub(crate) question: String,
    /// What forced a decision now.
    pub(crate) why: String,
    pub(crate) background: String,
    pub(crate) options: Vec<String>,
    /// The option the asking agent recommends.
    pub(crate) recommendation: Option<String>,
    /// For an approval, each file and why the agent wants to change it.
    pub(crate) files: Vec<(String, String)>,
    pub(crate) spec_file: Option<String>,
}

/// Everything that waits, oldest first within each kind.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Queue {
    items: Vec<Item>,
}

impl Queue {
    /// Reads the output of `egregore decision list --format json` and `egregore spec pending --format json`.
    ///
    /// # Errors
    ///
    /// Returns the parser's message when either is not the JSON those commands print.
    pub fn from_json(decisions: &str, specs: &str) -> Result<Self, String> {
        let listing: DecisionListing =
            serde_json::from_str(decisions).map_err(|err| format!("decision list: {err}"))?;
        let specs: SpecListing = serde_json::from_str(specs).map_err(|err| format!("spec pending: {err}"))?;
        let mut items: Vec<Item> = listing.decisions.into_iter().map(DecisionJson::into_item).collect();
        items.extend(specs.specs.into_iter().map(SpecJson::into_item));
        items.sort_by_key(|item| (item.kind, item.since.unwrap_or(u64::MAX)));
        Ok(Self { items })
    }

    #[cfg(test)]
    pub(crate) fn of(items: Vec<Item>) -> Self {
        Self { items }
    }

    /// Returns the items of `kind`, oldest first.
    pub(crate) fn of_kind(&self, kind: Kind) -> impl Iterator<Item = &Item> {
        self.items.iter().filter(move |item| item.kind == kind)
    }

    pub(crate) fn count(&self, kind: Kind) -> usize {
        self.of_kind(kind).count()
    }

    pub(crate) fn items(&self) -> &[Item] {
        &self.items
    }

    /// Takes out the item answered by `answer`.
    pub(crate) fn remove(&mut self, answer: &Answerable) {
        self.items.retain(|item| &item.answer != answer);
    }
}

#[derive(Deserialize)]
struct DecisionListing {
    decisions: Vec<DecisionJson>,
}

#[derive(Deserialize)]
struct DecisionJson {
    id: u64,
    kind: String,
    #[serde(default)]
    repo: String,
    issue: String,
    issue_title: Option<String>,
    terminal: String,
    asked_at: String,
    question: String,
    #[serde(default)]
    background: String,
    #[serde(default)]
    options: Vec<String>,
    #[serde(default)]
    files: Vec<FileJson>,
    recommendation: Option<String>,
    #[serde(default)]
    parts: Vec<PartJson>,
}

#[derive(Deserialize)]
struct PartJson {
    label: String,
    text: Option<String>,
}

#[derive(Deserialize)]
struct FileJson {
    path: String,
    reason: String,
}

impl DecisionJson {
    fn into_item(self) -> Item {
        let kind = if self.kind == "approval" { Kind::Approval } else { Kind::Decision };
        Item {
            kind,
            answer: Answerable::Decision(self.id),
            repo: self.repo,
            issue: self.issue,
            title: self.issue_title.unwrap_or_else(|| self.question.clone()),
            since: parse_utc(&self.asked_at),
            asker: self.terminal,
            question: self.question,
            why: self
                .parts
                .into_iter()
                .find(|part| part.label == "Why now")
                .and_then(|part| part.text)
                .unwrap_or_default(),
            background: self.background,
            options: self.options,
            recommendation: self.recommendation,
            files: self.files.into_iter().map(|file| (file.path, file.reason)).collect(),
            spec_file: None,
        }
    }
}

#[derive(Deserialize)]
struct SpecListing {
    specs: Vec<SpecJson>,
}

#[derive(Deserialize)]
struct SpecJson {
    repo: String,
    issue: String,
    spec_file: Option<String>,
    agent: Option<String>,
    requested_at: String,
}

impl SpecJson {
    fn into_item(self) -> Item {
        Item {
            kind: Kind::SpecReview,
            title: format!("spec for {}", self.issue),
            answer: Answerable::Spec { repo: self.repo.clone(), issue: self.issue.clone() },
            repo: self.repo,
            issue: self.issue,
            since: parse_utc(&self.requested_at),
            asker: self.agent.unwrap_or_default(),
            question: String::new(),
            why: String::new(),
            background: String::new(),
            options: Vec::new(),
            recommendation: None,
            files: Vec::new(),
            spec_file: self.spec_file,
        }
    }
}

/// Reads `YYYY-MM-DDTHH:MM:SSZ`, the form `epoch_secs_to_iso` writes, as Unix seconds.
fn parse_utc(text: &str) -> Option<u64> {
    let number = |range: std::ops::Range<usize>| text.get(range).and_then(|digits| digits.parse::<i64>().ok());
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    let shifted = if month <= 2 { year - 1 } else { year };
    let era = shifted.div_euclid(400);
    let year_of_era = shifted - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    u64::try_from(days * 86_400 + hour * 3600 + minute * 60 + second).ok()
}

/// Returns how long something has waited, as `2h47`, `49m`, or `12s`.
pub(crate) fn waited(since: Option<u64>, now: u64) -> String {
    let Some(since) = since else {
        return String::new();
    };
    let secs = now.saturating_sub(since);
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        _ => format!("{}h{:02}", secs / 3600, secs % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::{Answerable, Kind, Queue, parse_utc, waited};

    const DECISIONS: &str = r##"{"ledger":"/l.db","decisions":[
        {"id":7,"kind":"approval","repo":"a/b","issue":"#461","issue_url":null,"issue_title":"status as json",
         "pull_request_url":null,"terminal":"t14","asked_at":"2026-12-13T06:00:00Z","question":"Edit Cargo.toml?",
         "background":"","options":[],"recommendation":"","files":[{"path":"Cargo.toml","reason":"add a port"}],
         "parts":[],"answer":null},
        {"id":3,"kind":"decision","repo":"a/b","issue":"#423","issue_url":null,"issue_title":null,
         "pull_request_url":null,"terminal":"t9b","asked_at":"2026-12-13T05:00:00Z","question":"Keep the alias?",
         "background":"Three prompts use it.","options":["Remove it","Keep it"],"recommendation":"Remove it",
         "files":[],"parts":[],"answer":null}]}"##;

    #[test]
    fn decisions_and_approvals_come_apart_by_kind_and_answer_by_id() {
        // Setup
        let specs = r#"{"ledger":"/l.db","specs":[]}"#;

        // Execute
        let queue = Queue::from_json(DECISIONS, specs).expect("parses");

        // Assert
        let decision = queue.of_kind(Kind::Decision).next().expect("a decision");
        let approval = queue.of_kind(Kind::Approval).next().expect("an approval");
        assert_eq!((decision.answer.clone(), decision.title.as_str()), (Answerable::Decision(3), "Keep the alias?"));
        assert_eq!(decision.options, ["Remove it", "Keep it"]);
        assert_eq!(approval.files, [("Cargo.toml".to_owned(), "add a port".to_owned())]);
        assert_eq!(queue.count(Kind::SpecReview), 0);
    }

    #[test]
    fn a_pending_spec_answers_by_repository_and_issue() {
        // Setup
        let specs = r##"{"ledger":"/l.db","specs":[{"repo":"a/b","issue":"#512","issue_url":null,"spec_file":".agents/specs/512.md","episode":1,
            "agent":"t11","requested_at":"2026-12-13T06:30:00Z","closes_at":"2026-12-13T07:00:00Z","seconds_left":60}]}"##;

        // Execute
        let queue = Queue::from_json(r#"{"ledger":"/l.db","decisions":[]}"#, specs).expect("parses");

        // Assert
        let review = queue.of_kind(Kind::SpecReview).next().expect("a review");
        assert_eq!(review.answer, Answerable::Spec { repo: "a/b".to_owned(), issue: "#512".to_owned() });
        assert_eq!(review.spec_file.as_deref(), Some(".agents/specs/512.md"));
    }

    #[test]
    fn utc_times_read_back_as_the_seconds_they_were_written_from() {
        // Setup
        let text = "2023-11-14T22:13:20Z";

        // Execute
        let secs = parse_utc(text);

        // Assert
        assert_eq!(secs, Some(1_700_000_000));
    }

    #[test]
    fn waits_read_in_seconds_then_minutes_then_hours_and_minutes() {
        // Setup
        let now = 10_000;

        // Execute
        let shown = [waited(Some(now - 12), now), waited(Some(now - 49 * 60), now), waited(Some(now - 9_420), now)];

        // Assert
        assert_eq!(shown, ["12s", "49m", "2h37"]);
    }
}

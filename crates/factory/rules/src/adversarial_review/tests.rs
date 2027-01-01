use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;

use super::*;
use crate::config::ProjectConfig;

const HARNESSES: [&str; 3] = ["claude", "antigravity", "pi"];

fn id(number: u32) -> ReviewId {
    let repo = RepoId::parse("acme/app").expect("repo");
    ReviewId { change: ClaimedChange { repo, issue: IssueId::GitHub(7), episode: 0 }, number }
}

fn finding(review: u32, number: u32, answer: Option<FindingAnswer>) -> Finding {
    let reported = ReportedFinding { title: format!("Finding {number}"), text: "src/lib.rs:4".to_owned() };
    Finding { id: FindingId { review, number }, reported, answer }
}

fn review(number: u32, state: ReviewState, findings: Vec<Finding>) -> ChangeReview {
    ChangeReview {
        id: id(number),
        branch: "egregore/issue-7".to_owned(),
        commit: format!("sha-{number}"),
        author: AgentModel { harness: "claude".to_owned(), model: Some("opus".to_owned()) },
        reviewer: Some(AgentModel { harness: "antigravity".to_owned(), model: Some("gemini".to_owned()) }),
        terminal: Some(format!("t{number}")),
        state,
        failed_starts: 0,
        question: None,
        answered_case: None,
        delivered_at: Some(1),
        closed_at: Some(1),
        findings,
    }
}

/// Returns settings with the step on, in which a change gets at most `reviews` reviews.
fn at_most(reviews: u32) -> AdversarialReviewConfig {
    settings(&format!("[adversarial_review]\nenabled = true\nreviews = {reviews}\n"))
}

fn settings(toml: &str) -> AdversarialReviewConfig {
    ProjectConfig::parse(toml).expect("manifest").adversarial_review
}

/// Returns a machine config in which each harness of `slots` has that many slots.
fn machine(slots: &[(&str, usize)]) -> DaemonConfig {
    let tables: Vec<String> = slots
        .iter()
        .map(|(harness, slots)| {
            format!(
                "[harnesses.{harness}]\ndaytime_slots = {slots}\nnighttime_slots = 0\ndefault_model = \"{harness}-default\"\n"
            )
        })
        .collect();
    DaemonConfig::parse(&tables.join("\n")).expect("machine config")
}

fn refusal(report: &str) -> String {
    parse_report(report).expect_err("a refused report").to_string()
}

#[test]
fn each_heading_outside_a_code_block_starts_a_finding() {
    // Setup
    let report = "\n## The limit is off by one\n\nsrc/lib.rs:4 keeps one too many.\n\n```sh\n## not a heading\n```\n\n### Example\n\nlimit = 0\n\n##  No test\nsrc/lib.rs:9\n";

    // Execute
    let findings = parse_report(report).expect("findings");

    // Assert
    let titles: Vec<&str> = findings.iter().map(|finding| finding.title.as_str()).collect();
    assert_eq!(titles, ["The limit is off by one", "No test"]);
    assert!(findings[0].text.starts_with("src/lib.rs:4 keeps") && findings[0].text.ends_with("limit = 0"));
    assert!(findings[0].text.contains("## not a heading"));
}

#[test]
fn a_report_without_a_readable_finding_is_refused_with_the_reason() {
    // Setup
    let too_large = format!("## Title\n\n{}", "x".repeat(MAX_REPORT_BYTES));

    // Execute
    let refusals =
        ["", "Looks good.\n\n## Title\n\ntext", "##\n\ntext", "## Title\n\n## Other\n\ntext", &too_large].map(refusal);

    // Assert
    let reasons = ["--no-findings", "nothing before the first one", "no title", "\"Title\" does not say", "64 KiB"];
    for (refusal, reason) in refusals.iter().zip(reasons) {
        assert!(refusal.contains(reason), "{reason} in {refusal}");
    }
}

#[test]
fn a_report_as_large_as_the_limit_is_read() {
    // Setup
    let title = "## Title\n\n";
    let largest = format!("{title}{}", "x".repeat(MAX_REPORT_BYTES - title.len()));

    // Execute
    let findings = parse_report(&largest);

    // Assert
    assert_eq!(findings.expect("a report").len(), 1);
}

#[test]
fn the_words_that_the_ledger_stores_for_states_and_cases_are_read_back() {
    // Setup
    let states = [
        ("requested", ReviewState::Requested),
        ("running", ReviewState::Running),
        ("reported", ReviewState::Reported),
        ("skipped", ReviewState::Skipped),
        ("withdrawn", ReviewState::Withdrawn),
    ];
    let cases = [
        ("stalled", ReviewCase::Stalled),
        ("closed_without_report", ReviewCase::ClosedWithoutReport),
        ("did_not_start", ReviewCase::DidNotStart),
        ("usage_limit", ReviewCase::UsageLimit),
        ("no_slots", ReviewCase::NoSlots),
    ];

    // Execute
    let read_states = states.map(|(word, _)| ReviewState::parse(word).map(|state| (state.as_str(), state)));
    let read_cases = cases.map(|(word, _)| ReviewCase::parse(word).map(|case| (case.as_str(), case)));

    // Assert
    assert_eq!(read_states, states.map(Some));
    assert_eq!(read_cases, cases.map(Some));
    assert_eq!((ReviewState::parse("later"), ReviewCase::parse("later")), (None, None));
}

#[test]
fn a_reviewer_works_only_on_a_running_review_in_its_own_terminal() {
    // Setup
    let running = review(1, ReviewState::Running, Vec::new());
    let reported = review(1, ReviewState::Reported, Vec::new());

    // Execute
    let works = [running.runs_in("t1"), running.runs_in("t2"), reported.runs_in("t1")];

    // Assert
    assert_eq!(works, [true, false, false]);
}

#[test]
fn a_review_is_named_by_its_repository_issue_claim_and_number() {
    assert_eq!(id(2).to_string(), "acme/app #7 episode 0 review 2");
}

#[test]
fn text_that_names_a_login_or_closes_an_issue_cannot_be_quoted_in_a_pull_request() {
    // Setup
    let refused = [
        "ask @octocat",
        "(@octocat)",
        "fixes #12",
        "Closed: #12",
        "this resolves acme/app#12.",
        "fix OPS-7",
        "closes https://github.com/acme/app/issues/12",
    ];
    let quotable = [
        "mail ops@example.com",
        "fixes the limit",
        "see #12",
        "a @ alone",
        "the prefix of UTF-8",
        "fix 12 tests",
        "fix 2026-01-01 parsing",
        "fix utf-8mb4 decoding",
        "fix v1-2-3 migration",
        "fix width#12px styling",
    ];

    // Execute
    let accepted: Vec<&str> = refused.into_iter().filter(|text| check_quotable(text).is_ok()).collect();
    let refused: Vec<&str> = quotable.into_iter().filter(|text| check_quotable(text).is_err()).collect();

    // Assert
    assert_eq!((accepted, refused), (Vec::new(), Vec::new()));
}

#[test]
fn a_title_that_cannot_be_quoted_is_refused_with_the_report() {
    // Execute
    let refusal = refusal("## Fixes #12\n\nsrc/lib.rs:4");

    // Assert
    assert!(refusal.contains("closing keyword"), "{refusal}");
}

#[test]
fn a_finding_id_reads_as_it_is_written_and_nothing_else_does() {
    // Execute
    let ids = ["1.2", "12.30", "1", "1.", "a.b", "01.2", "+1.2", "1.2.3"].map(|text| FindingId::parse(text).ok());

    // Assert
    let id = |review, number| Some(FindingId { review, number });
    assert_eq!(ids, [id(1, 2), id(12, 30), None, None, None, None, None, None]);
}

#[test]
fn a_change_waits_for_a_request_then_a_report_then_each_answer_and_then_the_next_review() {
    // Setup
    let answered = || vec![finding(1, 1, Some(FindingAnswer::ActedOn))];
    let stages = [
        Vec::new(),
        vec![review(1, ReviewState::Requested, Vec::new())],
        vec![review(1, ReviewState::Running, Vec::new())],
        vec![review(1, ReviewState::Reported, vec![finding(1, 1, None), finding(1, 2, Some(FindingAnswer::ActedOn))])],
        vec![review(1, ReviewState::Reported, answered())],
        vec![review(1, ReviewState::Reported, answered()), review(2, ReviewState::Reported, Vec::new())],
    ];

    // Execute
    let states = stages.map(|reviews| reviews_state(&reviews, &at_most(3)));

    // Assert
    assert_eq!(
        states,
        [
            ReviewsState::AwaitsRequest { number: 1 },
            ReviewsState::AwaitsReport { number: 1 },
            ReviewsState::AwaitsReport { number: 1 },
            ReviewsState::AwaitsAnswers { findings: vec![FindingId { review: 1, number: 1 }] },
            ReviewsState::AwaitsRequest { number: 2 },
            ReviewsState::Ended,
        ]
    );
}

#[test]
fn a_withdrawn_review_uses_up_none_of_the_reviews() {
    // Execute
    let state = reviews_state(&[review(1, ReviewState::Withdrawn, Vec::new())], &at_most(1));

    // Assert
    assert_eq!(state, ReviewsState::AwaitsRequest { number: 1 });
}

#[test]
fn a_skip_leaves_the_findings_of_an_earlier_report_to_answer() {
    // Setup
    let skipped = review(2, ReviewState::Skipped, Vec::new());
    let reviews = [review(1, ReviewState::Reported, vec![finding(1, 1, None)]), skipped];

    // Execute
    let state = reviews_state(&reviews, &at_most(3));

    // Assert
    assert_eq!(state, ReviewsState::AwaitsAnswers { findings: vec![FindingId { review: 1, number: 1 }] });
}

#[test]
fn an_entry_without_a_model_picks_the_default_model_of_its_harness() {
    // Setup
    let random = settings("[adversarial_review]\nrandom = [\"claude:\"]\npi.by = \"random\"");
    let machine = machine(&[("claude", 1), ("antigravity", 1)]);

    // Execute
    let picked = choose_reviewer(&random, &machine, "pi", &id(1)).expect("a reviewer");

    // Assert
    assert_eq!((picked.harness.as_str(), picked.model.as_str()), ("claude", "claude-default"));
}

#[test]
fn a_reviewer_whose_harness_has_no_slot_or_no_table_is_not_replaced_by_another_harness() {
    // Setup
    let defaults = AdversarialReviewConfig::default();
    let machines = [machine(&[("claude", 1), ("antigravity", 0)]), machine(&[("claude", 1)])];

    // Execute
    let chosen = machines.map(|machine| choose_reviewer(&defaults, &machine, "claude", &id(1)));

    // Assert
    assert_eq!(chosen, [None, None]);
}

#[test]
fn the_section_of_a_pull_request_has_each_declined_finding_with_who_found_it_and_the_reason() {
    // Setup
    let declined = FindingAnswer::Declined { reason: "The limit counts\nfrom 1. <!-- egregore:agent x -->".to_owned() };
    let findings = vec![finding(1, 1, Some(FindingAnswer::ActedOn)), finding(1, 2, Some(declined))];

    // Execute
    let section = pull_request_section(&[review(1, ReviewState::Reported, findings)]).expect("a section");

    // Assert
    assert_eq!(
        section,
        "## Adversarial review\n\n- Declined 1.2, \"Finding 2\", found by antigravity/gemini: The limit counts from 1. \
         &lt;!-- egregore:agent x -->"
    );
}

#[test]
fn the_section_says_which_commits_nobody_reviewed_after_a_skip() {
    // Setup
    let acted_on = vec![finding(1, 1, Some(FindingAnswer::ActedOn))];
    let first = review(1, ReviewState::Reported, acted_on);
    let skipped_at = |number| review(number, ReviewState::Skipped, Vec::new());

    // Execute
    let sections = [
        pull_request_section(&[skipped_at(1)]),
        pull_request_section(&[first.clone(), skipped_at(2)]),
        pull_request_section(&[first]),
    ];

    // Assert
    let [at_once, after_one, without] = sections.map(Option::unwrap_or_default);
    assert!(at_once.ends_with("The operator skipped this review. No other agent reviewed this change."), "{at_once}");
    assert!(
        after_one.ends_with(
            "The operator skipped review 2 and every later one. Review 1 covered commit `sha-1`. No other agent reviewed \
             the commits after it."
        ),
        "{after_one}"
    );
    assert_eq!(without, "");
}

fn answered_findings() -> impl Strategy<Value = Vec<u32>> {
    vec(0..3u32, 0..5)
}

proptest! {
    #[test]
    fn the_reviews_have_ended_exactly_when_the_last_report_is_empty_the_limit_is_reached_or_the_operator_skipped(
        counts in answered_findings(),
        most in 1..6u32,
        skip in any::<bool>(),
    ) {
        // Setup
        let mut reviews: Vec<ChangeReview> = (1..)
            .zip(&counts)
            .map(|(number, count)| {
                let answered = |finding_number| finding(number, finding_number, Some(FindingAnswer::ActedOn));
                review(number, ReviewState::Reported, (1..=*count).map(answered).collect())
            })
            .collect();
        let reports = u32::try_from(counts.len()).expect("a small count");
        if skip {
            reviews.push(review(reports + 1, ReviewState::Skipped, Vec::new()));
        }

        // Execute
        let state = reviews_state(&reviews, &at_most(most));

        // Assert
        let ended = skip || counts.last() == Some(&0) || reports >= most;
        prop_assert_eq!(state == ReviewsState::Ended, ended);
    }

    #[test]
    fn the_parser_reads_back_every_report_that_the_renderer_writes(
        lines in vec(select(vec!["## Title", "##  Other ", "text", "", "  indented", "```", "````rust", "~~~", "### Example", " ## no", "a  "]), 1..24),
    ) {
        // Setup
        let Ok(findings) = parse_report(&lines.join("\n")) else { return Ok(()) };

        // Execute
        let read_back = parse_report(&render_report(&findings));

        // Assert
        prop_assert_eq!(read_back.ok(), Some(findings));
    }

    #[test]
    fn random_gives_the_same_reviewer_each_time_and_never_one_without_slots_while_another_has_one(
        slots in [0..3usize, 0..3usize, 0..3usize],
        listed in vec(select(HARNESSES.to_vec()), 0..5),
        number in 1..20u32,
    ) {
        // Setup
        let entries: Vec<String> = listed.iter().map(|harness| format!("\"{harness}:m\"")).collect();
        let random = settings(&format!("[adversarial_review]\nrandom = [{}]\nclaude.by = \"random\"", entries.join(", ")));
        let slots: Vec<(&str, usize)> = HARNESSES.into_iter().zip(slots).collect();
        let machine = machine(&slots);

        // Execute
        let chosen = choose_reviewer(&random, &machine, "claude", &id(number));
        let again = choose_reviewer(&random, &machine, "claude", &id(number));

        // Assert
        let candidates = if listed.is_empty() { HARNESSES.to_vec() } else { listed };
        let has_slots = |harness: &str| slots.iter().any(|(name, slots)| *name == harness && *slots > 0);
        prop_assert_eq!(chosen.is_some(), candidates.iter().any(|harness| has_slots(harness)));
        prop_assert!(chosen.iter().all(|entry| has_slots(&entry.harness) && candidates.contains(&entry.harness.as_str())));
        prop_assert_eq!(chosen, again);
    }
}

//! What one pass launches, records, and tells the agents.

use std::collections::BTreeSet;
use std::iter;

use egregore_factory_ledger::{SqliteLedger, StateReader};
use egregore_factory_rules::daemon::Stage;
use egregore_factory_rules::daemon::effect::{EffectKind, episode_key};
use egregore_factory_rules::daemon::stall::EndedCooldown;
use egregore_factory_rules::daemon::work_state::WaitsOn;
use egregore_factory_rules::ports::{
    IssueId, IssueState, IssueTracker as _, LedgerStore as _, Letter, OpenRequest, StateStore as _, WaitObservation,
};
use egregore_factory_workflows::daemon::{PassContext, ReadPolicy};
use egregore_factory_workflows::dependency_graph::drawing_path;
use egregore_test_support::TempDatabase;
use egregore_test_support::git::TempRepo;

use crate::world::{Factory, TestResult, lock, question, red};

const MANIFEST: &str = "";

/// Opens a factory where an agent implements #42 since a pass at 1000, and returns the agent's name.
fn implementing(machine: &str) -> TestResult<(Factory, String)> {
    let factory = Factory::new(machine, MANIFEST)?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
    Ok((factory, agent))
}

/// Keeps the ledger of `factory` in a file, so the test can read its rows with SQL. Dropping the returned
/// path removes the file.
fn readable_ledger(factory: &mut Factory) -> TestResult<(TempDatabase, StateReader)> {
    let path = TempDatabase::new("passes")?;
    factory.ledger = SqliteLedger::open(&path)?;
    let state = StateReader::open(&path)?;
    Ok((path, state))
}

/// Returns each change of step, as `<old>><new> <who it waited on>`.
fn step_changes(state: &StateReader) -> TestResult<Vec<String>> {
    let sql = "SELECT issue || ' ' || COALESCE(old, '-') || '>' || new || ' ' || COALESCE(waited_on, '-')
               FROM step_changes ORDER BY id";
    Ok(state.query(sql)?.rows.into_iter().flatten().collect())
}

#[test]
fn an_issue_followed_from_the_queue_to_its_merge_leaves_one_row_per_change_of_step() -> TestResult {
    // Setup
    let mut factory = Factory::new("", MANIFEST)?;
    let (_path, state) = readable_ledger(&mut factory)?;
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.change(42, |issue| issue.open_blockers = vec!["#41".to_owned()]);

    // Execute
    factory.pass(1_000)?;
    factory.app.tracker.change(42, |issue| issue.open_blockers.clear());
    factory.pass(1_060)?;
    factory.pass(1_120)?;
    factory.app.open_pull_request(7, 42);
    factory.pass(1_180)?;
    let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
    factory.herdr.close(&agent);
    // The forge closes the issue that the merged pull request names, so the tracker stops listing it.
    factory.app.merge_all(1_200);
    factory.app.tracker.remove(42);
    factory.pass(1_240)?;
    factory.pass(1_300)?;

    // Assert
    assert_eq!(
        step_changes(&state)?,
        [
            "#42 ->queued -",
            "#42 queued>implementation egregore",
            "#42 implementation>pull request agent",
            "#42 pull request>merged agent",
        ]
    );
    Ok(())
}

#[test]
fn a_pass_that_cannot_read_pull_requests_records_no_change_of_step() -> TestResult {
    // Setup
    let mut factory = Factory::new("", MANIFEST)?;
    let (_path, state) = readable_ledger(&mut factory)?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    factory.app.open_pull_request(7, 42);
    factory.pass(1_060)?;
    let before = step_changes(&state)?;

    // Execute
    factory.app.forge.fail_with(Some("HTTP 502"));
    factory.pass_with(1_120, &PassContext { policy: ReadPolicy::BestEffort, ..PassContext::default() })?;
    factory.app.forge.fail_with(None);
    factory.pass(1_180)?;

    // Assert
    assert_eq!(before.len(), 2, "{before:?}");
    assert_eq!(step_changes(&state)?, before);
    Ok(())
}

#[test]
fn an_agent_is_told_to_sign_with_the_projects_text_or_the_shipped_one_when_that_cannot_be_read() -> TestResult {
    // Setup
    let prompt_in = |checkout: &TempRepo| -> TestResult<(String, bool)> {
        let mut factory = Factory::new("", MANIFEST)?;
        factory.app.path.clone_from(&checkout.path);
        factory.app.file(42, "Load the manifest");
        factory.pass_with(1_000, &PassContext { policy: ReadPolicy::BestEffort, ..PassContext::default() })?;
        let prompt = factory.herdr.prompts().pop().ok_or("no agent launched")?;
        Ok((prompt, factory.log.with("comment-signature.md").is_empty()))
    };
    let (own, unreadable) = (TempRepo::new("signature-own")?, TempRepo::new("signature-unreadable")?);
    own.write(".agents/templates/comment-signature.md", "Our agent on {{work}}\n")?;
    unreadable.write(".agents/templates/comment-signature.md/inside", "")?;

    // Execute
    let (own_prompt, own_log_is_quiet) = prompt_in(&own)?;
    let (shipped_prompt, shipped_log_is_quiet) = prompt_in(&unreadable)?;

    // Assert
    let marker = "<!-- egregore:agent issue-42 -->";
    assert!(own_prompt.contains(&format!("Our agent on issue-42\n\n{marker}")), "{own_prompt}");
    assert!(
        shipped_prompt.contains("Written by ") && shipped_prompt.contains(&format!(".\n\n{marker}")),
        "{shipped_prompt}"
    );
    assert!(own_log_is_quiet && !shipped_log_is_quiet, "only the unreadable file is logged");
    Ok(())
}

#[test]
fn a_merge_first_seen_by_a_pass_that_cannot_list_issues_is_still_recorded() -> TestResult {
    // Setup
    let mut factory = Factory::new("", MANIFEST)?;
    let (_path, state) = readable_ledger(&mut factory)?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    factory.app.open_pull_request(7, 42);
    factory.pass(1_060)?;
    let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
    factory.herdr.close(&agent);

    // Execute
    factory.app.merge_all(1_100);
    factory.app.tracker.remove(42);
    factory.app.tracker.fail_with(Some("HTTP 502"));
    factory.pass_with(1_120, &PassContext { policy: ReadPolicy::BestEffort, ..PassContext::default() })?;
    factory.app.tracker.fail_with(None);
    factory.pass(1_180)?;

    // Assert
    let changes = step_changes(&state)?;
    assert_eq!(changes.last().map(String::as_str), Some("#42 pull request>merged agent"), "{changes:?}");
    Ok(())
}

#[test]
fn a_pass_that_cannot_list_closed_pull_requests_keeps_the_step_of_an_issue_whose_pull_request_left() -> TestResult {
    // Setup
    let mut factory = Factory::new("", MANIFEST)?;
    let (_path, state) = readable_ledger(&mut factory)?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    factory.app.open_pull_request(7, 42);
    factory.pass(1_060)?;
    let before = step_changes(&state)?;

    // Execute
    factory.app.abandon_all(1_100);
    factory.app.forge.fail_closed_listing_with("HTTP 502");
    factory.pass_with(1_120, &PassContext { policy: ReadPolicy::BestEffort, ..PassContext::default() })?;

    // Assert
    assert_eq!(before.len(), 2, "{before:?}");
    assert_eq!(step_changes(&state)?, before);
    Ok(())
}

#[test]
fn a_run_ends_at_the_time_its_agent_finished() -> TestResult {
    // Setup
    let mut factory = Factory::new("", MANIFEST)?;
    let (_path, state) = readable_ledger(&mut factory)?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
    // A terminal the pass still lists, beside the one that is gone.
    factory.herdr.seed_aeon();

    // Execute
    factory.herdr.finish(&agent, 1_030);
    factory.pass(1_060)?;

    // Assert
    let first_end = state.query("SELECT ended_at FROM runs ORDER BY id LIMIT 1")?;
    assert_eq!(first_end.rows, [["1970-01-01T00:17:10Z"]]);
    Ok(())
}

#[test]
fn the_ledger_names_the_models_that_answered_the_implementing_and_the_repair_agent_of_an_issue() -> TestResult {
    // Setup
    let mut factory = Factory::new("", MANIFEST)?;
    let (_path, state) = readable_ledger(&mut factory)?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let implementing = factory.herdr.agent("implement").ok_or("no agent launched")?;
    let fingerprint = factory.herdr.fingerprint(&implementing).ok_or("no fingerprint")?;

    // Execute
    factory.runtime.answer_with("claude-opus-5-6", &implementing, 1_030);
    factory.pass(1_060)?;
    factory.runtime.answer_with("claude-sonnet-5-6", &implementing, 1_090);
    factory.app.open_pull_request(7, 42);
    factory.app.rewrite_all("egregore/issue-42", &fingerprint.marker());
    factory.app.forge.finish_ci(&red());
    factory.pass(1_120)?;
    factory.herdr.close(&implementing);
    factory.pass(10_000)?;
    let repairing = factory.herdr.agent("repair").ok_or("no repair agent launched")?;
    factory.runtime.answer_with("gemini-helium-high", &repairing, 10_030);
    factory.pass(10_060)?;

    // Assert
    let models = state.query(
        "SELECT stage, run_models.model FROM runs JOIN run_models ON run_models.run = runs.id
         WHERE repo = 'acme/app' AND (issue = '#42' OR pull_request IN (
             SELECT number FROM pull_requests WHERE pull_requests.repo = runs.repo AND pull_requests.issue = 42))
         ORDER BY runs.id, run_models.model",
    )?;
    let expected =
        [["implement", "claude-opus-5-6"], ["implement", "claude-sonnet-5-6"], ["repair", "gemini-helium-high"]];
    assert_eq!(models.rows, expected);
    Ok(())
}

#[test]
fn a_brief_run_that_answers_and_finishes_before_the_next_pass_still_records_its_model() -> TestResult {
    // Setup
    let mut factory = Factory::new("", MANIFEST)?;
    let (_path, state) = readable_ledger(&mut factory)?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let implementing = factory.herdr.agent("implement").ok_or("no agent launched")?;

    // Execute
    factory.runtime.answer_with("claude-opus-5-6", &implementing, 1_010);
    factory.herdr.finish(&implementing, 1_020);
    factory.pass(1_060)?;

    // Assert
    let models = state.query(
        "SELECT stage, outcome, run_models.model FROM runs JOIN run_models ON run_models.run = runs.id
         WHERE repo = 'acme/app' AND issue = '#42'",
    )?;
    assert_eq!(models.rows, [["implement", "gone", "claude-opus-5-6"]]);
    Ok(())
}

#[test]
fn a_repair_agent_is_launched_for_the_issue_of_the_branch_it_repairs() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;
    let fingerprint = factory.herdr.fingerprint(&agent).ok_or("no fingerprint")?;
    factory.app.open_pull_request(7, 42);
    factory.app.rewrite_all("egregore/issue-42", &fingerprint.marker());
    factory.app.forge.finish_ci(&red());
    factory.herdr.close(&agent);

    // Execute
    factory.pass(10_000)?;

    // Assert
    let issue = Some("#42".to_owned());
    assert_eq!(factory.herdr.launched_issues(), [issue.clone(), issue]);
    Ok(())
}

#[test]
fn a_ready_issue_gets_one_agent_whose_run_the_ledger_follows_to_its_end() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    factory.app.file(42, "Load the manifest");

    // Execute
    let first = factory.pass(1_000)?;
    let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
    let second = factory.pass(1_060)?;
    factory.herdr.close(&agent);
    factory.pass(1_120)?;

    // Assert
    assert_eq!((first.launched.len(), second.launched.len()), (1, 0));
    let changes = factory.changes()?;
    assert_eq!(
        changes.iter().filter(|change| **change == format!("#42/{agent} implement working")).count(),
        1,
        "{changes:?}"
    );
    assert!(changes.contains(&format!("#42/{agent} outcome gone")), "{changes:?}");
    assert!(!factory.log.with(&format!("#42/{agent}")).is_empty(), "the log prints each change");
    assert_eq!(factory.herdr.namings(), 3, "each pass names the tabs earlier ones left unnamed");
    Ok(())
}

#[test]
fn a_claim_that_failed_after_its_launch_is_retried_without_another_launch() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.refuse_claims(Some("HTTP 502"));

    // Execute
    let first = factory.pass(1_000)?;
    let after_refusal = factory.app.tracker.stage(42);
    factory.app.tracker.refuse_claims(None);
    let second = factory.pass(1_060)?;

    // Assert
    assert_eq!((first.launched.len(), second.launched.len()), (1, 0));
    assert_eq!(after_refusal, Some(Stage::Ready));
    assert_eq!(factory.app.tracker.stage(42), Some(Stage::InProgress));
    Ok(())
}

#[test]
fn a_restarted_daemon_records_once_the_merge_of_a_pull_request_it_left_open() -> TestResult {
    // Setup
    let mut factory = Factory::new("", MANIFEST)?;
    factory.app.open_pull_request(7, 42);
    factory.pass(1_797_969_600)?;
    factory.app.open_pull_request(8, 43);
    factory.app.merge_all(1_797_970_000);
    factory.restart();

    // Execute
    factory.pass(1_797_973_200)?;
    factory.pass(1_797_973_260)?;

    // Assert
    let changes = factory.changes()?;
    assert_eq!(changes.iter().filter(|change| change.ends_with("state merged")).count(), 1, "{changes:?}");
    assert!(!changes.iter().any(|change| change.contains("PR 8")), "{changes:?}");
    Ok(())
}

#[test]
fn a_pull_request_is_followed_from_its_failed_ci_to_its_merge() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    factory.app.open_pull_request(7, 42);
    factory.pass(1_000)?;

    // Execute
    factory.app.forge.finish_ci(&red());
    factory.pass(1_060)?;
    let open = factory.changes()?;
    factory.app.merge_all(1_100);
    factory.pass(1_120)?;

    // Assert
    assert!(open.iter().any(|change| change.starts_with("PR 7 CI") && change.contains("failed")), "{open:?}");
    let changes = factory.changes()?;
    assert!(changes.contains(&"PR 7 state merged".to_owned()), "{changes:?}");
    Ok(())
}

#[test]
fn work_that_waits_is_kept_under_its_own_project_until_it_starts() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.change(42, |issue| issue.open_blockers = vec!["#41".to_owned()]);

    // Execute
    factory.pass(1_000)?;
    let blocked = (factory.waits(&factory.app)?, factory.waits(factory.other())?);
    factory.app.tracker.change(42, |issue| issue.open_blockers.clear());
    factory.pass(1_060)?;

    // Assert
    assert_eq!(blocked, (vec!["#42".to_owned()], Vec::new()));
    assert!(factory.waits(&factory.app)?.is_empty());
    Ok(())
}

#[test]
fn the_row_of_a_waiting_issue_follows_what_the_next_pass_sees() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.change(42, |issue| issue.open_blockers = vec!["#41".to_owned()]);
    factory.pass(1_000)?;

    // Execute
    factory.app.tracker.change(42, |issue| issue.open_blockers = vec!["#40".to_owned()]);
    factory.pass(1_060)?;

    // Assert
    let waits = factory.ledger.waits(&factory.app.repo)?;
    let reasons: Vec<&str> = waits.iter().map(|wait| wait.reason.as_str()).collect();
    assert_eq!(reasons, ["blocked by #40"]);
    Ok(())
}

#[test]
fn a_false_row_in_waits_holds_no_launch_and_the_pass_replaces_it() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    factory.app.file(42, "Load the manifest");
    let false_row = WaitObservation {
        work: "#42".to_owned(),
        condition: "open_blockers".to_owned(),
        waits_on: WaitsOn::Egregore,
        reason: "blocked by #41".to_owned(),
        until: None,
    };
    factory.ledger.observe_waits(&factory.app.repo, &[false_row], 900)?;

    // Execute
    let summary = factory.pass(1_000)?;

    // Assert
    assert_eq!(summary.launched.len(), 1);
    assert!(factory.waits(&factory.app)?.is_empty());
    Ok(())
}

#[test]
fn a_repair_that_waits_is_kept_when_only_the_fingerprint_ties_its_pull_request_to_an_issue() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;
    let fingerprint = factory.herdr.fingerprint(&agent).ok_or("no fingerprint")?;
    factory.app.open_pull_request(7, 42);
    factory.app.rewrite_all("load-the-manifest", &fingerprint.marker());
    factory.app.tracker.remove(42);
    factory.app.forge.finish_ci(&red());
    factory.herdr.turn(&agent, "error");

    // Execute
    factory.pass(10_000)?;

    // Assert
    assert_eq!(factory.waits(&factory.app)?, ["#42"]);
    let lines = factory.log.with("wait: agent");
    assert!(lines.iter().any(|line| line.starts_with("#42 ") && line.contains("stopped on an error")), "{lines:?}");
    Ok(())
}

#[test]
fn a_queued_issue_whose_fingerprint_an_errored_agent_carries_is_kept_among_the_waits() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;
    factory.herdr.turn(&agent, "error");
    factory.app.tracker.change(42, |issue| issue.stage = Stage::Ready);

    // Execute
    factory.pass(1_060)?;

    // Assert
    let waits = factory.ledger.waits(&factory.app.repo)?;
    let waits: Vec<_> = waits.iter().map(|wait| (wait.work.as_str(), wait.condition.as_str(), wait.waits_on)).collect();
    assert_eq!(waits, [("#42", "agent_errored", WaitsOn::Operator)]);
    Ok(())
}

#[test]
fn an_issue_waits_until_the_cooldown_the_daemon_holds_ends() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    factory.app.file(42, "Load the manifest");
    factory.runtime.cool("claude", 5_000);

    // Execute
    factory.pass(1_000)?;

    // Assert
    let waits = factory.ledger.waits(&factory.app.repo)?;
    let waits: Vec<_> = waits.iter().map(|wait| (wait.work.as_str(), wait.condition.as_str(), wait.until)).collect();
    assert_eq!(waits, [("#42", "no_free_slot", Some(5_000))]);
    Ok(())
}

#[test]
fn a_message_held_for_a_slot_is_recorded_for_its_own_project() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;
    let fingerprint = factory.herdr.fingerprint(&agent).ok_or("no fingerprint")?;
    factory.app.open_pull_request(7, 42);
    factory.app.rewrite_all("egregore/issue-42", &fingerprint.marker());
    factory.herdr.turn(&agent, "idle");
    factory.app.file(43, "Watch the manifest");
    factory.app.file(44, "Check the manifest");
    factory.pass(1_060)?;
    factory.app.forge.finish_ci(&red());

    // Execute
    factory.pass(2_400)?;

    // Assert
    let held = factory.ledger.waits(&factory.app.repo)?;
    assert!(
        held.iter().any(|wait| wait.work == "CI repair for pull request #7" && wait.condition == "message_held"),
        "{held:?}"
    );
    assert_eq!(factory.ledger.waits(&factory.other().repo)?, []);
    Ok(())
}

#[test]
fn a_pass_at_the_memory_limit_starts_and_tells_no_agent_and_the_next_one_below_it_does_both() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;
    let fingerprint = factory.herdr.fingerprint(&agent).ok_or("no fingerprint")?;
    factory.app.open_pull_request(7, 42);
    factory.app.rewrite_all("egregore/issue-42", &fingerprint.marker());
    factory.herdr.turn(&agent, "idle");
    factory.pass(1_060)?;
    factory.app.forge.finish_ci(&red());
    factory.app.file(43, "Watch the manifest");
    let launched_before = factory.herdr.launched_issues().len();
    drop(factory.herdr.take_sent(&agent));

    // Execute
    factory.runtime.read_memory_limit([Some(2_300)]);
    let writes_before = factory.writes();
    factory.pass(2_400)?;
    let at_limit = (factory.herdr.launched_issues().len(), factory.herdr.take_sent(&agent), factory.writes());
    let waits = factory.ledger.waits(&factory.app.repo)?;
    factory.runtime.read_memory_limit([None]);
    factory.pass(2_460)?;

    // Assert
    assert_eq!(at_limit, (launched_before, Vec::new(), writes_before));
    let has = |work: &str, condition: &str| waits.iter().any(|wait| wait.work == work && wait.condition == condition);
    assert!(has("#43", "at_memory_limit"), "{waits:?}");
    assert!(has("CI repair for pull request #7", "message_held"), "{waits:?}");
    assert_eq!(factory.herdr.launched_issues().len(), launched_before + 1);
    assert_eq!(factory.herdr.take_sent(&agent).len(), 1);
    Ok(())
}

#[test]
fn once_a_pass_reaches_the_memory_limit_it_starts_no_further_agent_and_claims_each_issue_whose_agent_started()
-> TestResult {
    // Setup: the limit is reached at each point of a pass in turn.
    let pass_with_free_reads = |free_reads: usize| -> TestResult<(usize, usize, usize)> {
        let factory = Factory::new("", MANIFEST)?;
        factory.app.file(42, "Load the manifest");
        factory.app.file(43, "Watch the manifest");
        factory.runtime.read_memory_limit(iter::repeat_n(None, free_reads).chain([Some(1_000)]));
        let launched = factory.pass(1_000)?.launched.len();
        let claimed = factory.writes().iter().filter(|call| *call == "claim_issue").count();
        let waits = factory.ledger.waits(&factory.app.repo)?;
        Ok((launched, claimed, waits.iter().filter(|wait| wait.condition == "at_memory_limit").count()))
    };

    // Execute
    let mut passes = (0..40).map(pass_with_free_reads).collect::<TestResult<Vec<_>>>()?;

    // Assert
    passes.dedup();
    assert_eq!(passes, [(0, 0, 2), (1, 1, 1), (2, 2, 0)]);
    Ok(())
}

#[test]
fn an_issue_whose_agent_launched_and_that_has_no_claim_is_claimed_once_while_that_agent_works() -> TestResult {
    // Setup
    let (factory, _agent) = implementing("")?;
    let claim = episode_key(EffectKind::Claim, &factory.app.repo, &IssueId::GitLab(42), 0);
    factory.ledger.forget_effect(&claim)?;
    factory.app.tracker.change(42, |issue| issue.stage = Stage::Ready);
    let writes_before = factory.writes().len();

    // Execute
    factory.pass(1_060)?;
    factory.pass(1_120)?;

    // Assert
    let claims = factory.writes()[writes_before..].iter().filter(|call| *call == "claim_issue").count();
    assert_eq!(claims, 1);
    assert!(factory.ledger.is_effect_applied(&claim)?);
    assert_eq!(factory.herdr.launched_issues().len(), 1);
    Ok(())
}

#[test]
fn a_claim_that_the_tracker_took_and_the_ledger_did_not_is_recorded_by_the_next_pass() -> TestResult {
    // Setup
    let (factory, _agent) = implementing("")?;
    let claim = episode_key(EffectKind::Claim, &factory.app.repo, &IssueId::GitLab(42), 0);
    factory.ledger.forget_effect(&claim)?;

    // Execute
    factory.pass(1_060)?;

    // Assert
    assert!(factory.ledger.is_effect_applied(&claim)?);
    assert_eq!(factory.herdr.launched_issues().len(), 1);
    Ok(())
}

#[test]
fn a_missing_claim_is_recorded_before_the_same_pass_returns_the_issue() -> TestResult {
    // Setup
    let (factory, _agent) = implementing("")?;
    let claim = episode_key(EffectKind::Claim, &factory.app.repo, &IssueId::GitLab(42), 0);
    factory.ledger.forget_effect(&claim)?;
    factory.app.open_pull_request(7, 42);
    factory.app.abandon_all(1_050);

    // Execute
    factory.pass(1_060)?;

    // Assert
    let stages: Vec<Stage> = factory.app.tracker.list_open_issues()?.iter().map(|issue| issue.stage).collect();
    assert_eq!(stages, [Stage::UnderSpecified]);
    assert!(factory.ledger.is_effect_applied(&claim)?);
    Ok(())
}

#[test]
fn two_open_questions_on_one_issue_share_its_row() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;
    factory.herdr.double(&agent, "second");
    factory.herdr.turn(&agent, "idle");
    factory.herdr.turn("second", "idle");
    let second = OpenRequest { id: "q-2".to_owned(), ..question("second", 1_000) };
    factory.specs.set_open_requests(vec![question(&agent, 1_000), second])?;

    // Execute
    factory.pass(1_060)?;

    // Assert
    let waits = factory.ledger.waits(&factory.app.repo)?;
    let reasons: Vec<_> = waits.iter().filter(|wait| wait.condition == "question").map(|wait| &wait.reason).collect();
    assert_eq!(reasons, ["question q-1; question q-2"]);
    Ok(())
}

#[test]
fn an_issue_waiting_behind_two_launches_gets_one_line_while_both_agents_work() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    for number in [42, 43, 44] {
        factory.app.file(number, "Load the manifest");
    }

    // Execute
    factory.pass(1_000)?;
    factory.pass(1_060)?;

    // Assert
    let lines = factory.log.with("slot");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("2 of 2 held"), "{lines:?}");
    Ok(())
}

#[test]
fn a_label_change_and_an_issue_that_leaves_the_queue_are_logged() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.change(42, |issue| issue.open_blockers = vec!["#41".to_owned()]);
    factory.pass(1_000)?;

    // Execute
    factory.app.tracker.change(42, |issue| issue.labels.push("needs-design".to_owned()));
    factory.pass(1_060)?;
    factory.app.tracker.remove(42);
    let before = factory.log.with("#42").len();
    factory.pass(1_120)?;

    // Assert
    assert_eq!(factory.log.with("needs-design").len(), 1);
    assert!(factory.log.with("#42").len() > before);
    Ok(())
}

#[test]
fn an_agent_hears_each_letter_once() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;
    factory.herdr.turn(&agent, "idle");
    let letter = |id: &str, text: &str| Letter {
        id: id.to_owned(),
        subject: "q-1".to_owned(),
        about: "the answer from aeon".to_owned(),
        text: text.to_owned(),
        addressees: BTreeSet::new(),
    };

    // Execute
    factory.specs.send_letter(&agent, letter("q-1 answer", "The ledger."))?;
    factory.pass(1_060)?;
    let first = factory.herdr.take_sent(&agent);
    factory.specs.send_letter(&agent, letter("event 9", "Go ahead."))?;
    factory.pass(1_120)?;
    let second = factory.herdr.take_sent(&agent);

    // Assert
    assert_eq!(first, ["The ledger."]);
    assert_eq!(second, ["Go ahead."]);
    Ok(())
}

#[test]
fn an_agent_at_rest_on_its_question_is_blocked_and_never_counts_as_stalled() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;
    factory.specs.set_open_requests(vec![question(&agent, 1_010)])?;

    // Execute
    factory.pass(1_060)?;
    let while_working = factory.changes()?;
    factory.herdr.turn(&agent, "idle");
    factory.pass(1_120)?;
    factory.pass(9_000)?;

    // Assert
    let blocked = format!("#42/{agent} state blocked");
    assert!(!while_working.contains(&blocked), "{while_working:?}");
    let changes = factory.changes()?;
    assert!(changes.contains(&blocked), "{changes:?}");
    assert_eq!(factory.runtime.unchanged_since(&agent), Some(9_000));
    assert!(factory.herdr.take_sent(&agent).is_empty(), "no nudge");
    Ok(())
}

#[test]
fn an_agent_at_rest_on_nothing_keeps_the_time_its_rest_began() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;
    factory.herdr.turn(&agent, "idle");

    // Execute
    factory.pass(1_060)?;
    factory.pass(1_120)?;

    // Assert
    assert_eq!(factory.runtime.unchanged_since(&agent), Some(1_060));
    Ok(())
}

#[test]
fn a_limit_shown_without_its_time_after_the_recorded_reset_cools_nothing_down_until_the_agent_worked() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;

    // Execute
    factory.herdr.rest_at_limit(&agent, 1_050, Some(1_100));
    factory.pass(1_060)?;
    let paused = factory.runtime.cooldowns();
    factory.herdr.rest_at_limit(&agent, 1_050, None);
    factory.pass(1_120)?;
    let after_reset = factory.runtime.cooldowns();
    factory.herdr.rest_at_limit(&agent, 1_170, None);
    factory.pass(1_180)?;
    let after_work = factory.runtime.cooldowns();

    // Assert
    assert_eq!(paused, [1_100]);
    assert_eq!(after_reset, paused);
    assert_eq!(after_work.len(), 2, "{after_work:?}");
    Ok(())
}

#[test]
fn an_old_limit_pauses_no_agent_after_the_ledger_holds_the_end_of_its_cooldown_and_a_new_limit_does() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;
    let end = EndedCooldown { ended_at: 1_055, until: 5_000 };
    factory.ledger.record_effect(&end.key("claude"), end.ended_at)?;

    // Execute
    factory.herdr.rest_at_limit(&agent, 1_050, Some(5_000));
    factory.pass(1_060)?;
    let at_the_old_limit = (factory.runtime.cooldowns(), factory.log.with("usage limit"));
    factory.herdr.rest_at_limit(&agent, 1_100, Some(6_000));
    factory.pass(1_120)?;

    // Assert
    assert_eq!(at_the_old_limit, (Vec::new(), Vec::new()));
    assert_eq!(factory.runtime.cooldowns(), [6_000]);
    let paused = factory.log.with("usage limit");
    assert!(matches!(&paused[..], [line] if line.contains("until 6000")), "{paused:?}");
    Ok(())
}

#[test]
fn an_agent_is_not_reported_paused_when_the_operator_ends_the_cooldown_during_the_pass() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;
    factory.runtime.end_cooldowns_at(1_055);

    // Execute
    factory.herdr.rest_at_limit(&agent, 1_050, Some(5_000));
    factory.pass(1_060)?;

    // Assert
    assert!(factory.runtime.cooldowns().is_empty());
    assert!(factory.log.with("usage limit").is_empty());
    Ok(())
}

#[test]
fn an_agent_stuck_on_one_status_is_nudged_once_and_stopped_a_window_later() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;
    factory.pass(1_060)?;

    // Execute
    factory.pass(1_060 + 31 * 60)?;
    let nudged = factory.herdr.take_sent(&agent);
    factory.pass(1_060 + 32 * 60)?;
    let repeated = factory.herdr.take_sent(&agent);
    let still_open = factory.herdr.agent("implement");
    factory.pass(1_060 + 62 * 60)?;
    let stopped = factory.changes()?;

    // Assert
    assert!(nudged.len() == 1 && nudged[0].contains("stall watch"), "{nudged:?}");
    assert!(repeated.is_empty(), "{repeated:?}");
    assert_eq!(still_open, Some(agent.clone()));
    assert!(stopped.iter().any(|change| change.starts_with(&format!("#42/{agent} outcome"))), "{stopped:?}");
    Ok(())
}

#[test]
fn a_pull_request_closed_while_the_issues_could_not_be_listed_returns_its_issue_later() -> TestResult {
    // Setup
    let (factory, _) = implementing("")?;
    factory.app.open_pull_request(7, 42);
    factory.pass(1_060)?;
    factory.app.abandon_all(1_100);
    factory.app.tracker.fail_with(Some("HTTP 502"));
    let best_effort = PassContext { policy: ReadPolicy::BestEffort, ..PassContext::default() };

    // Execute
    factory.pass_with(1_120, &best_effort)?;
    factory.app.tracker.fail_with(None);
    let listed = factory.pass(1_180)?;

    // Assert
    assert_eq!(listed.moved_issues, [(factory.app.repo.clone(), IssueId::GitLab(42))]);
    Ok(())
}

#[test]
fn the_aeon_hears_a_question_once_and_again_only_while_its_agent_still_waits() -> TestResult {
    // Setup
    let (factory, agent) = implementing("[aeon]\nwatch_minutes = 600\n")?;
    factory.herdr.turn(&agent, "idle");
    factory.specs.set_open_requests(vec![question(&agent, 1_000)])?;

    // Execute
    factory.pass(1_060)?;
    let asked = factory.herdr.take_sent("aeon");
    factory.pass(1_120)?;
    let repeated = factory.herdr.take_sent("aeon");
    factory.pass(1_000 + 31 * 60)?;
    let reminded = factory.herdr.take_sent("aeon");
    factory.herdr.close(&agent);
    factory.pass(1_000 + 61 * 60)?;
    let after_it_left = factory.herdr.take_sent("aeon");

    // Assert
    assert!(asked.len() == 1 && asked[0].contains("Which store holds it?"), "{asked:?}");
    assert!(repeated.is_empty(), "{repeated:?}");
    assert!(reminded.len() == 1 && reminded[0].starts_with("Unanswered for 31 minutes."), "{reminded:?}");
    assert!(after_it_left.is_empty(), "{after_it_left:?}");
    Ok(())
}

#[test]
fn a_pass_draws_the_dependency_graph() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    factory.app.file(42, "Load the manifest");
    let dir = std::env::temp_dir().join(format!("egregore-pass-graph-{}", std::process::id()));

    // Execute
    factory.pass_with(1_000, &PassContext { graph_dir: Some(&dir), ..PassContext::default() })?;
    let drawing = std::fs::read_to_string(drawing_path(&dir, &factory.app.repo));
    std::fs::remove_dir_all(&dir)?;

    // Assert
    assert!(drawing?.contains("Load the manifest"));
    Ok(())
}

#[test]
fn an_agent_launches_when_the_shared_target_directory_cannot_be_created() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    factory.app.file(42, "Load the manifest");
    factory.worktrees.fail_shared_target_with("no space left on device");

    // Execute
    factory.pass(1_000)?;

    // Assert
    assert!(factory.herdr.agent("implement").is_some());
    assert_eq!(factory.log.with("no space left on device").len(), 1);
    Ok(())
}

#[test]
fn the_first_pass_reads_every_issue_and_the_next_reads_from_the_newest_recorded_update() -> TestResult {
    // Setup
    let mut factory = Factory::new("", MANIFEST)?;
    let (_path, state) = readable_ledger(&mut factory)?;
    factory.app.tracker.update(42, IssueState::Closed, 900);

    // Execute
    factory.pass(1_000)?;
    factory.pass(1_060)?;

    // Assert
    assert_eq!(*lock(&factory.app.tracker.updates_asked), [None, Some(900)]);
    let issues = state.query("SELECT repo || issue || ' ' || state FROM issues")?.rows;
    assert_eq!(issues, [["acme/app#42 closed"]]);
    Ok(())
}

#[test]
fn a_pass_reads_every_issue_again_after_the_project_moves_to_another_team() -> TestResult {
    // Setup
    let mut factory = Factory::new("", MANIFEST)?;
    factory.app.config.tracker.team_key = Some("OPS".to_owned());
    factory.app.tracker.update(42, IssueState::Open, 900);

    // Execute
    factory.pass(1_000)?;
    factory.app.config.tracker.team_key = Some("WEB".to_owned());
    factory.pass(1_060)?;
    factory.pass(1_120)?;

    // Assert
    assert_eq!(*lock(&factory.app.tracker.updates_asked), [None, None, Some(900)]);
    Ok(())
}

#[test]
fn a_tracker_that_cannot_list_its_updated_issues_is_a_fault_and_the_pass_goes_on() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    factory.app.file(42, "Load the manifest");
    *lock(&factory.app.tracker.updates_down) = Some("the tracker is down".to_owned());

    // Execute
    factory.pass(1_000)?;

    // Assert
    assert!(factory.herdr.agent("implement").is_some(), "the pass launches the agent");
    assert_eq!(lock(&factory.other().tracker.updates_asked).len(), 1, "the other project is still read");
    let faults: Vec<String> =
        factory.changes()?.into_iter().filter(|change| change.contains("list updated issues")).collect();
    assert_eq!(faults.len(), 1, "{faults:?}");
    Ok(())
}

#[test]
fn a_harness_that_hangs_at_start_is_tried_once_in_each_pass_and_does_not_cool_down() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.other.file(43, "Save the manifest");
    factory.herdr.hang_at_start(&["claude"]);

    // Execute
    factory.pass(1_000)?;
    let in_first_pass = factory.herdr.launches().len();
    factory.pass(1_060)?;
    let in_both_passes = factory.herdr.launches().len();
    factory.herdr.hang_at_start(&[]);
    factory.pass(1_120)?;

    // Assert
    assert_eq!((in_first_pass, in_both_passes), (1, 2));
    assert_eq!(factory.herdr.launches().len(), 4);
    assert!(factory.runtime.cooldowns().is_empty());
    Ok(())
}

#[test]
fn work_goes_to_the_next_harness_of_the_role_in_the_same_pass_when_one_hangs_at_start() -> TestResult {
    // Setup
    let factory =
        Factory::new("[harnesses.pi]\ndaytime_slots = 2\nnighttime_slots = 2\ndefault_model = \"qwen\"\n", "")?;
    factory.app.file(42, "Load the manifest");
    factory.other.file(43, "Save the manifest");
    factory.herdr.hang_at_start(&["claude"]);

    // Execute
    factory.pass(1_000)?;

    // Assert
    let tried: Vec<String> = factory.herdr.launches().into_iter().map(|launch| launch.harness).collect();
    assert_eq!(tried, ["claude", "pi", "pi"]);
    let faults: Vec<String> = factory.changes()?.into_iter().filter(|change| change.contains("launch agent")).collect();
    assert_eq!(faults.len(), 1, "{faults:?}");
    Ok(())
}

//! A spec from its submission to the agent that acts on its verdict.

use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::daemon::comment_handover::{AgentMarker, CommentSignature};
use egregore_factory_rules::ports::{
    IssueId, SpecReview, SpecRuling, SpecStore as _, SpecVerdict, Stage, StateStore as _, StoredSpec,
};
use egregore_factory_workflows::spec::{SpecReviewProject, pending_spec_reviews};

use crate::world::{Factory, TestResult};

const SPECCED: &str = "[spec]\nenabled = true\n";
const ISSUE: IssueId = IssueId::GitLab(42);
const AEON: &str = "[aeon]\nwatch_minutes = 60000\n";
const OPERATOR_APPROVES: &str = "[spec]\nenabled = true\napproval = \"operator\"\n";
const BOTH_APPROVE: &str = "[spec]\nenabled = true\napproval = \"both\"\n";

/// Opens a factory whose spec agent has submitted a spec for #42 and rests, and returns the agent's name.
fn submitted(machine: &str) -> TestResult<(Factory, String)> {
    submitted_under(machine, SPECCED)
}

/// Opens a factory as [`submitted`] does, whose `acme/app` manifest is `manifest`.
pub(crate) fn submitted_under(machine: &str, manifest: &str) -> TestResult<(Factory, String)> {
    let factory = Factory::new(machine, manifest)?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let agent = factory.herdr.agent("spec").ok_or("no spec agent launched")?;
    let episode = factory.desk().submit(&factory.app.repo, &ISSUE, "1. Read the file.", "abc1234", 1_010)?;
    assert_eq!(episode, 0);
    factory.herdr.turn(&agent, "idle");
    Ok((factory, agent))
}

fn latest(factory: &Factory) -> TestResult<StoredSpec> {
    Ok(factory.specs.latest_spec(&factory.app.repo, &ISSUE, None)?.ok_or("no spec")?)
}

fn review(factory: &Factory) -> TestResult<SpecReview> {
    Ok(factory.specs.spec_review(&latest(factory)?)?)
}

/// Rules on the latest spec as the operator does on the board.
fn operator_rules(factory: &Factory, verdict: SpecVerdict, reason: &str, at: u64) -> TestResult {
    let ruling = SpecRuling { verdict, by: "austin".to_owned(), reason: reason.to_owned(), at };
    Ok(factory.specs.rule_on_spec(&latest(factory)?, &ruling)?)
}

#[test]
fn a_spec_waits_for_the_aeon_with_no_time_limit() -> TestResult {
    // Setup
    let (factory, _) = submitted(AEON)?;

    // Execute
    factory.pass(1_060)?;
    let asked = factory.herdr.take_sent("aeon");
    factory.pass(1_000_000)?;

    // Assert
    assert!(asked.len() == 1 && asked[0].contains("#42"), "{asked:?}");
    assert!(factory.herdr.take_sent("aeon").is_empty(), "asked once");
    assert_eq!(factory.waits(&factory.app)?, ["#42"]);
    assert_eq!(factory.herdr.agent("implement"), None);
    Ok(())
}

#[test]
fn a_blocked_issue_goes_back_with_the_signed_reason_and_a_blank_reason_changes_nothing() -> TestResult {
    // Setup
    let factory = Factory::new("", SPECCED)?;
    let signature = CommentSignature::new("Written by {{model}}.", Some("opus"), AgentMarker::for_issue(&ISSUE));
    let block = |reason: &str| factory.desk().block(&factory.app.repo, &ISSUE, reason, &signature);

    // Execute
    let refused = block(" \n");
    let writes_when_refused = factory.writes();
    block("The flag has no name.\n")?;

    // Assert
    assert!(refused.is_err());
    assert!(writes_when_refused.is_empty(), "{writes_when_refused:?}");
    let sent = "The flag has no name.\n\nWritten by opus.\n\n<!-- egregore:agent issue-42 -->";
    assert_eq!(factory.writes(), [format!("mark_not_ready #42: {sent}")]);
    assert!(!factory.log.with("The flag has no name.").is_empty(), "the log keeps the reason");
    Ok(())
}

#[test]
fn a_denied_spec_goes_back_to_its_agent_and_an_approved_one_on_to_an_implementing_agent() -> TestResult {
    // Setup
    let (factory, writer) = submitted(AEON)?;
    let repo = &factory.app.repo;

    // Execute
    let denied = factory.desk().review_deny(repo, &ISSUE, "Say which file.", "aeon", 1_020)?;
    factory.pass(1_060)?;
    factory.pass(1_120)?;
    let heard = factory.herdr.take_sent(&writer);
    factory.desk().submit(repo, &ISSUE, "1. Read egregore.toml.", "abc1234", 1_130)?;
    factory.desk().review_approve(repo, &ISSUE, "aeon", 1_140)?;
    factory.pass(1_180)?;

    // Assert
    assert_eq!(denied, 0);
    assert!(heard.len() == 1 && heard[0].contains("Say which file."), "{heard:?}");
    assert_eq!(factory.herdr.agent("spec"), None, "the spec agent is done");
    assert!(factory.herdr.agent("implement").is_some());
    let prompt = factory.herdr.prompts().pop().ok_or("no prompt")?;
    assert!(prompt.contains("1. Read egregore.toml."), "{prompt}");
    assert!(!factory.log.with("Say which file.").is_empty(), "the log keeps the reason");
    Ok(())
}

#[test]
fn a_denial_reaches_a_new_spec_agent_when_the_writer_is_gone() -> TestResult {
    // Setup
    let (factory, writer) = submitted(AEON)?;
    factory.desk().review_deny(&factory.app.repo, &ISSUE, "Say which file.", "aeon", 1_020)?;

    // Execute
    factory.herdr.close(&writer);
    factory.pass(1_060)?;

    // Assert
    let prompt = factory.herdr.prompts().pop().ok_or("no prompt")?;
    assert!(prompt.contains("Say which file.") && prompt.contains("1. Read the file."), "{prompt}");
    assert!(factory.herdr.agent("spec").is_some());
    Ok(())
}

#[test]
fn with_no_aeon_the_operator_rules_on_the_spec() -> TestResult {
    // Setup
    let (factory, _) = submitted("")?;

    // Execute
    factory.pass(1_060)?;

    // Assert
    assert_eq!(review(&factory)?, SpecReview::WithOperator);
    Ok(())
}

#[test]
fn a_spec_that_waits_for_the_operator_stays_pending_once_a_person_opens_a_pull_request_for_its_issue() -> TestResult {
    // Setup
    let (factory, _) = submitted("")?;
    factory.pass(1_060)?;
    factory.app.open_pull_request(7, 42);
    factory.app.rewrite_all("load-the-manifest", "Closes #42");

    // Execute
    factory.pass(1_120)?;

    // Assert
    let repo = &factory.app.repo;
    let waits = factory.ledger.waits(repo)?;
    let conditions: Vec<&str> = waits.iter().map(|wait| wait.condition.as_str()).collect();
    assert_eq!(conditions, ["spec_with_operator"]);
    let projects = [SpecReviewProject { repo: repo.clone(), tracker: TrackerKind::GitLab }];
    let pending = pending_spec_reviews(&factory.ledger, &factory.specs, &projects)?;
    let issues: Vec<&IssueId> = pending.iter().map(|pending| &pending.spec.issue).collect();
    assert_eq!(issues, [&ISSUE]);
    Ok(())
}

/// Returns what the thread of the factory's one spec on the board says last.
fn said_on_the_spec(factory: &Factory) -> TestResult<String> {
    let threads = factory.specs.spec_threads()?;
    let [(_, said)] = threads.as_slice() else { return Err(format!("expected one thread: {threads:?}").into()) };
    Ok(said.clone())
}

#[test]
fn a_spec_that_waits_for_the_operator_leaves_the_board_once_its_issue_closed() -> TestResult {
    // Setup
    let (factory, _) = submitted("")?;
    factory.pass(1_060)?;
    let waiting = review(&factory)?;

    // Execute
    factory.app.tracker.remove(42);
    factory.pass(1_120)?;

    // Assert
    assert_eq!(waiting, SpecReview::WithOperator);
    assert_eq!(review(&factory)?, SpecReview::WithAeon);
    let said = said_on_the_spec(&factory)?;
    assert!(said.contains("closed"), "{said}");
    Ok(())
}

#[test]
fn a_spec_that_waits_for_the_operator_leaves_the_board_once_its_issue_is_claimed_again() -> TestResult {
    // Setup
    let (factory, writer) = submitted("")?;
    factory.pass(1_060)?;

    // Execute
    factory.herdr.close(&writer);
    factory.app.tracker.change(42, |issue| issue.stage = Stage::Ready);
    factory.pass(1_120)?;
    factory.pass(1_180)?;

    // Assert
    assert_eq!(review(&factory)?, SpecReview::WithAeon);
    let said = said_on_the_spec(&factory)?;
    assert!(said.contains("claimed again"), "{said}");
    Ok(())
}

#[test]
fn a_spec_that_waits_for_the_operator_stays_on_the_board_while_its_issue_is_open_and_not_claimed_again() -> TestResult {
    // Setup
    let (factory, _) = submitted("")?;
    factory.pass(1_060)?;
    let asked = said_on_the_spec(&factory)?;

    // Execute
    factory.pass(1_120)?;
    factory.app.tracker.fail_with(Some("502"));
    let unread = factory.pass(1_180);
    factory.app.tracker.fail_with(None);
    factory.app.tracker.unlist(42);
    factory.pass(1_240)?;

    // Assert
    assert!(unread.is_err_and(|error| error.to_string().contains("502")));
    assert_eq!(review(&factory)?, SpecReview::WithOperator);
    assert_eq!(said_on_the_spec(&factory)?, asked);
    Ok(())
}

#[test]
fn the_aeon_is_asked_again_about_a_withdrawn_spec_when_its_issue_reopens_under_the_same_claim() -> TestResult {
    // Setup
    let (factory, _) = submitted_under(AEON, BOTH_APPROVE)?;
    factory.pass(1_060)?;
    let asked = factory.herdr.take_sent("aeon");
    factory.desk().review_approve(&factory.app.repo, &ISSUE, "aeon", 1_070)?;

    // Execute
    factory.herdr.close("aeon");
    factory.app.tracker.remove(42);
    factory.pass(1_120)?;
    factory.herdr.seed_aeon();
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.change(42, |issue| issue.stage = Stage::InProgress);
    factory.pass(1_180)?;

    // Assert
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(factory.herdr.take_sent("aeon"), asked);
    Ok(())
}

#[test]
fn a_spec_under_the_operators_eyes_or_approved_takes_no_new_revision() -> TestResult {
    // Setup
    let (factory, _) = submitted("")?;
    let repo = &factory.app.repo;
    let submit = |at| factory.desk().submit(repo, &ISSUE, "2. Another plan.", "abc1234", at);
    let spec = latest(&factory)?;

    // Execute
    factory.specs.send_spec_to_operator(&spec, "aeon", "It changes the board.", 1_020)?;
    let with_operator = submit(1_030);
    factory.desk().review_approve(repo, &ISSUE, "austin", 1_040)?;
    let approved = submit(1_050);

    // Assert
    assert!(with_operator.is_err_and(|error| error.to_string().contains("waits for the operator")));
    assert!(approved.is_err_and(|error| error.to_string().contains("austin already approved")));
    let kept = latest(&factory)?;
    assert_eq!(kept.revision, 1);
    assert!(matches!(
        factory.specs.spec_review(&kept)?,
        SpecReview::Ruled(ruling) if ruling.verdict == SpecVerdict::Approved
    ));
    Ok(())
}

#[test]
fn a_spec_only_the_operator_approves_skips_the_aeon_and_starts_an_implementing_agent_once_they_approve() -> TestResult {
    // Setup
    let (factory, _) = submitted_under(AEON, OPERATOR_APPROVES)?;

    // Execute
    factory.pass(1_060)?;
    let waiting = (review(&factory)?, factory.herdr.take_sent("aeon"), factory.herdr.agent("implement"));
    operator_rules(&factory, SpecVerdict::Approved, "", 1_070)?;
    factory.pass(1_120)?;

    // Assert
    assert_eq!(waiting, (SpecReview::WithOperator, Vec::new(), None));
    assert!(factory.herdr.agent("implement").is_some());
    Ok(())
}

#[test]
fn a_spec_both_approve_starts_an_implementing_agent_only_after_the_aeon_and_then_the_operator() -> TestResult {
    // Setup
    let (factory, _) = submitted_under(AEON, BOTH_APPROVE)?;

    // Execute
    factory.pass(1_060)?;
    let asked = factory.herdr.take_sent("aeon");
    let approved = factory.desk().review_approve(&factory.app.repo, &ISSUE, "aeon", 1_070)?;
    factory.pass(1_120)?;
    let waiting = (review(&factory)?, factory.herdr.agent("implement"));
    operator_rules(&factory, SpecVerdict::Approved, "", 1_130)?;
    factory.pass(1_180)?;

    // Assert
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(approved.review, SpecReview::WithOperator);
    assert_eq!(waiting, (SpecReview::WithOperator, None));
    assert!(factory.herdr.agent("implement").is_some());
    Ok(())
}

#[test]
fn a_revision_the_aeon_makes_goes_to_the_operator_in_place_of_the_spec_it_replaces_when_both_approve() -> TestResult {
    // Setup
    let (factory, _) = submitted_under(AEON, BOTH_APPROVE)?;
    let first = latest(&factory)?;

    // Execute
    factory.desk().review_revise(&factory.app.repo, &ISSUE, "1. Read egregore.toml.", "aeon", 1_070)?;

    // Assert
    assert_eq!(latest(&factory)?.body, "1. Read egregore.toml.");
    assert_eq!(review(&factory)?, SpecReview::WithOperator);
    assert_eq!(factory.specs.spec_review(&first)?, SpecReview::WithAeon, "the old revision stays off the board");
    let said = said_on_the_spec(&factory)?;
    assert!(said.contains("aeon rewrote this spec") && said.contains("your approval too"), "{said}");
    Ok(())
}

#[test]
fn a_revision_after_a_denial_by_either_reviewer_starts_with_the_aeon_when_both_approve() -> TestResult {
    for denied_by in ["aeon", "austin"] {
        // Setup
        let (factory, writer) = submitted_under(AEON, BOTH_APPROVE)?;
        let repo = &factory.app.repo;
        factory.pass(1_060)?;
        factory.herdr.take_sent("aeon");

        // Execute
        if denied_by == "aeon" {
            factory.desk().review_deny(repo, &ISSUE, "Say which file.", denied_by, 1_070)?;
        } else {
            factory.desk().review_approve(repo, &ISSUE, "aeon", 1_070)?;
            operator_rules(&factory, SpecVerdict::Denied, "Say which file.", 1_080)?;
        }
        factory.pass(1_120)?;
        let heard = factory.herdr.take_sent(&writer);
        factory.desk().submit(repo, &ISSUE, "1. Read egregore.toml.", "abc1234", 1_130)?;
        factory.pass(1_180)?;

        // Assert
        assert!(heard.len() == 1 && heard[0].contains("Say which file."), "{denied_by}: {heard:?}");
        assert_eq!(review(&factory)?, SpecReview::WithAeon, "{denied_by}");
        let asked = factory.herdr.take_sent("aeon");
        assert!(asked.iter().any(|sent| sent.contains("egregore spec review")), "{denied_by}: {asked:?}");
        assert_eq!(factory.herdr.agent("implement"), None, "{denied_by}");
    }
    Ok(())
}

#[test]
fn no_ruling_at_the_desk_counts_before_the_daemon_posts_a_spec_only_the_operator_approves() -> TestResult {
    // Setup
    let (factory, _) = submitted_under(AEON, OPERATOR_APPROVES)?;
    let (desk, repo) = (factory.desk(), &factory.app.repo);

    // Execute
    let refusals = [
        desk.review_approve(repo, &ISSUE, "aeon", 1_020).map(drop),
        desk.review_revise(repo, &ISSUE, "2. Another plan.", "aeon", 1_030).map(drop),
        desk.review_deny(repo, &ISSUE, "Too broad.", "aeon", 1_040).map(drop),
    ];

    // Assert
    for refused in refusals {
        assert!(refused.is_err_and(|error| error.to_string().contains("`[spec] approval` is `operator`")));
    }
    assert_eq!(latest(&factory)?.revision, 1);
    assert_eq!(review(&factory)?, SpecReview::WithAeon);
    Ok(())
}

//! A spec from its submission to the agent that acts on its verdict.

use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::daemon::comment_handover::{AgentMarker, CommentSignature};
use egregore_factory_rules::ports::{IssueId, SpecReview, SpecStore as _, SpecVerdict, StateStore as _};
use egregore_factory_workflows::spec::{SpecReviewProject, pending_spec_reviews};

use crate::world::{Factory, TestResult};

const SPECCED: &str = "[spec]\nenabled = true\n";
const ISSUE: IssueId = IssueId::GitLab(42);

/// Opens a factory whose spec agent has submitted a spec for #42 and rests, and returns the agent's name.
fn submitted(machine: &str) -> TestResult<(Factory, String)> {
    let factory = Factory::new(machine, SPECCED)?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let agent = factory.herdr.agent("spec").ok_or("no spec agent launched")?;
    let episode = factory.desk().submit(&factory.app.repo, &ISSUE, "1. Read the file.", "abc1234", 1_010)?;
    assert_eq!(episode, 0);
    factory.herdr.turn(&agent, "idle");
    Ok((factory, agent))
}

#[test]
fn a_spec_waits_for_the_aeon_with_no_time_limit() -> TestResult {
    // Setup
    let (factory, _) = submitted("[aeon]\nwatch_minutes = 60000\n")?;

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
    let (factory, writer) = submitted("[aeon]\nwatch_minutes = 60000\n")?;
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
    let (factory, writer) = submitted("[aeon]\nwatch_minutes = 60000\n")?;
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
    let spec = factory.specs.latest_spec(&factory.app.repo, &ISSUE, None)?.ok_or("no spec")?;
    assert_eq!(factory.specs.spec_review(&spec)?, SpecReview::WithOperator);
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

#[test]
fn a_spec_under_the_operators_eyes_or_approved_takes_no_new_revision() -> TestResult {
    // Setup
    let (factory, _) = submitted("")?;
    let repo = &factory.app.repo;
    let submit = |at| factory.desk().submit(repo, &ISSUE, "2. Another plan.", "abc1234", at);
    let spec = factory.specs.latest_spec(repo, &ISSUE, None)?.ok_or("no spec")?;

    // Execute
    factory.specs.send_spec_to_operator(&spec, "It changes the board.", 1_020)?;
    let with_operator = submit(1_030);
    factory.desk().review_approve(repo, &ISSUE, "austin", 1_040)?;
    let approved = submit(1_050);

    // Assert
    assert!(with_operator.is_err_and(|error| error.to_string().contains("waits for the operator")));
    assert!(approved.is_err_and(|error| error.to_string().contains("austin already approved")));
    let kept = factory.specs.latest_spec(repo, &ISSUE, None)?.ok_or("no spec")?;
    assert_eq!(kept.revision, 1);
    assert!(matches!(
        factory.specs.spec_review(&kept)?,
        SpecReview::Ruled(ruling) if ruling.verdict == SpecVerdict::Approved
    ));
    Ok(())
}

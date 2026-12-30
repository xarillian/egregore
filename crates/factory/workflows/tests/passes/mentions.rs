//! The operator's mentions, from a reply to the agent that hears it or the notice that none did.

use std::collections::BTreeSet;

use egregore_contracts::work::{MentionKind, MentionName};
use egregore_factory_rules::error::Error;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{IssueId, LedgerStore as _, Letter, Mention};
use egregore_factory_workflows::daemon::{PassContext, ReadPolicy, run_pass};
use egregore_factory_workflows::work_registry::WorkRegistry;

use crate::archon_pull_requests::{HERALD, with_pull_request};
use crate::world::{Factory, TestResult};

const AEON: &str = "[aeon]\nwatch_minutes = 60000\n";
const SPECCED: &str = "[spec]\nenabled = true\n";
const ISSUE: IssueId = IssueId::GitLab(42);
const THREAD: &str = "thr-7";

/// Posts the operator's reply number `seq`, which names `names`, on a thread about nothing in particular.
fn reply(factory: &Factory, seq: u64, names: &[&str]) -> TestResult {
    let mut mentions = factory.specs.mentions.lock().map_err(|e| Error::Database(e.to_string()))?;
    mentions.push(Mention {
        letter: news(seq),
        message: format!("msg-{seq}"),
        names: names.iter().map(|name| (*name).to_owned()).collect(),
        board: "general".to_owned(),
        parent_ref: None,
    });
    Ok(())
}

fn news(seq: u64) -> Letter {
    Letter {
        id: format!("event {seq}"),
        subject: THREAD.to_owned(),
        about: "a reply from operator".to_owned(),
        text: format!("Reply {seq}."),
        addressees: BTreeSet::new(),
    }
}

/// Returns the text of each notice posted, oldest first.
fn notices(factory: &Factory) -> TestResult<Vec<String>> {
    let posted = factory.specs.notices.lock().map_err(|e| Error::Database(e.to_string()))?;
    assert!(posted.iter().all(|(thread, _)| thread == THREAD), "{posted:?}");
    Ok(posted.iter().map(|(_, text)| text.clone()).collect())
}

/// Returns a pass that goes on after a failed read, as the daemon's do.
fn best_effort<'a>() -> PassContext<'a> {
    PassContext { policy: ReadPolicy::BestEffort, ..PassContext::default() }
}

/// Opens a factory with an implementing agent at rest on #42, and returns the agent's name.
fn resting() -> TestResult<(Factory, String)> {
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
    factory.herdr.turn(&agent, "idle");
    Ok((factory, agent))
}

#[test]
fn the_agent_on_a_mentioned_issue_hears_the_reply_once_and_the_thread_gets_no_notice() -> TestResult {
    // Setup
    let (factory, agent) = resting()?;
    reply(&factory, 1, &["issue-42"])?;

    // Execute
    factory.pass(1_060)?;
    let first = factory.herdr.take_sent(&agent);
    factory.pass(1_120)?;

    // Assert
    assert_eq!(first, ["Reply 1."]);
    assert!(factory.herdr.take_sent(&agent).is_empty());
    assert!(notices(&factory)?.is_empty());
    Ok(())
}

#[test]
fn an_agent_mentioned_on_a_thread_it_started_hears_the_reply_once() -> TestResult {
    // Setup
    let (factory, agent) = resting()?;
    factory.specs.send_letter(&agent, news(1))?;
    reply(&factory, 1, &["issue-42"])?;

    // Execute
    factory.pass(1_060)?;
    factory.pass(1_120)?;

    // Assert
    assert_eq!(factory.herdr.take_sent(&agent), ["Reply 1."]);
    Ok(())
}

#[test]
fn the_agent_on_an_issue_hears_a_mention_of_its_pull_request() -> TestResult {
    // Setup
    let (factory, agent) = resting()?;
    let fingerprint = factory.herdr.fingerprint(&agent).ok_or("no fingerprint")?;
    factory.app.open_pull_request(7, 42);
    factory.app.mark_all(&fingerprint.marker());
    reply(&factory, 1, &["pr-7"])?;

    // Execute
    factory.pass(1_060)?;

    // Assert
    assert_eq!(factory.herdr.take_sent(&agent), ["Reply 1."]);
    assert!(notices(&factory)?.is_empty());
    Ok(())
}

#[test]
fn a_mention_of_an_archons_pull_request_or_its_issue_reaches_the_archon_once_with_no_notice() -> TestResult {
    for name in ["pr-7", "issue-42"] {
        // Setup
        let factory = with_pull_request(HERALD)?;
        factory.app.rewrite_all("fix/loader", "Closes #42");
        reply(&factory, 1, &[name])?;

        // Execute
        factory.pass(1_000)?;
        factory.pass(1_060)?;

        // Assert
        let letters = factory.archons.letters();
        let heard: Vec<_> = letters.iter().map(|(archon, letter)| (archon.as_str(), letter.text.as_str())).collect();
        assert_eq!(heard, [("herald", "Reply 1.")], "{name}");
        assert!(notices(&factory)?.is_empty(), "{name}");
    }
    Ok(())
}

#[test]
fn a_mention_of_a_pull_request_whose_archon_may_not_change_the_project_waits_with_one_notice() -> TestResult {
    // Setup
    let factory = with_pull_request("[archons.herald]\n")?;
    reply(&factory, 1, &["pr-7"])?;

    // Execute
    factory.pass(1_000)?;
    factory.pass(1_060)?;

    // Assert
    assert!(factory.archons.letters().is_empty());
    assert_eq!(notices(&factory)?, ["No agent is working on #7. The next one gets this reply."]);
    Ok(())
}

#[test]
fn the_aeon_hears_a_mention_once() -> TestResult {
    // Setup
    let factory = Factory::new(AEON, "")?;
    reply(&factory, 1, &["aeon"])?;

    // Execute
    factory.pass(1_060)?;
    let first = factory.herdr.take_sent("aeon");
    factory.pass(1_120)?;

    // Assert
    assert_eq!(first, ["Reply 1."]);
    assert!(factory.herdr.take_sent("aeon").is_empty());
    Ok(())
}

#[test]
fn an_aeon_that_starts_later_hears_a_mention_from_before_it_and_the_thread_gets_no_notice() -> TestResult {
    // Setup
    let factory = Factory::new(AEON, "")?;
    factory.herdr.close("aeon");
    reply(&factory, 1, &["aeon"])?;

    // Execute
    factory.pass(1_060)?;
    factory.herdr.seed_aeon();
    factory.pass(1_120)?;

    // Assert
    assert_eq!(factory.herdr.take_sent("aeon"), ["Reply 1."]);
    assert!(notices(&factory)?.is_empty());
    Ok(())
}

#[test]
fn a_mention_after_the_spec_waits_for_the_implementing_agent_and_no_later_agent_hears_it() -> TestResult {
    // Setup
    let factory = Factory::new(AEON, SPECCED)?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let writer = factory.herdr.agent("spec").ok_or("no spec agent launched")?;
    factory.desk().submit(&factory.app.repo, &ISSUE, "1. Read the file.", "abc1234", 1_010)?;
    factory.herdr.turn(&writer, "idle");
    reply(&factory, 1, &["issue-42"])?;

    // Execute
    factory.pass(1_060)?;
    let writer_heard = factory.herdr.take_sent(&writer);
    let while_waiting = notices(&factory)?;
    factory.desk().review_approve(&factory.app.repo, &ISSUE, "aeon", 1_070)?;
    factory.pass(1_120)?;
    let implementer = factory.herdr.agent("implement").ok_or("no implementing agent launched")?;
    factory.herdr.turn(&implementer, "idle");
    factory.pass(1_180)?;
    let implementer_heard = factory.herdr.take_sent(&implementer);
    factory.herdr.double(&implementer, "successor");
    factory.herdr.close(&implementer);
    factory.pass(1_240)?;

    // Assert
    assert!(writer_heard.is_empty(), "{writer_heard:?}");
    assert_eq!(while_waiting, ["No agent is working on #42. The next one gets this reply."]);
    assert_eq!(implementer_heard, ["Reply 1."]);
    assert!(factory.herdr.take_sent("successor").is_empty(), "the reply was heard");
    assert_eq!(notices(&factory)?.len(), 1);
    Ok(())
}

#[test]
fn a_mention_of_an_open_issue_no_agent_works_on_gets_one_notice_and_no_question_to_the_tracker() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(77, "Load the manifest");
    factory.app.tracker.change(77, |issue| issue.open_blockers = vec!["#41".to_owned()]);
    reply(&factory, 1, &["issue-77"])?;

    // Execute
    for now in [1_000, 1_060, 1_120] {
        factory.pass(now)?;
    }

    // Assert
    assert_eq!(notices(&factory)?, ["No agent is working on #77. The next one gets this reply."]);
    assert_eq!(factory.app.tracker.lookups(), 0);
    assert_eq!(factory.log.with("No agent is working on #77.").len(), 1);
    Ok(())
}

#[test]
fn a_mention_of_a_closed_issue_gets_one_notice_and_reaches_no_agent_after_the_issue_reopens() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.tracker.close(94);
    reply(&factory, 1, &["issue-94"])?;

    // Execute
    factory.pass(1_000)?;
    factory.app.tracker.reopen(94);
    factory.app.file(94, "Load the manifest");
    factory.pass(1_060)?;
    let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
    factory.herdr.turn(&agent, "idle");
    factory.pass(1_120)?;

    // Assert
    assert_eq!(notices(&factory)?, ["#94 is closed. No agent received this."]);
    assert!(factory.herdr.take_sent(&agent).is_empty());
    assert_eq!(factory.app.tracker.lookups(), 1);
    Ok(())
}

#[test]
fn an_issue_the_tracker_lists_neither_as_open_nor_as_closed_is_looked_up_once_and_its_reply_waits() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    reply(&factory, 1, &["issue-95"])?;

    // Execute
    factory.pass(1_000)?;
    factory.pass(1_060)?;

    // Assert
    assert_eq!(notices(&factory)?, ["No agent is working on #95. The next one gets this reply."]);
    assert_eq!(factory.app.tracker.lookups(), 1);
    Ok(())
}

#[test]
fn a_mention_of_a_pull_request_that_is_not_open_says_it_is_closed() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    reply(&factory, 1, &["pr-7"])?;

    // Execute
    factory.pass(1_000)?;
    factory.pass(1_060)?;

    // Assert
    assert_eq!(notices(&factory)?, ["#7 is closed. No agent received this."]);
    Ok(())
}

#[test]
fn a_mention_that_was_heard_or_answered_stays_so_once_its_project_is_no_longer_polled() -> TestResult {
    // Setup
    let (factory, agent) = resting()?;
    factory.app.tracker.close(94);
    reply(&factory, 1, &["issue-42", "issue-94"])?;
    factory.pass(1_060)?;
    let while_polled = notices(&factory)?;

    // Execute
    let [_, other] = factory.projects();
    run_pass(&factory.config, &[other], &factory.deps(), 14, 1_120, &PassContext::default())?;

    // Assert
    assert_eq!(factory.herdr.take_sent(&agent), ["Reply 1."]);
    assert_eq!(while_polled, ["#94 is closed. No agent received this."]);
    assert_eq!(notices(&factory)?, while_polled);
    Ok(())
}

#[test]
fn a_mention_gets_no_notice_until_the_tracker_says_whether_the_issue_is_closed() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.tracker.close(94);
    factory.app.tracker.fail_lookups_with(Some("the tracker is down"));
    reply(&factory, 1, &["issue-94"])?;

    // Execute
    factory.pass_with(1_000, &best_effort())?;
    let while_down = notices(&factory)?;
    factory.app.tracker.fail_lookups_with(None);
    factory.pass(1_060)?;

    // Assert
    assert!(while_down.is_empty(), "{while_down:?}");
    assert_eq!(notices(&factory)?, ["#94 is closed. No agent received this."]);
    Ok(())
}

#[test]
fn a_mention_gets_no_notice_while_the_open_issues_are_unread() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.tracker.fail_with(Some("the tracker is down"));
    reply(&factory, 1, &["issue-77"])?;

    // Execute
    factory.pass_with(1_000, &best_effort())?;

    // Assert
    assert!(notices(&factory)?.is_empty());
    assert_eq!(factory.app.tracker.lookups(), 0);
    Ok(())
}

#[test]
fn a_name_that_is_no_work_reaches_no_agent_and_gets_no_notice() -> TestResult {
    // Setup
    let (factory, agent) = resting()?;
    reply(&factory, 1, &[&agent, "aeon-2", "oracle", "issue-", "pr-x"])?;

    // Execute
    factory.pass(1_060)?;

    // Assert
    assert!(factory.herdr.take_sent(&agent).is_empty());
    assert!(notices(&factory)?.is_empty());
    Ok(())
}

#[test]
fn the_names_to_mention_are_the_agents_that_run_by_their_work_and_no_issue_without_one() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let repo = &factory.app.repo;
    factory.app.open_pull_request(9, 1);
    factory.app.rewrite_all("bump-the-lockfile", "Bumps it.");
    let fingerprint = Fingerprint::parse("lock-aaaaaa").ok_or("no fingerprint")?;
    factory.ledger.record_pull_request_fingerprint(repo, 9, &fingerprint)?;
    factory.herdr.seed_carrier("repairer", repo, &fingerprint);
    factory.app.file(42, "Load the manifest");
    factory.app.file(77, "Name the flag");
    factory.app.tracker.change(77, |issue| issue.open_blockers = vec!["#41".to_owned()]);
    let registry = WorkRegistry::new();
    let published = PassContext { work_registry: Some(&registry), ..PassContext::default() };

    // Execute
    let before = registry.mentionable_agents();
    factory.pass_with(1_000, &published)?;
    factory.pass_with(1_060, &published)?;

    // Assert
    assert_eq!(before, []);
    let agent = |name: &str, about: &str| MentionName {
        name: name.to_owned(),
        kind: MentionKind::Agent,
        about: about.to_owned(),
        project: Some("acme/app".to_owned()),
    };
    let expected = [agent("issue-42", "Load the manifest"), agent("pr-9", "Load the manifest")];
    assert_eq!(registry.mentionable_agents(), expected);
    Ok(())
}

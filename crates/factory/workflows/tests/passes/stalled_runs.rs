//! What follows the stop of a stalled agent, from its first stall to the operator's answer.

use std::path::PathBuf;

use egregore_factory_rules::daemon::effect::EffectKind;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    AgentSession, AgentWork, BlockingRequest, Checkout, IssueId, LedgerStore as _, NotResumedCause, Stage, StallAnswer,
    StateStore as _,
};

use crate::world::{Factory, TestResult, lock, red};

const MINUTE: u64 = 60;
const LAST_MESSAGE: &str = "Waiting for the build to finish.";

/// A factory whose agent on #42 stops making progress whenever the test lets time pass.
struct Stalling {
    factory: Factory,
    agent: String,
    fingerprint: Fingerprint,
    now: u64,
}

impl Stalling {
    /// Launches an agent that reports session `s1` in a worktree that carries its fingerprint.
    fn new(machine: &str) -> TestResult<Self> {
        let factory = Factory::new(machine, "")?;
        factory.app.file(42, "Load the manifest");
        factory.pass(1_000)?;
        let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
        let fingerprint = factory.herdr.fingerprint(&agent).ok_or("no fingerprint")?;
        factory.worktrees.hold(Checkout {
            path: PathBuf::from("/worktrees/issue-42"),
            branch: "egregore/issue-42".to_owned(),
            head: "abc1234".to_owned(),
            fingerprint: Some(fingerprint.clone()),
        });
        factory.herdr.say_last(LAST_MESSAGE);
        factory.runtime.report_session(&agent, &session("s1"));
        Ok(Self { factory, agent, fingerprint, now: 1_000 })
    }

    /// Runs a pass a minute after the last one.
    fn pass(&mut self) -> TestResult {
        self.now += MINUTE;
        self.factory.pass(self.now)?;
        Ok(())
    }

    /// Leaves the agent without progress until the stall watch nudged and stopped it.
    fn stall(&mut self) -> TestResult {
        self.pass()?;
        for _ in 0..2 {
            self.now += 31 * MINUTE;
            self.factory.pass(self.now)?;
        }
        match self.factory.herdr.agent("implement").or_else(|| self.factory.herdr.agent("repair")) {
            Some(agent) => Err(format!("{agent} still runs").into()),
            None => Ok(()),
        }
    }

    /// Stalls the agent twice in one session, which reaches the default limit, and lets the daemon ask the operator.
    fn stall_to_the_limit(&mut self) -> TestResult {
        self.stall()?;
        self.pass()?;
        self.stall()?;
        self.pass()
    }

    /// Returns the session that each launch was to resume, oldest first.
    fn sessions(&self) -> Vec<Option<AgentSession>> {
        self.factory.herdr.launches().into_iter().map(|launch| launch.resume).collect()
    }

    /// Returns the condition of each wait that the ledger holds for #42 or its pull request.
    fn waits(&self) -> TestResult<Vec<String>> {
        Ok(self.factory.ledger.waits(&self.factory.app.repo)?.into_iter().map(|wait| wait.condition).collect())
    }
}

fn session(id: &str) -> AgentSession {
    AgentSession {
        harness: "claude".to_owned(),
        session_id: id.to_owned(),
        transcript: PathBuf::from(format!("/transcripts/{id}.jsonl")),
    }
}

#[test]
fn the_first_stall_resumes_the_session_in_its_worktree_and_moves_no_issue_and_starts_no_spec_agent() -> TestResult {
    // Setup
    let mut stalling = Stalling::new("")?;
    let writes_before = stalling.factory.writes();

    // Execute
    stalling.stall()?;
    stalling.pass()?;

    // Assert
    let launches = stalling.factory.herdr.launches();
    let [_, resumed] = launches.as_slice() else { return Err(format!("{launches:?}").into()) };
    assert_eq!(resumed.resume, Some(session("s1")));
    assert_eq!((resumed.name.as_str(), resumed.work.kind.as_str()), (stalling.agent.as_str(), "implement"));
    assert_eq!((&resumed.fingerprint, resumed.branch.as_str()), (&stalling.fingerprint, "egregore/issue-42"));
    assert_eq!(resumed.worktree, PathBuf::from("/worktrees/issue-42"));
    assert!(resumed.prompt.contains("working 1h2m with no status message"), "{}", resumed.prompt);
    assert!(resumed.prompt.ends_with("stops it and asks the operator how the work goes on."), "{}", resumed.prompt);
    assert_eq!(stalling.factory.writes(), writes_before);
    assert!(stalling.factory.specs.stall_questions()?.is_empty());
    Ok(())
}

#[test]
fn a_resumed_or_a_replacing_agent_never_counts_as_an_agent_whose_issue_has_no_claim() -> TestResult {
    for resume_failure in [None, Some("the harness did not reach its prompt")] {
        // Setup
        let mut stalling = Stalling::new("")?;
        if let Some(reason) = resume_failure {
            stalling.factory.herdr.refuse_resumes(NotResumedCause::SessionLost, reason);
        }
        let subject = "acme/app #42";
        let recorded = |stalling: &Stalling, kind| stalling.factory.ledger.applied_effects(kind, subject);
        let launched_before = recorded(&stalling, EffectKind::Launch)?;

        // Execute
        stalling.stall()?;
        for _ in 0..3 {
            stalling.pass()?;
        }

        // Assert
        assert!(stalling.factory.herdr.agent("implement").is_some(), "{resume_failure:?}");
        assert_eq!(recorded(&stalling, EffectKind::Launch)?, launched_before, "{resume_failure:?}");
        let claims = stalling.factory.writes().iter().filter(|write| *write == "claim_issue").count();
        assert_eq!(claims, 1, "{resume_failure:?}");
    }
    Ok(())
}

#[test]
fn the_last_stall_of_a_session_asks_the_operator_and_starts_no_agent_until_they_answer() -> TestResult {
    // Setup
    let mut stalling = Stalling::new("")?;

    // Execute
    stalling.stall_to_the_limit()?;
    for _ in 0..3 {
        stalling.pass()?;
    }

    // Assert
    let questions = stalling.factory.specs.stall_questions()?;
    let [question] = questions.as_slice() else { return Err(format!("{questions:?}").into()) };
    assert_eq!(question.work, AgentWork::Implement(IssueId::GitLab(42)));
    assert_eq!(question.title, "Stalled agent on acme/app#42: Load the manifest");
    assert!(question.body.starts_with("The implementing agent stalled 2 times in the same session."), "{question:?}");
    assert_eq!(question.body.matches("Z: working 1h2m with no status message").count(), 2, "{question:?}");
    assert!(question.body.contains(&format!("> {LAST_MESSAGE}")), "{question:?}");
    assert_eq!(stalling.factory.herdr.launches().len(), 2);
    assert!(!stalling.factory.writes().iter().any(|write| write.starts_with("drop_claim")));
    assert_eq!(stalling.waits()?, ["stalled_with_operator"]);
    let blocking = stalling.factory.specs.blocking.lock().map_err(|e| e.to_string())?;
    assert_eq!(blocking.last(), Some(&vec![BlockingRequest::Thread("thr-stall-1".to_owned())]));
    Ok(())
}

#[test]
fn at_a_limit_of_one_the_first_stall_asks_the_operator() -> TestResult {
    // Setup
    let mut stalling = Stalling::new("")?;
    stalling.factory.config.max_session_stalls = std::num::NonZeroU32::MIN;

    // Execute
    stalling.stall()?;
    stalling.pass()?;

    // Assert
    assert_eq!(stalling.factory.specs.stall_questions()?.len(), 1);
    assert_eq!(stalling.factory.herdr.launches().len(), 1);
    Ok(())
}

#[test]
fn a_restarted_daemon_resumes_a_stopped_agent_once_and_still_asks_at_the_second_stall() -> TestResult {
    // Setup
    let mut stalling = Stalling::new("")?;

    // Execute
    stalling.stall()?;
    stalling.factory.restart();
    stalling.pass()?;
    stalling.pass()?;
    let after_first = stalling.factory.herdr.launches().len();
    stalling.factory.restart();
    stalling.stall()?;
    stalling.factory.restart();
    stalling.pass()?;
    stalling.pass()?;

    // Assert
    assert_eq!(after_first, 2);
    assert_eq!(stalling.factory.herdr.launches().len(), 2);
    assert_eq!(stalling.factory.specs.stall_questions()?.len(), 1);
    Ok(())
}

#[test]
fn a_session_that_cannot_be_resumed_gets_a_new_agent_on_the_same_branch_without_a_cooldown() -> TestResult {
    // Setup
    let mut stalling = Stalling::new("")?;
    stalling.factory.herdr.refuse_resumes(NotResumedCause::SessionLost, "the harness did not reach its prompt");

    // Execute
    stalling.stall()?;
    stalling.pass()?;
    let held = stalling.factory.herdr.agent("implement");
    stalling.pass()?;

    // Assert
    let launches = stalling.factory.herdr.launches();
    let [_, refused, replacing] = launches.as_slice() else { return Err(format!("{launches:?}").into()) };
    assert_eq!((refused.resume.is_some(), held), (true, None));
    assert_eq!((&replacing.resume, replacing.work.kind.as_str()), (&None, "implement"));
    assert_eq!((&replacing.fingerprint, replacing.branch.as_str()), (&stalling.fingerprint, "egregore/issue-42"));
    for part in
        ["## Earlier agent", "The session could not be resumed: the harness did not reach its prompt.", LAST_MESSAGE]
    {
        assert!(replacing.prompt.contains(part), "{part} in {}", replacing.prompt);
    }
    assert!(stalling.factory.runtime.cooldowns().is_empty());
    Ok(())
}

#[test]
fn a_session_that_starts_too_slowly_once_goes_on_at_the_next_try() -> TestResult {
    // Setup
    let mut stalling = Stalling::new("")?;
    stalling.factory.herdr.refuse_resumes(NotResumedCause::StartTimeout, "the session did not start working");
    stalling.stall()?;
    stalling.pass()?;

    // Execute
    stalling.factory.herdr.accept_resumes();
    stalling.pass()?;

    // Assert
    assert_eq!(stalling.sessions(), [None, Some(session("s1")), Some(session("s1"))]);
    assert_eq!(stalling.factory.herdr.agent("implement"), Some(stalling.agent.clone()));
    assert!(stalling.factory.ledger.open_stalls()?.is_empty());
    Ok(())
}

#[test]
fn a_session_that_starts_too_slowly_twice_gets_a_new_agent_even_when_the_daemon_restarts_in_between() -> TestResult {
    // Setup
    let mut stalling = Stalling::new("")?;
    stalling.factory.herdr.refuse_resumes(NotResumedCause::StartTimeout, "the session did not start working");

    // Execute
    stalling.stall()?;
    stalling.pass()?;
    stalling.factory.restart();
    stalling.pass()?;
    stalling.pass()?;

    // Assert
    assert_eq!(stalling.sessions(), [None, Some(session("s1")), Some(session("s1")), None]);
    let replacing = stalling.factory.herdr.launches().pop().ok_or("no launch")?;
    let failure = "The session could not be resumed: the session did not start working.";
    assert!(replacing.prompt.contains(failure), "{}", replacing.prompt);
    Ok(())
}

#[test]
fn new_agents_that_stall_in_a_row_without_a_session_ask_the_operator_at_the_limit() -> TestResult {
    // Setup
    let mut stalling = Stalling::new("")?;
    stalling.factory.herdr.refuse_resumes(NotResumedCause::SessionLost, "the harness did not reach its prompt");
    stalling.stall()?;
    stalling.pass()?;
    stalling.pass()?;
    stalling.factory.runtime.report_session(&stalling.agent, &session("s2"));

    // Execute
    stalling.stall()?;
    stalling.pass()?;

    // Assert
    let questions = stalling.factory.specs.stall_questions()?;
    assert_eq!(questions.len(), 1);
    assert!(questions[0].body.starts_with("2 agents in a row stalled on this work"), "{questions:?}");
    Ok(())
}

#[test]
fn a_new_agent_after_the_operators_answer_reads_their_note_and_starts_a_count_of_its_own() -> TestResult {
    // Setup
    let mut stalling = Stalling::new("")?;
    stalling.stall_to_the_limit()?;

    // Execute
    stalling
        .factory
        .specs
        .answer_stall_questions(&StallAnswer::StartAgent { note: "Skip the slow test.".to_owned() })?;
    stalling.pass()?;
    stalling.factory.runtime.report_session(&stalling.agent, &session("s2"));
    stalling.stall()?;
    stalling.pass()?;

    // Assert
    let launches = stalling.factory.herdr.launches();
    let [_, _, replacing, resumed] = launches.as_slice() else { return Err(format!("{launches:?}").into()) };
    assert!(replacing.prompt.contains("The operator wrote to you:\n\nSkip the slow test."), "{}", replacing.prompt);
    assert_eq!((&replacing.resume, &resumed.resume), (&None, &Some(session("s2"))));
    Ok(())
}

#[test]
fn an_issue_that_the_operator_sends_back_is_released_with_the_report_and_their_note() -> TestResult {
    // Setup
    let mut stalling = Stalling::new("")?;
    stalling.stall_to_the_limit()?;

    // Execute
    let answer = StallAnswer::HandBack { note: "The issue needs a design.".to_owned(), at: stalling.now };
    stalling.factory.specs.answer_stall_questions(&answer)?;
    stalling.pass()?;
    stalling.pass()?;

    // Assert
    let writes = stalling.factory.writes();
    let released: Vec<&String> = writes.iter().filter(|write| write.starts_with("drop_claim")).collect();
    let [comment] = released.as_slice() else { return Err(format!("{writes:?}").into()) };
    for part in [
        "drop_claim #42: ",
        "- **Stage:** implement\n",
        "> The issue needs a design.",
        "once the maintainer marks it ready again.",
    ] {
        assert!(comment.contains(part), "{part} in {comment}");
    }
    assert!(comment.ends_with("\n\n<!-- egregore:agent issue-42 -->"), "{comment}");
    assert_eq!(stalling.factory.herdr.launches().len(), 2);
    Ok(())
}

/// Stalls the implementing agent of #42 to the limit while its pull request #7 is open, and has the operator send the
/// issue back.
fn sent_back_with_a_pull_request() -> TestResult<Stalling> {
    sent_back_with_a_pull_request_by(|_| ())
}

/// Does what [`sent_back_with_a_pull_request`] does, on a factory that `prepare` changed first.
fn sent_back_with_a_pull_request_by(prepare: impl FnOnce(&Stalling)) -> TestResult<Stalling> {
    let mut stalling = Stalling::new("")?;
    prepare(&stalling);
    stalling.factory.app.open_pull_request(7, 42);
    stalling.factory.app.mark_all(&stalling.fingerprint.marker());
    stalling.stall_to_the_limit()?;
    let answer = StallAnswer::HandBack { note: String::new(), at: stalling.now };
    stalling.factory.specs.answer_stall_questions(&answer)?;
    stalling.pass()?;
    Ok(stalling)
}

/// Something on a pull request that otherwise brings an agent to it, with its name.
type Cause = (&'static str, fn(&Stalling));

#[test]
fn no_agent_starts_on_the_open_pull_request_of_an_issue_sent_back_until_the_issue_is_ready_again() -> TestResult {
    let causes: [Cause; 3] = [
        ("red CI", |stalling| stalling.factory.app.forge.finish_ci(&red())),
        ("a comment", |stalling| {
            stalling.factory.app.forge.give_feedback(70, 7, "Try the other parser.", stalling.now + 1);
        }),
        ("a conflict", |stalling| stalling.factory.app.conflict_all("")),
    ];
    for (cause, happen) in causes {
        // Setup
        let mut stalling = sent_back_with_a_pull_request()?;
        let launched = stalling.factory.herdr.launches().len();

        // Execute
        happen(&stalling);
        // The default `[ci] repair_delay_minutes` has to pass first.
        stalling.now += 10 * MINUTE;
        stalling.pass()?;
        stalling.factory.restart();
        stalling.pass()?;
        let (held, waits) = (stalling.factory.herdr.launches().len(), stalling.waits()?);
        stalling.factory.app.tracker.change(42, |issue| issue.stage = Stage::Ready);
        stalling.pass()?;
        stalling.pass()?;

        // Assert
        assert_eq!(held, launched, "{cause}");
        assert!(waits.contains(&"left_to_operator".to_owned()), "{cause}: {waits:?}");
        assert_eq!(stalling.factory.herdr.launches().len(), launched + 1, "{cause}");
        let releases = stalling.factory.writes().iter().filter(|write| write.starts_with("drop_claim")).count();
        assert_eq!(releases, 1, "{cause}");
    }
    Ok(())
}

#[test]
fn an_issue_that_moved_before_its_release_failed_still_keeps_agents_off_its_pull_request() -> TestResult {
    // Setup
    let mut stalling = sent_back_with_a_pull_request_by(|stalling| {
        *lock(&stalling.factory.app.tracker.release_comment_down) = Some("502 Bad Gateway".to_owned());
    })?;
    let launched = stalling.factory.herdr.launches().len();

    // Execute
    stalling.factory.app.forge.finish_ci(&red());
    stalling.now += 10 * MINUTE;
    stalling.pass()?;
    stalling.pass()?;

    // Assert
    assert_eq!(stalling.factory.herdr.launches().len(), launched);
    assert!(stalling.waits()?.contains(&"left_to_operator".to_owned()), "{:?}", stalling.waits()?);
    Ok(())
}

#[test]
fn the_stall_of_an_issue_sent_back_ends_when_its_pull_request_closes() -> TestResult {
    // Setup
    let mut stalling = sent_back_with_a_pull_request()?;
    stalling.pass()?;
    let held = stalling.factory.ledger.open_stalls()?.len();

    // Execute
    stalling.factory.app.abandon_all(stalling.now);
    stalling.pass()?;

    // Assert
    assert_eq!((held, stalling.factory.ledger.open_stalls()?.len()), (1, 0));
    Ok(())
}

#[test]
fn a_stall_of_an_issue_that_closed_ends_and_withdraws_its_question() -> TestResult {
    // Setup
    let mut stalling = Stalling::new("")?;
    stalling.stall_to_the_limit()?;

    // Execute
    stalling.factory.app.tracker.remove(42);
    stalling.pass()?;

    // Assert
    assert!(stalling.factory.ledger.open_stalls()?.is_empty());
    assert_eq!(stalling.factory.herdr.launches().len(), 2);
    Ok(())
}

/// Stalls a repair agent on pull request #7 to the limit, on a head whose CI stays red.
fn stalled_repair() -> TestResult<Stalling> {
    let mut stalling = Stalling::new("")?;
    stalling.factory.herdr.close(&stalling.agent);
    stalling.factory.app.open_pull_request(7, 42);
    stalling.factory.app.mark_all(&stalling.fingerprint.marker());
    stalling.factory.app.forge.finish_ci(&red());
    // The default `[ci] repair_delay_minutes` has to pass first.
    stalling.now += 10 * MINUTE;
    stalling.pass()?;
    let repairer = stalling.factory.herdr.agent("repair").ok_or("no repair agent")?;
    stalling.factory.runtime.report_session(&repairer, &session("s2"));
    stalling.stall_to_the_limit()?;
    Ok(stalling)
}

#[test]
fn a_pull_request_left_to_the_operator_gets_no_agent_until_its_head_changes() -> TestResult {
    // Setup
    let mut stalling = stalled_repair()?;
    let question = stalling.factory.specs.stall_questions()?.pop().ok_or("no question")?;
    let answer = StallAnswer::HandBack { note: String::new(), at: stalling.now };

    // Execute
    stalling.factory.specs.answer_stall_questions(&answer)?;
    stalling.pass()?;
    stalling.pass()?;
    let (kept, waits) = (stalling.factory.herdr.launches().len(), stalling.waits()?);
    stalling.factory.app.forge.push_all("def5678");
    stalling.factory.app.forge.finish_ci(&red());
    stalling.pass()?;

    // Assert
    assert_eq!(question.work, AgentWork::Repair { pr_number: 7 });
    assert_eq!(kept, 3);
    assert!(waits.contains(&"left_to_operator".to_owned()), "{waits:?}");
    assert_eq!(stalling.factory.herdr.launches().len(), 4);
    Ok(())
}

#[test]
fn a_comment_after_the_operator_kept_a_pull_request_brings_an_agent_back_to_it() -> TestResult {
    // Setup
    let mut stalling = stalled_repair()?;
    let answer = StallAnswer::HandBack { note: String::new(), at: stalling.now };
    stalling.factory.specs.answer_stall_questions(&answer)?;
    stalling.pass()?;

    // Execute
    stalling.factory.app.forge.give_feedback(70, 7, "Try the other parser.", stalling.now + 1);
    stalling.pass()?;
    stalling.pass()?;

    // Assert
    assert_eq!(stalling.factory.herdr.launches().len(), 4);
    assert!(stalling.factory.ledger.open_stalls()?.is_empty());
    Ok(())
}

#[test]
fn a_new_repair_agent_after_the_operators_answer_continues_in_the_checkout_of_the_pull_request() -> TestResult {
    // Setup
    let mut stalling = stalled_repair()?;

    // Execute
    stalling.factory.specs.answer_stall_questions(&StallAnswer::StartAgent { note: String::new() })?;
    stalling.pass()?;

    // Assert
    let launches = stalling.factory.herdr.launches();
    let replacing = launches.last().ok_or("no launch")?;
    assert_eq!((&replacing.resume, replacing.work.kind.as_str()), (&None, "repair"));
    assert_eq!(replacing.worktree, PathBuf::from("/worktrees/issue-42"));
    assert!(replacing.prompt.starts_with("# Continue the Repair of PR #7 (acme/app)"), "{}", replacing.prompt);
    assert!(replacing.prompt.contains("## Earlier agent"), "{}", replacing.prompt);
    assert!(!replacing.prompt.contains("{{"), "{}", replacing.prompt);
    Ok(())
}

#[test]
fn a_harness_that_fails_to_resume_one_session_is_not_tried_with_another_until_the_next_pass() -> TestResult {
    // Setup
    let mut stalling = Stalling::new("")?;
    stalling.factory.app.file(43, "Save the manifest");
    stalling.pass()?;
    let second = stalling.factory.herdr.launches().pop().ok_or("no second agent")?;
    stalling.factory.worktrees.hold(Checkout {
        path: second.worktree.clone(),
        branch: second.branch.clone(),
        head: "abc1234".to_owned(),
        fingerprint: Some(second.fingerprint.clone()),
    });
    stalling.factory.runtime.report_session(&second.name, &session("s2"));
    stalling.stall()?;
    stalling.factory.herdr.refuse_resumes(NotResumedCause::SessionLost, "the harness ended at once");
    let resumes = |stalling: &Stalling| {
        let launches = stalling.factory.herdr.launches();
        launches.into_iter().filter_map(|launch| launch.resume).map(|session| session.session_id).collect::<Vec<_>>()
    };

    // Execute
    stalling.pass()?;
    let after_one = resumes(&stalling);
    stalling.pass()?;

    // Assert
    assert_eq!(after_one, ["s1"]);
    assert_eq!(resumes(&stalling), ["s1", "s2"]);
    Ok(())
}

#[test]
fn a_new_agent_that_the_harness_refuses_leaves_the_stall_open_and_no_terminal_behind() -> TestResult {
    // Setup
    let mut stalling = Stalling::new("")?;
    stalling.stall_to_the_limit()?;
    let answer = StallAnswer::StartAgent { note: String::new() };
    stalling.factory.specs.answer_stall_questions(&answer)?;
    stalling.factory.herdr.refuse_launches("usage limit reached");

    // Execute
    stalling.pass()?;

    // Assert
    assert_eq!(stalling.factory.herdr.agent("implement"), None);
    assert_eq!(stalling.factory.ledger.open_stalls()?.len(), 1);
    assert!(!stalling.factory.runtime.cooldowns().is_empty());
    Ok(())
}

#[test]
fn a_new_agent_for_an_issue_whose_pull_request_is_open_continues_the_pull_request() -> TestResult {
    // Setup
    let mut stalling = Stalling::new("")?;
    stalling.factory.app.open_pull_request(7, 42);
    stalling.factory.app.mark_all(&stalling.fingerprint.marker());
    stalling.factory.herdr.refuse_resumes(NotResumedCause::SessionLost, "the harness did not reach its prompt");

    // Execute
    stalling.stall()?;
    stalling.pass()?;
    stalling.pass()?;

    // Assert
    let replacing = stalling.factory.herdr.launches().pop().ok_or("no launch")?;
    assert_eq!((&replacing.resume, replacing.work.kind.as_str()), (&None, "repair"));
    assert!(replacing.prompt.starts_with("# Continue the Repair of PR #7 (acme/app)"), "{}", replacing.prompt);
    assert!(replacing.prompt.contains("## Earlier agent"), "{}", replacing.prompt);
    Ok(())
}

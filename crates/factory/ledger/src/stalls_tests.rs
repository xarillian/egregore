use std::path::PathBuf;

use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    AgentObservation, AgentSession, AgentStage, RepoId, RunWork, SessionStall, StallOutcome, StallRecord, StalledRun,
    StateStore as _,
};
use proptest::option;
use proptest::prelude::*;
use proptest::sample::select;

use super::SqliteLedger;
use super::schema::init_schema;

/// 2026-12-22T20:00:00Z.
const T0: u64 = 1_797_969_600;

fn session(id: &str) -> AgentSession {
    AgentSession {
        harness: "claude".to_owned(),
        session_id: id.to_owned(),
        transcript: PathBuf::from(format!("/transcripts/{id}.jsonl")),
    }
}

fn agent(terminal: &str, session: Option<AgentSession>) -> AgentObservation {
    AgentObservation {
        repo: RepoId::parse("acme/app").expect("repo"),
        work: RunWork::Issue("#42".to_owned()),
        stage: AgentStage::Implement,
        agent: "ldthmrgp".to_owned(),
        terminal: terminal.to_owned(),
        harness: "claude".to_owned(),
        model: Some("opus".to_owned()),
        effort: Some("medium".to_owned()),
        worktree: "/tmp/issue-42".to_owned(),
        branch: Some("egregore/issue-42".to_owned()),
        state: "working".to_owned(),
        status_message: None,
        fingerprint: Fingerprint::parse("ldthmrgp-abc123"),
        session,
    }
}

fn stall(reason: &str) -> StallRecord {
    StallRecord {
        reason: reason.to_owned(),
        next_step: "Open the pull request.".to_owned(),
        report: "- **Stage:** implement".to_owned(),
        last_message: None,
        head_sha: None,
    }
}

/// Starts a run for `agent`, stops it for `reason`, and returns the open stall.
fn stop(ledger: &SqliteLedger, agent: &AgentObservation, reason: &str, at: u64) -> StalledRun {
    drop(ledger.record_run_start(agent, at).expect("start"));
    ledger.record_stall(&agent.terminal, &stall(reason), at).expect("stall");
    drop(ledger.end_run(&agent.terminal, "stalled", at).expect("end"));
    let open = ledger.open_stalls().expect("stalls");
    let [stalled] = open.as_slice() else { panic!("one open stall, not {open:?}") };
    stalled.clone()
}

#[test]
fn a_run_keeps_the_first_fingerprint_and_session_that_a_pass_observes_of_it() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let unidentified = AgentObservation { fingerprint: None, ..agent("t1", None) };
    let observe = |agent: AgentObservation| {
        drop(ledger.observe_agents(&[agent], &[], T0).expect("observe"));
        ledger.run_session("t1").expect("session")
    };

    // Execute
    let seen = [unidentified, agent("t1", Some(session("s1"))), agent("t1", Some(session("s2"))), agent("t1", None)]
        .map(observe);
    ledger.record_stall("t1", &stall("idle"), T0).expect("stall");

    // Assert
    assert_eq!(seen, [None, Some(session("s1")), Some(session("s1")), Some(session("s1"))]);
    let open = ledger.open_stalls().expect("stalls");
    assert_eq!(open[0].run.fingerprint, Fingerprint::parse("ldthmrgp-abc123"));
}

#[test]
fn the_stalls_of_a_session_count_over_all_of_its_runs_and_a_new_session_starts_at_its_own() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let reasons = |stalled: &StalledRun| {
        stalled.session_stalls.iter().map(|SessionStall { at, reason }| (*at, reason.clone())).collect::<Vec<_>>()
    };

    // Execute
    let first = stop(&ledger, &agent("t1", Some(session("s1"))), "idle", T0);
    ledger.end_stall(first.id, StallOutcome::Resumed, T0).expect("resumed");
    let second = stop(&ledger, &agent("t2", Some(session("s1"))), "red CI", T0 + 60);
    ledger.end_stall(second.id, StallOutcome::Replaced, T0 + 60).expect("replaced");
    let other = stop(&ledger, &agent("t3", Some(session("s2"))), "idle again", T0 + 120);

    // Assert
    assert_eq!(reasons(&first), [(T0, "idle".to_owned())]);
    assert_eq!(reasons(&second), [(T0, "idle".to_owned()), (T0 + 60, "red CI".to_owned())]);
    assert_eq!(reasons(&other), [(T0 + 120, "idle again".to_owned())]);
}

#[test]
fn a_run_keeps_its_first_stall_and_an_ended_run_gets_none() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let stopped = stop(&ledger, &agent("t1", None), "idle", T0);

    // Execute
    ledger.record_stall("t1", &stall("after its end"), T0 + 1).expect("ended run");
    drop(ledger.record_run_start(&agent("t2", None), T0 + 2).expect("start"));
    ledger.record_stall("t2", &stall("first"), T0 + 2).expect("stall");
    ledger.record_stall("t2", &stall("second"), T0 + 3).expect("stall");

    // Assert
    let open = ledger.open_stalls().expect("stalls");
    assert_eq!(open[0], stopped);
    assert_eq!(open.iter().map(|stalled| stalled.stall.reason.as_str()).collect::<Vec<_>>(), ["idle", "first"]);
}

#[test]
fn replacements_count_in_a_row_until_a_resume_or_an_answered_question_breaks_the_row() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let mut at = T0;
    let mut stop_and_end = |outcome: StallOutcome, thread: Option<&str>| {
        at += 60;
        let stalled = stop(&ledger, &agent(&format!("t{at}"), None), "idle", at);
        if let Some(thread) = thread {
            ledger.record_stall_question(stalled.id, thread).expect("question");
        }
        ledger.end_stall(stalled.id, outcome, at).expect("end");
        stalled.unanswered_replacements
    };

    // Execute
    let counts = [
        stop_and_end(StallOutcome::Replaced, None),
        stop_and_end(StallOutcome::Replaced, None),
        stop_and_end(StallOutcome::Replaced, Some("thr-7")),
        stop_and_end(StallOutcome::Replaced, None),
        stop_and_end(StallOutcome::Resumed, None),
        stop_and_end(StallOutcome::Replaced, None),
    ];

    // Assert
    assert_eq!(counts, [1, 2, 3, 1, 2, 1]);
}

#[test]
fn upgrading_a_version_7_ledger_adds_the_stalls_and_keeps_its_runs() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    drop(ledger.record_run_start(&agent("t1", None), T0).expect("start"));
    ledger
        .conn
        .execute_batch(
            "DROP TABLE stalls;
             ALTER TABLE runs DROP COLUMN fingerprint;
             ALTER TABLE runs DROP COLUMN session_id;
             ALTER TABLE runs DROP COLUMN transcript;
             DELETE FROM schema_migrations WHERE component = 'ledger' AND version = 9;",
        )
        .expect("version 7");

    // Execute
    init_schema(&ledger.conn).expect("upgrade");
    drop(ledger.observe_agents(&[agent("t1", Some(session("s1")))], &[], T0 + 60).expect("observe"));

    // Assert
    assert_eq!(ledger.open_run_terminals().expect("runs"), ["t1"]);
    assert_eq!(ledger.run_session("t1").expect("session"), Some(session("s1")));
    assert_eq!(ledger.open_stalls().expect("stalls"), []);
}

fn observation() -> impl Strategy<Value = AgentObservation> {
    (
        prop_oneof![
            any::<u32>().prop_map(|number| RunWork::Issue(format!("#{number}"))),
            any::<u32>().prop_map(|number| RunWork::PullRequest(number.into())),
        ],
        select(vec![AgentStage::Spec, AgentStage::Implement, AgentStage::Repair]),
        select(vec!["claude", "antigravity", "pi"]),
        (option::of(".*"), option::of(".*"), option::of(".*"), option::of(".*")),
        option::of("[a-f0-9]{6}"),
        option::of(("[a-z0-9-]{1,20}", "/[ -~]{1,40}")),
    )
        .prop_map(|(work, stage, harness, (model, effort, branch, status_message), fingerprint, session)| {
            AgentObservation {
                work,
                stage,
                harness: harness.to_owned(),
                model,
                effort,
                branch,
                status_message,
                fingerprint: fingerprint.and_then(|suffix| Fingerprint::parse(&format!("ldthmrgp-{suffix}"))),
                session: session.map(|(session_id, transcript)| AgentSession {
                    harness: harness.to_owned(),
                    session_id,
                    transcript: transcript.into(),
                }),
                ..agent("t1", None)
            }
        })
}

proptest! {
    #[test]
    fn a_stored_stall_reads_back_equal(
        run in observation(),
        texts in (".*", ".*", ".*"),
        last_message in option::of(".*"),
        head_sha in option::of("[a-f0-9]{40}"),
        resume_failure in option::of(".*"),
        thread in option::of("thr-[0-9]{1,4}"),
    ) {
        // Setup
        let ledger = SqliteLedger::open_in_memory().expect("ledger");
        let (reason, next_step, report) = texts;
        let stall = StallRecord { reason: reason.clone(), next_step, report, last_message, head_sha };
        drop(ledger.record_run_start(&run, T0).expect("start"));

        // Execute
        ledger.record_stall("t1", &stall, T0).expect("stall");
        if let Some(reason) = &resume_failure {
            ledger.record_resume_failure(1, reason).expect("resume failure");
        }
        if let Some(thread) = &thread {
            ledger.record_stall_question(1, thread).expect("question");
        }

        // Assert
        let session_stalls = vec![SessionStall { at: T0, reason }];
        let stored = StalledRun { id: 1, run, stall, session_stalls, unanswered_replacements: 1, resume_failure, thread };
        prop_assert_eq!(ledger.open_stalls().expect("stalls"), [stored]);
    }
}

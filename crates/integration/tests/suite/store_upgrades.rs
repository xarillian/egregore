//! Opens one `egregore.db` in an older layout with each store that shares it, as the daemon does when it starts.

use std::collections::BTreeMap;

use egregore_contracts::DaemonPollingState;
use egregore_divining_domain::RankWeights;
use egregore_divining_store::DiviningStore;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::adversarial_review::{AgentModel, ClaimedChange, ReviewId};
use egregore_factory_rules::daemon::effect::{AppliedEffect, failed_judgement_key};
use egregore_factory_rules::ports::{
    ChangeReviewStore as _, CommittedChange, IssueId, LedgerStore, RepoId, ReviewRequest, StateStore, StatusSource,
};
use egregore_swarm_store::SwarmStore;
use egregore_test_support::temp_socket_dir;
use rusqlite::Connection;

/// Takes a new database back to ledger version 3, divining version 6, and swarm version 1.
const OLDER_LAYOUT: &str = "
ALTER TABLE daemon_state DROP COLUMN stopped;
DROP TABLE stop_requests;
DROP TABLE archon_worktrees;
DROP TABLE pull_request_fingerprints;
DROP INDEX triage_verdicts_head;
ALTER TABLE triage_verdicts DROP COLUMN description;
ALTER TABLE verdict_handovers DROP COLUMN source;
ALTER TABLE daemon_actions DROP COLUMN detail;
DROP TABLE issue_steps;
DROP TABLE step_changes;
DROP TABLE usage_limits;
DROP INDEX changes_subject;
DROP TABLE waits;
CREATE TABLE waits (repo TEXT NOT NULL, work TEXT NOT NULL, reason TEXT NOT NULL, since TEXT NOT NULL,
    PRIMARY KEY (repo, work));

ALTER TABLE threads DROP COLUMN parent_kind;
DROP TABLE held_answers;
DROP TABLE work_reactions;
DROP INDEX idx_questions_issue;
DROP TABLE rank_weights;
CREATE TABLE rank_weights (id INTEGER PRIMARY KEY AUTOINCREMENT, weights_json TEXT NOT NULL,
    active INTEGER NOT NULL CHECK(active IN (0, 1)), source_proposal_id TEXT, activated_at INTEGER NOT NULL);
CREATE UNIQUE INDEX idx_rank_weights_single_active ON rank_weights(active) WHERE active = 1;
CREATE TABLE weight_proposals (id TEXT PRIMARY KEY, proposer_id TEXT NOT NULL, weights_json TEXT NOT NULL,
    rationale TEXT NOT NULL DEFAULT '', based_on_seq INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending', 'approved', 'rejected')),
    created_at INTEGER NOT NULL, resolved_at INTEGER);

ALTER TABLE archon_wake_batches DROP COLUMN wake_source;

DROP TABLE stalls;
ALTER TABLE runs DROP COLUMN fingerprint;
ALTER TABLE runs DROP COLUMN session_id;
ALTER TABLE runs DROP COLUMN transcript;
DELETE FROM schema_migrations WHERE (component = 'ledger' AND version > 3)
    OR (component = 'divining' AND version > 6) OR (component = 'swarm' AND version > 1);
";

const OLDER_ROWS: &str = "
INSERT INTO daemon_state (id, polling, updated_at) VALUES (1, 0, 100);
INSERT INTO waits VALUES ('acme/app', '#7', 'no free slot', '2026-12-22T09:00:00Z');
INSERT INTO daemon_actions VALUES ('review-judgement', 'acme/app pull request 7', 'sha-7 failed', 100);
INSERT INTO triage_verdicts (kind, repo, target_number, head_sha, verdict, reasons_json, classifiers_json)
    VALUES ('review', 'acme/app', 7, 'sha-7', 'action_required', '[\"Touches a guardrail\"]', '[]');
INSERT INTO verdict_handovers (repo, pr_number, head_sha, state, description)
    VALUES ('acme/app', 7, 'sha-7', 'failure', 'Touches a guardrail');
INSERT INTO weight_proposals VALUES ('wp-1', 'divining', '{}', 'urgent threads opened first', 7, 'approved', 100, 110);
INSERT INTO archon_wake_batches (batch_id, agent_name, trigger_kind, fired_at, outcome)
    VALUES ('batch-old', 'herald', 'mailbox', 1000, 'completed');
";

#[test]
fn a_database_that_every_store_has_to_upgrade_keeps_its_pause_verdicts_learned_weights_and_wakes() {
    // Setup
    let dir = temp_socket_dir("store-upgrades");
    let path = dir.join("egregore.db");
    drop((SqliteLedger::open(&path).expect("ledger"), SwarmStore::open(&path).expect("swarm")));
    drop(DiviningStore::open(&path).expect("divining"));
    let learned = RankWeights { urgency_urgent: 99.0, ..RankWeights::default() };
    let old = Connection::open(&path).expect("database");
    old.execute_batch(OLDER_LAYOUT).expect("older layout");
    old.execute_batch(OLDER_ROWS).expect("older rows");
    old.execute(
        "INSERT INTO rank_weights (weights_json, active, source_proposal_id, activated_at) VALUES (?1, 1, 'wp-1', 110)",
        [serde_json::to_string(&learned).expect("encode")],
    )
    .expect("older weights");
    let repo = RepoId::parse("acme/app").expect("repo");

    // Execute
    let ledger = SqliteLedger::open(&path).expect("upgrade the ledger");
    let swarm = SwarmStore::open(&path).expect("upgrade swarm");
    let divining = DiviningStore::open(&path).expect("upgrade divining");

    // Assert
    assert_eq!(ledger.daemon_polling_state().expect("polling state"), DaemonPollingState::Paused);
    assert_eq!(ledger.stop_requests().expect("stop requests"), []);
    assert_eq!(ledger.waits(&repo).expect("waits"), [], "the next pass writes them again with their conditions");
    let head = (7, "sha-7".to_owned());
    assert_eq!(ledger.review_verdicts(&repo).expect("verdicts")[&head].reasons, ["Touches a guardrail"]);
    let handed_over = ledger.handed_over_verdict(&repo, 7, "sha-7").expect("hand-over").expect("kept");
    assert_eq!(handed_over.source, StatusSource::Forge(None));
    assert_eq!(ledger.pull_request_fingerprints(&repo).expect("fingerprints"), []);
    assert_eq!(ledger.open_stalls().expect("stalls"), []);
    let failed = failed_judgement_key(&repo, 7, "sha-7");
    let kept = AppliedEffect { event: failed.event, applied_at: 100, detail: None };
    assert_eq!(ledger.applied_effects(failed.kind, &failed.subject).expect("effects"), [kept]);
    let weights = divining.active_weights().expect("weights");
    assert_eq!((weights.weights, weights.rationale.as_str()), (learned, "urgent threads opened first"));
    assert_eq!(divining.held_answers().expect("held answers"), []);
    assert_eq!(swarm.count_wakes_since("herald", 0).expect("wakes"), 1);
    assert_eq!(swarm.count_agent_wakes_since("herald", 0).expect("agent wakes"), 0);
    let versions: BTreeMap<String, i64> = old
        .prepare("SELECT component, MAX(version) FROM schema_migrations GROUP BY component")
        .and_then(|mut statement| statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect())
        .expect("versions");
    assert_eq!(
        versions,
        BTreeMap::from([("divining", 12), ("ledger", 13), ("swarm", 4)].map(|(k, v)| (k.to_owned(), v)))
    );
    drop(std::fs::remove_dir_all(&dir));
}

#[test]
fn a_ledger_from_before_the_reviews_of_changes_keeps_its_rows_and_stores_reviews() {
    // Setup
    let dir = std::env::temp_dir().join(format!("egregore-upgrade-reviews-{}", std::process::id()));
    drop(std::fs::remove_dir_all(&dir));
    let path = dir.join("egregore.db");
    drop(SqliteLedger::open(&path).expect("ledger"));
    Connection::open(&path)
        .and_then(|old| {
            old.execute_batch(
                "DROP TABLE review_findings; DROP TABLE change_reviews;
                 DELETE FROM schema_migrations WHERE component = 'ledger' AND version > 12;
                 INSERT INTO stop_requests (terminal, agent, asked_at) VALUES ('t1', 'sigil', 100);",
            )
        })
        .expect("version 12");
    let repo = RepoId::parse("acme/app").expect("repo");
    let change = ClaimedChange { repo, issue: IssueId::GitHub(7), episode: 0 };
    let request = ReviewRequest {
        id: ReviewId { change: change.clone(), number: 1 },
        change: CommittedChange {
            branch: "egregore/issue-7".to_owned(),
            commit: "abc123".to_owned(),
            author: AgentModel { harness: "claude".to_owned(), model: None },
        },
    };

    // Execute
    let ledger = SqliteLedger::open(&path).expect("upgrade the ledger");
    ledger.request_review(&request, 200).expect("request");

    // Assert
    assert_eq!(ledger.stop_requests().expect("stop requests").len(), 1);
    assert_eq!(ledger.reviews_of(&change).expect("reviews").len(), 1);
    drop(std::fs::remove_dir_all(&dir));
}

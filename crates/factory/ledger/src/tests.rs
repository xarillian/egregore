use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::daemon::effect::{AppliedEffect, EffectKey, EffectKind};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    Approval, ArchonWorktree, BranchUpdate, ClassifierOverrideStat, DaemonPollingState, IssueId, IssueReadiness,
    LedgerStore, OverrideRecord, RepoId, Resolution, SnagInput, SnagKind, StackedBase, StatusSource, StatusVerdict,
    StopRequest, TerminalActivity, TerminalInfo, TriageVerdict, TriageVerdictRecord,
};
use egregore_factory_rules::triage::review_rules::CheckConclusion;
use rusqlite::Connection;

use super::SqliteLedger;
use super::schema::{RETIRED_RAM_TABLES, init_schema};

fn table_names(conn: &Connection) -> BTreeSet<String> {
    let mut stmt =
        conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'").expect("stmt");
    stmt.query_map([], |row| row.get::<_, String>(0)).expect("rows").map(|r| r.expect("name")).collect()
}

#[test]
fn fresh_schema_contains_only_durable_tables_and_drops_retired_ram_tables_on_upgrade() {
    // Setup
    let fresh = SqliteLedger::open_in_memory().expect("fresh ledger");
    let legacy_conn = Connection::open_in_memory().expect("legacy conn");
    for table in RETIRED_RAM_TABLES {
        legacy_conn.execute_batch(&format!("CREATE TABLE {table} (id INTEGER PRIMARY KEY);")).expect("create legacy");
    }

    // Execute
    init_schema(&legacy_conn).expect("upgrade legacy");
    let fresh_tables = table_names(&fresh.conn);
    let upgraded_tables = table_names(&legacy_conn);
    let v2_migrations: i64 = legacy_conn
        .query_row("SELECT COUNT(*) FROM schema_migrations WHERE component = 'ledger' AND version = 2", [], |r| {
            r.get(0)
        })
        .expect("migration row");

    // Assert
    for table in RETIRED_RAM_TABLES {
        assert!(!fresh_tables.contains(*table), "fresh db must not contain {table}");
        assert!(!upgraded_tables.contains(*table), "upgraded db must drop {table}");
    }
    assert!(fresh_tables.contains("runs"));
    assert!(fresh_tables.contains("daemon_state"));
    assert!(fresh_tables.contains("schema_migrations"));
    assert_eq!(v2_migrations, 1);
}

#[test]
fn a_ledger_from_an_earlier_release_keeps_its_digests_rows() {
    // Setup
    let fresh = SqliteLedger::open_in_memory().expect("fresh ledger");
    let earlier = Connection::open_in_memory().expect("earlier ledger");
    earlier
        .execute_batch(
            "CREATE TABLE digests (id INTEGER PRIMARY KEY AUTOINCREMENT, sent_at TEXT NOT NULL, cursor_at TEXT NOT NULL);
             INSERT INTO digests (sent_at, cursor_at) VALUES ('2026-12-05T13:00:00Z', '2026-12-05T13:00:00Z');",
        )
        .expect("digests table");

    // Execute
    init_schema(&earlier).expect("upgrade");

    // Assert
    let sent_at: String = earlier.query_row("SELECT sent_at FROM digests", [], |row| row.get(0)).expect("one row");
    assert_eq!(sent_at, "2026-12-05T13:00:00Z");
    assert!(!table_names(&fresh.conn).contains("digests"), "a new ledger has no digests table");
}

#[test]
fn upgrading_a_version_4_ledger_adds_the_step_and_usage_limit_tables() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger
        .conn
        .execute_batch(
            "DROP TABLE issue_steps; DROP TABLE step_changes; DROP TABLE usage_limits;
             DELETE FROM schema_migrations WHERE component = 'ledger' AND version >= 5;",
        )
        .expect("version 4");

    // Execute
    init_schema(&ledger.conn).expect("upgrade");

    // Assert
    let tables = table_names(&ledger.conn);
    assert!(["issue_steps", "step_changes", "usage_limits"].iter().all(|table| tables.contains(*table)), "{tables:?}");
    let version: i64 = ledger
        .conn
        .query_row("SELECT MAX(version) FROM schema_migrations WHERE component = 'ledger'", [], |r| r.get(0))
        .expect("version");
    assert_eq!(version, 13);
}

#[test]
fn upgrading_a_version_7_ledger_adds_the_issues_and_keeps_its_pull_requests() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger
        .conn
        .execute_batch(
            "DROP TABLE issues; ALTER TABLE pull_requests DROP COLUMN opened_at;
             INSERT INTO pull_requests (repo, number, head_sha, ci, state, updated_at)
             VALUES ('acme/app', 7, 'abc', 'passed', 'merged', '2026-12-22T20:00:00Z');
             DELETE FROM schema_migrations WHERE component = 'ledger' AND version = 8;",
        )
        .expect("version 7");

    // Execute
    init_schema(&ledger.conn).expect("upgrade");

    // Assert
    assert!(table_names(&ledger.conn).contains("issues"));
    let opened_at: Option<String> = ledger
        .conn
        .query_row("SELECT opened_at FROM pull_requests WHERE number = 7", [], |r| r.get(0))
        .expect("the older pull request");
    assert_eq!(opened_at, None);
}

#[test]
fn upgrading_a_version_5_ledger_adds_the_pull_request_fingerprint_table() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger
        .conn
        .execute_batch(
            "DROP TABLE pull_request_fingerprints;
             DELETE FROM schema_migrations WHERE component = 'ledger' AND version = 6;",
        )
        .expect("version 5");
    let repo = RepoId::parse("acme/app").expect("repo");

    // Execute
    init_schema(&ledger.conn).expect("upgrade");

    // Assert
    assert_eq!(ledger.pull_request_fingerprints(&repo).expect("list"), []);
    let version: i64 = ledger
        .conn
        .query_row("SELECT MAX(version) FROM schema_migrations WHERE component = 'ledger'", [], |r| r.get(0))
        .expect("version");
    assert_eq!(version, 13);
}

#[test]
fn an_archon_worktree_is_listed_until_it_is_forgotten_and_its_branch_has_one_owner() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let worktree = |repo: &str, archon: &str| ArchonWorktree {
        repo: RepoId::parse(repo).expect("repo"),
        branch: "fix/cache".to_owned(),
        archon: archon.to_owned(),
        path: PathBuf::from(format!("/state/archons/{archon}/worktrees/{repo}")),
        fingerprint: Fingerprint::parse("fxcch-1a2b3c").expect("fingerprint"),
    };
    let (app, retaken, lib) =
        (worktree("acme/app", "herald"), worktree("acme/app", "gardener"), worktree("acme/lib", "herald"));

    // Execute
    for recorded in [&app, &lib, &retaken] {
        ledger.record_archon_worktree(recorded).expect("record");
    }
    let listed = ledger.archon_worktrees().expect("list");
    ledger.forget_archon_worktree(&app.repo, &app.branch).expect("forget");

    // Assert
    assert_eq!(listed, [retaken, lib.clone()]);
    assert_eq!(ledger.archon_worktrees().expect("list"), [lib]);
}

#[test]
fn the_first_fingerprint_recorded_for_a_pull_request_wins_and_lists_by_repository() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let (repo, other) = (RepoId::parse("acme/app").expect("repo"), RepoId::parse("acme/other").expect("repo"));
    let first = Fingerprint::parse("gdpn-1a2b3c").expect("fingerprint");
    let renamed = Fingerprint::parse("rnmd-1a2b3c").expect("fingerprint");

    // Execute
    let stored = ledger.record_pull_request_fingerprint(&repo, 7, &first).expect("record");
    let kept = ledger.record_pull_request_fingerprint(&repo, 7, &renamed).expect("record again");
    ledger.record_pull_request_fingerprint(&other, 7, &renamed).expect("record other");

    // Assert
    assert_eq!((stored, kept), (first.clone(), first.clone()));
    assert_eq!(ledger.pull_request_fingerprints(&repo).expect("list"), [(7, first)]);
}

#[test]
fn the_first_fingerprint_recorded_for_an_issue_wins_and_lists_by_repository() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let (repo, other) = (RepoId::parse("acme/app").expect("repo"), RepoId::parse("acme/other").expect("repo"));
    let first = Fingerprint::parse("gdpn-1a2b3c").expect("fingerprint");
    let renamed = Fingerprint::parse("rnmd-1a2b3c").expect("fingerprint");

    // Execute
    let stored = ledger.record_fingerprint(&repo, &IssueId::GitHub(7), &first).expect("record");
    let kept = ledger.record_fingerprint(&repo, &IssueId::GitHub(7), &renamed).expect("record again");
    ledger.record_fingerprint(&other, &IssueId::GitHub(7), &renamed).expect("record other");

    // Assert
    assert_eq!((stored, kept), (first.clone(), first.clone()));
    assert_eq!(ledger.fingerprints(&repo, TrackerKind::GitHub).expect("list"), [(IssueId::GitHub(7), first)]);
}

#[test]
fn fingerprints_recorded_under_another_tracker_stay_out_of_the_list() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let repo = RepoId::parse("acme/app").expect("repo");
    let github = Fingerprint::parse("gdpn-1a2b3c").expect("fingerprint");
    let linear = Fingerprint::parse("lnr-4d5e6f").expect("fingerprint");
    ledger.record_fingerprint(&repo, &IssueId::GitHub(12), &github).expect("record github");
    ledger.record_fingerprint(&repo, &IssueId::Linear("OPS-3".to_owned()), &linear).expect("record linear");

    // Execute
    let listed = ledger.fingerprints(&repo, TrackerKind::Linear).expect("list after a tracker change");

    // Assert
    assert_eq!(listed, [(IssueId::Linear("OPS-3".to_owned()), linear)]);
}

#[test]
fn applied_effects_and_counts_round_trip() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let k1 = EffectKey { kind: EffectKind::Nudge, subject: "acme/app 1".to_owned(), event: "e1".to_owned() };

    // Execute
    ledger.record_effect(&k1, 100).expect("record");
    ledger.record_effect(&k1, 200).expect("ignore duplicate");

    // Assert
    assert!(ledger.is_effect_applied(&k1).expect("applied"));
    assert_eq!(ledger.count_effects(EffectKind::Nudge, "acme/app 1").expect("count"), 1);
    assert_eq!(ledger.count_effects(EffectKind::Stop, "acme/app 1").expect("other kind"), 0);
    assert_eq!(
        ledger.applied_effects(EffectKind::Nudge, "acme/app 1").expect("list"),
        [AppliedEffect { event: "e1".to_owned(), applied_at: 100, detail: None }]
    );
}

#[test]
fn a_renewed_effect_keeps_one_record_with_its_latest_time_and_detail() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let key = EffectKey { kind: EffectKind::ReviewJudgement, subject: "acme/app 1".to_owned(), event: "e1".to_owned() };

    // Execute
    ledger.renew_effect(&key, 100, "the model is down").expect("record");
    ledger.renew_effect(&key, 200, "the key is not set").expect("renew");

    // Assert
    assert_eq!(
        ledger.applied_effects(EffectKind::ReviewJudgement, "acme/app 1").expect("list"),
        [AppliedEffect { event: "e1".to_owned(), applied_at: 200, detail: Some("the key is not set".to_owned()) }]
    );
}

#[test]
fn a_forgotten_effect_leaves_the_other_effects_on_its_subject() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let effect = |event: &str| EffectKey {
        kind: EffectKind::ReviewJudgement,
        subject: "acme/app 1".to_owned(),
        event: event.to_owned(),
    };
    ledger.record_effect(&effect("judged"), 100).expect("record");
    ledger.record_effect(&effect("failed"), 200).expect("record");

    // Execute
    ledger.forget_effect(&effect("failed")).expect("forget");

    // Assert
    let left = ledger.applied_effects(EffectKind::ReviewJudgement, "acme/app 1").expect("list");
    assert_eq!(left, [AppliedEffect { event: "judged".to_owned(), applied_at: 100, detail: None }]);
}

#[test]
fn handed_over_verdict_replaces_the_last_one_for_its_head() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let repo = RepoId::parse("acme/app").expect("repo");
    let held = StatusVerdict {
        state: "failure".to_owned(),
        description: "Classifier held diff".to_owned(),
        source: StatusSource::Forge(Some("github-actions[bot]".to_owned())),
    };

    // Execute
    ledger.record_handed_over_verdict(&repo, 1, "sha1", &held).expect("record");

    // Assert
    assert_eq!(ledger.handed_over_verdict(&repo, 1, "sha1").expect("get"), Some(held));
    assert_eq!(ledger.handed_over_verdict(&repo, 1, "sha2").expect("other sha"), None);
}

#[test]
fn a_handed_over_verdict_keeps_whether_the_ledger_or_the_forge_gave_it() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let repo = RepoId::parse("acme/app").expect("repo");
    let verdict = |source| StatusVerdict { state: "failure".to_owned(), description: "Held".to_owned(), source };
    let given = [verdict(StatusSource::Ledger), verdict(StatusSource::Forge(None))];

    // Execute
    let kept = given.clone().map(|verdict| {
        ledger.record_handed_over_verdict(&repo, 1, "sha1", &verdict).expect("record");
        ledger.handed_over_verdict(&repo, 1, "sha1").expect("read")
    });

    // Assert
    assert_eq!(kept, given.map(Some));
}

#[test]
fn the_latest_review_verdict_of_each_head_in_the_repository_comes_back_with_its_description() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let repo = RepoId::parse("acme/app").expect("repo");
    let held = held_review(&repo, "abc", &["panics"]);
    let approved = TriageVerdictRecord {
        verdict: TriageVerdict::Review {
            number: 9,
            head_sha: "abc".to_owned(),
            conclusion: CheckConclusion::Success,
            description: "Approved by the maintainer".to_owned(),
        },
        reasons: Vec::new(),
        classifiers: Vec::new(),
        ..held.clone()
    };
    let elsewhere = held_review(&RepoId::parse("acme/other").expect("repo"), "abc", &[]);

    // Execute
    for record in [&held, &approved, &held_review(&repo, "def", &[]), &elsewhere] {
        ledger.record_triage_verdict(record).expect("record");
    }

    // Assert
    let verdicts = ledger.review_verdicts(&repo).expect("verdicts");
    let read: Vec<_> = verdicts
        .iter()
        .map(|((number, sha), stored)| (*number, sha.as_str(), stored.conclusion, stored.description.as_str()))
        .collect();
    assert_eq!(
        read,
        [
            (9, "abc", CheckConclusion::Success, "Approved by the maintainer"),
            (9, "def", CheckConclusion::ActionRequired, "Requires maintainer review: Classifier held panics"),
        ]
    );
    assert_eq!(verdicts[&(9, "def".to_owned())].reasons, ["Classifier held panics"]);
}

fn issue_verdict(repo: &RepoId, number: u64, readiness: IssueReadiness, reasons: &[&str]) -> TriageVerdictRecord {
    TriageVerdictRecord {
        repo: repo.clone(),
        verdict: TriageVerdict::Issue { number, readiness },
        reasons: reasons.iter().map(|reason| (*reason).to_owned()).collect(),
        classifiers: Vec::new(),
    }
}

#[test]
fn an_issue_counts_as_sent_back_only_while_its_newest_verdict_in_the_repository_says_so() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let repo = RepoId::parse("acme/app").expect("repo");
    let elsewhere = RepoId::parse("acme/other").expect("repo");
    let records = [
        issue_verdict(&repo, 4, IssueReadiness::Ready, &[]),
        issue_verdict(&repo, 4, IssueReadiness::NotReady, &["No criteria", "Two features"]),
        issue_verdict(&repo, 5, IssueReadiness::NotReady, &["No criteria"]),
        issue_verdict(&repo, 5, IssueReadiness::Ready, &[]),
        issue_verdict(&elsewhere, 6, IssueReadiness::NotReady, &["No criteria"]),
        issue_verdict(&elsewhere, 4, IssueReadiness::Ready, &[]),
        held_review(&repo, "abc", &[]),
    ];
    for record in &records {
        ledger.record_triage_verdict(record).expect("record");
    }

    // Execute
    let sent_back = ledger.issues_sent_back(&repo).expect("sent back");

    // Assert
    let read: Vec<_> = sent_back.iter().map(|(number, issue)| (*number, issue.reasons.join("; "))).collect();
    assert_eq!(read, [(4, "No criteria; Two features".to_owned())]);
    assert!(sent_back[&4].recorded_at_epoch_secs > 1_700_000_000, "{sent_back:?}");
}

#[test]
fn an_issue_that_the_operator_sent_back_counts_only_once_triage_sends_it_back_too() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let repo = RepoId::parse("acme/app").expect("repo");
    let by_triage = issue_verdict(&repo, 4, IssueReadiness::NotReady, &["No criteria"]);
    let by_operator = issue_verdict(&repo, 4, IssueReadiness::SentBackByOperator, &["The operator sent it back."]);

    // Execute
    let counted = [&by_triage, &by_operator, &by_triage].map(|record| {
        ledger.record_triage_verdict(record).expect("record");
        ledger.issues_sent_back(&repo).expect("sent back").len()
    });

    // Assert
    assert_eq!(counted, [1, 0, 1]);
}

#[test]
fn verdicts_stored_before_their_new_columns_existed_still_load() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger
        .conn
        .execute_batch(
            "ALTER TABLE triage_verdicts DROP COLUMN description;
             ALTER TABLE triage_verdicts DROP COLUMN sent_back_by;
             ALTER TABLE verdict_handovers DROP COLUMN source;
             INSERT INTO triage_verdicts (kind, repo, target_number, head_sha, verdict, reasons_json, classifiers_json)
             VALUES ('review', 'acme/app', 9, 'abc', 'action_required', '[]', '[]'),
                    ('issue', 'acme/app', 4, NULL, 'not_ready', '[\"No criteria\"]', '[]');
             INSERT INTO verdict_handovers (repo, pr_number, head_sha, state, description, creator)
             VALUES ('acme/app', 9, 'abc', 'failure', 'Held', 'github-actions[bot]');",
        )
        .expect("older schema");
    let repo = RepoId::parse("acme/app").expect("repo");

    // Execute
    init_schema(&ledger.conn).expect("upgrade");

    // Assert
    let verdicts = ledger.review_verdicts(&repo).expect("verdicts");
    assert_eq!(verdicts[&(9, "abc".to_owned())].description, "");
    let heard = ledger.handed_over_verdict(&repo, 9, "abc").expect("heard").expect("a verdict");
    assert_eq!(heard.source, StatusSource::Forge(Some("github-actions[bot]".to_owned())));
    assert_eq!(ledger.issues_sent_back(&repo).expect("sent back")[&4].reasons, ["No criteria"]);
}

#[test]
fn resolutions_branch_updates_and_stacked_bases_persist() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let repo = RepoId::parse("acme/app").expect("repo");
    let res = Resolution { repo: repo.clone(), issue: IssueId::GitHub(5), episode: 1, branch: "feat/x".to_owned() };
    let update = BranchUpdate {
        pr_number: 10,
        old_head_sha: "old".to_owned(),
        default_tip_sha: "tip".to_owned(),
        updated_at: 500,
        prior_approval: Approval::Maintainer,
    };
    let unapproved = BranchUpdate { pr_number: 11, prior_approval: Approval::None, ..update.clone() };

    // Execute
    ledger.record_resolution(&res).expect("res");
    ledger.record_branch_update(&repo, &update).expect("update");
    ledger.record_branch_update(&repo, &unapproved).expect("unapproved update");
    ledger.record_stacked_base(&repo, 10, "feat/base", 500).expect("stack");

    // Assert
    assert_eq!(ledger.resolution_on_branch(&repo, "feat/x", TrackerKind::GitHub).expect("get res"), Some(res));
    assert_eq!(ledger.latest_branch_updates(&repo).expect("updates"), [update, unapproved]);
    assert_eq!(
        ledger.stacked_bases(&repo).expect("bases"),
        [StackedBase { pr_number: 10, base_ref: "feat/base".to_owned() }]
    );
}

#[test]
fn classifier_override_stats_aggregate_holds_and_overrides() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let repo = RepoId::parse("acme/app").expect("repo");
    ledger.record_triage_verdict(&held_review(&repo, "abc", &["panics"])).expect("verdict");
    ledger
        .record_override(&OverrideRecord {
            repo,
            pr_number: 9,
            head_sha: "abc".into(),
            method: "maintainer".into(),
            classifiers: vec!["panics".into()],
        })
        .expect("override");

    // Execute
    let stats = ledger.classifier_override_stats().expect("stats");

    // Assert
    assert_eq!(
        stats,
        vec![ClassifierOverrideStat { repo: "acme/app".into(), classifier: "panics".into(), holds: 1, overrides: 1 }]
    );
}

#[test]
fn daemon_polling_state_defaults_to_polling_and_persists_pauses() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let default = ledger.daemon_polling_state().expect("default");

    // Execute
    ledger.set_daemon_polling_state(DaemonPollingState::Paused, 1_700_000_000).expect("pause");
    let paused = ledger.daemon_polling_state().expect("paused");
    ledger.set_daemon_polling_state(DaemonPollingState::Polling, 1_700_000_010).expect("resume");
    let resumed = ledger.daemon_polling_state().expect("resumed");

    // Assert
    assert_eq!(
        (default, paused, resumed),
        (DaemonPollingState::Polling, DaemonPollingState::Paused, DaemonPollingState::Polling)
    );
}

fn stop_request(terminal: &str, asked_at: u64) -> StopRequest {
    StopRequest { terminal: terminal.to_owned(), agent: format!("agent-{terminal}"), asked_at, resumed_at: None }
}

fn terminal(address: &str) -> TerminalInfo {
    TerminalInfo {
        address: address.to_owned(),
        name: Some(format!("agent-{address}")),
        cwd: PathBuf::new(),
        status_state: "working".to_owned(),
        labels: BTreeMap::new(),
        activity: TerminalActivity::default(),
    }
}

#[test]
fn each_polling_state_and_every_stop_request_survive_a_reopen() {
    // Setup
    let dir = std::env::temp_dir().join(format!("egregore-ledger-stop-{}", std::process::id()));
    let database = dir.join("egregore.db");
    let states = [DaemonPollingState::Stopped, DaemonPollingState::Paused, DaemonPollingState::Polling];

    // Execute
    let read = states.map(|state| {
        SqliteLedger::open(&database).expect("ledger").set_daemon_polling_state(state, 100).expect("set");
        SqliteLedger::open(&database).expect("ledger").daemon_polling_state().expect("state")
    });
    let ledger = SqliteLedger::open(&database).expect("ledger");
    ledger.record_stop_request(&stop_request("t2", 120)).expect("record");
    ledger.record_stop_request(&stop_request("t1", 110)).expect("record");
    ledger.record_stop_request(&stop_request("t1", 999)).expect("record again");
    let requests = SqliteLedger::open(&database).expect("ledger").stop_requests().expect("requests");

    // Assert
    assert_eq!(read, states);
    assert_eq!(requests, [stop_request("t1", 110), stop_request("t2", 120)]);
    drop(std::fs::remove_dir_all(&dir));
}

#[test]
fn a_stopped_factory_reads_as_paused_to_a_build_that_knows_only_polling() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");

    // Execute
    ledger.set_daemon_polling_state(DaemonPollingState::Stopped, 100).expect("stop");
    let polling: i64 =
        ledger.conn.query_row("SELECT polling FROM daemon_state WHERE id = 1", [], |r| r.get(0)).expect("row");

    // Assert
    assert_eq!(polling, 0);
}

#[test]
fn a_polling_state_saved_before_stop_existed_still_loads() {
    // Setup
    let conn = Connection::open_in_memory().expect("conn");
    conn.execute_batch(
        "CREATE TABLE daemon_state (id INTEGER PRIMARY KEY CHECK (id = 1), polling INTEGER NOT NULL DEFAULT 1,
             updated_at INTEGER NOT NULL);
         INSERT INTO daemon_state (id, polling, updated_at) VALUES (1, 0, 100);",
    )
    .expect("old schema");

    // Execute
    init_schema(&conn).expect("upgrade");
    let loaded = SqliteLedger { conn }.daemon_polling_state().expect("state");

    // Assert
    assert_eq!(loaded, DaemonPollingState::Paused);
}

#[test]
fn a_resumed_request_lasts_until_the_polling_state_is_set_and_a_closed_agent_loses_its_request() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    for terminal in ["resumed", "open", "closed", "reused"] {
        ledger.record_stop_request(&stop_request(terminal, 100)).expect("record");
    }
    ledger.mark_stop_request_resumed("resumed", 150).expect("resume");
    let terminals = |ledger: &SqliteLedger| {
        let requests = ledger.stop_requests().expect("requests");
        requests.into_iter().map(|request| (request.terminal, request.resumed_at)).collect::<Vec<_>>()
    };

    let successor = TerminalInfo { name: Some("successor".to_owned()), ..terminal("reused") };

    // Execute
    ledger.drop_closed_stop_requests(&[terminal("resumed"), terminal("open"), successor]).expect("drop closed");
    let before = terminals(&ledger);
    ledger.set_daemon_polling_state(DaemonPollingState::Stopped, 200).expect("stop");
    let after = terminals(&ledger);

    // Assert
    assert_eq!(before, [("open".to_owned(), None), ("resumed".to_owned(), Some(150))]);
    assert_eq!(after, [("open".to_owned(), None)]);
}

/// Returns review triage's hold of pull request #9 at `head_sha` in `repo` by `classifiers`.
fn held_review(repo: &RepoId, head_sha: &str, classifiers: &[&str]) -> TriageVerdictRecord {
    TriageVerdictRecord {
        repo: repo.clone(),
        verdict: TriageVerdict::Review {
            number: 9,
            head_sha: head_sha.to_owned(),
            conclusion: CheckConclusion::ActionRequired,
            description: "Requires maintainer review: Classifier held panics".to_owned(),
        },
        reasons: vec!["Classifier held panics".to_owned()],
        classifiers: classifiers.iter().map(|&name| name.to_owned()).collect(),
    }
}

#[test]
fn a_held_review_gives_back_its_classifiers_for_its_head_only() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let repo = RepoId::parse("acme/app").expect("repo");
    let passed = TriageVerdictRecord {
        verdict: TriageVerdict::Review {
            number: 9,
            head_sha: "def".to_owned(),
            conclusion: CheckConclusion::Success,
            description: "May merge on its own".to_owned(),
        },
        reasons: Vec::new(),
        classifiers: Vec::new(),
        ..held_review(&repo, "def", &[])
    };

    // Execute
    ledger.record_triage_verdict(&held_review(&repo, "abc", &["panics", "diff"])).expect("hold");
    ledger.record_triage_verdict(&passed).expect("pass");

    // Assert
    let held = |sha| ledger.held_classifiers_for_sha(&repo, 9, sha).expect("held classifiers");
    assert_eq!(held("abc"), Some(vec!["panics".to_owned(), "diff".to_owned()]));
    assert_eq!(held("def"), None, "a passing verdict holds nothing");
}

#[test]
fn ci_repair_attempts_count_per_head() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let repo = RepoId::parse("acme/app").expect("repo");

    // Execute
    let first = ledger.record_ci_repair_attempt(&repo, 22, "sha1", "CI", 1_796_374_800).expect("first");
    let second = ledger.record_ci_repair_attempt(&repo, 22, "sha1", "CI", 1_796_374_900).expect("second");

    // Assert
    assert_eq!((first, second), (1, 2));
    assert_eq!(ledger.ci_repair_attempts(&repo, 22, "sha1").expect("attempts"), 2);
    assert_eq!(ledger.ci_repair_attempts(&repo, 22, "sha2").expect("other head"), 0);
}

#[test]
fn effect_kinds_keep_the_labels_earlier_releases_stored() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let labels = [
        (EffectKind::AeonLaunch, "aeon-launch"),
        (EffectKind::AeonWatch, "aeon-watch"),
        (EffectKind::BoardMail, "board-mail"),
        (EffectKind::BranchUpdateNotice, "branch-update-notice"),
        (EffectKind::IssueQuestion, "issue-question"),
        (EffectKind::LintHold, "lint-hold"),
        (EffectKind::ReviewJudgement, "review-judgement"),
        (EffectKind::ReviewPost, "review-post"),
        (EffectKind::Claim, "claim"),
        (EffectKind::Comment, "comment"),
        (EffectKind::Conflict, "conflict"),
        (EffectKind::CooldownEnded, "cooldown-ended"),
        (EffectKind::Handover, "handover"),
        (EffectKind::Launch, "launch"),
        (EffectKind::MemoryStop, "memory-stop"),
        (EffectKind::MentionNotice, "mention-notice"),
        (EffectKind::Merge, "merge"),
        (EffectKind::Nudge, "nudge"),
        (EffectKind::OfferIssue, "offer-issue"),
        (EffectKind::OperatorSendBack, "operator-send-back"),
        (EffectKind::Pause, "pause"),
        (EffectKind::ReapprovalNotice, "reapproval-notice"),
        (EffectKind::Release, "release"),
        (EffectKind::RemoveWorktree, "remove-worktree"),
        (EffectKind::Reopen, "reopen"),
        (EffectKind::Repair, "repair"),
        (EffectKind::RepairWait, "repair-wait"),
        (EffectKind::Return, "return"),
        (EffectKind::SendBack, "send-back"),
        (EffectKind::SpecReviewRequest, "spec-review-request"),
        (EffectKind::SpecReturn, "spec-return"),
        (EffectKind::Stack, "stack"),
        (EffectKind::Stop, "stop"),
        (EffectKind::TriageDispatch, "triage-dispatch"),
        (EffectKind::TriageRun, "triage-run"),
        (EffectKind::UpdateBranch, "update-branch"),
        (EffectKind::UsageLimit, "usage-limit"),
    ];

    // Execute
    for (kind, label) in labels {
        let key = EffectKey { kind, subject: label.to_owned(), event: "e".to_owned() };
        ledger.record_effect(&key, 1).expect("record");
    }

    // Assert
    let mut stmt = ledger.conn.prepare("SELECT kind, subject FROM daemon_actions").expect("stmt");
    let stored: Vec<(String, String)> =
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).expect("rows").map(|r| r.expect("row")).collect();
    assert_eq!(stored.len(), labels.len());
    assert!(stored.iter().all(|(kind, subject)| kind == subject), "{stored:?}");
}

fn path_snag(reporter: Option<&str>) -> SnagInput {
    SnagInput {
        kind: SnagKind::Repair,
        repo: "acme/app".to_owned(),
        model: "opus".to_owned(),
        summary: "node is missing from PATH".to_owned(),
        hypothesis: None,
        reporter: reporter.map(str::to_owned),
    }
}

#[test]
fn a_snag_repeated_without_a_reporter_keeps_the_earlier_one() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");

    // Execute
    let reporters = [None, Some("ldthmrgp"), None, Some("herald")]
        .map(|reporter| ledger.upsert_snag("f1", &path_snag(reporter)).expect("snag").reporter);

    // Assert
    assert_eq!(reporters.each_ref().map(Option::as_deref), [None, Some("ldthmrgp"), Some("ldthmrgp"), Some("herald")]);
}

#[test]
fn snags_stored_before_the_reporter_column_existed_still_load() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger.conn.execute_batch("ALTER TABLE snags DROP COLUMN reporter").expect("old table");
    let old =
        "INSERT INTO snags (fingerprint, kind, repo, model, summary) VALUES ('f1', 'repair', 'acme/app', 'opus', 's')";
    ledger.conn.execute(old, []).expect("old snag");

    // Execute
    init_schema(&ledger.conn).expect("migrate");
    let snags = ledger.list_recent_snags(5).expect("snags");

    // Assert
    assert_eq!(snags.len(), 1);
    assert_eq!((snags[0].summary.as_str(), snags[0].reporter.as_deref()), ("s", None));
}

use std::collections::BTreeSet;

use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::daemon::effect::{AppliedEffect, EffectKey, RecordedEffect};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    BranchUpdate, ClassifierOverrideStat, DaemonPollingState, IssueId, LedgerStore, OverrideRecord, RepoId, Resolution,
    StackedBase, StatusVerdict, TriageVerdictRecord,
};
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

    // Assert
    for table in RETIRED_RAM_TABLES {
        assert!(!fresh_tables.contains(*table), "fresh db must not contain {table}");
        assert!(!upgraded_tables.contains(*table), "upgraded db must drop {table}");
    }
    assert!(fresh_tables.contains("runs"));
    assert!(fresh_tables.contains("daemon_state"));
    assert!(fresh_tables.contains("schema_migrations"));
    let v2: i64 = if upgraded_tables.contains("schema_migrations") {
        legacy_conn
            .query_row("SELECT COUNT(*) FROM schema_migrations WHERE component = 'ledger' AND version = 2", [], |r| {
                r.get(0)
            })
            .expect("migration row")
    } else {
        0
    };
    assert_eq!(v2, 1);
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
fn effects_of_one_kind_list_every_subject_oldest_first() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let key = |kind, subject: &str| EffectKey { kind, subject: subject.to_owned(), event: "episode 0".to_owned() };
    ledger.record_effect(&key("spec-review-request", "acme/app 8"), 300).expect("later");
    ledger.record_effect(&key("spec-review-request", "acme/app 7"), 100).expect("earlier");
    ledger.record_effect(&key("claim", "acme/app 7"), 50).expect("other kind");

    // Execute
    let effects = ledger.effects_of_kind("spec-review-request").expect("query");

    // Assert
    assert_eq!(
        effects,
        [
            RecordedEffect { subject: "acme/app 7".to_owned(), event: "episode 0".to_owned(), applied_at: 100 },
            RecordedEffect { subject: "acme/app 8".to_owned(), event: "episode 0".to_owned(), applied_at: 300 },
        ]
    );
}

#[test]
fn applied_effects_and_counts_round_trip() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let k1 = EffectKey { kind: "nudge", subject: "acme/app 1".to_owned(), event: "e1".to_owned() };

    // Execute
    ledger.record_effect(&k1, 100).expect("record");
    ledger.record_effect(&k1, 200).expect("ignore duplicate");

    // Assert
    assert!(ledger.is_effect_applied(&k1).expect("applied"));
    assert_eq!(ledger.count_effects("nudge", "acme/app 1").expect("count"), 1);
    assert_eq!(
        ledger.applied_effects("nudge", "acme/app 1").expect("list"),
        [AppliedEffect { event: "e1".to_owned(), applied_at: 100 }]
    );
}

#[test]
fn handed_over_verdict_replaces_the_last_one_for_its_head() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let held = StatusVerdict {
        state: "failure".to_owned(),
        description: "Classifier held diff".to_owned(),
        creator: Some("github-actions[bot]".to_owned()),
    };

    // Execute
    ledger.record_handed_over_verdict("acme/app", 1, "sha1", &held).expect("record");

    // Assert
    assert_eq!(ledger.handed_over_verdict("acme/app", 1, "sha1").expect("get"), Some(held));
    assert_eq!(ledger.handed_over_verdict("acme/app", 1, "sha2").expect("other sha"), None);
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
        was_approved: true,
    };

    // Execute
    ledger.record_resolution(&res).expect("res");
    ledger.record_branch_update(&repo, &update).expect("update");
    ledger.record_stacked_base(&repo, 10, "feat/base", 500).expect("stack");

    // Assert
    assert_eq!(ledger.resolution_on_branch(&repo, "feat/x", TrackerKind::GitHub).expect("get res"), Some(res));
    assert_eq!(ledger.latest_branch_updates(&repo).expect("updates"), [update]);
    assert_eq!(
        ledger.stacked_bases(&repo).expect("bases"),
        [StackedBase { pr_number: 10, base_ref: "feat/base".to_owned() }]
    );
}

#[test]
fn classifier_override_stats_aggregate_holds_and_overrides() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger
        .record_triage_verdict(&TriageVerdictRecord {
            kind: "review".into(),
            repo: "acme/app".into(),
            target_number: 9,
            head_sha: Some("abc".into()),
            verdict: "action_required".into(),
            reasons_json: "[]".into(),
            classifiers_json: r#"["panics"]"#.into(),
        })
        .expect("verdict");
    ledger
        .record_override(&OverrideRecord {
            repo: "acme/app".into(),
            pr_number: 9,
            head_sha: "abc".into(),
            method: "maintainer".into(),
            classifiers_json: r#"["panics"]"#.into(),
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

    // Execute & Assert
    assert_eq!(ledger.daemon_polling_state().expect("default"), DaemonPollingState::Polling);
    ledger.set_daemon_polling_state(DaemonPollingState::Paused, 1_700_000_000).expect("pause");
    assert_eq!(ledger.daemon_polling_state().expect("paused"), DaemonPollingState::Paused);
    ledger.set_daemon_polling_state(DaemonPollingState::Polling, 1_700_000_010).expect("resume");
    assert_eq!(ledger.daemon_polling_state().expect("resumed"), DaemonPollingState::Polling);
}

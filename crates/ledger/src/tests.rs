use std::collections::BTreeMap;

use egregore_domain::config::ForgeKind;
use egregore_domain::config::TrackerKind;
use egregore_domain::daemon::effect::{AppliedEffect, EffectKey, RecordedEffect};
use egregore_domain::fingerprint::Fingerprint;
use egregore_domain::ports::{
    ActivityMark, BranchUpdate, ClassifierOverrideStat, DecisionLinks, HeldMessage, IssueId, LedgerStore, NewDecision,
    ObservedPr, OverrideRecord, ProjectMirrorState, RepoId, RequestedFile, Resolution, SpecSubmission, StackedBase,
    StatusVerdict, TriageVerdictRecord, WatchedState,
};

use super::SqliteLedger;

#[test]
fn the_first_fingerprint_recorded_for_an_issue_wins_and_lists_by_repository() {
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let (repo, other) = (RepoId::parse("acme/app").expect("repo"), RepoId::parse("acme/other").expect("repo"));
    let first = Fingerprint::parse("gdpn-1a2b3c").expect("fingerprint");
    let renamed = Fingerprint::parse("rnmd-1a2b3c").expect("fingerprint");

    let stored = ledger.record_fingerprint(&repo, &IssueId::GitHub(7), &first).expect("record");
    let kept = ledger.record_fingerprint(&repo, &IssueId::GitHub(7), &renamed).expect("record again");
    ledger.record_fingerprint(&other, &IssueId::GitHub(7), &renamed).expect("record other");

    assert_eq!((stored, kept), (first.clone(), first.clone()));
    assert_eq!(ledger.fingerprints(&repo, TrackerKind::GitHub).expect("list"), [(IssueId::GitHub(7), first)]);
}

#[test]
fn fingerprints_recorded_under_another_tracker_stay_out_of_the_list() {
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let repo = RepoId::parse("acme/app").expect("repo");
    let github = Fingerprint::parse("gdpn-1a2b3c").expect("fingerprint");
    let linear = Fingerprint::parse("lnr-4d5e6f").expect("fingerprint");
    ledger.record_fingerprint(&repo, &IssueId::GitHub(12), &github).expect("record github");
    ledger.record_fingerprint(&repo, &IssueId::Linear("OPS-3".to_owned()), &linear).expect("record linear");

    let listed = ledger.fingerprints(&repo, TrackerKind::Linear).expect("list after a tracker change");

    assert_eq!(listed, [(IssueId::Linear("OPS-3".to_owned()), linear)]);
}

fn approval_request() -> NewDecision {
    NewDecision {
        repo: RepoId::parse("acme/app").expect("repo"),
        issue: IssueId::GitHub(7),
        terminal: "t10".to_owned(),
        question: "Approve changes to 1 file?".to_owned(),
        why: String::new(),
        options: vec!["Approve".to_owned(), "Refuse".to_owned()],
        recommendation: String::new(),
        context: "The pane mod runs commands".to_owned(),
        files: vec![RequestedFile { path: ".agents/guardrails".to_owned(), reason: "Guard herdr/mods/".to_owned() }],
        links: DecisionLinks {
            forge: Some(ForgeKind::GitLab),
            repo_web_url: Some("https://gitlab.example.com/acme/app".to_owned()),
            issue_url: Some("https://gitlab.example.com/acme/app/-/issues/7".to_owned()),
            issue_title: Some("Guard the pane mod".to_owned()),
        },
        asked_at_epoch_secs: 100,
    }
}

#[test]
fn an_approval_request_keeps_its_files_why_and_links() {
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let request = approval_request();

    let id = ledger.record_decision(&request).expect("record");

    let stored = ledger.get_decision(id).expect("get").expect("stored");
    assert_eq!(stored.files, request.files);
    assert_eq!(stored.links, request.links);
    assert_eq!(stored.why, request.why);
    assert!(stored.is_approval());
}

#[test]
fn a_decision_asked_before_the_scheme_reads_back_with_no_why_files_or_links() {
    let path = std::env::temp_dir().join(format!("egregore-old-decisions-{}.db", std::process::id()));
    let old = rusqlite::Connection::open(&path).expect("old ledger");
    old.execute_batch(
        "CREATE TABLE decisions (
            id INTEGER PRIMARY KEY AUTOINCREMENT, repo TEXT NOT NULL, tracker_kind TEXT NOT NULL,
            issue TEXT NOT NULL, terminal TEXT NOT NULL, question TEXT NOT NULL, options_json TEXT NOT NULL,
            recommendation TEXT NOT NULL, context TEXT NOT NULL, asked_at INTEGER NOT NULL, answer TEXT,
            answered_at INTEGER, delivery TEXT);
         INSERT INTO decisions (repo, tracker_kind, issue, terminal, question, options_json, recommendation,
            context, asked_at) VALUES ('acme/app', 'github', '7', 't10', 'Where?', '[\"A\",\"B\"]', 'A', '', 100);",
    )
    .expect("old schema");
    drop(old);

    let ledger = SqliteLedger::open(&path).expect("migrated ledger");
    let stored = ledger.get_decision(1).expect("get").expect("stored");
    std::fs::remove_file(&path).expect("remove scratch ledger");

    assert_eq!(stored.question, "Where?");
    assert_eq!(stored.why, "");
    assert!(stored.files.is_empty());
    assert_eq!(stored.links, DecisionLinks::default());
}

fn open_pull_request(number: u64, head_ref: &str) -> ObservedPr {
    ObservedPr {
        number,
        head_sha: "abc".to_owned(),
        head_ref: head_ref.to_owned(),
        base_ref: "main".to_owned(),
        ci_key: "passed".to_owned(),
        review_triage: None,
    }
}

#[test]
fn the_open_pull_request_on_a_branch_is_found_only_in_its_own_project() {
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let app = RepoId::parse("acme/app").expect("repo");
    let other = RepoId::parse("acme/other").expect("repo");
    let mirror = ProjectMirrorState {
        observed_prs: vec![open_pull_request(9, "egregore/issue-7"), open_pull_request(10, "egregore/issue-8")],
        ..ProjectMirrorState::default()
    };

    ledger.save_project_mirror(&app, &mirror).expect("save mirror");

    assert_eq!(ledger.open_pull_request_on_branch(&app, "egregore/issue-7").expect("query"), Some(9));
    assert_eq!(ledger.open_pull_request_on_branch(&app, "egregore/issue-9").expect("query"), None);
    assert_eq!(ledger.open_pull_request_on_branch(&other, "egregore/issue-7").expect("query"), None);
}

#[test]
fn effects_of_one_kind_list_every_subject_oldest_first() {
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let key = |kind, subject: &str| EffectKey { kind, subject: subject.to_owned(), event: "episode 0".to_owned() };
    ledger.record_effect(&key("spec-review-request", "acme/app 8"), 300).expect("later");
    ledger.record_effect(&key("spec-review-request", "acme/app 7"), 100).expect("earlier");
    ledger.record_effect(&key("claim", "acme/app 7"), 50).expect("other kind");

    let effects = ledger.effects_of_kind("spec-review-request").expect("query");

    assert_eq!(
        effects,
        [
            RecordedEffect { subject: "acme/app 7".to_owned(), event: "episode 0".to_owned(), applied_at: 100 },
            RecordedEffect { subject: "acme/app 8".to_owned(), event: "episode 0".to_owned(), applied_at: 300 },
        ]
    );
}

fn verdict(state: &str, description: &str) -> StatusVerdict {
    StatusVerdict {
        state: state.to_owned(),
        description: description.to_owned(),
        creator: Some("github-actions[bot]".to_owned()),
    }
}

#[test]
fn a_handed_over_verdict_replaces_the_last_one_for_its_head_only() {
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let held = verdict("failure", "Classifier held diff");
    let bypassed = verdict("success", "Bypassed by the maintainer");

    ledger.record_handed_over_verdict("acme/app", 106, "sha-1", &held).expect("record hold");
    ledger.record_handed_over_verdict("acme/app", 106, "sha-1", &bypassed).expect("record bypass");
    ledger.record_handed_over_verdict("acme/app", 106, "sha-2", &held).expect("record next head");

    assert_eq!(ledger.handed_over_verdict("acme/app", 106, "sha-1").expect("read"), Some(bypassed));
    assert_eq!(ledger.handed_over_verdict("acme/app", 106, "sha-2").expect("read"), Some(held));
    assert_eq!(ledger.handed_over_verdict("acme/app", 107, "sha-1").expect("read"), None);
}

#[test]
fn a_spec_submission_counts_only_for_its_own_issue_and_claim_episode() {
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let repo = RepoId::parse("acme/app").expect("repo");
    let submission = |commit: &str| SpecSubmission {
        repo: repo.clone(),
        issue: IssueId::GitHub(7),
        episode: 1,
        commit: commit.to_owned(),
    };

    ledger.record_spec_submission(&submission("aaa")).expect("first submission");
    ledger.record_spec_submission(&submission("bbb")).expect("resubmission replaces it");

    assert!(ledger.spec_submitted(&repo, &IssueId::GitHub(7), 1).expect("query"));
    assert!(!ledger.spec_submitted(&repo, &IssueId::GitHub(7), 0).expect("earlier episode"));
    assert!(!ledger.spec_submitted(&repo, &IssueId::GitHub(8), 1).expect("other issue"));
    let commits: Vec<String> = ledger
        .conn
        .prepare("SELECT commit_sha FROM spec_submissions")
        .and_then(|mut stmt| stmt.query_map([], |r| r.get(0))?.collect())
        .expect("rows");
    assert_eq!(commits, ["bbb"]);
}

#[test]
fn a_branch_reports_its_latest_resolution_and_no_other_branch_or_repo_sees_it() {
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let repo = RepoId::parse("acme/app").expect("repo");
    let resolution = |issue: IssueId, episode: u64, branch: &str| Resolution {
        repo: repo.clone(),
        issue,
        episode,
        branch: branch.to_owned(),
    };
    let reopened = resolution(IssueId::GitLab(7), 1, "egregore/issue-7");

    ledger.record_resolution(&resolution(IssueId::GitLab(7), 0, "egregore/issue-7")).expect("first close");
    ledger.record_resolution(&reopened).expect("close after a reopen");
    ledger.record_resolution(&resolution(IssueId::Linear("OPS-3".to_owned()), 0, "ops-3")).expect("linear");

    assert_eq!(
        ledger.resolution_on_branch(&repo, "egregore/issue-7", TrackerKind::GitLab).expect("query"),
        Some(reopened)
    );
    assert_eq!(
        ledger.resolution_on_branch(&repo, "ops-3", TrackerKind::Linear).expect("query").map(|r| r.issue),
        Some(IssueId::Linear("OPS-3".to_owned()))
    );
    assert_eq!(
        ledger.resolution_on_branch(&repo, "egregore/issue-8", TrackerKind::GitLab).expect("other branch"),
        None
    );
    let other_repo = RepoId::parse("acme/other").expect("repo");
    assert_eq!(
        ledger.resolution_on_branch(&other_repo, "egregore/issue-7", TrackerKind::GitLab).expect("other repo"),
        None
    );
}

#[test]
fn a_stacked_pull_request_keeps_every_base_it_was_recorded_on_within_its_own_project() {
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let (app, other) = (RepoId::parse("acme/app").expect("repo"), RepoId::parse("acme/other").expect("repo"));

    ledger.record_stacked_base(&app, 105, "egregore/issue-87", 100).expect("record");
    ledger.record_stacked_base(&app, 101, "egregore/issue-87", 100).expect("record");
    ledger.record_stacked_base(&app, 105, "egregore/issue-80", 200).expect("one level down");
    ledger.record_stacked_base(&app, 105, "egregore/issue-87", 300).expect("again");
    ledger.record_stacked_base(&other, 7, "feature/base", 100).expect("record");

    assert_eq!(
        ledger.stacked_bases(&app).expect("bases"),
        vec![
            StackedBase { pr_number: 101, base_ref: "egregore/issue-87".to_owned() },
            StackedBase { pr_number: 105, base_ref: "egregore/issue-87".to_owned() },
            StackedBase { pr_number: 105, base_ref: "egregore/issue-80".to_owned() },
        ]
    );
    assert_eq!(ledger.stacked_bases(&other).expect("bases").len(), 1);
}

fn held(terminal: &str, about: &str, reason: &str) -> HeldMessage {
    HeldMessage { terminal: terminal.to_owned(), about: about.to_owned(), reason: reason.to_owned() }
}

#[test]
fn held_messages_are_replaced_per_project_and_keep_the_time_they_were_first_held() {
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let repair = held("t13", "CI repair for pull request #145", "no free claude slot (2 of 2 held)");
    let comments = held("t14", "1 comment on pull request #12", "claude is cooling down after a rate limit");
    let elsewhere = held("t2", "CI repair for pull request #7", "no free claude slot (1 of 1 held)");
    ledger.replace_held_messages("acme/app", std::slice::from_ref(&repair), 100).expect("first pass");
    ledger.replace_held_messages("acme/other", std::slice::from_ref(&elsewhere), 100).expect("other project");

    let still_full = held("t13", "CI repair for pull request #145", "no free claude slot (3 of 2 held)");
    ledger.replace_held_messages("acme/app", &[still_full.clone(), comments.clone()], 400).expect("second pass");

    assert_eq!(ledger.held_messages("acme/app").expect("read"), [(still_full, 100), (comments, 400)]);
    assert_eq!(ledger.held_messages("acme/other").expect("read"), [(elsewhere.clone(), 100)]);

    ledger.replace_held_messages("acme/app", &[], 700).expect("everything went out");

    assert_eq!(ledger.held_messages("acme/app").expect("read"), []);
    assert_eq!(ledger.held_messages("acme/other").expect("read"), [(elsewhere, 100)]);
}

#[test]
fn each_pull_request_reports_only_its_latest_branch_update_within_its_own_project() {
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let (app, other) = (RepoId::parse("acme/app").expect("repo"), RepoId::parse("acme/other").expect("repo"));
    let update = |pr_number, old: &str, tip: &str, updated_at| BranchUpdate {
        pr_number,
        old_head_sha: old.to_owned(),
        default_tip_sha: tip.to_owned(),
        updated_at,
        was_approved: pr_number == 7,
    };

    ledger.record_branch_update(&app, &update(7, "a", "tip-1", 100)).expect("first update");
    ledger.record_branch_update(&app, &update(7, "b", "tip-2", 200)).expect("second update");
    ledger.record_branch_update(&app, &update(5, "c", "tip-1", 150)).expect("other pull request");
    ledger.record_branch_update(&app, &update(5, "c", "tip-3", 300)).expect("same head, newer tip");
    ledger.record_branch_update(&other, &update(7, "z", "tip-9", 400)).expect("other project");

    assert_eq!(
        ledger.latest_branch_updates(&app).expect("updates"),
        vec![update(5, "c", "tip-3", 300), update(7, "b", "tip-2", 200)]
    );
    assert_eq!(ledger.latest_branch_updates(&other).expect("updates"), vec![update(7, "z", "tip-9", 400)]);
}

#[test]
fn applied_effects_and_mirror_states_round_trip_per_project() {
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let first = EffectKey { kind: "claim", subject: "acme/app #7".to_owned(), event: "episode 0".to_owned() };
    let second = EffectKey { kind: "claim", subject: "acme/app #7".to_owned(), event: "episode 1".to_owned() };

    ledger.record_effect(&first, 100).expect("record");
    ledger.record_effect(&first, 200).expect("idempotent insert");
    ledger.record_effect(&second, 300).expect("record second");

    assert!(ledger.is_effect_applied(&first).expect("query"));
    assert_eq!(ledger.count_effects("claim", "acme/app #7").expect("count"), 2);

    let repo = RepoId::parse("acme/app").expect("repo");
    assert_eq!(ledger.load_project_mirror(&repo).expect("empty mirror"), ProjectMirrorState::default());

    let state = ProjectMirrorState {
        comments_cursor: Some(500),
        closed_prs_cursor: Some(450),
        observed_prs: vec![ObservedPr {
            number: 9,
            head_sha: "abc".to_owned(),
            head_ref: "feat/x".to_owned(),
            base_ref: "main".to_owned(),
            ci_key: "passed".to_owned(),
            review_triage: Some(StatusVerdict {
                state: "success".to_owned(),
                description: "Pass".to_owned(),
                creator: Some("github-actions[bot]".to_owned()),
            }),
        }],
        watched: None,
    };
    ledger.save_project_mirror(&repo, &state).expect("save mirror");
    assert_eq!(ledger.load_project_mirror(&repo).expect("load mirror"), state);

    let replaced = ProjectMirrorState {
        comments_cursor: Some(600),
        closed_prs_cursor: Some(600),
        observed_prs: Vec::new(),
        watched: None,
    };
    ledger.save_project_mirror(&repo, &replaced).expect("replace mirror");
    assert_eq!(ledger.load_project_mirror(&repo).expect("reload"), replaced);
}

#[test]
fn applied_effects_list_every_event_of_one_kind_and_subject_oldest_first() {
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let key =
        |kind, subject: &str, event: &str| EffectKey { kind, subject: subject.to_owned(), event: event.to_owned() };
    ledger.record_effect(&key("nudge", "acme/app implement #7 t1", "same status since 50"), 300).expect("later");
    ledger.record_effect(&key("nudge", "acme/app implement #7 t1", "no pull request"), 100).expect("earlier");
    ledger.record_effect(&key("stop", "acme/app implement #7 t1", "no pull request"), 400).expect("other kind");
    ledger.record_effect(&key("nudge", "acme/app spec #7 t2", "no spec in episode 0"), 200).expect("other subject");

    let nudges = ledger.applied_effects("nudge", "acme/app implement #7 t1").expect("query");

    assert_eq!(
        nudges,
        [
            AppliedEffect { event: "no pull request".to_owned(), applied_at: 100 },
            AppliedEffect { event: "same status since 50".to_owned(), applied_at: 300 },
        ]
    );
    assert!(ledger.applied_effects("nudge", "acme/app implement #8 t1").expect("query").is_empty());
}

#[test]
fn saved_activity_marks_replace_every_earlier_mark() {
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let mark = |terminal: &str, message: Option<&str>, since| ActivityMark {
        terminal: terminal.to_owned(),
        state: "working".to_owned(),
        status_message: message.map(str::to_owned),
        foreground: Some("cargo test".to_owned()),
        since,
    };
    ledger.save_agent_activity(&[mark("t-gone", Some("Reading"), 10), mark("t1", None, 20)]).expect("first save");

    ledger.save_agent_activity(&[mark("t1", Some("Running tests"), 30)]).expect("second save");

    assert_eq!(ledger.load_agent_activity().expect("load"), [mark("t1", Some("Running tests"), 30)]);
}

#[test]
fn a_watched_baseline_round_trips_and_no_baseline_stays_none() {
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let repo = RepoId::parse("acme/app").expect("repo");
    let watched = WatchedState {
        issue_labels: BTreeMap::from([
            ("#12".to_owned(), vec!["egregore:triage".to_owned(), "p2".to_owned()]),
            ("OPS-7".to_owned(), Vec::new()),
        ]),
        pr_labels: BTreeMap::from([(9, vec!["egregore:bypass".to_owned()])]),
        agent_states: BTreeMap::from([("t7".to_owned(), "working".to_owned())]),
    };
    let with_baseline = ProjectMirrorState { watched: Some(watched), ..ProjectMirrorState::default() };

    ledger.save_project_mirror(&repo, &ProjectMirrorState::default()).expect("save without baseline");
    assert_eq!(ledger.load_project_mirror(&repo).expect("load").watched, None);
    ledger.save_project_mirror(&repo, &with_baseline).expect("save baseline");
    assert_eq!(ledger.load_project_mirror(&repo).expect("load"), with_baseline);
    ledger.save_project_mirror(&repo, &ProjectMirrorState::default()).expect("drop baseline");
    assert_eq!(ledger.load_project_mirror(&repo).expect("load").watched, None);
}

#[test]
fn records_verdicts_and_aggregates_classifier_override_stats() {
    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");

    ledger
        .record_triage_verdict(&TriageVerdictRecord {
            kind: "review".into(),
            repo: "xarillian/chorus-rust".into(),
            target_number: 68,
            head_sha: Some("sha1".into()),
            verdict: "action_required".into(),
            reasons_json: "[\"Jev held diff\"]".into(),
            classifiers_json: "[\"diff\",\"panics\"]".into(),
        })
        .expect("insert verdict 1");

    ledger
        .record_triage_verdict(&TriageVerdictRecord {
            kind: "review".into(),
            repo: "xarillian/chorus-rust".into(),
            target_number: 69,
            head_sha: Some("sha2".into()),
            verdict: "action_required".into(),
            reasons_json: "[\"Jev held diff\"]".into(),
            classifiers_json: "[\"diff\"]".into(),
        })
        .expect("insert verdict 2");

    let held_for_sha1 =
        ledger.held_classifiers_for_sha("xarillian/chorus-rust", 68, "sha1").expect("query held classifiers");
    assert_eq!(held_for_sha1.as_deref(), Some("[\"diff\",\"panics\"]"));

    ledger
        .record_override(&OverrideRecord {
            repo: "xarillian/chorus-rust".into(),
            pr_number: 68,
            head_sha: "sha1".into(),
            method: "bypass".into(),
            classifiers_json: "[\"diff\",\"panics\"]".into(),
        })
        .expect("insert override");

    let stats = ledger.classifier_override_stats().expect("stats");
    assert_eq!(
        stats,
        vec![
            ClassifierOverrideStat {
                repo: "xarillian/chorus-rust".into(),
                classifier: "diff".into(),
                holds: 2,
                overrides: 1,
            },
            ClassifierOverrideStat {
                repo: "xarillian/chorus-rust".into(),
                classifier: "panics".into(),
                holds: 1,
                overrides: 1,
            },
        ]
    );
}

#[test]
fn decisions_round_trip_oldest_first_and_preserve_tracker_issue_variants() {
    use egregore_domain::ports::{DecisionFilter, DeliveryStatus, NewDecision};

    let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
    let gh_repo = RepoId::parse("acme/gh").expect("gh repo");
    let gl_repo = RepoId::parse("acme/gl").expect("gl repo");
    let lin_repo = RepoId::parse("linear/workspace").expect("lin repo");

    let d1 = ledger
        .record_decision(&NewDecision {
            repo: gh_repo.clone(),
            issue: IssueId::GitHub(42),
            terminal: "t10".to_owned(),
            question: "First?".to_owned(),
            why: String::new(),
            options: vec!["A".to_owned(), "B".to_owned()],
            recommendation: "A".to_owned(),
            context: "Context 1".to_owned(),
            files: Vec::new(),
            links: egregore_domain::ports::DecisionLinks::default(),
            asked_at_epoch_secs: 200,
        })
        .expect("d1");
    let d2 = ledger
        .record_decision(&NewDecision {
            repo: gl_repo,
            issue: IssueId::GitLab(42),
            terminal: "t11".to_owned(),
            question: "Earlier?".to_owned(),
            why: String::new(),
            options: vec!["X".to_owned(), "Y".to_owned()],
            recommendation: "Y".to_owned(),
            context: "Context 2".to_owned(),
            files: Vec::new(),
            links: egregore_domain::ports::DecisionLinks::default(),
            asked_at_epoch_secs: 100,
        })
        .expect("d2");
    let d3 = ledger
        .record_decision(&NewDecision {
            repo: lin_repo,
            issue: IssueId::Linear("ENG-7".to_owned()),
            terminal: "t12".to_owned(),
            question: "Third?".to_owned(),
            why: String::new(),
            options: vec!["P".to_owned(), "Q".to_owned()],
            recommendation: "P".to_owned(),
            context: String::new(),
            files: Vec::new(),
            links: egregore_domain::ports::DecisionLinks::default(),
            asked_at_epoch_secs: 300,
        })
        .expect("d3");

    assert_eq!(ledger.pending_decisions_count(&gh_repo, &IssueId::GitHub(42)).expect("count"), 1);

    let pending = ledger.list_decisions(DecisionFilter::PendingOnly).expect("pending");
    let ids: Vec<u64> = pending.iter().map(|d| d.id).collect();
    assert_eq!(ids, [d2, d1, d3]);
    assert_eq!(pending[0].issue, IssueId::GitLab(42));
    assert_eq!(pending[1].issue, IssueId::GitHub(42));
    assert_eq!(pending[2].issue, IssueId::Linear("ENG-7".to_owned()));

    ledger.record_decision_answer(d1, "Pick A", 500, DeliveryStatus::Undelivered).expect("answer d1");
    assert_eq!(ledger.pending_decisions_count(&gh_repo, &IssueId::GitHub(42)).expect("count after answer"), 0);
    assert!(ledger.record_decision_answer(d1, "Pick B", 510, DeliveryStatus::Delivered).is_err());

    ledger.set_decision_delivery(d1, DeliveryStatus::Delivered).expect("deliver d1");
    let fetched = ledger.get_decision(d1).expect("get").expect("present");
    let ans = fetched.answer.expect("answered");
    assert_eq!(ans.text, "Pick A");
    assert_eq!(ans.answered_at_epoch_secs, 500);
    assert_eq!(ans.delivery, DeliveryStatus::Delivered);

    let pending_after = ledger.list_decisions(DecisionFilter::PendingOnly).expect("pending after");
    assert_eq!(pending_after.iter().map(|d| d.id).collect::<Vec<_>>(), [d2, d3]);

    let all = ledger.list_decisions(DecisionFilter::All).expect("all");
    assert_eq!(all.iter().map(|d| d.id).collect::<Vec<_>>(), [d2, d1, d3]);
}

#[test]
fn model_cooldowns_spec_reviews_and_notification_tables_round_trip() {
    use egregore_domain::ports::{DecisionNotificationRecord, SpecReviewOutcome};

    let ledger = SqliteLedger::open_in_memory().expect("ledger");

    assert!(!ledger.is_model_in_cooldown("claude", "fable", 1_000).expect("initially clear"));
    ledger.set_model_cooldown("claude", "fable", 1_500, "usage allowance").expect("set cooldown");
    assert!(ledger.is_model_in_cooldown("claude", "fable", 1_499).expect("before deadline"));
    assert!(!ledger.is_model_in_cooldown("claude", "fable", 1_500).expect("at deadline"));
    assert!(!ledger.is_model_in_cooldown("claude", "opus", 1_100).expect("other model clear"));

    let repo = RepoId::parse("acme/app").expect("repo");
    let issue = IssueId::GitHub(125);
    assert!(!ledger.spec_reviewed(&repo, &issue, 2).expect("not reviewed"));
    ledger.record_spec_review(&repo, &issue, 2, SpecReviewOutcome::Revised, 2_000).expect("revise");
    assert!(ledger.spec_reviewed(&repo, &issue, 2).expect("reviewed"));
    ledger.record_spec_review(&repo, &issue, 2, SpecReviewOutcome::Approved, 2_100).expect("approve");
    assert!(ledger.spec_reviewed(&repo, &issue, 2).expect("still reviewed"));

    ledger
        .record_decision_notification(&DecisionNotificationRecord {
            decision_id: 7,
            channel: "discord".to_owned(),
            external_channel_id: "dm-1".to_owned(),
            external_message_id: "msg-100".to_owned(),
        })
        .expect("record notif");
    let list = ledger.list_decision_notifications("discord").expect("list");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].external_message_id, "msg-100");

    assert_eq!(ledger.notification_cursor("discord", "dm-1").expect("empty cursor"), None);
    ledger.set_notification_cursor("discord", "dm-1", "msg-100").expect("set cursor");
    assert_eq!(ledger.notification_cursor("discord", "dm-1").expect("cursor").as_deref(), Some("msg-100"));
    ledger.set_notification_cursor("discord", "dm-1", "msg-101").expect("update cursor");
    assert_eq!(ledger.notification_cursor("discord", "dm-1").expect("updated").as_deref(), Some("msg-101"));
}

#[test]
fn daemon_polling_state_defaults_to_polling_and_persists_pauses() {
    let ledger = SqliteLedger::open_in_memory().expect("ledger");

    assert_eq!(ledger.daemon_polling_state().expect("default"), egregore_domain::ports::DaemonPollingState::Polling);

    ledger.set_daemon_polling_state(egregore_domain::ports::DaemonPollingState::Paused, 1_700_000_000).expect("pause");
    assert_eq!(ledger.daemon_polling_state().expect("paused"), egregore_domain::ports::DaemonPollingState::Paused);

    ledger
        .set_daemon_polling_state(egregore_domain::ports::DaemonPollingState::Polling, 1_700_000_010)
        .expect("resume");
    assert_eq!(ledger.daemon_polling_state().expect("resumed"), egregore_domain::ports::DaemonPollingState::Polling);
}

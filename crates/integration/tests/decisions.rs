mod support;

use std::fs;
use std::time::Duration;

use egregore_adapters::herdr::HerdrAdapter;
use egregore_adapters::ledger::SqliteLedger;
use egregore_domain::ports::{DecisionFilter, DecisionLinks, DeliveryStatus, IssueId, LedgerStore, RepoId};
use egregore_engine::decisions::{AskRequest, Reply, answer_decision, ask_decision};
use support::{TempRepo, create_executable_script};

#[test]
fn ask_then_answer_produces_one_hc_send_to_asking_terminal_and_handles_gone_terminal() {
    let dir = TempRepo::new("decisions-hc").expect("temp dir");
    let calls_log = dir.path.join("hc_calls.log");
    let msg_file = dir.path.join("hc_msg.txt");
    create_executable_script(
        &dir.path,
        "fake_hc.sh",
        &format!(
            r#"#!/usr/bin/env sh
set -eu
if [ "$1" = "send" ]; then
  if [ "$2" = "t999" ]; then
    printf '{{"error":{{"kind":"not_found","message":"no terminal t999"}}}}\n' >&2
    exit 3
  fi
  printf '%s\n' "$2" >> "{}"
  printf '%s' "$3" > "{}"
  exit 0
fi
exit 1
"#,
            calls_log.display(),
            msg_file.display()
        ),
    )
    .expect("fake hc");

    let repo = RepoId::parse("acme/app").expect("repo");
    let launcher = HerdrAdapter::with_bin(
        dir.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(20),
    );
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let opts = vec!["Option A".to_owned(), "Option B".to_owned()];

    let d1 = ask_decision(
        &ledger,
        &AskRequest {
            repo: &repo,
            issue: &IssueId::GitHub(14),
            terminal: Some("t111"),
            question: "Which option?",
            why: "The schema blocks the next step.",
            options: &opts,
            recommendation: "Option A",
            context: "Needed for #14",
            files: &[],
            links: &DecisionLinks::default(),
            now_epoch_secs: 1_700_000_000,
        },
    )
    .expect("ask live");

    let out =
        answer_decision(&ledger, &launcher, d1, Reply::Text("Choose Option A"), 1_700_000_060).expect("answer live");
    assert_eq!(out.delivery, DeliveryStatus::Delivered);
    let calls = fs::read_to_string(&calls_log).expect("read calls log");
    assert_eq!(calls.lines().collect::<Vec<_>>(), ["t111"]);
    let sent = fs::read_to_string(&msg_file).expect("read msg file");
    assert!(sent.contains(&format!("Decision #{d1}")), "{sent}");
    assert!(sent.contains("Which option?"), "{sent}");
    assert!(sent.contains("Choose Option A"), "{sent}");

    let d2 = ask_decision(
        &ledger,
        &AskRequest {
            repo: &repo,
            issue: &IssueId::GitHub(14),
            terminal: Some("t999"),
            question: "Gone terminal?",
            why: "The schema blocks the next step.",
            options: &opts,
            recommendation: "Option B",
            context: "",
            files: &[],
            links: &DecisionLinks::default(),
            now_epoch_secs: 1_700_000_100,
        },
    )
    .expect("ask gone");

    let gone_out =
        answer_decision(&ledger, &launcher, d2, Reply::Text("Choose Option B"), 1_700_000_160).expect("answer gone");
    assert_eq!(gone_out.delivery, DeliveryStatus::Undelivered);
    let second = answer_decision(&ledger, &launcher, d2, Reply::Text("Choose Option A"), 1_700_000_200)
        .expect_err("second answer must fail")
        .to_string();
    assert!(second.contains("2023-11-14T22:16:00Z"), "{second}");
    assert!(ledger.list_decisions(DecisionFilter::PendingOnly).expect("pending").is_empty());
    assert_eq!(ledger.list_decisions(DecisionFilter::All).expect("all").len(), 2);
}

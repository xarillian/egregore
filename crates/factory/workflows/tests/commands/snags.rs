//! What a reported snag is known by, and what the issue it files is called.

use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::{ForgeKind, ProjectConfig, SnagPriorities};
use egregore_factory_rules::ports::{RepoId, SnagInput, SnagKind};
use egregore_factory_rules::templates::{SNAG, Template, TemplateScope};
use egregore_factory_workflows::snags::{SnagDestination, report_snag, snag_fingerprint};
use egregore_test_support::http::{MockHttpServer, MockResponse};

use crate::fixtures::Checkout;

#[test]
fn reports_that_differ_only_in_spacing_and_case_are_one_snag_and_any_other_difference_makes_another() {
    // Setup
    let reported = (SnagKind::Repair, "acme/app", "cargo is not on PATH");
    let same = (SnagKind::Repair, " Acme/App ", "Cargo is  not\non PATH ");
    let others = [
        (SnagKind::Improvement, "acme/app", "cargo is not on PATH"),
        (SnagKind::Repair, "acme/site", "cargo is not on PATH"),
        (SnagKind::Repair, "acme/app", "node is not on PATH"),
    ];

    // Execute
    let fingerprint = |(kind, repo, summary)| snag_fingerprint(kind, repo, summary);
    let (first, again, different) = (fingerprint(reported), fingerprint(same), others.map(fingerprint));

    // Assert
    assert_eq!(again, first);
    assert!(!different.contains(&first), "{different:?}");
}

#[test]
fn the_issue_of_a_snag_has_the_summary_on_one_line_and_cut_to_72_characters_as_its_title() {
    // Setup
    let gitlab = MockHttpServer::with_responses([MockResponse::json(201, r#"{"iid":7}"#)]).expect("mock GitLab");
    let repo = RepoId::parse("acme/app").expect("repo");
    let tracker = GitLabAdapter::with_api_base(repo, gitlab.base_url(), "tok");
    let snag = SnagInput {
        kind: SnagKind::Repair,
        repo: "acme/app".to_owned(),
        model: "claude-sonnet".to_owned(),
        summary: "cargo is not on PATH\nin shells that the daemon launches, so every build step of the agent fails"
            .to_owned(),
        hypothesis: None,
        reporter: None,
    };

    // Execute
    report_snag(
        &SqliteLedger::open_in_memory().expect("ledger"),
        Some(SnagDestination {
            tracker: &tracker,
            priorities: SnagPriorities::default(),
            template: &SNAG.as_shipped(),
        }),
        &snag,
    )
    .expect("snag");

    // Assert
    let filed: serde_json::Value = serde_json::from_str(&gitlab.requests()[0].body).expect("the filed issue");
    assert_eq!(
        filed["title"],
        "[self-repair] cargo is not on PATH in shells that the daemon launches, so every bui..."
    );
}

#[test]
fn a_snag_carries_the_label_that_the_manifest_gives_its_kind() {
    // Setup
    let manifest = "[labels]\npriority = [\"urgent\", \"soon\", \"later\"]\n[snags]\nrepair_priority = \"urgent\"\n";
    let config = ProjectConfig::parse(manifest).expect("manifest");
    let created = [r#"{"iid":7}"#, r#"{"iid":8}"#].map(|body| MockResponse::json(201, body));
    let gitlab = MockHttpServer::with_responses(created).expect("mock GitLab");
    let tracker = GitLabAdapter::with_api_base(RepoId::parse("acme/app").expect("repo"), gitlab.base_url(), "tok")
        .with_labels(config.labels.clone());
    let ledger = SqliteLedger::open_in_memory().expect("ledger");

    // Execute
    for kind in [SnagKind::Repair, SnagKind::Improvement] {
        let snag = SnagInput {
            kind,
            repo: "acme/app".to_owned(),
            model: "claude-sonnet".to_owned(),
            summary: "cargo is not on PATH".to_owned(),
            hypothesis: None,
            reporter: None,
        };
        report_snag(
            &ledger,
            Some(SnagDestination {
                tracker: &tracker,
                priorities: config.snags.priorities,
                template: &SNAG.as_shipped(),
            }),
            &snag,
        )
        .expect("snag");
    }

    // Assert
    let labels: Vec<String> = gitlab
        .requests()
        .iter()
        .map(|request| serde_json::from_str::<serde_json::Value>(&request.body).expect("issue")["labels"].to_string())
        .collect();
    assert!(labels[0].contains("urgent"), "{labels:?}");
    assert!(labels[1].contains("later"), "{labels:?}");
}

#[test]
fn an_issue_fills_in_every_placeholder_that_the_snag_template_declares() {
    // Setup
    let checkout = Checkout::with(&[(".agents/templates/snag.md", &every_placeholder(&SNAG))]).expect("checkout");
    let scope = TemplateScope {
        checkout: checkout.0.clone(),
        main_checkout: checkout.0.clone(),
        forge: ForgeKind::GitLab,
        machine_dir: None,
    };
    let gitlab = MockHttpServer::with_responses([MockResponse::json(201, r#"{"iid":7}"#)]).expect("mock GitLab");
    let repo = RepoId::parse("acme/app").expect("repo");
    let tracker = GitLabAdapter::with_api_base(repo, gitlab.base_url(), "tok");
    let snag = SnagInput {
        kind: SnagKind::Repair,
        repo: "acme/app".to_owned(),
        model: "claude-sonnet".to_owned(),
        summary: "cargo is not on PATH".to_owned(),
        hypothesis: None,
        reporter: None,
    };

    // Execute
    report_snag(
        &SqliteLedger::open_in_memory().expect("ledger"),
        Some(SnagDestination {
            tracker: &tracker,
            priorities: SnagPriorities::default(),
            template: &SNAG.find(&scope).expect("template"),
        }),
        &snag,
    )
    .expect("snag");

    // Assert
    let filed = &gitlab.requests()[0].body;
    assert!(filed.contains("cargo is not on PATH") && !filed.contains("{{"), "{filed}");
}

/// Returns a template text that uses each placeholder `template` declares.
fn every_placeholder(template: &Template) -> String {
    template.placeholders().iter().map(|placeholder| format!("{{{{{}}}}}\n", placeholder.name)).collect()
}

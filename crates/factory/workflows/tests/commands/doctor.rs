//! What `egregore diagnose` says about a project's lints.

use std::io;

use egregore_factory_rules::config::{ForgeKind, ManifestDefaults};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::environment::AgentsConfig;
use egregore_factory_rules::templates::TemplateScope;
use egregore_factory_workflows::diagnose::{CheckStatus, check_templates, run_doctor};
use egregore_factory_workflows::merge_rule::StatusPoster;

use crate::fixtures::Checkout;

const LINT: &str = "instructions: Restated?\ncriteria:\n  clean: No.\n  restates: Yes.\nmerges_on: [clean]\n";

/// Returns how `diagnose` judges the lints of a project with `files`.
fn lints_finding(files: &[(&str, &str)], defaults: &ManifestDefaults) -> io::Result<Option<(CheckStatus, String)>> {
    let checkout = Checkout::with(files)?;
    let findings = run_doctor(&checkout.0, Err("offline"), &AgentsConfig::new(), defaults, StatusPoster::Unknown);
    Ok(findings.into_iter().find(|finding| finding.check == "lints").map(|finding| (finding.status, finding.detail)))
}

fn linted(manifest: &str) -> io::Result<Option<(CheckStatus, String)>> {
    let files = [(".agents/egregore.toml", manifest), (".agents/lints/comments.yml", LINT)];
    lints_finding(&files, &ManifestDefaults::default())
}

/// Returns how `diagnose` judges each template of a project with `files`, on a machine without any.
fn template_findings(files: &[(&str, &str)]) -> io::Result<Vec<(String, CheckStatus, String)>> {
    let checkout = Checkout::with(files)?;
    let scope = TemplateScope {
        checkout: checkout.0.clone(),
        main_checkout: checkout.0.clone(),
        forge: ForgeKind::GitHub,
        machine_dir: Some(checkout.0.join("machine")),
    };
    let findings = check_templates(&scope);
    Ok(findings.into_iter().map(|finding| (finding.check, finding.status, finding.detail)).collect())
}

#[test]
fn each_template_passes_with_its_source_and_warns_about_what_egregore_will_not_fill_in_or_an_agents_tag() {
    // Setup
    let signature = ".agents/templates/comment-signature.md";
    let edited = [
        (".github/pull_request_template.md", "# {{anything}}"),
        (".agents/templates/snag.md", "{{summary}} {{nobody}} {{owner}}"),
        (signature, "<!-- egregore:agent issue-7 -->"),
    ];

    // Execute
    let shipped = template_findings(&[]).expect("checkout");
    let edited = template_findings(&edited).expect("checkout");
    let empty = template_findings(&[(".agents/templates/snag.md", ""), (signature, "")]).expect("checkout");
    let unreadable = template_findings(&[(".agents/templates/snag.md/inside", "")]).expect("checkout");

    // Assert
    let names = ["template:pull-request", "template:snag", "template:comment-signature"];
    assert_eq!(shipped.iter().map(|finding| finding.0.as_str()).collect::<Vec<_>>(), names);
    assert!(shipped.iter().all(|finding| finding.1 == CheckStatus::Pass), "{shipped:?}");
    assert_eq!((edited[0].1, edited[1].1, edited[2].1), (CheckStatus::Pass, CheckStatus::Warn, CheckStatus::Warn));
    assert!(edited[1].2.contains("`{{nobody}}`, `{{owner}}`"), "{}", edited[1].2);
    assert!(edited[2].2.contains(signature) && edited[2].2.contains("egregore:agent"), "{}", edited[2].2);
    assert_eq!((empty[1].1, empty[2].1), (CheckStatus::Warn, CheckStatus::Pass));
    assert_eq!(unreadable[1].1, CheckStatus::Fail);
    assert!(unreadable[1].2.contains(".agents/templates/snag.md"), "{}", unreadable[1].2);
}

#[test]
fn lints_a_model_can_judge_where_they_run_pass_and_so_does_a_project_without_any() {
    // Execute
    let judged = ["", "[classifier]\nbackend = \"local\"\n[lint]\nrun = \"before\"\n"]
        .map(|manifest| linted(manifest).expect("checkout"));
    let none = lints_finding(&[(".agents/egregore.toml", "")], &ManifestDefaults::default()).expect("checkout");

    // Assert
    for finding in judged {
        assert_eq!(finding, Some((CheckStatus::Pass, "validated 1 lint(s)".to_owned())));
    }
    let empty = "no lint in .agents/lints/, so `egregore lint` has nothing to judge".to_owned();
    assert_eq!(none, Some((CheckStatus::Pass, empty)));
}

#[test]
fn lints_no_model_can_judge_where_they_run_fail_saying_why() {
    // Execute
    let none = linted("[classifier]\nbackend = \"none\"\n").expect("checkout").expect("a finding");
    let local_in_ci = linted("[classifier]\nbackend = \"local\"\n").expect("checkout").expect("a finding");

    // Assert
    assert_eq!((none.0, local_in_ci.0), (CheckStatus::Fail, CheckStatus::Fail));
    assert!(none.1.contains("[classifier]"), "{}", none.1);
    assert!(local_in_ci.1.starts_with("lints run in CI"), "{}", local_in_ci.1);
}

#[test]
fn local_model_the_machine_defaults_to_judges_lints_here_while_ci_keeps_the_manifests() {
    // Setup
    let machine = DaemonConfig::parse("[defaults.lint]\nbackend = \"local\"\n").expect("machine config");
    let files = [(".agents/egregore.toml", ""), (".agents/lints/comments.yml", LINT)];

    // Execute
    let finding = lints_finding(&files, &machine.defaults).expect("checkout");

    // Assert
    assert_eq!(finding, Some((CheckStatus::Pass, "validated 1 lint(s)".to_owned())));
}

#[test]
fn lints_only_in_ci_fail_where_the_daemon_judges_and_no_workflow_runs_them() -> io::Result<()> {
    // Setup
    let judge = "[classifier]\nbackend = \"jev\"\n[review]\nruns = \"daemon\"\n";
    let workflow = (".github/workflows/egregore.yml", "on: pull_request\n");
    let dispatched = (".forgejo/workflows/egregore.yml", "on: workflow_dispatch\n");
    let forgejo = "[forge]\nkind = \"forgejo\"\nhost = \"forge.example\"\n";
    let status_with = |run: &str, forge: &str, extra: &[(&str, &str)]| {
        let manifest = format!("{judge}{forge}[lint]\nrun = \"{run}\"\n");
        let files =
            [&[(".agents/egregore.toml", manifest.as_str()), (".agents/lints/comments.yml", LINT)], extra].concat();
        lints_finding(&files, &ManifestDefaults::default())
    };
    let status = |run, extra: &[_]| status_with(run, "", extra);

    // Execute
    let found = [status("ci", &[])?, status("both", &[])?, status("ci", &[workflow])?];
    let started_by_nothing = status_with("ci", forgejo, &[dispatched])?;

    // Assert
    let statuses = found.map(|finding| finding.map(|(status, _)| status));
    assert_eq!(statuses, [Some(CheckStatus::Fail), Some(CheckStatus::Pass), Some(CheckStatus::Pass)]);
    assert!(
        started_by_nothing.is_some_and(|(_, detail)| detail.contains("nothing starts a review workflow")),
        "the daemon starts the workflow on Forgejo only for review triage in CI"
    );
    Ok(())
}

#[test]
fn only_a_project_that_ci_judges_needs_its_secrets_read_from_the_forge() -> io::Result<()> {
    // Setup
    let secrets_finding = |runs: &str| -> io::Result<Option<CheckStatus>> {
        let checkout = Checkout::with(&[(".agents/egregore.toml", &format!("[review]\nruns = \"{runs}\"\n"))])?;
        let defaults = ManifestDefaults::default();
        let findings = run_doctor(&checkout.0, Err("offline"), &AgentsConfig::new(), &defaults, StatusPoster::Unknown);
        Ok(findings.into_iter().find(|finding| finding.check == "triage-secrets").map(|finding| finding.status))
    };

    // Execute
    let found = [secrets_finding("daemon")?, secrets_finding("ci")?];

    // Assert
    assert_eq!(found, [Some(CheckStatus::Pass), Some(CheckStatus::Skip)]);
    Ok(())
}

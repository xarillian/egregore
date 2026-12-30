//! `egregore snag` run by an agent goes through its board socket to a real daemon, which records the snag in its own
//! database and files it for the project that the snag is about.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Output;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::ports::{LedgerStore as _, SnagRecord};
use egregore_test_support::http::{MockHttpServer, MockResponse};
use egregore_test_support::temp_socket_dir;

use crate::processes::with_gitlab;
use crate::support::factory::{AGENT, Factory, TestResult, add_checkout, answer_as_gitlab, servitor, text};

const SUMMARY: &str = "node is missing from PATH";

/// Starts a daemon that lists acme/app, where the servitor works, and acme/other, and that has the archon `herald`.
fn start(label: &str) -> TestResult<Factory> {
    start_on(label, MockHttpServer::with_handler(answer_as_gitlab)?)
}

fn start_on(label: &str, gitlab: MockHttpServer) -> TestResult<Factory> {
    Factory::start_with(label, gitlab, |root| {
        format!("[projects.\"acme/other\"]\npath = {:?}\n[archons.herald]\n", root.join("other"))
    })
}

fn snag<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    [&["snag", "--kind", "repair"], extra, &[SUMMARY]].concat()
}

/// Runs `egregore snag` as `herald` does in checkout `dir`.
fn report_as_herald(factory: &Factory, dir: &str) -> TestResult<Output> {
    let socket = factory.root.join(".run/egregore/agents/herald/board.sock");
    servitor(&factory.root, &factory.root.join(dir), &socket, &snag(&[]))
}

fn snags(factory: &Factory) -> TestResult<Vec<SnagRecord>> {
    Ok(SqliteLedger::open(&factory.db())?.list_recent_snags(10)?)
}

/// The project, the reporter, and the issue of a snag in the daemon's database.
type Recorded = (String, Option<String>, Option<u64>);

fn recorded(factory: &Factory) -> TestResult<Vec<Recorded>> {
    Ok(snags(factory)?.into_iter().map(|snag| (snag.repo, snag.reporter, snag.github_issue_number)).collect())
}

fn by(repo: &str, reporter: &str, issue: Option<u64>) -> Recorded {
    (repo.to_owned(), Some(reporter.to_owned()), issue)
}

/// Returns the paths of the issues opened so far.
fn filed(factory: &Factory) -> Vec<String> {
    factory.writes().into_iter().map(|request| request.path).collect()
}

#[test]
fn a_servitors_snag_goes_to_the_project_it_names() -> TestResult {
    // Setup
    let factory = start("snag-named")?;

    // Execute
    let output = factory.servitor("wt", &snag(&["--project", "acme/other"]))?;

    // Assert
    assert!(output.status.success() && text(&output).contains("filed acme/other #9"), "{}", text(&output));
    assert_eq!(filed(&factory), ["/api/v4/projects/acme%2Fother/issues"]);
    assert_eq!(recorded(&factory)?, [by("acme/other", AGENT, Some(9))]);
    Ok(())
}

#[test]
fn a_servitors_snag_without_a_project_goes_to_the_one_it_was_launched_for_and_a_repeat_only_counts() -> TestResult {
    // Setup
    let factory = start("snag-launched")?;

    // Execute
    let outputs = ["other", "wt"].map(|dir| factory.servitor(dir, &snag(&[])));

    // Assert
    for (output, said) in outputs.into_iter().zip(["filed acme/app #9", "occurrences: 2"]) {
        let output = output?;
        assert!(output.status.success() && text(&output).contains(said), "{}", text(&output));
    }
    assert_eq!(filed(&factory), ["/api/v4/projects/acme%2Fapp/issues"]);
    assert_eq!(recorded(&factory)?, [by("acme/app", AGENT, Some(9))]);
    Ok(())
}

#[test]
fn a_servitors_snag_about_no_project_stays_in_the_daemons_database() -> TestResult {
    // Setup
    let factory = start("snag-no-project")?;

    // Execute
    let output = factory.servitor("wt", &snag(&["--no-issue"]))?;

    // Assert
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(filed(&factory), Vec::<String>::new());
    assert_eq!(recorded(&factory)?, [by("acme/app", AGENT, None)]);
    Ok(())
}

#[test]
fn a_refused_report_says_why_and_records_nothing() -> TestResult {
    // Setup
    let factory = start("snag-refused")?;
    let (long_text, long_name) = ("é".repeat(4_001), "m".repeat(201));
    let long_summary = ["snag", "--kind", "repair", &long_text];
    let cases = [
        (snag(&["--project", "other"]), "unknown project `other`; known projects: acme/app, acme/other"),
        (snag(&["--ledger", "own.db"]), "--ledger does not work with EGREGORE_BOARD_SOCKET set"),
        (snag(&["--repo-path", "."]), "--repo-path does not work with EGREGORE_BOARD_SOCKET set"),
        (snag(&["--repo", "acme/other"]), "Name another one with --project"),
        (snag(&["--hypothesis", &long_text]), "the hypothesis has 4001 characters, and the limit is 4000"),
        (snag(&["--model", &long_name]), "the model has 201 characters, and the limit is 200"),
        (long_summary.to_vec(), "the summary has 4001 characters, and the limit is 4000"),
    ];

    // Execute
    let outputs = cases.map(|(args, why)| (factory.servitor("wt", &args), why));

    // Assert
    for (output, why) in outputs {
        let output = output?;
        assert!(!output.status.success() && text(&output).contains(why), "{}", text(&output));
    }
    assert!(!factory.root.join("wt/own.db").exists());
    assert_eq!(filed(&factory), Vec::<String>::new());
    assert_eq!(recorded(&factory)?, []);
    Ok(())
}

#[test]
fn a_manifest_that_does_not_load_is_named_to_the_servitor_but_not_quoted() -> TestResult {
    // Setup
    let factory = start("snag-manifest")?;
    fs::write(factory.root.join("other/.agents/egregore.toml"), "hidden_key = \"hidden value\"\n")?;

    // Execute
    let output = factory.servitor("wt", &snag(&["--project", "acme/other"]))?;

    // Assert
    let said = text(&output);
    assert!(
        !output.status.success() && said.contains("the .agents/egregore.toml of acme/other does not load"),
        "{said}"
    );
    assert!(!said.contains("hidden") && !said.contains(&factory.root.display().to_string()), "{said}");
    assert_eq!(recorded(&factory)?, []);
    Ok(())
}

#[test]
fn the_daemons_log_says_why_a_recorded_snag_has_no_issue() -> TestResult {
    // Setup
    let refusing = MockHttpServer::with_handler(|request| {
        if request.method == "POST" { MockResponse::text(403, "no access") } else { answer_as_gitlab(request) }
    })?;
    let factory = start_on("snag-unfiled", refusing)?;
    let templates = factory.root.join("other/.agents/templates");
    fs::create_dir_all(&templates)?;
    symlink("/nonexistent/snag.md", templates.join("snag.md"))?;

    // Execute
    let refused = factory.servitor("wt", &snag(&[]))?;
    let unreadable = factory.servitor("wt", &snag(&["--project", "acme/other"]))?;

    // Assert
    assert!(!refused.status.success(), "{}", text(&refused));
    assert!(unreadable.status.success() && text(&unreadable).contains("No issue filed"), "{}", text(&unreadable));
    let mut snags = recorded(&factory)?;
    snags.sort();
    assert_eq!(snags, [by("acme/app", AGENT, None), by("acme/other", AGENT, None)]);
    let log = fs::read_to_string(factory.root.join(".local/state/egregore/daemon.log"))?;
    let logged = |project: &str, why: &str| {
        log.lines().any(|line| [project, "file a snag", why].iter().all(|part| line.contains(part)))
    };
    assert!(logged("[app]", "403") && logged("[other]", "templates/snag.md"), "{log}");
    Ok(())
}

#[test]
fn a_summary_at_the_limit_is_recorded_whole() -> TestResult {
    // Setup
    let factory = start("snag-limit")?;
    let summary = "é".repeat(4_000);

    // Execute
    let output = factory.servitor("wt", &["snag", "--kind", "improvement", "--no-issue", &summary])?;

    // Assert
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(snags(&factory)?.into_iter().map(|snag| snag.summary).collect::<Vec<_>>(), [summary]);
    Ok(())
}

#[test]
fn an_archons_snag_goes_to_the_listed_project_it_works_in() -> TestResult {
    // Setup
    let factory = start("snag-herald")?;

    // Execute
    let output = report_as_herald(&factory, "other")?;

    // Assert
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(filed(&factory), ["/api/v4/projects/acme%2Fother/issues"]);
    assert_eq!(recorded(&factory)?, [by("acme/other", "herald", Some(9))]);
    Ok(())
}

#[test]
fn an_archons_snag_from_an_unlisted_project_that_files_none_reaches_the_daemons_database() -> TestResult {
    // Setup
    let factory = start("snag-unlisted")?;
    let site = factory.root.join("site");
    add_checkout(&site, "site", "http://127.0.0.1:9")?;
    let mut manifest = fs::OpenOptions::new().append(true).open(site.join(".agents/egregore.toml"))?;
    manifest.write_all(b"[snags]\ntarget = \"ledger\"\n")?;

    // Execute
    let unfiled = text(&report_as_herald(&factory, "site")?);
    let first = recorded(&factory)?;
    SqliteLedger::open(&factory.db())?.link_snag_issue(&snags(&factory)?[0].fingerprint, 17)?;
    let already_filed = text(&report_as_herald(&factory, "site")?);

    // Assert
    assert_eq!(first, [by("acme/site", "herald", None)]);
    assert!(unfiled.contains("snags.target = \"ledger\""), "{unfiled}");
    assert!(already_filed.contains("occurrences: 2") && !already_filed.contains("No issue"), "{already_filed}");
    Ok(())
}

#[test]
fn an_archons_snag_from_an_unlisted_project_with_a_tracker_is_filed_by_the_command_itself() -> TestResult {
    // Setup
    let factory = start("snag-itself")?;
    let site = factory.root.join("site");
    add_checkout(&site, "site", &factory.gitlab_url())?;

    // Execute
    let output = with_gitlab(&factory.root)
        .args(snag(&[]))
        .current_dir(&site)
        .env("EGREGORE_BOARD_SOCKET", factory.root.join(".run/egregore/agents/herald/board.sock"))
        .output()?;

    // Assert
    assert!(output.status.success() && text(&output).contains("filed acme/site #9"), "{}", text(&output));
    assert_eq!(filed(&factory), ["/api/v4/projects/acme%2Fsite/issues"]);
    assert_eq!(recorded(&factory)?, [], "the daemon recorded nothing");
    Ok(())
}

#[test]
fn a_snag_is_recorded_while_the_tracker_holds_another_ones_request() -> TestResult {
    // Setup
    let (arrived, has_arrived) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let gitlab = MockHttpServer::with_handler(move |request| {
        if request.method == "POST"
            && (arrived.send(()).is_err() || released.recv_timeout(Duration::from_secs(30)).is_err())
        {
            return MockResponse::text(500, "the test never released this request");
        }
        answer_as_gitlab(request)
    })?;
    let factory = start_on("snag-held", gitlab)?;

    // Execute
    let (while_held, released, held) = thread::scope(|scope| {
        let held = scope.spawn(|| factory.servitor("wt", &snag(&[])).map_err(|err| err.to_string()));
        let tracker_called = has_arrived.recv_timeout(Duration::from_secs(30));
        let args = ["snag", "--kind", "repair", "--no-issue", "gh hit its rate limit"];
        let second = factory.servitor("wt", &args).map(|output| (output, recorded(&factory)));
        let released = release.send(());
        (tracker_called.map(|()| second), released, held.join())
    });

    // Assert
    let (second, during) = while_held??;
    released?;
    assert!(second.status.success(), "{}", text(&second));
    assert_eq!(during?, [by("acme/app", AGENT, None), by("acme/app", AGENT, None)], "neither has an issue yet");
    let first = held.map_err(|_panic| "the first report panicked")??;
    assert!(text(&first).contains("filed acme/app #9"), "{}", text(&first));
    Ok(())
}

#[test]
fn without_a_daemon_a_snag_fails_and_opens_no_database() -> TestResult {
    // Setup
    let root = temp_socket_dir("snag-no-daemon");
    add_checkout(&root.join("app"), "app", "http://127.0.0.1:9")?;

    // Execute
    let output = servitor(&root, &root.join("app"), Path::new("/nowhere/board.sock"), &snag(&[]))?;

    // Assert
    let said = text(&output);
    assert!(!output.status.success(), "{said}");
    assert!(
        said.contains("no daemon answers at /nowhere/board.sock") && said.contains("nothing was recorded"),
        "{said}"
    );
    drop(fs::remove_dir_all(&root));
    Ok(())
}

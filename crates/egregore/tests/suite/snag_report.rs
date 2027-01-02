//! Runs `egregore snag` as a subprocess to check where each project's snags are filed.

use crate::isolated;
use crate::support::{self, stderr, stdout};

use std::env;
use std::fs;
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;

use egregore_contracts::xdg::MANIFEST_DEFAULTS_ENV;
use egregore_factory_ledger::{SqliteLedger, SqliteStageStore};
use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::daemon::Stage;
use egregore_factory_rules::ports::{IssueId, LedgerStore, RepoId, SnagInput, SnagKind, StageStore};
use egregore_factory_workflows::snags::snag_fingerprint;
use egregore_test_support::http::{MockHttpServer, MockResponse};

const SOURCE_REPO: &str = "acme/widgets";
const SUMMARY: &str = "node is missing from PATH in daemon-launched shells";
const CREDENTIAL_VARS: [&str; 7] = [
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GITLAB_TOKEN",
    "GL_TOKEN",
    "LINEAR_API_KEY",
    "LINEAR_CLIENT_ID",
    "LINEAR_CLIENT_SECRET",
];

/// Holds a git checkout unique to one test and removes it on drop, even when the test fails.
struct ScratchProject {
    path: PathBuf,
}

impl ScratchProject {
    fn new(name: &str, manifest: Option<&str>) -> io::Result<Self> {
        let path = env::temp_dir().join(format!("egregore-cli-{name}-{}", std::process::id()));
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        fs::create_dir_all(path.join("src"))?;
        let project = Self { path };
        project.git(&["init", "--quiet"])?;
        project.git(&["remote", "add", "origin", "https://github.com/acme/widgets.git"])?;
        if let Some(manifest) = manifest {
            fs::create_dir_all(project.path.join(".agents"))?;
            fs::write(project.path.join(".agents/egregore.toml"), manifest)?;
        }
        Ok(project)
    }

    fn git(&self, args: &[&str]) -> io::Result<String> {
        support::git(&self.path, args)
    }

    fn ledger(&self) -> PathBuf {
        self.path.join("egregore.db")
    }

    /// Runs `egregore snag` from `project` with only the credentials in `credentials` set and no `gh` login.
    fn report(&self, project: &Path, extra: &[&str], credentials: &[(&str, &str)]) -> io::Result<Output> {
        self.snag_command()?
            .arg("--repo-path")
            .arg(project)
            .args(extra)
            .arg(SUMMARY)
            .envs(credentials.iter().copied())
            .output()
    }

    /// Runs `egregore snag` in this project without `--repo-path`, with a GitLab token.
    fn report_from_inside(&self, extra: &[&str]) -> io::Result<Output> {
        self.snag_command()?.args(extra).arg(SUMMARY).current_dir(&self.path).env("GITLAB_TOKEN", "token").output()
    }

    /// Returns `egregore snag` on this project's ledger, without a credential or a `gh` login.
    fn snag_command(&self) -> io::Result<Command> {
        let path = support::gh_on_path(&self.path.join("fake-bin"), "exit 1")?;
        let mut command = isolated::egregore(&self.path);
        command.args(["snag", "--kind", "repair", "--ledger"]).arg(self.ledger()).env("PATH", path);
        for var in CREDENTIAL_VARS {
            command.env_remove(var);
        }
        Ok(command)
    }
}

impl Drop for ScratchProject {
    fn drop(&mut self) {
        let _cleanup: io::Result<()> = fs::remove_dir_all(&self.path);
    }
}

/// Answers one HTTP request on a local port with each of its bodies in turn and returns what those requests said.
struct ScriptedServer {
    base_url: String,
    handle: thread::JoinHandle<io::Result<String>>,
}

impl ScriptedServer {
    fn start(bodies: &'static [&'static str]) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let base_url = format!("http://{}", listener.local_addr()?);
        let handle = thread::spawn(move || {
            let mut requests = String::new();
            for body in bodies {
                let (stream, _peer) = listener.accept()?;
                requests.push_str(&read_request(&stream)?);
                let mut writer = stream;
                write!(
                    writer,
                    "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )?;
            }
            Ok(requests)
        });
        Ok(Self { base_url, handle })
    }

    /// Returns the requests the server saw, or an empty string when nothing called it.
    fn requests(self) -> String {
        // Connect once more so a server nobody called stops waiting.
        let _wake: io::Result<TcpStream> = TcpStream::connect(self.base_url.trim_start_matches("http://"));
        self.handle.join().ok().and_then(Result::ok).unwrap_or_default()
    }
}

fn read_request(stream: &TcpStream) -> io::Result<String> {
    let mut reader = BufReader::new(stream);
    let mut request = String::new();
    let mut content_length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            content_length = value.trim().parse().unwrap_or(0);
        }
        request.push_str(&line);
        if line.trim().is_empty() {
            break;
        }
    }
    let mut body = vec![0; content_length];
    reader.read_exact(&mut body)?;
    request.push_str(&String::from_utf8_lossy(&body));
    Ok(request)
}

#[test]
fn report_outside_a_managed_project_files_nothing_even_with_a_token() {
    let project = ScratchProject::new("snag-unmanaged", None).expect("project");

    let output = project.report(&project.path, &[], &[("GH_TOKEN", "token")]).expect("run egregore");

    assert!(output.status.success(), "the snag is still recorded: {output:?}");
    let stdout = stdout(&output);
    assert!(stdout.contains("has no .agents/egregore.toml, so the snag stays in the local ledger"), "{stdout}");
    assert!(!stdout.contains(" and filed "), "{stdout}");
}

#[test]
fn report_from_a_ledger_project_files_nothing() {
    let project = ScratchProject::new("snag-ledger", Some("[snags]\ntarget = \"ledger\"\n")).expect("project");

    let output = project.report(&project.path, &[], &[("GH_TOKEN", "token")]).expect("run egregore");

    assert!(output.status.success(), "{output:?}");
    let stdout = stdout(&output);
    assert!(stdout.contains("files no snags as issues"), "{stdout}");
    assert!(!stdout.contains(" and filed "), "{stdout}");
}

#[test]
fn report_files_on_the_projects_own_gitlab_tracker() {
    // Setup
    let gitlab = ScriptedServer::start(&[r#"{"iid": 5}"#]).expect("gitlab");
    let manifest = format!(
        "[forge]\nkind = \"gitlab\"\nhost = \"{}\"\n\n[tracker]\nkind = \"gitlab\"\n\n[snags]\nfile_issues = true\n",
        gitlab.base_url
    );
    let project = ScratchProject::new("snag-gitlab", Some(&manifest)).expect("project");
    project.git(&["remote", "set-url", "origin", "git@gitlab.example.com:platform/billing.git"]).expect("origin");

    // Execute
    let output = project
        .report(&project.path.join("src"), &[], &[("GITLAB_TOKEN", "token"), ("GH_TOKEN", "token")])
        .expect("run egregore");

    // Assert
    assert!(output.status.success(), "{output:?}");
    assert!(stdout(&output).contains("filed platform/billing #5"), "{}", stdout(&output));
    let request = gitlab.requests();
    assert!(request.starts_with("POST /api/v4/projects/platform%2Fbilling/issues "), "{request}");
    assert!(request.contains("[self-repair] node is missing from PATH"), "{request}");
    assert!(request.contains("snag:repair"), "{request}");
    assert!(!request.contains("egregore:"), "no stage label queues the issue: {request}");
    let recorded = SqliteLedger::open(&project.ledger()).expect("ledger").list_recent_snags(1).expect("snags");
    assert_eq!(
        recorded.first().map(|snag| (snag.repo.as_str(), snag.github_issue_number)),
        Some(("platform/billing", Some(5)))
    );
}

#[test]
fn report_files_the_projects_snag_template_and_warns_about_the_placeholder_it_leaves() {
    // Setup
    let gitlab = ScriptedServer::start(&[r#"{"iid": 5}"#]).expect("gitlab");
    let manifest = format!(
        "[forge]\nkind = \"gitlab\"\nhost = \"{}\"\n\n[tracker]\nkind = \"gitlab\"\n\n[snags]\nfile_issues = true\n",
        gitlab.base_url
    );
    let project = ScratchProject::new("snag-template", Some(&manifest)).expect("project");
    let template = project.path.join(".agents/templates/snag.md");
    fs::create_dir_all(template.parent().expect("parent")).expect("templates");
    fs::write(&template, "Seen: {{summary}}. Cause: {{hypothesis}}. Owner: {{nobody}}\n").expect("template");

    // Execute
    let output = project
        .report(&project.path, &["--hypothesis", "{{quoted}} is unset"], &[("GITLAB_TOKEN", "token")])
        .expect("run egregore");

    // Assert
    let stdout = stdout(&output);
    assert!(output.status.success(), "{output:?}");
    assert!(stdout.contains("filed acme/widgets #5"), "{stdout}");
    let warning = stdout.lines().find(|line| line.starts_with("Warning: ")).expect("warning");
    assert!(warning.contains("`{{nobody}}`") && warning.contains(".agents/templates/snag.md"), "{warning}");
    assert!(!warning.contains("quoted"), "{warning}");
    let request = gitlab.requests();
    assert!(request.contains(&format!("Seen: {SUMMARY}.")) && request.contains("Owner: {{nobody}}"), "{request}");
}

#[test]
fn a_snag_template_that_cannot_be_read_keeps_the_snag_in_the_ledger_and_names_the_file() {
    // Setup
    let project =
        ScratchProject::new("snag-dangling", Some("[tracker]\nkind = \"github\"\n[snags]\nfile_issues = true\n"))
            .expect("project");
    let template = project.path.join(".agents/templates/snag.md");
    fs::create_dir_all(template.parent().expect("parent")).expect("templates");
    std::os::unix::fs::symlink("/nonexistent/snag.md", &template).expect("link");

    // Execute
    let output = project.report(&project.path, &[], &[("GH_TOKEN", "token")]).expect("run egregore");

    // Assert
    let stdout = stdout(&output);
    assert!(output.status.success(), "{output:?}");
    assert!(stdout.contains("No issue filed on acme/widgets") && stdout.contains("templates/snag.md"), "{stdout}");
    let recorded = SqliteLedger::open(&project.ledger()).expect("ledger").list_recent_snags(1).expect("snags");
    assert_eq!(recorded.len(), 1);
}

#[test]
fn report_on_a_forgejo_project_keeps_the_issues_stage_in_the_named_ledger() {
    // Setup
    let forgejo = ScriptedServer::start(&[
        r#"[{"id":1,"name":"snag:repair"},{"id":2,"name":"p1"}]"#,
        r#"{"id":3,"name":"Bug"}"#,
        r#"{"number":8}"#,
    ])
    .expect("forgejo");
    let manifest = format!(
        "[forge]\nkind = \"forgejo\"\nhost = \"{}\"\n\n[tracker]\nkind = \"forgejo\"\n\n[snags]\nfile_issues = true\n",
        forgejo.base_url
    );
    let project = ScratchProject::new("snag-forgejo", Some(&manifest)).expect("project");

    // Execute
    let output = project.report(&project.path, &[], &[("FORGEJO_TOKEN", "token")]).expect("run egregore");

    // Assert
    assert!(output.status.success(), "{output:?}");
    assert!(stdout(&output).contains("filed acme/widgets #8"), "{}", stdout(&output));
    let repo = RepoId::parse(SOURCE_REPO).expect("repo");
    let stages = SqliteStageStore::open(&project.ledger()).expect("store").stages(&repo, TrackerKind::Forgejo);
    assert_eq!(stages.expect("stages").get(&IssueId::Forgejo(8)), Some(&Stage::UnderSpecified));
}

#[test]
fn report_from_a_checkout_without_an_origin_names_the_project_by_its_directory() {
    let project = ScratchProject::new("snag-no-origin", Some("[snags]\nfile_issues = true\n")).expect("project");
    project.git(&["remote", "remove", "origin"]).expect("remove origin");

    let output = project.report(&project.path, &[], &[("GH_TOKEN", "token")]).expect("run egregore");

    assert!(output.status.success(), "the snag is still recorded: {output:?}");
    let stdout = stdout(&output);
    assert!(stdout.contains("No issue filed on the project's tracker: the checkout has no origin remote"), "{stdout}");
    let recorded = SqliteLedger::open(&project.ledger()).expect("ledger").list_recent_snags(1).expect("snags");
    let directory = format!("egregore-cli-snag-no-origin-{}", std::process::id());
    assert_eq!(recorded.first().map(|snag| snag.repo.clone()), Some(directory));
}

#[test]
fn report_on_a_linear_project_without_credentials_names_the_team() {
    let manifest =
        "[forge]\nkind = \"gitlab\"\n\n[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n[snags]\nfile_issues = true\n";
    let project = ScratchProject::new("snag-linear", Some(manifest)).expect("project");

    let output = project.report(&project.path, &[], &[("GH_TOKEN", "token")]).expect("run egregore");

    assert!(output.status.success(), "the snag is still recorded: {output:?}");
    let stdout = stdout(&output);
    assert!(stdout.contains("No issue filed on Linear team OPS: "), "{stdout}");
    assert!(stdout.contains("LINEAR_API_KEY"), "{stdout}");
}

#[test]
fn report_to_a_linear_project_without_credentials_names_the_project() {
    let manifest = "[snags]\nfile_issues = true\ntarget = \"linear\"\nteam_key = \"OPS\"\nproject = \"Tech Debt\"\n";
    let project = ScratchProject::new("snag-linear-project", Some(manifest)).expect("project");

    let output = project.report(&project.path, &[], &[("GH_TOKEN", "token")]).expect("run egregore");

    assert!(output.status.success(), "the snag is still recorded: {output:?}");
    let stdout = stdout(&output);
    assert!(stdout.contains("No issue filed on Linear project \"Tech Debt\" in team OPS: "), "{stdout}");
}

#[test]
fn report_to_a_github_target_without_a_token_says_no_issue_was_filed() {
    let manifest = "[snags]\nfile_issues = true\ntarget = \"github\"\nrepo = \"acme/factory\"\n";
    let project = ScratchProject::new("snag-no-token", Some(manifest)).expect("project");

    let output = project.report(&project.path, &[], &[]).expect("run egregore");

    assert!(output.status.success(), "the snag is still recorded: {output:?}");
    let stdout = stdout(&output);
    assert!(stdout.contains("Recorded snag"), "{stdout}");
    assert!(stdout.contains("No issue filed on acme/factory: "), "{stdout}");
    assert!(stdout.contains("no GitHub token: set GH_TOKEN or GITHUB_TOKEN"), "{stdout}");
}

#[test]
fn report_with_no_issue_flag_stays_quiet_about_the_target() {
    let manifest = "[snags]\nfile_issues = true\ntarget = \"github\"\nrepo = \"acme/factory\"\n";
    let project = ScratchProject::new("snag-no-issue", Some(manifest)).expect("project");

    let output = project.report(&project.path, &["--no-issue"], &[]).expect("run egregore");

    assert!(output.status.success(), "{output:?}");
    let stdout = stdout(&output);
    assert!(stdout.contains("Recorded snag"), "{stdout}");
    assert!(!stdout.contains("No issue filed"), "--no-issue asked for no issue: {stdout}");
}

#[test]
fn report_of_an_already_filed_snag_stays_quiet_about_the_target() {
    let manifest = "[snags]\nfile_issues = true\ntarget = \"github\"\nrepo = \"acme/factory\"\n";
    let project = ScratchProject::new("snag-already-filed", Some(manifest)).expect("project");
    let ledger = SqliteLedger::open(&project.ledger()).expect("ledger");
    let fingerprint = snag_fingerprint(SnagKind::Repair, SOURCE_REPO, SUMMARY);
    let input = SnagInput {
        kind: SnagKind::Repair,
        repo: SOURCE_REPO.to_owned(),
        model: "unknown".to_owned(),
        summary: SUMMARY.to_owned(),
        hypothesis: None,
        reporter: None,
    };
    ledger.upsert_snag(&fingerprint, &input).expect("first report");
    ledger.link_snag_issue(&fingerprint, 17).expect("link issue");
    drop(ledger);

    let output = project.report(&project.path, &["--repo", SOURCE_REPO], &[]).expect("run egregore");

    assert!(output.status.success(), "{output:?}");
    let stdout = stdout(&output);
    assert!(stdout.contains("occurrences: 2"), "{stdout}");
    assert!(!stdout.contains("No issue filed"), "the snag already has an issue: {stdout}");
}

#[test]
fn report_with_an_invalid_snags_repo_fails_before_recording() {
    let manifest = "[snags]\nfile_issues = true\ntarget = \"github\"\nrepo = \"not-a-repo\"\n";
    let project = ScratchProject::new("snag-bad-target", Some(manifest)).expect("project");

    let output = project.report(&project.path, &[], &[]).expect("run egregore");

    assert!(!output.status.success(), "an invalid snags.repo is an error: {output:?}");
    assert!(!project.ledger().exists(), "nothing was recorded");
}

#[test]
fn report_help_asks_for_observations_and_labels_the_hypothesis_as_inference() {
    // Execute
    let output = isolated::egregore(Path::new(env!("CARGO_TARGET_TMPDIR")))
        .args(["snag", "--help"])
        .output()
        .expect("run egregore");

    // Assert
    assert!(output.status.success(), "{output:?}");
    let help = stdout(&output);
    assert!(help.contains("What you observed"), "{help}");
    assert!(help.contains("unverified inference"), "{help}");
}

#[test]
fn report_follows_the_machine_configs_default_snag_target() {
    // Setup
    let project = ScratchProject::new("snag-default", Some("")).expect("project");
    let machine = project.path.join(".config/egregore");
    fs::create_dir_all(&machine).expect("config directory");
    fs::write(machine.join("config.toml"), "[defaults.snags]\nfile_issues = true\ntarget = \"ledger\"\n")
        .expect("machine config");

    // Execute
    let output = project.report(&project.path, &[], &[("GH_TOKEN", "token")]).expect("run egregore");

    // Assert
    assert!(output.status.success(), "{output:?}");
    let stdout = stdout(&output);
    assert!(stdout.contains("files no snags as issues"), "{stdout}");
}

#[test]
fn report_in_a_sandbox_follows_the_defaults_the_daemon_handed_over() {
    // Setup
    let project = ScratchProject::new("snag-handed-over", Some("")).expect("project");
    let handed_over = project.path.join("manifest_defaults.toml");
    fs::write(&handed_over, "[defaults.snags]\nfile_issues = true\ntarget = \"ledger\"\n")
        .expect("handed-over defaults");
    let handed_over = handed_over.display().to_string();

    // Execute
    let output = project
        .report(&project.path, &[], &[("GH_TOKEN", "token"), (MANIFEST_DEFAULTS_ENV, &handed_over)])
        .expect("run egregore");

    // Assert
    assert!(output.status.success(), "{output:?}");
    let stdout = stdout(&output);
    assert!(stdout.contains("files no snags as issues"), "{stdout}");
}

/// Two projects that one machine config lists. Snags are reported from `current` and are about `named`.
struct TwoProjects {
    current: ScratchProject,
    named: ScratchProject,
}

impl TwoProjects {
    fn new(label: &str, current: &str, named: &str) -> io::Result<Self> {
        let current = ScratchProject::new(&format!("{label}-current"), Some(current))?;
        let named = ScratchProject::new(&format!("{label}-named"), Some(named))?;
        named.git(&["remote", "set-url", "origin", "https://github.com/acme/moved.git"])?;
        let machine = current.path.join(".config/egregore");
        fs::create_dir_all(&machine)?;
        let listed = [(SOURCE_REPO, &current), ("acme/tool", &named)]
            .map(|(name, project)| format!("[projects.\"{name}\"]\npath = {:?}\n", project.path));
        fs::write(machine.join("config.toml"), listed.concat())?;
        Ok(Self { current, named })
    }

    fn report(&self, extra: &[&str]) -> io::Result<Output> {
        self.current.report_from_inside(extra)
    }
}

fn gitlab_manifest(host: &str) -> String {
    format!(
        "[forge]\nkind = \"gitlab\"\nhost = \"{host}\"\n\n[tracker]\nkind = \"gitlab\"\n\n[snags]\nfile_issues = true\n"
    )
}

const TO_THE_LEDGER: &str = "[snags]\ntarget = \"ledger\"\n";

#[test]
fn a_snag_about_a_named_project_is_filed_there_with_its_template() {
    // Setup
    let gitlab = MockHttpServer::with_responses([MockResponse::json(201, r#"{"iid": 5}"#)]).expect("gitlab");
    let projects =
        TwoProjects::new("snag-to-named", TO_THE_LEDGER, &gitlab_manifest(&gitlab.base_url())).expect("projects");
    for (project, text) in [(&projects.current, "current {{summary}}"), (&projects.named, "named {{summary}}")] {
        let templates = project.path.join(".agents/templates");
        fs::create_dir_all(&templates).expect("templates");
        fs::write(templates.join("snag.md"), text).expect("template");
    }

    // Execute
    let output = projects.report(&["--project", "Acme/Tool"]).expect("run egregore");

    // Assert
    assert!(output.status.success(), "{output:?}");
    assert!(stdout(&output).contains("filed acme/tool #5"), "{}", stdout(&output));
    let requests = gitlab.requests();
    let paths: Vec<&str> = requests.iter().map(|request| request.path.as_str()).collect();
    assert_eq!(paths, ["/api/v4/projects/acme%2Ftool/issues"]);
    assert!(requests[0].body.contains(&format!("named {SUMMARY}")), "{requests:?}");
    let recorded = SqliteLedger::open(&projects.current.ledger()).expect("ledger").list_recent_snags(5).expect("snags");
    assert_eq!(recorded.len(), 1);
    assert_eq!((recorded[0].repo.as_str(), recorded[0].reporter.as_deref()), ("acme/tool", None));
}

#[test]
fn a_snag_about_a_named_project_that_keeps_its_snags_is_not_filed_on_the_current_ones_tracker() {
    // Setup
    let gitlab = MockHttpServer::with_responses([MockResponse::json(201, r#"{"iid": 5}"#)]).expect("gitlab");
    let projects =
        TwoProjects::new("snag-kept", &gitlab_manifest(&gitlab.base_url()), TO_THE_LEDGER).expect("projects");

    // Execute
    let output = projects.report(&["--project", "acme/tool"]).expect("run egregore");

    // Assert
    assert!(output.status.success(), "{output:?}");
    let stdout = stdout(&output);
    assert!(stdout.contains("no snags as issues for the checkout of acme/tool"), "{stdout}");
    assert_eq!(gitlab.requests(), [], "nothing was filed");
}

#[test]
fn a_named_projects_manifest_decides_even_in_a_hook_of_another_repository() {
    // Setup
    let gitlab = MockHttpServer::with_responses([MockResponse::json(201, r#"{"iid": 5}"#)]).expect("gitlab");
    let projects =
        TwoProjects::new("snag-hook", &gitlab_manifest(&gitlab.base_url()), TO_THE_LEDGER).expect("projects");
    let current = &projects.current;

    // Execute
    let output = current
        .snag_command()
        .expect("command")
        .args(["--project", "acme/tool", SUMMARY])
        .current_dir(&current.path)
        .env("GITLAB_TOKEN", "token")
        .env("GIT_DIR", current.path.join(".git"))
        .output()
        .expect("run egregore");

    // Assert
    assert!(output.status.success(), "{output:?}");
    assert!(stdout(&output).contains("no snags as issues for the checkout of acme/tool"), "{output:?}");
    assert_eq!(gitlab.requests(), [], "nothing was filed");
}

#[test]
fn an_unknown_project_fails_lists_the_known_ones_and_records_nothing() {
    // Setup
    let projects = TwoProjects::new("snag-unknown", TO_THE_LEDGER, TO_THE_LEDGER).expect("projects");

    // Execute
    let outputs = [&["--project", "tool"][..], &["--project", "tool", "--no-issue"]].map(|args| projects.report(args));

    // Assert
    for output in outputs {
        let output = output.expect("run egregore");
        assert!(!output.status.success(), "{output:?}");
        let said = stderr(&output);
        assert!(said.contains("unknown project `tool`; known projects: acme/widgets, acme/tool"), "{said}");
    }
    assert!(!projects.current.ledger().exists(), "nothing was recorded");
}

#[test]
fn a_named_project_without_a_machine_config_fails_and_names_the_file() {
    // Setup
    let project = ScratchProject::new("snag-no-config", Some(TO_THE_LEDGER)).expect("project");

    // Execute
    let output = project.report_from_inside(&["--project", "acme/tool"]).expect("run egregore");

    // Assert
    assert!(!output.status.success(), "{output:?}");
    assert!(stderr(&output).contains(".config/egregore/config.toml"), "{}", stderr(&output));
    assert!(!project.ledger().exists(), "nothing was recorded");
}

#[test]
fn a_named_project_is_refused_beside_another_way_to_name_one() {
    // Setup
    let projects = TwoProjects::new("snag-conflict", TO_THE_LEDGER, TO_THE_LEDGER).expect("projects");

    // Execute
    let outputs = [["--repo", "acme/app"], ["--repo-path", "."]]
        .map(|other| projects.report(&[&["--project", "acme/tool"][..], &other].concat()));

    // Assert
    for output in outputs {
        let output = output.expect("run egregore");
        assert!(!output.status.success() && stderr(&output).contains("cannot be used with"), "{output:?}");
    }
    assert!(!projects.current.ledger().exists(), "nothing was recorded");
}

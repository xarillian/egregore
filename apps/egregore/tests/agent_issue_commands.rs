//! `egregore spec submit` and `egregore issue resolve` run as a sandboxed servitor runs them: with an empty home and
//! only its board socket. A real daemon records each result in its own database.

mod isolated;

use std::error::Error;
use std::fs;
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use egregore_contracts::divining_capnp as dc;
use egregore_divining_domain::{AttachmentId, NewSpec, NewVerdict, SpecRecord, VerdictKind};
use egregore_divining_server::{rpc_save_spec, rpc_submit_verdict};
use egregore_divining_store::DiviningStore;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::daemon::effect::{EffectKey, EffectKind, issue_subject};
use egregore_factory_rules::ports::{IssueId, LedgerStore as _, RepoId, Resolution};
use egregore_ipc::rpc::connect_uds;
use egregore_test_support::{temp_socket_dir, write_executable};
use tokio::task::LocalSet;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const AGENT: &str = "ldthmrgp";
const BRANCH: &str = "egregore/issue-7";

/// A request the tracker got: its method, path, and body.
type Requests = Arc<Mutex<Vec<(String, String, String)>>>;

/// Serves GitLab issue 7, with no notes or links, and accepts every write. Returns its base URL.
fn serve_gitlab(requests: Requests) -> io::Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let base_url = format!("http://{}", listener.local_addr()?);
    thread::spawn(move || {
        for stream in listener.incoming().filter_map(Result::ok) {
            drop(answer(stream, &requests));
        }
    });
    Ok(base_url)
}

fn answer(mut stream: TcpStream, requests: &Requests) -> TestResult {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut words = line.split_whitespace().map(str::to_owned);
    let (method, path) = (words.next().ok_or("no method")?, words.next().ok_or("no path")?);
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header == "\r\n" {
            break;
        }
        if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse()?;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let reply = match method.as_str() {
        "GET" if path.ends_with("/issues/7") => {
            r##"{"iid":7,"title":"Add a flag","description":"","labels":[],"issue_type":"issue","created_at":"2026-01-01T00:00:00Z"}"##
        }
        "GET" => "[]",
        _ => "{}",
    };
    requests.lock().map_err(|err| err.to_string())?.push((method, path, String::from_utf8(body)?));
    write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len())?;
    Ok(())
}

fn git(dir: &Path, args: &[&str]) -> TestResult<String> {
    let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
    let output = Command::new("git").args(identity).args(args).current_dir(dir).output()?;
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// A running daemon that launched servitor [`AGENT`] for acme/app #7, and that servitor's side of the sandbox. Drop
/// kills the daemon and removes everything.
struct Factory {
    root: PathBuf,
    daemon: Child,
    requests: Requests,
}

impl Factory {
    fn start(label: &str) -> TestResult<Self> {
        let root = temp_socket_dir(label);
        fs::create_dir_all(root.join("sandbox"))?;
        let requests = Requests::default();
        let host = serve_gitlab(Arc::clone(&requests))?;
        for name in ["app", "other"] {
            add_checkout(&root.join(name), name, &host)?;
        }
        git(&root.join("app"), &["worktree", "add", "--quiet", "-b", BRANCH, "../wt"])?;
        git(&root.join("wt"), &["commit", "--quiet", "--allow-empty", "-m", "ahead of origin"])?;
        write_hc(&root)?;
        fs::write(
            root.join("config.toml"),
            format!("[aeon]\n\n[projects.\"acme/app\"]\npath = {:?}\n", root.join("app")),
        )?;
        fs::write(root.join("sandbox/text.md"), "1. Add `--flag`.\n")?;
        record(&root, EffectKind::Claim)?;
        let daemon = outside(&root)
            .args(["daemon", "run", "--paused", "--config"])
            .arg(root.join("config.toml"))
            .arg("--ledger")
            .arg(root.join("daemon.db"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(root.join("daemon.err"))?)
            .spawn()?;
        let factory = Self { root, daemon, requests };
        let until = Instant::now() + Duration::from_secs(30);
        while !factory.socket().exists() {
            let said = fs::read_to_string(factory.root.join("daemon.err"))?;
            assert!(Instant::now() < until, "the daemon served no agent socket: {said}");
            thread::sleep(Duration::from_millis(25));
        }
        Ok(factory)
    }

    fn socket(&self) -> PathBuf {
        self.root.join(format!(".run/egregore/agents/{AGENT}.sock"))
    }

    fn db(&self) -> PathBuf {
        self.root.join("daemon.db")
    }

    /// Runs egregore as the servitor does, from checkout `dir`, and checks that it opened no database of its own.
    fn servitor(&self, dir: &str, args: &[&str]) -> TestResult<Output> {
        servitor(&self.root, &self.root.join(dir), &self.socket(), args)
    }

    /// Runs egregore as the operator does, outside the sandbox.
    fn operator(&self, args: &[&str]) -> TestResult<Output> {
        let mut command = outside(&self.root);
        command.args(args).arg("--ledger").arg(self.db()).current_dir(self.root.join("app"));
        Ok(command.output()?)
    }

    /// Returns the tracker writes so far.
    fn writes(&self) -> TestResult<Vec<(String, String, String)>> {
        let requests = self.requests.lock().map_err(|err| err.to_string())?;
        Ok(requests.iter().filter(|(method, ..)| method != "GET").cloned().collect())
    }

    fn request_count(&self) -> TestResult<usize> {
        Ok(self.requests.lock().map_err(|err| err.to_string())?.len())
    }

    fn latest_spec(&self, issue: &str) -> TestResult<Option<SpecRecord>> {
        Ok(DiviningStore::open(&self.db())?.latest_spec("acme/app", issue, None)?)
    }

    fn resolution(&self) -> TestResult<Option<Resolution>> {
        let repo = RepoId::parse("acme/app")?;
        Ok(SqliteLedger::open(&self.db())?.resolution_on_branch(&repo, BRANCH, TrackerKind::GitLab)?)
    }
}

impl Drop for Factory {
    fn drop(&mut self) {
        drop(self.daemon.kill());
        drop(self.daemon.wait());
        drop(fs::remove_dir_all(&self.root));
    }
}

/// Creates the checkout of `acme/<name>`, whose GitLab is at `host`, with `origin/main` at its first commit.
fn add_checkout(path: &Path, name: &str, host: &str) -> TestResult {
    fs::create_dir_all(path.join(".agents"))?;
    fs::write(
        path.join(".agents/egregore.toml"),
        format!(
            "default_branch = \"main\"\n[forge]\nkind = \"gitlab\"\nhost = \"{host}\"\n[tracker]\nkind = \
             \"gitlab\"\n[pickup]\nunfiltered = true\n[spec]\nenabled = true\n"
        ),
    )?;
    git(path, &["init", "--quiet", "-b", "main"])?;
    git(path, &["remote", "add", "origin", &format!("https://gitlab.com/acme/{name}.git")])?;
    git(path, &["commit", "--quiet", "--allow-empty", "-m", "init"])?;
    git(path, &["update-ref", "refs/remotes/origin/main", "HEAD"])?;
    Ok(())
}

/// Writes a fake `hc` that lists the servitor's terminal with the labels the daemon launched it with.
fn write_hc(root: &Path) -> io::Result<()> {
    let labels = serde_json::json!({
        "egregore.harness": "claude",
        "egregore.repo": "acme/app",
        "egregore.stage": "spec",
        "egregore.issue": "#7",
        "egregore.worktree": root.join("wt"),
    });
    let listing =
        serde_json::json!({ "terminals": [{ "address": "t1", "name": AGENT, "cwd": "/", "status": "working" }] });
    let detail = serde_json::json!({ "address": "t1", "parent": null, "labels": labels });
    let script =
        format!("#!/bin/sh\ncase \"$1\" in\nls) echo '{listing}';;\nget) echo '{detail}';;\n*) exit 1;;\nesac\n");
    write_executable(&root.join("bin/hc"), &script)
}

/// Records `kind` for issue 7's first claim episode in the daemon's database.
fn record(root: &Path, kind: EffectKind) -> TestResult {
    let subject = issue_subject(&RepoId::parse("acme/app")?, &IssueId::GitLab(7));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
    let key = EffectKey { kind, subject, event: "episode 0".to_owned() };
    SqliteLedger::open(&root.join("daemon.db"))?.record_effect(&key, now)?;
    Ok(())
}

/// Returns a command with the daemon's home, tracker token, and fake `hc`.
fn outside(root: &Path) -> Command {
    let mut command = isolated::egregore(root);
    command
        .env("PATH", format!("{}:/usr/bin:/bin", root.join("bin").display()))
        .env("GITLAB_TOKEN", "token")
        .current_dir(root);
    command
}

/// Runs egregore with an empty home, no tracker token, and the board socket at `socket`.
fn servitor(root: &Path, dir: &Path, socket: &Path, args: &[&str]) -> TestResult<Output> {
    let home = root.join("sandbox/home");
    fs::create_dir_all(&home)?;
    let output = isolated::egregore(&home)
        .args(args)
        .current_dir(dir)
        .env_remove("GITLAB_TOKEN")
        .env("EGREGORE_BOARD_SOCKET", socket)
        .output()?;
    assert_eq!(fs::read_dir(&home)?.count(), 0, "`egregore {args:?}` wrote to the servitor's home");
    Ok(output)
}

fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

const SUBMIT: [&str; 5] = ["spec", "submit", "7", "--file", "../sandbox/text.md"];
const RESOLVE: [&str; 5] = ["issue", "resolve", "7", "--file", "../sandbox/text.md"];

#[test]
fn a_submitted_spec_reaches_the_daemons_database_and_the_pending_list() -> TestResult {
    // Setup
    let factory = Factory::start("submit")?;
    record(&factory.root, EffectKind::SpecReviewRequest)?;
    let origin_main = git(&factory.root.join("app"), &["rev-parse", "origin/main"])?;

    // Execute
    let submitted = factory.servitor("wt", &SUBMIT)?;
    let config = factory.root.join("config.toml").display().to_string();
    let pending = factory.operator(&["spec", "pending", "--config", &config])?;

    // Assert
    assert!(submitted.status.success(), "{}", text(&submitted));
    assert_eq!(text(&submitted), "Stop here: the daemon hands #7 to an implementing agent.\n");
    let spec = factory.latest_spec("#7")?.ok_or("no spec stored")?;
    assert_eq!((spec.body.as_str(), spec.commit_sha), ("1. Add `--flag`.", origin_main));
    assert!(text(&pending).contains("acme/app #7 (episode 0)"), "{}", text(&pending));
    Ok(())
}

#[test]
fn a_blocked_spec_sends_the_issue_back_with_the_signed_reason() -> TestResult {
    // Setup
    let factory = Factory::start("block")?;

    // Execute
    let blocked = factory.servitor("wt", &["spec", "submit", "7", "--blocked", "The flag has no name."])?;

    // Assert
    assert!(blocked.status.success(), "{}", text(&blocked));
    assert_eq!(text(&blocked), "Stop here: #7 waits for the operator.\n");
    let writes = factory.writes()?;
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(writes[0].2.contains("egregore:under-specified"), "{writes:?}");
    assert!(writes[1].1.ends_with("/issues/7/notes"), "{writes:?}");
    assert!(writes[1].2.contains("The flag has no name."), "{writes:?}");
    assert!(writes[1].2.contains("<!-- egregore:agent issue-7 -->"), "{writes:?}");
    assert!(factory.latest_spec("#7")?.is_none());
    Ok(())
}

#[test]
fn a_resolved_issue_is_closed_and_recorded_with_the_worktrees_branch() -> TestResult {
    // Setup
    let factory = Factory::start("resolve")?;

    // Execute
    let resolved = factory.servitor("wt", &RESOLVE)?;

    // Assert
    assert!(resolved.status.success(), "{}", text(&resolved));
    assert_eq!(text(&resolved), "Stop here: #7 is closed as already solved.\n");
    let writes = factory.writes()?;
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(writes[0].2.contains("1. Add `--flag`."), "{writes:?}");
    assert!(writes[1].2.contains("\"close\""), "{writes:?}");
    let resolution = factory.resolution()?.ok_or("no resolution recorded")?;
    assert_eq!((resolution.issue, resolution.episode), (IssueId::GitLab(7), 0));
    Ok(())
}

#[test]
fn another_issue_and_a_chosen_ledger_are_refused_and_change_nothing() -> TestResult {
    // Setup
    let factory = Factory::start("refuse")?;
    let mut other_issue = [SUBMIT, RESOLVE];
    for args in &mut other_issue {
        args[2] = "8";
    }

    // Execute
    let other_issue = other_issue.map(|args| factory.servitor("wt", &args));
    let other_repo = [SUBMIT, RESOLVE].map(|args| factory.servitor("other", &args));
    let chosen = [SUBMIT, RESOLVE].map(|args| factory.servitor("wt", &[&args[..], &["--ledger", "own.db"]].concat()));

    // Assert
    let cases = [
        (other_issue, "launched for acme/app #7, not acme/app #8"),
        (other_repo, "launched for acme/app #7, not acme/other #7"),
        (chosen, "--ledger does not work with EGREGORE_BOARD_SOCKET set"),
    ];
    for (outputs, why) in cases {
        for output in outputs {
            let output = output?;
            assert!(!output.status.success() && text(&output).contains(why), "{}", text(&output));
        }
    }
    assert!(!factory.root.join("wt/own.db").exists());
    assert_eq!(factory.request_count()?, 0, "the tracker heard nothing");
    assert!(factory.latest_spec("#7")?.is_none() && factory.latest_spec("#8")?.is_none());
    assert!(factory.resolution()?.is_none());
    Ok(())
}

/// Tries each way to approve or replace a spec that the board socket could offer, and returns the calls it granted.
fn grants_beyond_a_servitor(socket: &Path, attachment: AttachmentId) -> TestResult<Vec<&'static str>> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    LocalSet::new().block_on(&runtime, async {
        let (service, task) = connect_uds::<dc::divining_service::Client>(socket).await?;
        let verdict = NewVerdict::by_operator(attachment, VerdictKind::Approve, 10);
        let spec = NewSpec {
            repo: "acme/app".to_owned(),
            issue: "#7".to_owned(),
            episode: 0,
            commit_sha: "abc".to_owned(),
            author_id: AGENT.to_owned(),
            body: "Replaced".to_owned(),
            created_at: 10,
        };
        let granted = [
            ("saveSpec", rpc_save_spec(&service, &spec).await.is_ok()),
            ("submitVerdict", rpc_submit_verdict(&service, &verdict).await.is_ok()),
            ("feedViewer", service.feed_viewer_request().send().promise.await.is_ok()),
        ];
        task.abort();
        Ok(granted.into_iter().filter_map(|(call, ok)| ok.then_some(call)).collect())
    })
}

#[test]
fn a_servitor_can_neither_approve_a_spec_nor_replace_an_approved_one() -> TestResult {
    // Setup
    let factory = Factory::start("approve")?;
    let submitted = factory.servitor("wt", &SUBMIT)?;
    let store = DiviningStore::open(&factory.db())?;
    let draft = store.spec_draft_attachments("acme/app", "#7", 0)?.into_iter().next().ok_or("no draft")?;

    // Execute
    let granted = grants_beyond_a_servitor(&factory.socket(), draft.id)?;
    let unreviewed = store.spec_draft_attachments("acme/app", "#7", 0)?.iter().all(|draft| draft.verdict.is_none());
    let approved = factory.operator(&["spec", "review", "7", "--approve"])?;
    fs::write(factory.root.join("sandbox/text.md"), "2. Something else.\n")?;
    let replaced = factory.servitor("wt", &SUBMIT)?;

    // Assert
    assert!(submitted.status.success(), "{}", text(&submitted));
    assert_eq!(granted, Vec::<&str>::new());
    assert!(unreviewed, "no call through the socket recorded a verdict");
    assert!(approved.status.success(), "{}", text(&approved));
    assert!(!replaced.status.success() && text(&replaced).contains("already reviewed"), "{}", text(&replaced));
    assert_eq!(factory.latest_spec("#7")?.map(|spec| spec.body).as_deref(), Some("1. Add `--flag`."));
    Ok(())
}

#[test]
fn without_a_daemon_both_commands_fail_and_open_no_database() -> TestResult {
    // Setup
    let root = temp_socket_dir("no-daemon");
    fs::create_dir_all(root.join("sandbox"))?;
    fs::write(root.join("sandbox/text.md"), "1. Add `--flag`.\n")?;
    add_checkout(&root.join("app"), "app", "http://127.0.0.1:9")?;
    let (absent, stale) = (root.join("absent.sock"), root.join("stale.sock"));
    drop(UnixListener::bind(&stale)?);

    // Execute
    let mut outputs = Vec::new();
    for socket in [&absent, &stale] {
        for args in [SUBMIT, RESOLVE] {
            outputs.push(servitor(&root, &root.join("app"), socket, &args)?);
        }
    }

    // Assert
    for output in outputs {
        let said = text(&output);
        assert!(!output.status.success(), "{said}");
        assert!(said.contains("no daemon answers at") && said.contains("EGREGORE_BOARD_SOCKET"), "{said}");
    }
    drop(fs::remove_dir_all(&root));
    Ok(())
}

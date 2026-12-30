//! A real daemon with one servitor, and the servitor's side of its sandbox: an empty home and only its board socket.

use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use egregore_divining_domain::SpecRecord;
use egregore_divining_store::DiviningStore;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::daemon::effect::{EffectKey, EffectKind, issue_subject};
use egregore_factory_rules::ports::{IssueId, LedgerStore as _, RepoId, Resolution};
use egregore_test_support::http::{MockHttpServer, MockResponse, RecordedRequest};
use egregore_test_support::{temp_socket_dir, write_executable};

use crate::isolated;

pub(crate) type TestResult<T = ()> = Result<T, Box<dyn Error>>;

pub(crate) const AGENT: &str = "ldthmrgp";
pub(crate) const BRANCH: &str = "egregore/issue-7";

/// Answers as a GitLab with issue 7, which has no notes or links. It accepts every write, and a new issue is number 9.
pub(crate) fn answer_as_gitlab(request: &RecordedRequest) -> MockResponse {
    let body = match request.method.as_str() {
        "POST" if request.path.ends_with("/issues") => r#"{"iid":9}"#,
        "GET" if request.path.ends_with("/issues/7") => {
            r##"{"iid":7,"title":"Add a flag","description":"","labels":[],"issue_type":"issue","created_at":"2026-01-01T00:00:00Z"}"##
        }
        "GET" => "[]",
        _ => "{}",
    };
    MockResponse::json(200, body)
}

pub(crate) fn git(dir: &Path, args: &[&str]) -> TestResult<String> {
    let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
    let output = Command::new("git").args(identity).args(args).current_dir(dir).output()?;
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// A running daemon that launched servitor [`AGENT`] for acme/app #7, and that servitor's side of the sandbox. Drop
/// kills the daemon and removes everything.
pub(crate) struct Factory {
    pub(crate) root: PathBuf,
    daemon: Child,
    gitlab: MockHttpServer,
}

impl Factory {
    pub(crate) fn start(label: &str) -> TestResult<Self> {
        Self::start_with(label, MockHttpServer::with_handler(answer_as_gitlab)?, |_root| String::new())
    }

    /// Starts the daemon with `gitlab` as the tracker of every checkout, and with the tables that `more_config` returns
    /// for the root directory added to its config.
    pub(crate) fn start_with(
        label: &str,
        gitlab: MockHttpServer,
        more_config: impl FnOnce(&Path) -> String,
    ) -> TestResult<Self> {
        let root = temp_socket_dir(label);
        fs::create_dir_all(root.join("sandbox"))?;
        for name in ["app", "other"] {
            add_checkout(&root.join(name), name, &gitlab.base_url())?;
        }
        git(&root.join("app"), &["worktree", "add", "--quiet", "-b", BRANCH, "../wt"])?;
        git(&root.join("wt"), &["commit", "--quiet", "--allow-empty", "-m", "ahead of origin"])?;
        write_hc(&root)?;
        fs::write(
            root.join("config.toml"),
            format!("[aeon]\n\n[projects.\"acme/app\"]\npath = {:?}\n{}", root.join("app"), more_config(&root)),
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
        let factory = Self { root, daemon, gitlab };
        let until = Instant::now() + Duration::from_secs(30);
        while !factory.socket().exists() {
            let said = fs::read_to_string(factory.root.join("daemon.err"))?;
            assert!(Instant::now() < until, "the daemon served no agent socket: {said}");
            thread::sleep(Duration::from_millis(25));
        }
        Ok(factory)
    }

    pub(crate) fn socket(&self) -> PathBuf {
        self.root.join(format!(".run/egregore/agents/{AGENT}/board.sock"))
    }

    pub(crate) fn db(&self) -> PathBuf {
        self.root.join("daemon.db")
    }

    /// Runs egregore as the servitor does, from checkout `dir`, and checks that it opened no database of its own.
    pub(crate) fn servitor(&self, dir: &str, args: &[&str]) -> TestResult<Output> {
        servitor(&self.root, &self.root.join(dir), &self.socket(), args)
    }

    /// Runs egregore as the operator does, outside the sandbox.
    pub(crate) fn operator(&self, args: &[&str]) -> TestResult<Output> {
        let mut command = outside(&self.root);
        command.args(args).arg("--ledger").arg(self.db()).current_dir(self.root.join("app"));
        Ok(command.output()?)
    }

    pub(crate) fn gitlab_url(&self) -> String {
        self.gitlab.base_url()
    }

    /// Returns the tracker writes so far.
    pub(crate) fn writes(&self) -> Vec<RecordedRequest> {
        self.gitlab.requests().into_iter().filter(|request| request.method != "GET").collect()
    }

    pub(crate) fn latest_spec(&self, issue: &str) -> TestResult<Option<SpecRecord>> {
        Ok(DiviningStore::open(&self.db())?.latest_spec("acme/app", issue, None)?)
    }

    pub(crate) fn resolution(&self) -> TestResult<Option<Resolution>> {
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
pub(crate) fn add_checkout(path: &Path, name: &str, host: &str) -> TestResult {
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
        "egregore.model": "opus",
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
pub(crate) fn outside(root: &Path) -> Command {
    let mut command = isolated::egregore(root);
    command
        .env("PATH", format!("{}:/usr/bin:/bin", root.join("bin").display()))
        .env("GITLAB_TOKEN", "token")
        .current_dir(root);
    command
}

/// Runs egregore with an empty home, no tracker token, and the board socket at `socket`.
pub(crate) fn servitor(root: &Path, dir: &Path, socket: &Path, args: &[&str]) -> TestResult<Output> {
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

pub(crate) fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

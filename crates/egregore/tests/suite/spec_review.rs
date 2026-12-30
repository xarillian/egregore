//! `egregore spec review` and `egregore issue resolve` against a GitLab tracker the test serves.

use crate::isolated;
use std::error::Error;
use std::fs;
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::thread;

use egregore_contracts::{SpecReview, SpecVerdict};
use egregore_divining_domain::NewSpec;
use egregore_divining_store::DiviningStore;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::daemon::effect::{EffectKey, EffectKind};
use egregore_factory_rules::ports::LedgerStore as _;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const ISSUE: &str = r###"{"iid": 7, "title": "Add forks", "description": "## Acceptance criteria\n- [ ] AC1: Forks work.",
    "labels": [], "issue_type": "issue", "created_at": "2026-12-22T09:00:00Z"}"###;

/// Answers every request with issue #7, or with no notes or links, and returns each request line it receives.
fn serve_gitlab() -> io::Result<(String, Receiver<String>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let host = format!("http://{}", listener.local_addr()?);
    let (seen, requests) = mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(request) = stream.and_then(|stream| answer(&stream)) else { return };
            if seen.send(request).is_err() {
                return;
            }
        }
    });
    Ok((host, requests))
}

fn answer(stream: &TcpStream) -> io::Result<String> {
    let mut reader = BufReader::new(stream);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let mut length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().map_err(io::Error::other)?;
        }
        if header.trim().is_empty() {
            break;
        }
    }
    reader.read_exact(&mut vec![0; length])?;
    let lists = request.starts_with("GET") && (request.contains("/notes") || request.contains("/links"));
    let body = if lists { "[]" } else { ISSUE };
    let mut writer = stream;
    write!(
        writer,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    Ok(request.trim().to_owned())
}

/// A checkout of acme/app whose claimed issue #7 has a submitted spec, removed on drop.
struct Project {
    root: PathBuf,
    requests: Receiver<String>,
}

impl Project {
    fn new(name: &str) -> TestResult<Self> {
        let root = std::env::temp_dir().join(format!("egregore-spec-review-{name}-{}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        fs::create_dir_all(root.join(".agents"))?;
        let (host, requests) = serve_gitlab()?;
        fs::write(
            root.join(".agents/egregore.toml"),
            format!("[forge]\nkind = \"gitlab\"\nhost = \"{host}\"\n\n[tracker]\nkind = \"gitlab\"\n"),
        )?;
        for args in [
            &["init", "--quiet", "--initial-branch=egregore/issue-7"][..],
            &["remote", "add", "origin", "https://gitlab.com/acme/app.git"],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "base",
            ],
        ] {
            assert!(Command::new("git").args(args).current_dir(&root).status()?.success(), "git {args:?}");
        }
        let project = Self { root, requests };
        project.store()?.save_spec(&NewSpec {
            repo: "acme/app".to_owned(),
            issue: "#7".to_owned(),
            episode: 0,
            commit_sha: "abc123".to_owned(),
            author_id: "ldthmrgp".to_owned(),
            body: "AC1: use forks.".to_owned(),
            created_at: 1,
        })?;
        let claim =
            EffectKey { kind: EffectKind::Claim, subject: "acme/app #7".to_owned(), event: "episode 0".to_owned() };
        SqliteLedger::open(&project.root.join("egregore.db"))?.record_effect(&claim, 1)?;
        Ok(project)
    }

    /// Sets `[spec] approval` in the manifest.
    fn approved_by(&self, approval: &str) -> TestResult {
        let manifest = self.root.join(".agents/egregore.toml");
        let text = fs::read_to_string(&manifest)?;
        Ok(fs::write(manifest, format!("{text}\n[spec]\napproval = \"{approval}\"\n"))?)
    }

    fn store(&self) -> TestResult<DiviningStore> {
        Ok(DiviningStore::open(&self.root.join("egregore.db"))?)
    }

    fn egregore(&self) -> Command {
        let mut command = isolated::egregore(&self.root);
        command.current_dir(&self.root).env("GITLAB_TOKEN", "token").env("USER", "xarillian");
        command.env_remove("EGREGORE_BOARD_SOCKET");
        command
    }

    /// Runs `command` over the project's database and returns what it prints.
    fn printed(&self, command: &mut Command) -> TestResult<String> {
        let output = command.arg("--ledger").arg(self.root.join("egregore.db")).output()?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into());
        }
        Ok(String::from_utf8(output.stdout)?)
    }

    /// Returns the latest revision's body, and who ruled on it with what verdict.
    fn ruling(&self) -> TestResult<(String, SpecVerdict, String)> {
        let store = self.store()?;
        let spec = store.latest_spec("acme/app", "#7", None)?.ok_or("no spec")?;
        let SpecReview::Ruled(ruling) = store.spec_review(&spec.id)? else { return Err("no one ruled".into()) };
        Ok((spec.body, ruling.verdict, ruling.by))
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.root));
    }
}

#[test]
fn the_operator_approves_a_spec_as_it_was_submitted() -> TestResult {
    // Setup
    let project = Project::new("approve")?;

    // Execute
    let said = project.printed(project.egregore().args(["spec", "review", "7", "--approve"]))?;

    // Assert
    assert!(said.contains("\nApproved spec for acme/app #7 (episode 0).\n"), "{said}");
    assert_eq!(project.ruling()?, ("AC1: use forks.".to_owned(), SpecVerdict::Approved, "xarillian".to_owned()));
    Ok(())
}

#[test]
fn a_reviewer_who_revises_a_spec_approves_their_own_version() -> TestResult {
    // Setup
    let project = Project::new("revise")?;
    let revised = project.root.join("revised.md");
    fs::write(&revised, "AC1: use clones.")?;

    // Execute
    let said = project.printed(project.egregore().args(["spec", "review", "7", "--revise"]).arg(&revised))?;

    // Assert
    assert!(said.contains("\nRevised spec for acme/app #7 (episode 0).\n"), "{said}");
    assert_eq!(project.ruling()?, ("AC1: use clones.".to_owned(), SpecVerdict::Approved, "xarillian".to_owned()));
    Ok(())
}

#[test]
fn a_denial_from_the_aeons_session_is_the_aeons() -> TestResult {
    // Setup
    let project = Project::new("deny")?;

    // Execute
    let said = project.printed(
        project
            .egregore()
            .args(["spec", "review", "7", "--deny", "Too broad."])
            .env("EGREGORE_BOARD_SOCKET", project.root.join("aeon.sock")),
    )?;

    // Assert
    assert!(said.ends_with("\nDenied spec for acme/app #7 (episode 0).\n"), "{said}");
    assert_eq!(project.ruling()?, ("AC1: use forks.".to_owned(), SpecVerdict::Denied, "aeon".to_owned()));
    Ok(())
}

#[test]
fn a_spec_the_aeon_approved_waits_for_the_operator_and_takes_no_second_approval_when_both_approve() -> TestResult {
    // Setup
    let project = Project::new("both")?;
    project.approved_by("both")?;
    let approve = || {
        let mut command = project.egregore();
        command.args(["spec", "review", "7", "--approve"]);
        command.env("EGREGORE_BOARD_SOCKET", project.root.join("aeon.sock"));
        project.printed(&mut command)
    };

    // Execute
    let first = approve()?;
    let second = approve();

    // Assert
    assert!(first.contains("waits for the operator on the board"), "{first}");
    assert!(second.is_err_and(|error| error.to_string().contains("already waits for the operator")));
    let store = project.store()?;
    let spec = store.latest_spec("acme/app", "#7", None)?.ok_or("no spec")?;
    assert_eq!(store.spec_review(&spec.id)?, SpecReview::WithOperator);
    Ok(())
}

#[test]
fn a_review_is_refused_naming_the_setting_when_only_the_operator_approves_specs() -> TestResult {
    // Setup
    let project = Project::new("operator")?;
    project.approved_by("operator")?;

    // Execute
    let refused = project.printed(project.egregore().args(["spec", "review", "7", "--approve"]));

    // Assert
    assert!(refused.is_err_and(|error| error.to_string().contains("`[spec] approval` is `operator`")));
    assert!(project.ruling().is_err(), "no one ruled");
    Ok(())
}

#[test]
fn resolving_an_issue_comments_on_it_and_closes_it() -> TestResult {
    // Setup
    let project = Project::new("resolve")?;
    let comment = project.root.join("solved.md");
    fs::write(&comment, "Solved by !12.")?;

    // Execute
    let said = project.printed(project.egregore().args(["issue", "resolve", "7", "--file"]).arg(&comment))?;

    // Assert
    assert!(said.ends_with("\nStop here: #7 is closed as already solved.\n"), "{said}");
    let requests: Vec<String> = project.requests.try_iter().collect();
    let sent = |start: &str| requests.iter().any(|request| request.starts_with(start));
    assert!(sent("POST /api/v4/projects/acme%2Fapp/issues/7/notes "), "{requests:?}");
    assert!(sent("PUT /api/v4/projects/acme%2Fapp/issues/7 "), "{requests:?}");
    Ok(())
}

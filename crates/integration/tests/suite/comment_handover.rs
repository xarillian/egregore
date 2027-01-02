//! The daemon hands each new comment on a pull request or issue to the agent carrying its work's fingerprint: it
//! messages an idle agent, launches one in the checkout carrying the fingerprint when none runs, skips readers, the
//! agent's own comments, and work without a fingerprint, and hands each comment over once, even after a restart.

use crate::support;
use std::fs;
use std::path::{Path, PathBuf};

use crate::support::TestResult;
use crate::support::{
    ClassifierSet, MockServer, TempRepo, create_executable_script, daemon_log_in, logged_messages, recorded,
};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::world::FINGERPRINT_LABEL;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    CodeForge, IssueId, IssueTracker, LedgerStore, ProjectMirrorState, RepoId, WorktreeManager,
};
use egregore_factory_workflows::daemon::{DaemonDeps, PassContext, ProjectHandle, ReadPolicy, run_pass};
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

/// 2026-12-04T12:00:00Z.
const NOW: u64 = 1_796_385_600;
/// 2026-12-04T11:00:00Z, the cursor a previous pass left.
const CURSOR: u64 = NOW - 3_600;
const POSTED_AT: &str = "2026-12-04T11:30:00Z";
const BRANCH: &str = "egregore/issue-30";

#[derive(Clone, Copy)]
enum Forge {
    GitHub,
    GitLab,
}

impl Forge {
    const fn issue_30(self) -> IssueId {
        match self {
            Self::GitHub => IssueId::GitHub(30),
            Self::GitLab => IssueId::GitLab(30),
        }
    }

    /// Returns the fingerprint egregore minted for issue 30 when it claimed it.
    fn fingerprint(self) -> TestResult<Fingerprint> {
        Ok(Fingerprint::mint(&RepoId::parse("acme/app")?, &self.issue_30(), "Add the flag"))
    }
}

struct Factory {
    repo: TempRepo,
    worktree: PathBuf,
    server: MockServer,
    forge: Forge,
    fingerprint: Fingerprint,
    swarm: egregore_swarm_core::InMemorySwarmState,
    mirrors: egregore_factory_workflows::daemon::InMemoryMirrorStore,
}

impl Factory {
    /// Builds a project whose issue 30 is factory work: the ledger holds its fingerprint and its `egregore/issue-30`
    /// worktree carries it. The forge answers with `server`.
    fn new(prefix: &str, forge: Forge, server: MockServer) -> TestResult<Self> {
        let repo = TempRepo::new(prefix)?;
        support::write_standard_classifiers(&repo, ClassifierSet::IssuesOnly)?;
        if matches!(forge, Forge::GitLab) {
            repo.write(
                ".agents/egregore.toml",
                "default_branch = \"main\"\n\n[forge]\nkind = \"gitlab\"\n\n[tracker]\nkind = \"gitlab\"\n\n[review]\nruns = \"ci\"\n",
            )?;
        }
        repo.write("README.md", "ok\n")?;
        repo.init_git_with_base("main")?;
        let worktree = fs::canonicalize(&repo.path)?.join(".agents/worktrees/issue-30");
        repo.git(&["worktree", "add", "--quiet", "-b", BRANCH, &worktree.display().to_string()])?;
        write_fake_hc(&repo.path)?;
        let fingerprint = forge.fingerprint()?;
        LocalWorktreeManager.write_fingerprint(&worktree, &fingerprint)?;
        let factory = Self {
            repo,
            worktree,
            server,
            forge,
            fingerprint,
            swarm: egregore_swarm_core::InMemorySwarmState::new(),
            mirrors: egregore_factory_workflows::daemon::InMemoryMirrorStore::new(),
        };
        factory.ledger()?.record_fingerprint(&RepoId::parse("acme/app")?, &forge.issue_30(), &factory.fingerprint)?;
        factory.set_agent(None)?;
        factory.rewind_cursor()?;
        Ok(factory)
    }

    /// Lists one agent terminal in the worktree carrying issue 30's fingerprint with `status`, or none.
    fn set_agent(&self, status: Option<&str>) -> TestResult {
        let labels =
            serde_json::json!({ "egregore.harness": "claude", (FINGERPRINT_LABEL): self.fingerprint.as_str() });
        let terminals: Vec<_> = status
            .into_iter()
            .map(|status| serde_json::json!({ "address": "t30", "cwd": self.worktree, "status": status, "labels": labels }))
            .collect();
        fs::write(self.repo.path.join("terminals.json"), serde_json::json!({ "terminals": terminals }).to_string())?;
        Ok(())
    }

    /// Sets the comment cursor before the test's comments, as a pass that ran an hour ago leaves it. Rewinding after a
    /// pass lists the same comments again, as a restarted daemon whose cursor another comment held back would.
    fn rewind_cursor(&self) -> TestResult {
        use egregore_factory_rules::ports::MirrorStore;
        let state = ProjectMirrorState {
            comments_cursor: Some(CURSOR),
            closed_prs_cursor: Some(CURSOR),
            observed_prs: Vec::new(),
            watched: None,
        };
        self.mirrors.save_project_mirror(&RepoId::parse("acme/app")?, &state)?;
        Ok(())
    }

    fn comments_cursor(&self) -> TestResult<Option<u64>> {
        use egregore_factory_rules::ports::MirrorStore;
        Ok(self.mirrors.load_project_mirror(&RepoId::parse("acme/app")?)?.comments_cursor)
    }

    /// Runs one daemon pass against a ledger opened afresh, as a restarted daemon would.
    fn pass(&self) -> TestResult {
        self.pass_with(ReadPolicy::Strict)
    }

    fn pass_with(&self, policy: ReadPolicy) -> TestResult {
        let config = DaemonConfig::parse(&format!(
            "[projects.\"acme/app\"]\npath = \"{}\"\n\n\
             [harnesses.claude]\ndaytime_slots = 2\nnighttime_slots = 2\n\
             default_model = \"claude-sonnet\"\ndefault_effort = \"high\"\n",
            self.repo.path.display()
        ))?;
        let repo = RepoId::parse("acme/app")?;
        let github = GitHubAdapter::with_urls(
            repo.clone(),
            &self.server.base_url,
            format!("{}/graphql", self.server.base_url),
            "tok",
        );
        let gitlab = GitLabAdapter::with_api_base(repo.clone(), format!("{}/api/v4", self.server.base_url), "glpat");
        let (tracker, forge): (&dyn IssueTracker, &dyn CodeForge) = match self.forge {
            Forge::GitHub => (&github, &github),
            Forge::GitLab => (&gitlab, &gitlab),
        };
        let projects = [ProjectHandle {
            repo,
            path: self.repo.path.clone(),
            config: ProjectConfig::load_from_repo(&self.repo.path)?,
            tracker,
            forge,
        }];
        let launcher = support::fake_hc_launcher(&self.repo.path.join("fake_hc.sh"));
        let ledger = self.ledger()?;
        let log = daemon_log_in(&self.repo.path)?;
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger: &ledger,
            runtime_state: &self.swarm,
            mirrors: &self.mirrors,
            specs: support::spec_store::empty_specs(),
            board: support::spec_store::empty_specs(),
            log: &log,
            decision_model: &|_| Ok(None),
            review: None,
            archons: None,
            machine_templates: None,
        };
        run_pass(&config, &projects, &deps, 14, NOW, &PassContext { policy, ..PassContext::default() })?;
        Ok(())
    }

    fn ledger(&self) -> TestResult<SqliteLedger> {
        Ok(SqliteLedger::open(&self.repo.path.join("egregore.db"))?)
    }

    fn sends(&self) -> TestResult<Vec<String>> {
        Ok(recorded(&self.repo.path.join("sends.log"), "end-of-send\n")?)
    }

    fn launches(&self) -> TestResult<Vec<String>> {
        Ok(recorded(&self.repo.path.join("runs.log"), "end-of-run\n")?)
    }

    fn log_messages(&self) -> TestResult<Vec<String>> {
        Ok(logged_messages(&self.repo.path)?)
    }
}

fn write_fake_hc(dir: &Path) -> std::io::Result<()> {
    let at = dir.display();
    let script = format!(
        r#"#!/usr/bin/env sh
set -eu
cmd=$1
shift
case "$cmd" in
  ls) cat '{at}/terminals.json' ;;
  get) echo '{{"address":"t31","parent":null,"status":{{"state":"working","msg":"reading comments"}},"labels":{{}}}}' ;;
  send) printf '%s\n' "$*" end-of-send >> '{at}/sends.log' ;;
  run) printf '%s\n' "$*" end-of-run >> '{at}/runs.log' ;;
esac
"#
    );
    create_executable_script(dir, "fake_hc.sh", &script)
}

/// Whether the issue branch has an open pull request yet, and whether its body carries issue 30's fingerprint.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Branch {
    WithPullRequest,
    WithUnmarkedPullRequest,
    IssueOnly,
}

/// Comments a GitHub fake serves, by the list each one belongs to.
#[derive(Clone, Default)]
struct GitHubComments {
    conversation: Vec<serde_json::Value>,
    inline: Vec<serde_json::Value>,
}

/// Serves a GitHub project where pull request 31 is open from `egregore/issue-30` with green CI, `maintainer` may
/// write, and `reader` may only read.
fn github(comments: GitHubComments, branch: Branch) -> TestResult<MockServer> {
    let body = match branch {
        Branch::WithPullRequest => Forge::GitHub.fingerprint()?.marker(),
        Branch::WithUnmarkedPullRequest | Branch::IssueOnly => "Adds the flag.".to_owned(),
    };
    Ok(MockServer::github(move |req| {
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=100") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        ("GET", p) if p.contains("/pulls?head=") => {
            let prs = if branch == Branch::IssueOnly { serde_json::json!([]) } else { serde_json::json!([{ "state": "open", "merged_at": null }]) };
            (200, prs.to_string())
        }
        ("GET", p) if p.starts_with("/repos/acme/app/issues/comments?since=") => {
            (200, serde_json::Value::from(comments.conversation.clone()).to_string())
        }
        ("GET", p) if p.starts_with("/repos/acme/app/pulls/comments?since=") => {
            (200, serde_json::Value::from(comments.inline.clone()).to_string())
        }
        ("GET", "/repos/acme/app/collaborators/maintainer/permission") => (200, r#"{"permission":"write"}"#.to_owned()),
        ("GET", "/repos/acme/app/collaborators/reader/permission") => (200, r#"{"permission":"read"}"#.to_owned()),
        ("GET", p)
            if p.contains("/pulls?state=closed")
                || p.contains("/issues?state=closed")
                || p.contains("/comments?since=")
                || p.contains("/reviews?") =>
        {
            (200, "[]".to_owned())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            let nodes = if branch == Branch::IssueOnly { Vec::new() } else { vec![open_pull_request(&body)] };
            (200, serde_json::json!({ "data": { "repository": { "pullRequests": { "pageInfo": { "hasNextPage": false }, "nodes": nodes } } } }).to_string())
        }
        ("POST", "/graphql") => (200, r#"{"data":{"search":{"pageInfo":{"hasNextPage":false},"nodes":[]}}}"#.to_owned()),
        ("GET", p) if p.contains("/commits/") && p.contains("/statuses") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    }
    })?)
}

fn open_pull_request(body: &str) -> serde_json::Value {
    serde_json::json!({
        "number": 31,
        "title": "Add the flag",
        "body": body,
        "headRefOid": "sha-31",
        "isCrossRepository": false,
        "headRefName": BRANCH,
        "baseRefName": "main",
        "labels": { "nodes": [] },
        "commits": { "nodes": [{ "commit": {
            "status": null,
            "checkSuites": { "nodes": [{
                "status": "COMPLETED",
                "conclusion": "SUCCESS",
                "createdAt": "2026-12-04T10:00:00Z",
                "updatedAt": "2026-12-04T10:05:00Z",
                "workflowRun": { "url": "https://ci.example/31", "workflow": { "name": "CI" } }
            }] }
        } }] }
    })
}

fn inline_comment(id: u64, author: &str, body: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "pull_request_url": "https://api.github.com/repos/acme/app/pulls/31",
        "html_url": format!("https://github.com/acme/app/pull/31#discussion_r{id}"),
        "body": body,
        "created_at": POSTED_AT,
        "user": { "login": author },
        "path": "src/flag.rs",
        "line": 12,
        "original_line": 12
    })
}

fn issue_comment(id: u64, author: &str, body: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "issue_url": "https://api.github.com/repos/acme/app/issues/30",
        "html_url": format!("https://github.com/acme/app/issues/30#issuecomment-{id}"),
        "body": body,
        "created_at": POSTED_AT,
        "user": { "login": author }
    })
}

#[test]
fn an_inline_review_comment_reaches_the_idle_agent_once_even_after_a_restart() -> TestResult {
    let comments = GitHubComments {
        inline: vec![inline_comment(501, "maintainer", "Name this flag --dry-run.")],
        ..Default::default()
    };
    let factory = Factory::new("comment-idle", Forge::GitHub, github(comments, Branch::WithPullRequest)?)?;
    factory.set_agent(Some("idle"))?;

    factory.pass()?;

    let sends = factory.sends()?;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert!(sends[0].starts_with("t30 New comments on acme/app pull request #31 and issue #30"), "{}", sends[0]);
    assert!(sends[0].contains("1. maintainer, inline review comment, https://github.com/acme/app/pull/31#discussion_r501, src/flag.rs line 12"), "{}", sends[0]);
    assert!(sends[0].contains("   > Name this flag --dry-run."), "{}", sends[0]);
    assert!(sends[0].contains("<!-- egregore:agent issue-30 -->"), "{}", sends[0]);
    assert!(factory.launches()?.is_empty());
    let messages = factory.log_messages()?;
    assert!(
        messages
            .iter()
            .any(|m| m == "PR 31 told: terminal t30 (https://github.com/acme/app/pull/31#discussion_r501) [app]"),
        "{messages:?}"
    );
    assert_eq!(factory.comments_cursor()?, Some(NOW));

    factory.rewind_cursor()?;
    factory.pass()?;

    assert_eq!(factory.sends()?.len(), 1, "a restarted daemon must not hand the comment over again");
    Ok(())
}

#[test]
fn a_comment_waits_for_a_busy_agent_and_holds_the_cursor_until_it_lands() -> TestResult {
    let comments =
        GitHubComments { inline: vec![inline_comment(502, "maintainer", "Add a test.")], ..Default::default() };
    let factory = Factory::new("comment-busy", Forge::GitHub, github(comments, Branch::WithPullRequest)?)?;
    factory.set_agent(Some("working"))?;

    factory.pass()?;

    assert!(factory.sends()?.is_empty());
    assert!(factory.launches()?.is_empty());
    assert_eq!(factory.comments_cursor()?, Some(1_796_383_800), "the cursor stops at the waiting comment");

    factory.set_agent(Some("done"))?;
    factory.pass()?;

    assert_eq!(factory.sends()?.len(), 1);
    assert_eq!(factory.comments_cursor()?, Some(NOW));
    Ok(())
}

#[test]
fn a_launched_agent_gets_the_projects_signature_and_the_shipped_one_when_the_projects_cannot_be_read() -> TestResult {
    // Setup
    let launch_with = |label: &str, set_up: &dyn Fn(&Path) -> std::io::Result<()>| -> TestResult<_> {
        let comments = GitHubComments {
            conversation: vec![issue_comment(601, "maintainer", "Also cover the config file.")],
            ..Default::default()
        };
        let factory = Factory::new(label, Forge::GitHub, github(comments, Branch::IssueOnly)?)?;
        let templates = factory.repo.path.join(".agents/templates");
        fs::create_dir_all(&templates)?;
        set_up(&templates.join("comment-signature.md"))?;

        // Execute
        factory.pass_with(ReadPolicy::BestEffort)?;
        Ok((factory.launches()?.concat(), factory.log_messages()?.join("\n")))
    };
    let (own, _) = launch_with("signature-own", &|path| fs::write(path, "{{model}} here, on {{work}}\n"))?;
    let (shipped, log) =
        launch_with("signature-dangling", &|path| std::os::unix::fs::symlink("/nonexistent/signature.md", path))?;

    // Assert
    assert!(own.contains("claude-sonnet here, on issue-30\n\n<!-- egregore:agent issue-30 -->"), "{own}");
    assert!(shipped.contains("Written by claude-sonnet.\n\n<!-- egregore:agent issue-30 -->"), "{shipped}");
    assert!(log.contains(".agents/templates/comment-signature.md"), "{log}");
    Ok(())
}

#[test]
fn an_issue_comment_with_no_live_agent_launches_one_in_the_issue_worktree_once() -> TestResult {
    let comments = GitHubComments {
        conversation: vec![issue_comment(601, "maintainer", "Also cover the config file.")],
        ..Default::default()
    };
    let factory = Factory::new("comment-launch", Forge::GitHub, github(comments, Branch::IssueOnly)?)?;

    factory.pass()?;

    let launches = factory.launches()?;
    assert_eq!(launches.len(), 1, "{launches:?}");
    assert!(launches[0].contains(&format!("--cwd {}", factory.worktree.display())), "{}", launches[0]);
    assert!(launches[0].contains("Answer comments on issue #30 (acme/app)"), "{}", launches[0]);
    assert!(launches[0].contains("   > Also cover the config file."), "{}", launches[0]);
    let signed = "Written by claude-sonnet.\n\n<!-- egregore:agent issue-30 -->";
    assert!(launches[0].contains(signed), "{}", launches[0]);
    assert!(launches[0].contains(&format!("--label {FINGERPRINT_LABEL}={}", factory.fingerprint)), "{}", launches[0]);
    assert!(!launches[0].contains("{{"), "{}", launches[0]);
    assert!(factory.sends()?.is_empty());
    let messages = factory.log_messages()?;
    assert!(
        messages.iter().any(|m| m == "#30/30 implement: working (claude claude-sonnet high) [app]"),
        "{messages:?}"
    );

    factory.rewind_cursor()?;
    factory.pass()?;

    assert_eq!(factory.launches()?.len(), 1, "the same comment must not launch a second agent");
    Ok(())
}

#[test]
fn comments_from_a_reader_and_from_the_agent_itself_are_skipped_once() -> TestResult {
    let comments = GitHubComments {
        conversation: vec![
            issue_comment(701, "reader", "Please add dark mode."),
            issue_comment(702, "maintainer", "Done.\n\n<!-- egregore:agent issue-30 -->"),
        ],
        ..Default::default()
    };
    let factory = Factory::new("comment-skip", Forge::GitHub, github(comments, Branch::WithPullRequest)?)?;
    factory.set_agent(Some("idle"))?;

    factory.pass()?;

    let messages = factory.log_messages()?;
    let skipped = |url: &str| messages.iter().filter(|m| m.contains("comment: skipped (") && m.contains(url)).count();
    assert_eq!(skipped("https://github.com/acme/app/issues/30#issuecomment-701"), 1, "{messages:?}");
    assert_eq!(skipped("https://github.com/acme/app/issues/30#issuecomment-702"), 1, "{messages:?}");
    assert!(messages.iter().any(|m| m.contains("(reader lacks write access, ")), "{messages:?}");
    assert!(messages.iter().any(|m| m.contains("(the agent's own comment, ")), "{messages:?}");
    assert!(factory.sends()?.is_empty());
    assert!(factory.launches()?.is_empty());

    factory.rewind_cursor()?;
    factory.pass()?;

    let messages = factory.log_messages()?;
    let second_pass =
        messages.iter().rposition(|m| m.starts_with("Pass started")).map_or(&messages[..], |at| &messages[at..]);
    assert!(!second_pass.iter().any(|m| m.starts_with("Skipped comment")), "a skip is logged once: {messages:?}");
    assert!(factory.sends()?.is_empty());
    Ok(())
}

#[test]
fn a_comment_on_a_pull_request_whose_body_carries_no_fingerprint_is_skipped_once_and_reaches_no_agent() -> TestResult {
    let comments =
        GitHubComments { inline: vec![inline_comment(503, "maintainer", "Add a test.")], ..Default::default() };
    let factory = Factory::new("comment-unmarked", Forge::GitHub, github(comments, Branch::WithUnmarkedPullRequest)?)?;
    factory.set_agent(Some("idle"))?;

    factory.pass()?;

    let skip = "PR 31 comment: skipped (not the factory's work, https://github.com/acme/app/pull/31#discussion_r503)";
    let messages = factory.log_messages()?;
    let skipped: Vec<_> = messages.iter().filter(|m| m.starts_with(skip)).collect();
    assert_eq!(skipped.len(), 1, "{messages:?}");

    assert!(factory.sends()?.is_empty());
    assert!(factory.launches()?.is_empty());

    factory.rewind_cursor()?;
    factory.pass()?;

    let messages = factory.log_messages()?;
    assert_eq!(messages.iter().filter(|m| m.starts_with(skip)).count(), 1, "a skip is logged once: {messages:?}");
    assert!(factory.sends()?.is_empty());
    assert!(factory.launches()?.is_empty());
    Ok(())
}

/// Serves a GitLab project where merge request 8 is open from `egregore/issue-30` with a passing pipeline and issue 30's
/// fingerprint in its description, and its one discussion is a `DiffNote` by a Developer.
fn gitlab() -> TestResult<MockServer> {
    let description = Forge::GitLab.fingerprint()?.marker();
    Ok(MockServer::start(move |req| {
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/v4/projects/acme%2Fapp/merge_requests?state=opened&with_merge_status_recheck=true&per_page=100&page=1") => (
            200,
            serde_json::json!([{
                "iid": 8,
                "title": "Add the flag",
                "description": description,
                "sha": "sha-8",
                "source_branch": BRANCH,
                "source_project_id": 1,
                "target_project_id": 1,
                "target_branch": "main",
                "labels": []
            }])
            .to_string(),
        ),
        ("GET", p) if p.starts_with("/api/v4/projects/acme%2Fapp/merge_requests?source_branch=") => {
            (200, r#"[{"iid":8,"state":"opened"}]"#.to_owned())
        }
        ("GET", p) if p.contains("/pipelines?") => (
            200,
            serde_json::json!([{ "id": 1, "status": "success", "web_url": "https://gitlab.example/p/1", "created_at": "2026-12-04T10:00:00Z" }]).to_string(),
        ),
        ("GET", "/api/v4/projects/acme%2Fapp/merge_requests/8/discussions?per_page=100&page=1") => (
            200,
            serde_json::json!([{
                "individual_note": false,
                "notes": [{
                    "id": 901,
                    "type": "DiffNote",
                    "body": "Rename this.",
                    "created_at": POSTED_AT,
                    "system": false,
                    "author": { "id": 44, "username": "developer" },
                    "position": { "new_path": "src/flag.rs", "new_line": 7, "old_path": "src/flag.rs", "old_line": null }
                }]
            }])
            .to_string(),
        ),
        ("GET", "/api/v4/projects/acme%2Fapp/members/all/44") => (200, r#"{"access_level":30}"#.to_owned()),
        ("GET", p) if p.contains("/statuses") || p.contains("/discussions?") || p.contains("/issues?") || p.contains("/merge_requests?state=all") => {
            (200, "[]".to_owned())
        }
        _ => (404, "{}".to_owned()),
    }
    })?)
}

#[test]
fn a_gitlab_diff_note_by_a_developer_reaches_the_idle_agent_with_its_file_and_line() -> TestResult {
    let factory = Factory::new("comment-gitlab", Forge::GitLab, gitlab()?)?;
    factory.set_agent(Some("idle"))?;

    factory.pass()?;

    let sends = factory.sends()?;
    assert_eq!(sends.len(), 1, "{sends:?}");
    let base = &factory.server.base_url;
    assert!(
        sends[0].contains(&format!(
            "1. developer, inline review comment, {base}/acme/app/-/merge_requests/8#note_901, src/flag.rs line 7"
        )),
        "{}",
        sends[0]
    );
    assert!(sends[0].contains("   > Rename this."), "{}", sends[0]);
    Ok(())
}

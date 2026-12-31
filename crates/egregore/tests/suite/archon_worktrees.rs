//! `egregore worktree create` and `egregore pr open` run as a sandboxed archon runs them, with only its board socket. A
//! real daemon makes the worktrees, and a fake GitLab holds the merge requests.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Output};
use std::sync::{Arc, Mutex, PoisonError};

use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::ports::{ArchonWorktree, LedgerStore as _};
use egregore_swarm_store::SwarmStore;
use egregore_test_support::http::{MockHttpServer, MockResponse, RecordedRequest};
use egregore_test_support::{temp_socket_dir, write_executable};

use crate::processes::{start_paused, wait_for_socket, with_gitlab};
use crate::support::{git, text};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// A merge request of the fake GitLab.
#[derive(Debug, Clone)]
struct MergeRequest {
    project: String,
    branch: String,
    description: String,
    state: &'static str,
}

type MergeRequests = Arc<Mutex<Vec<MergeRequest>>>;

/// Answers for `acme/app` and `acme/site`, whose merge requests `held` keeps, each numbered by its place there.
fn answer_gitlab(held: &MergeRequests, request: &RecordedRequest) -> MockResponse {
    let mut held = held.lock().unwrap_or_else(PoisonError::into_inner);
    let project = if request.path.contains("acme%2Fsite") { "acme/site" } else { "acme/app" };
    if request.method == "POST" && request.path.ends_with("/merge_requests") {
        let asked: serde_json::Value = match serde_json::from_str(&request.body) {
            Ok(asked) => asked,
            Err(err) => return MockResponse::json(400, err.to_string()),
        };
        let text = |field: &str| asked[field].as_str().unwrap_or_default().to_owned();
        held.push(MergeRequest {
            project: project.to_owned(),
            branch: text("source_branch"),
            description: text("description"),
            state: "opened",
        });
        let created = serde_json::json!({ "iid": held.len(), "web_url": "https://gitlab.example/mr" });
        return MockResponse::json(201, created.to_string());
    }
    let on_branch = |mr: &MergeRequest| request.path.contains(&format!("source_branch={}", mr.branch));
    let listed: serde_json::Value = (1..)
        .zip(held.iter())
        .filter(|(_, mr)| mr.project == project && on_branch(mr))
        .map(|(iid, mr)| {
            serde_json::json!({ "iid": iid, "state": mr.state, "target_branch": "main", "merge_commit_sha": "abc1234" })
        })
        .collect();
    MockResponse::json(200, listed.to_string())
}

/// A running, paused daemon whose archon herald may change acme/app and acme/site, and not acme/other. Drop kills the
/// daemon and removes everything.
struct Machine {
    root: PathBuf,
    daemon: Child,
    merge_requests: MergeRequests,
    _gitlab: MockHttpServer,
}

impl Machine {
    fn start(label: &str) -> TestResult<Self> {
        let root = temp_socket_dir(label);
        let merge_requests = MergeRequests::default();
        let held = Arc::clone(&merge_requests);
        let gitlab = MockHttpServer::with_handler(move |request| answer_gitlab(&held, request))?;
        let mut config = String::from("[archons.herald]\nimplement_in = [\"acme/app\", \"acme/site\"]\n");
        for name in ["app", "site", "other"] {
            add_checkout(&root, name, &gitlab.base_url())?;
            config.push_str(&format!("[projects.\"acme/{name}\"]\npath = {:?}\n", root.join(name)));
        }
        fs::write(root.join("config.toml"), config)?;
        let template =
            with_gitlab(&root).args(["template", "show", "pull-request"]).current_dir(root.join("app")).output()?;
        fs::write(root.join("body.md"), format!("Closes #12\n\n{}", String::from_utf8(template.stdout)?))?;
        write_executable(&root.join("bin/hc"), "#!/bin/sh\necho '{\"terminals\":[]}'\n")?;
        let daemon = start_paused(&root)?;
        let machine = Self { root, daemon, merge_requests, _gitlab: gitlab };
        wait_for_socket(&machine.root, &machine.socket())?;
        Ok(machine)
    }

    fn socket(&self) -> PathBuf {
        self.root.join(".run/egregore/agents/herald/board.sock")
    }

    fn herald(&self, args: &[&str]) -> TestResult<Output> {
        Ok(with_gitlab(&self.root).args(args).env("EGREGORE_BOARD_SOCKET", self.socket()).output()?)
    }

    fn create_worktree(&self, project: &str, branch: &str) -> TestResult<Output> {
        self.herald(&["worktree", "create", project, branch])
    }

    /// Makes a worktree of acme/`name` on `branch` with one pushed commit, and opens its pull request.
    fn propose(&self, name: &str, branch: &str) -> TestResult<Output> {
        let project = format!("acme/{name}");
        let made = self.create_worktree(&project, branch)?;
        assert!(made.status.success(), "{}", text(&made));
        let path = String::from_utf8(made.stdout)?.lines().next().ok_or("no path")?.to_owned();
        git(Path::new(&path), &["commit", "--quiet", "--allow-empty", "-m", "fix(app): load the manifest once"])?;
        git(Path::new(&path), &["push", "--quiet", "origin", branch])?;
        self.open_pull_request(&project, branch, Path::new(&path))
    }

    /// Opens a pull request of `project` from `branch`, in the worktree at `path`.
    fn open_pull_request(&self, project: &str, branch: &str, path: &Path) -> TestResult<Output> {
        let (path, body) = (path.display().to_string(), self.root.join("body.md").display().to_string());
        let title = "fix(app): load the manifest once";
        self.herald(&[
            "pr",
            "open",
            project,
            "--title",
            title,
            "--body-file",
            &body,
            "--head",
            branch,
            "--repo-path",
            &path,
        ])
    }

    fn rows(&self) -> TestResult<Vec<ArchonWorktree>> {
        Ok(SqliteLedger::open(&self.root.join("daemon.db"))?.archon_worktrees()?)
    }

    fn merge_requests(&self) -> Vec<MergeRequest> {
        self.merge_requests.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn merge(&self, index: usize) {
        self.merge_requests.lock().unwrap_or_else(PoisonError::into_inner)[index].state = "merged";
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        drop(self.daemon.kill());
        drop(self.daemon.wait());
        drop(fs::remove_dir_all(&self.root));
    }
}

/// Creates the checkout of acme/`name`, whose GitLab is at `host`, with `main` pushed to a bare repository beside it.
fn add_checkout(root: &Path, name: &str, host: &str) -> TestResult {
    let path = root.join(name);
    fs::create_dir_all(path.join(".agents"))?;
    let manifest = format!(
        "default_branch = \"main\"\n[forge]\nkind = \"gitlab\"\nhost = \"{host}\"\n[tracker]\nkind = \"gitlab\"\nmaintainer = \"austin\"\n[pickup]\nunfiltered = true\n"
    );
    fs::write(path.join(".agents/egregore.toml"), manifest)?;
    git(root, &["init", "--quiet", "--bare", "-b", "main", &format!("{name}.git")])?;
    git(&path, &["init", "--quiet", "-b", "main"])?;
    git(&path, &["add", "."])?;
    git(&path, &["commit", "--quiet", "-m", "init"])?;
    git(&path, &["remote", "add", "origin", &root.join(format!("{name}.git")).display().to_string()])?;
    git(&path, &["push", "--quiet", "origin", "main"])?;
    Ok(())
}

#[test]
fn an_archon_opens_a_pull_request_in_each_project_it_may_change() -> TestResult {
    // Setup
    let machine = Machine::start("archon-pr")?;

    // Execute
    let opened = [machine.propose("app", "fix/loader")?, machine.propose("site", "fix/loader")?];

    // Assert
    for output in &opened {
        assert!(output.status.success(), "{}", text(output));
    }
    let held = machine.merge_requests();
    assert_eq!(held.iter().map(|mr| mr.project.as_str()).collect::<Vec<_>>(), ["acme/app", "acme/site"]);
    let rows = machine.rows()?;
    assert_eq!(rows.len(), 2);
    for (mr, row) in held.iter().zip(&rows) {
        assert!(mr.description.contains("Opened by the archon `herald`."), "{}", mr.description);
        assert!(mr.description.contains(row.fingerprint.as_str()), "{}", mr.description);
        assert_eq!((row.archon.as_str(), row.branch.as_str()), ("herald", "fix/loader"));
    }
    let alarms = SwarmStore::open(&machine.root.join("daemon.db"))?.list_pending_alarms("herald")?;
    assert_eq!(alarms.len(), 2, "each worktree wakes the archon: {alarms:?}");
    assert!(alarms.iter().all(|alarm| alarm.created_by == SwarmStore::DAEMON));
    Ok(())
}

#[test]
fn a_refused_worktree_leaves_no_folder_branch_or_row() -> TestResult {
    // Setup
    let machine = Machine::start("archon-refused")?;
    git(&machine.root.join("app"), &["branch", "local-only"])?;
    git(&machine.root.join("app"), &["push", "--quiet", "origin", "main:refs/heads/remote-only"])?;
    let branches = |name: &str| git(&machine.root.join(name), &["branch", "--all"]);
    let before = [branches("app")?, branches("other")?];

    // Execute
    let refused = [
        ("acme/other", "fix/loader", "It may change acme/app, acme/site"),
        ("acme/app", "local-only", "already exists"),
        ("acme/app", "remote-only", "already exists"),
        ("acme/app", "egregore/issue-7", "names the branches of issues"),
        ("acme/app", "fix..loader", "git does not accept"),
    ]
    .map(|(project, branch, why)| (machine.create_worktree(project, branch), why));
    let outside = with_gitlab(&machine.root).args(["worktree", "create", "acme/app", "fix/loader"]).output()?;

    // Assert
    for (output, why) in refused {
        let output = output?;
        assert!(!output.status.success() && text(&output).contains(why), "no `{why}` in {}", text(&output));
    }
    assert!(!outside.status.success() && text(&outside).contains("only an archon"), "{}", text(&outside));
    assert_eq!([branches("app")?, branches("other")?], before);
    assert_eq!(machine.rows()?, []);
    let folder = machine.root.join(".local/state/egregore/archons/herald/worktrees");
    let made = fs::read_dir(folder).map_or_else(|_| 0, Iterator::count);
    assert_eq!(made, 0);
    Ok(())
}

#[test]
fn a_pull_request_from_a_second_branch_in_the_same_worktree_is_refused() -> TestResult {
    // Setup
    let machine = Machine::start("archon-second")?;
    let first = machine.propose("app", "fix/loader")?;
    let worktree = machine.rows()?.remove(0).path;
    git(&worktree, &["switch", "--quiet", "--create", "fix/parser"])?;
    git(&worktree, &["push", "--quiet", "origin", "fix/parser"])?;

    // Execute
    let second = machine.open_pull_request("acme/app", "fix/parser", &worktree)?;

    // Assert
    assert!(first.status.success(), "{}", text(&first));
    let said = text(&second);
    assert!(!second.status.success() && said.contains("has no worktree of acme/app on `fix/parser`"), "{said}");
    assert_eq!(machine.merge_requests().len(), 1);
    Ok(())
}

#[test]
fn a_fourth_pull_request_waits_for_one_of_the_three_to_merge_and_a_used_branch_is_refused() -> TestResult {
    // Setup
    let machine = Machine::start("archon-limit")?;
    for branch in ["one", "two", "three"] {
        let opened = machine.propose("app", branch)?;
        assert!(opened.status.success(), "{}", text(&opened));
    }

    // Execute
    let at_limit = machine.propose("site", "four")?;
    machine.merge(0);
    let four = machine.rows()?.into_iter().find(|row| row.branch == "four").ok_or("no row")?;
    let after_merge = machine.open_pull_request("acme/site", "four", &four.path)?;
    git(&machine.root.join("app"), &["worktree", "remove", "--force", &machine.rows()?[0].path.display().to_string()])?;
    git(&machine.root.join("app"), &["branch", "-D", "one"])?;
    git(&machine.root.join("app"), &["push", "--quiet", "origin", "--delete", "one"])?;
    let reused = machine.create_worktree("acme/app", "one")?;

    // Assert
    let said = text(&at_limit);
    assert!(!at_limit.status.success(), "{said}");
    for named in ["`open_pull_requests`", "allows 3", "acme/app#1", "acme/app#2", "acme/app#3"] {
        assert!(said.contains(named), "no {named} in {said}");
    }
    assert!(after_merge.status.success(), "{}", text(&after_merge));
    assert!(text(&reused).contains("pull request #1 of acme/app was already on"), "{}", text(&reused));
    Ok(())
}

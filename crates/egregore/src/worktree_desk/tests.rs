use std::fs;
use std::path::PathBuf;

use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::ports::WorktreeManager as _;
use egregore_swarm_core::AgentLifecycle;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use egregore_swarm_store::SwarmStore;
use egregore_test_support::git::git_as_author;
use egregore_test_support::http::{MockHttpServer, MockResponse};

use super::{ArchonPullRequests, WorktreeDesks};
use crate::live_machine::Live;

/// The desks of a machine whose archon herald may change acme/app, a checkout in `root` with `main` pushed. Drop removes
/// `root`.
struct Office {
    root: PathBuf,
    app: PathBuf,
    desks: WorktreeDesks,
    _forge: MockHttpServer,
}

impl Office {
    /// Opens desks that keep the archons' folders in `state` and their records in `database`, both in the root.
    fn open(label: &str, state: &str, database: &str) -> Self {
        let root = std::env::temp_dir().join(format!("egregore-desk-{label}-{}", std::process::id()));
        drop(fs::remove_dir_all(&root));
        let (origin, app) = (root.join("origin.git"), root.join("app"));
        fs::create_dir_all(app.join(".agents")).expect("app");
        fs::write(app.join(".agents/egregore.toml"), "default_branch = \"main\"\n").expect("manifest");
        git_as_author(&root, &["init", "--quiet", "--bare", "-b", "main", "origin.git"]).expect("git");
        git_as_author(&app, &["init", "--quiet", "-b", "main"]).expect("git");
        git_as_author(&app, &["commit", "--quiet", "--allow-empty", "-m", "init"]).expect("git");
        git_as_author(&app, &["remote", "add", "origin", &origin.display().to_string()]).expect("git");
        git_as_author(&app, &["push", "--quiet", "origin", "main"]).expect("git");
        let forge = MockHttpServer::with_handler(|_| MockResponse::json(200, "[]")).expect("forge");
        let url = forge.base_url();
        let machine = DaemonConfig::parse(&format!(
            "[projects.\"acme/app\"]\npath = {app:?}\n[archons.herald]\nimplement_in = [\"acme/app\"]\n"
        ))
        .expect("machine config");
        let desks = WorktreeDesks {
            db_path: root.join(database),
            machine: Live::new(machine),
            state_dir: root.join(state),
            connect_forge: Box::new(move |repo, _, _| {
                Ok(Box::new(GitHubAdapter::with_urls(repo.clone(), &url, format!("{url}/graphql"), "tok")))
            }),
        };
        Self { root, app, desks, _forge: forge }
    }
}

impl Drop for Office {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.root));
    }
}

#[test]
fn a_worktree_that_cannot_be_recorded_is_removed_with_its_branch() {
    // Setup
    // The checkout is a directory and no database, so nothing can be recorded.
    let office = Office::open("undo", "state", "app");

    // Execute
    let made = office.desks.create("herald", "acme/app", "fix/loader");

    // Assert
    let said = made.expect_err("nothing recorded").to_string();
    assert!(said.contains("database"), "{said}");
    assert_eq!(git_as_author(&office.app, &["branch", "--list", "fix/loader"]).expect("git"), "");
    assert!(!office.root.join("state/archons/herald/worktrees/acme__app/fix-loader").exists());
}

#[cfg(unix)]
#[test]
fn a_worktree_under_a_linked_state_directory_is_recorded_at_the_path_that_git_lists() {
    // Setup
    let office = Office::open("linked", "linked", "egregore.db");
    drop(SwarmStore::open(&office.root.join("egregore.db")).expect("store").ensure_agent(
        "herald",
        AgentLifecycle::OnDemand,
        100,
    ));
    fs::create_dir_all(office.root.join("disk")).expect("disk");
    std::os::unix::fs::symlink(office.root.join("disk"), office.root.join("linked")).expect("link");

    // Execute
    let made = office.desks.create("herald", "acme/app", "fix/loader").expect("worktree");

    // Assert
    let listed = LocalWorktreeManager.list_checkouts(&office.app).expect("checkouts");
    assert!(listed.iter().any(|checkout| checkout.path == made), "{made:?} is not in {listed:?}");
    assert_eq!(office.desks.recorded().expect("rows")[0].path, made);
}

#[test]
fn an_archon_has_room_only_below_its_limit() {
    // Setup
    let with = |count: usize| ArchonPullRequests {
        archon: "herald".to_owned(),
        place: "[archons.herald]".to_owned(),
        limit: 2,
        open: (1..=count).map(|number| format!("acme/app#{number}")).collect(),
    };

    // Execute
    let refused = [2, 3].map(|count| with(count).require_room().expect_err("at the limit").to_string());

    // Assert
    assert!(with(0).require_room().is_ok() && with(1).require_room().is_ok());
    for said in &refused {
        for named in ["`open_pull_requests`", "[archons.herald]", "acme/app#1", "acme/app#2"] {
            assert!(said.contains(named), "{said}");
        }
    }
}

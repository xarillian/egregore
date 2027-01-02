//! Chooses the projects `egregore daemon run` and `egregore status` work on from the directory they start in.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use clap::Args;

use egregore_config::environment::AgentsConfig;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::{DaemonConfig, ProjectEntry};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::RepoId;
use egregore_swarm_runtime::git::{checkout_root, main_checkout_root, origin_url};

/// Flags choosing where `egregore daemon run` and `egregore status` look for their projects.
#[derive(Debug, Default, Args)]
pub(crate) struct ProjectScopeArgs {
    /// Use the machine config's `[projects]` tables wherever the command starts.
    #[arg(long)]
    all: bool,
}

impl ProjectScopeArgs {
    /// Returns the scope the flags choose: the current directory, or the machine config's projects with `--all`.
    pub(crate) fn scope(&self) -> Result<ProjectScope> {
        if self.all { Ok(ProjectScope::All) } else { Ok(ProjectScope::StartedIn(env::current_dir()?)) }
    }
}

/// Where `egregore daemon run` and `egregore status` look for their projects.
#[derive(Debug)]
pub(crate) enum ProjectScope {
    /// The project whose checkout holds this directory, or the machine config's `[projects]` tables outside any project.
    StartedIn(PathBuf),
    /// The project whose main checkout is at this canonical root.
    Checkout(PathBuf),
    /// The machine config's `[projects]` tables, wherever the command starts.
    All,
}

impl ProjectScope {
    /// Looks up the project that holds the starting directory once, so a daemon keeps its scope even when the
    /// checkout's manifest is missing for a while.
    pub(crate) fn settled(&self) -> Result<Self> {
        Ok(self.root()?.map_or(Self::All, Self::Checkout))
    }

    fn root(&self) -> Result<Option<PathBuf>> {
        match self {
            Self::StartedIn(start) => project_root(start),
            Self::Checkout(root) => Ok(Some(root.clone())),
            Self::All => Ok(None),
        }
    }
}

/// Returns the projects in `scope`: the one project whose checkout holds the starting directory, or else the machine
/// config's `[projects]` tables.
pub(crate) fn chosen_projects(daemon_cfg: &DaemonConfig, scope: &ProjectScope) -> Result<Vec<ProjectEntry>> {
    let Some(root) = scope.root()? else {
        return Ok(daemon_cfg.projects.clone());
    };
    match listed_entry(daemon_cfg, &root) {
        Some(entry) => Ok(vec![entry]),
        None => Ok(vec![unlisted_entry(root)?]),
    }
}

/// Returns the canonical main checkout root of the project holding `start`, or `None` outside any project.
fn project_root(start: &Path) -> Result<Option<PathBuf>> {
    let checkout = match checkout_root(start) {
        Ok(checkout) => checkout,
        Err(Error::Git(_)) => return Ok(None),
        Err(err) => return Err(err),
    };
    if !ProjectConfig::manifest_path(&checkout).is_file() {
        return Ok(None);
    }
    Ok(Some(fs::canonicalize(main_checkout_root(&checkout)?)?))
}

/// Returns what each role gets from this machine in the project whose checkout holds `path`.
pub(crate) fn machine_agents_at(daemon_cfg: &DaemonConfig, path: &Path) -> Result<AgentsConfig> {
    let entry = project_root(path)?.and_then(|root| listed_entry(daemon_cfg, &root));
    entry.map_or_else(|| Ok(daemon_cfg.agents.clone()), |entry| Ok(daemon_cfg.agents_in(&RepoId::parse(&entry.repo)?)))
}

/// Returns the `[projects]` table whose path is `root`.
fn listed_entry(daemon_cfg: &DaemonConfig, root: &Path) -> Option<ProjectEntry> {
    // A path that does not resolve cannot be this checkout, so it fails to match instead of failing the command.
    daemon_cfg.projects.iter().find(|entry| fs::canonicalize(&entry.path).is_ok_and(|path| path == root)).cloned()
}

/// Builds an entry for a project the machine config does not list, named by its `origin` remote.
fn unlisted_entry(root: PathBuf) -> Result<ProjectEntry> {
    let repo = origin_slug(&root)?;
    Ok(ProjectEntry {
        repo: repo.to_string(),
        path: root,
        max_concurrent: None,
        archons: Vec::new(),
        agents: AgentsConfig::new(),
    })
}

/// Reads the `owner/repo` slug from the `origin` remote of the checkout at `root`.
fn origin_slug(root: &Path) -> Result<RepoId> {
    let unreadable = |remote: &str, cause: Error| {
        Error::Config(format!(
            "cannot read a repository slug from remote `origin`{remote} of {}: {cause}",
            root.display()
        ))
    };
    let url = origin_url(root).map_err(|cause| unreadable("", cause))?;
    RepoId::from_remote_url(&url).map_err(|cause| unreadable(&format!(" ({url})"), cause))
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use egregore_factory_rules::daemon::{DaemonConfig, ProjectEntry};
    use egregore_test_support::git::git_as_author as git;

    use super::{ProjectScope, chosen_projects};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    /// Holds a scratch directory unique to one test and removes it on drop, even when the test fails.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> io::Result<Self> {
            let path = env::temp_dir().join(format!(
                "egregore-cli-projects-{}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path)?;
            Ok(Self(fs::canonicalize(path)?))
        }

        /// Creates a committed git checkout at `name`, with `origin` set to `remote` when given.
        fn checkout(&self, name: &str, remote: Option<&str>, manifest: Manifest) -> io::Result<PathBuf> {
            let path = self.0.join(name);
            fs::create_dir_all(path.join("src"))?;
            git(&path, &["init", "--quiet"])?;
            if let Some(remote) = remote {
                git(&path, &["remote", "add", "origin", remote])?;
            }
            if manifest == Manifest::Present {
                fs::create_dir_all(path.join(".agents"))?;
                fs::write(path.join(".agents/egregore.toml"), "")?;
                git(&path, &["add", ".agents/egregore.toml"])?;
            }
            git(&path, &["commit", "--quiet", "--allow-empty", "-m", "base"])?;
            Ok(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.0));
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Manifest {
        Present,
        Absent,
    }

    const WIDGETS_REMOTE: &str = "https://github.com/acme/widgets.git";

    /// Returns a machine config listing `listed` as `acme/listed` with a cap of 2, plus an unrelated project.
    fn machine_config(listed: &Path) -> DaemonConfig {
        DaemonConfig::parse(&format!(
            "[projects.\"acme/elsewhere\"]\npath = \"/nonexistent/elsewhere\"\n\n\
             [projects.\"acme/listed\"]\npath = \"{}\"\nmax_concurrent = 2\n",
            listed.display()
        ))
        .expect("machine config")
    }

    fn started_in(dir: &Path) -> ProjectScope {
        ProjectScope::StartedIn(dir.to_path_buf())
    }

    fn slugs_and_paths(entries: &[ProjectEntry]) -> Vec<(&str, &Path)> {
        entries.iter().map(|entry| (entry.repo.as_str(), entry.path.as_path())).collect()
    }

    #[test]
    fn inside_a_listed_project_only_its_entry_is_chosen() {
        // Setup
        let scratch = Scratch::new().expect("scratch");
        let checkout = scratch.checkout("listed", Some(WIDGETS_REMOTE), Manifest::Present).expect("checkout");
        let config = machine_config(&checkout);

        // Execute
        let chosen = chosen_projects(&config, &started_in(&checkout.join("src"))).expect("chosen");

        // Assert
        assert_eq!(chosen, [config.projects[1].clone()]);
        assert_eq!(chosen[0].repo, "acme/listed");
        assert_eq!(chosen[0].max_concurrent.map(usize::from), Some(2));
    }

    #[test]
    fn inside_an_unlisted_project_its_origin_names_the_one_project_chosen() {
        // Setup
        let scratch = Scratch::new().expect("scratch");
        let listed = scratch.checkout("listed", Some(WIDGETS_REMOTE), Manifest::Present).expect("listed");
        let unlisted = scratch.checkout("unlisted", Some(WIDGETS_REMOTE), Manifest::Present).expect("unlisted");

        // Execute
        let chosen = chosen_projects(&machine_config(&listed), &started_in(&unlisted)).expect("chosen");

        // Assert
        assert_eq!(slugs_and_paths(&chosen), [("acme/widgets", unlisted.as_path())]);
        assert_eq!(chosen[0].max_concurrent, None);
    }

    #[test]
    fn an_unlisted_project_whose_origin_names_no_repository_is_an_error_naming_the_remote() {
        // Setup
        let scratch = Scratch::new().expect("scratch");
        let listed = scratch.checkout("listed", Some(WIDGETS_REMOTE), Manifest::Present).expect("listed");
        let unlisted = scratch.checkout("unlisted", Some("/srv/git/widgets"), Manifest::Present).expect("unlisted");

        // Execute
        let err = chosen_projects(&machine_config(&listed), &started_in(&unlisted)).expect_err("bad remote");

        // Assert
        let message = err.to_string();
        assert!(message.contains("`origin` (/srv/git/widgets)"), "{message}");
    }

    #[test]
    fn an_unlisted_project_without_origin_is_an_error_naming_origin() {
        // Setup
        let scratch = Scratch::new().expect("scratch");
        let listed = scratch.checkout("listed", Some(WIDGETS_REMOTE), Manifest::Present).expect("listed");
        let unlisted = scratch.checkout("unlisted", None, Manifest::Present).expect("unlisted");

        // Execute
        let err = chosen_projects(&machine_config(&listed), &started_in(&unlisted)).expect_err("no remote");

        // Assert
        let message = err.to_string();
        assert!(message.contains("remote `origin` of"), "{message}");
    }

    #[test]
    fn inside_a_worktree_of_a_listed_project_the_project_is_chosen() {
        // Setup
        let scratch = Scratch::new().expect("scratch");
        let checkout = scratch.checkout("listed", Some(WIDGETS_REMOTE), Manifest::Present).expect("checkout");
        git(&checkout, &["worktree", "add", "--quiet", ".agents/worktrees/x", "-b", "x"]).expect("worktree");
        let config = machine_config(&checkout);

        // Execute
        let chosen = chosen_projects(&config, &started_in(&checkout.join(".agents/worktrees/x"))).expect("chosen");

        // Assert
        assert_eq!(slugs_and_paths(&chosen), [("acme/listed", checkout.as_path())]);
    }

    #[test]
    fn outside_any_git_checkout_every_listed_project_is_chosen() {
        // Setup
        let scratch = Scratch::new().expect("scratch");
        let listed = scratch.checkout("listed", Some(WIDGETS_REMOTE), Manifest::Present).expect("listed");
        let plain = scratch.0.join("plain");
        fs::create_dir_all(&plain).expect("plain dir");
        let config = machine_config(&listed);

        // Execute
        let chosen = chosen_projects(&config, &started_in(&plain)).expect("chosen");

        // Assert
        assert_eq!(chosen, config.projects);
    }

    #[test]
    fn in_a_checkout_without_a_manifest_every_listed_project_is_chosen() {
        // Setup
        let scratch = Scratch::new().expect("scratch");
        let listed = scratch.checkout("listed", Some(WIDGETS_REMOTE), Manifest::Present).expect("listed");
        let unmanaged = scratch.checkout("unmanaged", Some(WIDGETS_REMOTE), Manifest::Absent).expect("unmanaged");
        let config = machine_config(&listed);

        // Execute
        let chosen = chosen_projects(&config, &started_in(&unmanaged)).expect("chosen");

        // Assert
        assert_eq!(chosen, config.projects);
    }

    #[test]
    fn with_all_every_listed_project_is_chosen_even_inside_a_project() {
        // Setup
        let scratch = Scratch::new().expect("scratch");
        let checkout = scratch.checkout("listed", Some(WIDGETS_REMOTE), Manifest::Present).expect("checkout");
        let config = machine_config(&checkout);

        // Execute
        let chosen = chosen_projects(&config, &ProjectScope::All).expect("chosen");

        // Assert
        assert_eq!(chosen, config.projects);
    }

    #[test]
    fn a_settled_scope_keeps_its_project_when_the_manifest_goes_missing() {
        // Setup
        let scratch = Scratch::new().expect("scratch");
        let checkout = scratch.checkout("listed", Some(WIDGETS_REMOTE), Manifest::Present).expect("checkout");
        let config = machine_config(&checkout);
        let settled = started_in(&checkout.join("src")).settled().expect("settled");
        fs::remove_file(checkout.join(".agents/egregore.toml")).expect("remove manifest");

        // Execute
        let chosen = chosen_projects(&config, &settled).expect("chosen");

        // Assert
        assert_eq!(chosen, [config.projects[1].clone()]);
    }

    #[test]
    fn a_scope_settled_outside_any_project_keeps_every_listed_project() {
        // Setup
        let scratch = Scratch::new().expect("scratch");
        let config = machine_config(Path::new("/nonexistent/listed"));

        // Execute
        let settled = started_in(&scratch.0).settled().expect("settled");

        // Assert
        assert_eq!(chosen_projects(&config, &settled).expect("chosen"), config.projects);
    }

    #[cfg(unix)]
    #[test]
    fn a_listed_path_through_a_symlink_still_matches_its_checkout() {
        // Setup
        let scratch = Scratch::new().expect("scratch");
        let checkout = scratch.checkout("listed", Some(WIDGETS_REMOTE), Manifest::Present).expect("checkout");
        let link = scratch.0.join("link");
        std::os::unix::fs::symlink(&checkout, &link).expect("symlink");
        let config = machine_config(&link);

        // Execute
        let chosen = chosen_projects(&config, &started_in(&checkout)).expect("chosen");

        // Assert
        assert_eq!(slugs_and_paths(&chosen), [("acme/listed", link.as_path())]);
    }
}

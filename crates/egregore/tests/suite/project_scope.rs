//! Runs `egregore daemon serve --once` and `egregore status` from different directories to check which projects each picks.

use crate::isolated;
use crate::support::window::open_window;
use crate::support::{git, stderr};
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use egregore_contracts::window::WINDOW_ENV;
use egregore_test_support::write_executable;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// Points the forge and tracker at a closed local port so no pass reaches a real network.
const GITLAB_MANIFEST: &str = "default_branch = \"main\"\n[forge]\nkind = \"gitlab\"\nhost = \"http://127.0.0.1:9\"\n\n[tracker]\nkind = \"gitlab\"\n\
                               maintainer = \"austin\"\n\n[queue]\nunfiltered = true\n";

/// Holds a scratch directory unique to one test, with a failing `hc` on `PATH`, and removes it on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> io::Result<Self> {
        let path = env::temp_dir().join(format!(
            "egregore-cli-project-scope-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("bin"))?;
        fs::create_dir_all(path.join("state"))?;
        write_executable(&path.join("bin/hc"), "#!/bin/sh\necho 'hc daemon not running' >&2\nexit 1\n")?;
        Ok(Self(path))
    }

    /// Replaces the failing `hc` with one that lists no terminals, so a pass goes on to poll each project's forge.
    fn with_no_terminals(self) -> io::Result<Self> {
        write_executable(&self.0.join("bin/hc"), "#!/bin/sh\necho '{\"terminals\":[]}'\n")?;
        Ok(self)
    }

    /// Creates a committed GitLab project checkout at `name` whose `origin` is `remote`.
    fn project(&self, name: &str, remote: &str) -> io::Result<PathBuf> {
        let path = self.0.join(name);
        fs::create_dir_all(path.join(".agents"))?;
        fs::write(path.join(".agents/egregore.toml"), GITLAB_MANIFEST)?;
        git(&path, &["init", "--quiet"])?;
        git(&path, &["remote", "add", "origin", remote])?;
        git(&path, &["add", "."])?;
        git(&path, &["commit", "--quiet", "-m", "base"])?;
        Ok(path)
    }

    /// Writes a machine config listing `projects` as `(slug, path)` pairs.
    fn machine_config(&self, projects: &[(&str, &Path)]) -> io::Result<PathBuf> {
        let entries: String = projects
            .iter()
            .map(|(repo, path)| format!("[projects.\"{repo}\"]\npath = \"{}\"\n\n", path.display()))
            .collect();
        let path = self.0.join("config.toml");
        fs::write(&path, entries)?;
        Ok(path)
    }

    /// Runs `egregore <args> --config <config> --ledger <scratch ledger>` from `cwd`.
    fn egregore(&self, cwd: &Path, args: &[&str], config: &Path) -> io::Result<Output> {
        isolated::egregore(&self.0)
            .args(args)
            .arg("--config")
            .arg(config)
            .arg("--ledger")
            .arg(self.0.join("ledger.db"))
            .current_dir(cwd)
            .env("PATH", format!("{}:/usr/bin:/bin", self.0.join("bin").display()))
            .env("XDG_STATE_HOME", self.0.join("state"))
            .env("GITLAB_TOKEN", "dummy")
            .env(WINDOW_ENV, open_window(&self.0)?)
            .stdin(Stdio::null())
            .output()
    }

    fn daemon_log(&self) -> io::Result<String> {
        fs::read_to_string(self.0.join("state/egregore/daemon.log"))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

#[test]
fn run_inside_an_unlisted_project_polls_only_that_project() {
    let scratch = Scratch::new().and_then(Scratch::with_no_terminals).expect("scratch");
    let listed = scratch.project("listed", "https://gitlab.example.com/acme/listed.git").expect("listed");
    let widgets = scratch.project("widgets", "https://gitlab.example.com/acme/widgets.git").expect("widgets");
    let config = scratch.machine_config(&[("acme/listed", &listed)]).expect("config");

    let _output = scratch.egregore(&widgets, &["daemon", "serve", "--once"], &config).expect("run egregore");

    let log = scratch.daemon_log().expect("daemon.log");
    assert!(log.contains("[widgets]"), "{log}");
    assert!(!log.contains("[listed]"), "{log}");
}

#[test]
fn a_project_whose_forge_does_not_name_its_default_branch_waits() {
    // Setup
    let scratch = Scratch::new().and_then(Scratch::with_no_terminals).expect("scratch");
    let widgets = scratch.project("widgets", "https://gitlab.example.com/acme/widgets.git").expect("widgets");
    let unnamed = GITLAB_MANIFEST.replace("default_branch = \"main\"\n", "");
    fs::write(widgets.join(".agents/egregore.toml"), unnamed).expect("manifest");
    let config = scratch.machine_config(&[("acme/widgets", &widgets)]).expect("config");

    // Execute
    let output = scratch.egregore(&widgets, &["daemon", "serve", "--once"], &config).expect("run egregore");

    // Assert
    let log = scratch.daemon_log().expect("daemon.log");
    assert!(output.status.success(), "{output:?}");
    assert!(log.contains("Agents cannot work on acme/widgets: its default branch cannot be read"), "{log}");
}

#[test]
fn run_with_all_inside_a_project_polls_the_machine_config_projects() {
    let scratch = Scratch::new().and_then(Scratch::with_no_terminals).expect("scratch");
    let listed = scratch.project("listed", "https://gitlab.example.com/acme/listed.git").expect("listed");
    let widgets = scratch.project("widgets", "https://gitlab.example.com/acme/widgets.git").expect("widgets");
    let config = scratch.machine_config(&[("acme/listed", &listed)]).expect("config");

    let _output = scratch.egregore(&widgets, &["daemon", "serve", "--once", "--all"], &config).expect("run egregore");

    let log = scratch.daemon_log().expect("daemon.log");
    assert!(log.contains("[listed]"), "{log}");
    assert!(!log.contains("[widgets]"), "{log}");
}

#[test]
fn run_outside_any_project_polls_the_machine_config_projects() {
    let scratch = Scratch::new().and_then(Scratch::with_no_terminals).expect("scratch");
    let plain = scratch.0.join("plain");
    fs::create_dir_all(&plain).expect("plain dir");
    let listed = scratch.project("listed", "https://gitlab.example.com/acme/listed.git").expect("listed");
    let config = scratch.machine_config(&[("acme/listed", &listed)]).expect("config");

    let _output = scratch.egregore(&plain, &["daemon", "serve", "--once"], &config).expect("run egregore");

    let log = scratch.daemon_log().expect("daemon.log");
    assert!(log.contains("[listed]"), "{log}");
}

#[test]
fn status_inside_an_unlisted_project_with_an_unreadable_remote_fails_naming_the_remote() {
    let scratch = Scratch::new().expect("scratch");
    let widgets = scratch.project("widgets", "/srv/git/widgets").expect("widgets");
    let config = scratch.machine_config(&[]).expect("config");

    let output = scratch.egregore(&widgets, &["status"], &config).expect("run egregore");

    assert!(!output.status.success());
    let stderr = stderr(&output);
    assert!(stderr.contains("remote `origin` (/srv/git/widgets)"), "{stderr}");
}

#[test]
fn status_with_all_skips_the_project_it_starts_in() {
    let scratch = Scratch::new().expect("scratch");
    let widgets = scratch.project("widgets", "/srv/git/widgets").expect("widgets");
    let config = scratch.machine_config(&[]).expect("config");

    let output = scratch.egregore(&widgets, &["status", "--all"], &config).expect("run egregore");

    let stderr = stderr(&output);
    assert!(!stderr.contains("/srv/git/widgets"), "{stderr}");
    assert!(stderr.contains("hc daemon not running"), "{stderr}");
}

#[test]
fn status_fails_on_a_listed_project_whose_manifest_does_not_load() {
    // Setup
    let scratch = Scratch::new().expect("scratch");
    let listed = scratch.project("listed", "https://gitlab.example.com/acme/listed.git").expect("listed");
    fs::write(listed.join(".agents/egregore.toml"), "poll = 1\n").expect("manifest");
    let config = scratch.machine_config(&[("acme/listed", &listed)]).expect("config");

    // Execute
    let output = scratch.egregore(&scratch.0, &["status", "--all"], &config).expect("run egregore");

    // Assert
    assert!(!output.status.success());
    let stderr = stderr(&output);
    assert!(stderr.contains("unknown field `poll`"), "{stderr}");
}

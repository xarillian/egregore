//! Commits with git through the wrapper a launched agent's terminal starts with, so that the configured hook runs the
//! `egregore` binary.

use crate::isolated;
use crate::support::write_stand_in;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use egregore_contracts::model_attribution::{MODEL_ATTRIBUTION_ENV, ModelAttribution};
use egregore_harness_env::identity::{AgentIdentityConfig, AttributionCheck, ServitorLaunch, wrap_with_identity};

const EGREGORE: &str = env!("CARGO_BIN_EXE_egregore");
const ATTRIBUTED: &str = "Add notes\n\nCo-Authored-By: Claude <noreply@anthropic.com>";

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A git repository with one commit and no hook, beside the agent's home, removed on drop.
struct Checkout {
    home: PathBuf,
    root: PathBuf,
}

impl Checkout {
    fn new() -> io::Result<Self> {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let home = std::env::temp_dir().join(format!("egregore-attribution-{}-{id}", std::process::id()));
        drop(fs::remove_dir_all(&home));
        let root = home.join("project");
        fs::create_dir_all(&root)?;
        let checkout = Self { home, root };
        for args in [
            &["init", "--quiet"][..],
            &["config", "user.name", "Egregore Test"],
            &["config", "user.email", "test@egregore.invalid"],
            &["config", "commit.gpgsign", "false"],
            &["commit", "--quiet", "--allow-empty", "-m", "Start"],
        ] {
            checkout.git(args)?;
        }
        Ok(checkout)
    }

    /// Returns `program` to run in the checkout outside any agent's terminal.
    fn command(&self, program: &str) -> Command {
        let mut command = isolated::binary(program, &self.home);
        command.current_dir(&self.root).env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
        command
    }

    fn git(&self, args: &[&str]) -> io::Result<String> {
        let output = self.command("git").args(args).output()?;
        if !output.status.success() {
            return Err(io::Error::other(String::from_utf8_lossy(&output.stderr).into_owned()));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    /// Returns the two terminals egregore launches agents in.
    fn identities(&self) -> [AgentIdentityConfig; 2] {
        let servitor = ServitorLaunch {
            egregore_bin: PathBuf::from(EGREGORE),
            config_path: None,
            tool_dir: self.home.join("wrappers"),
            search_path: None,
            gh_config_dir: self.home.join("gh"),
            unset_env_vars: Vec::new(),
            preflight: None,
        };
        [AgentIdentityConfig::operator(["FORGEJO_TOKEN"]), AgentIdentityConfig::Servitor(servitor)]
    }

    /// Commits with `message_args`, as an agent in the terminal that `command` wraps would.
    fn commit(&self, command: &[String], message_args: &[&str]) -> io::Result<Output> {
        let (program, args) = command.split_first().ok_or_else(|| io::Error::other("an empty command"))?;
        self.command(program).args(args).args(message_args).output()
    }

    fn head(&self) -> io::Result<String> {
        self.git(&["rev-parse", "HEAD"])
    }
}

impl Drop for Checkout {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.home));
    }
}

fn git_commit() -> Vec<String> {
    ["git", "commit", "--quiet", "--allow-empty"].map(str::to_owned).to_vec()
}

fn refusing() -> AttributionCheck {
    AttributionCheck::Installed { egregore_bin: PathBuf::from(EGREGORE) }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn an_attributed_commit_is_refused_before_it_exists_in_a_repository_with_no_hook_of_its_own() {
    // Setup
    let checkout = Checkout::new().expect("checkout");
    let message_file = checkout.home.join("message");
    fs::write(&message_file, ATTRIBUTED).expect("message file");
    let message_file = message_file.display().to_string();
    let before = checkout.head().expect("head");

    for identity in checkout.identities() {
        let agent = wrap_with_identity(git_commit(), &identity, &refusing()).expect("wrap");

        // Execute
        let typed = checkout.commit(&agent, &["-m", ATTRIBUTED]).expect("git runs");
        let from_file = checkout.commit(&agent, &["-F", &message_file]).expect("git runs");

        // Assert
        for output in [typed, from_file] {
            assert!(!output.status.success());
            let shown = stderr(&output);
            assert!(shown.contains("`Co-Authored-By: Claude <noreply@anthropic.com>`"), "{shown}");
            assert!(shown.contains("`model_attribution = true`"), "{shown}");
        }
        assert_eq!(checkout.head().expect("head"), before);
    }
}

#[test]
fn a_clean_commit_and_one_crediting_a_person_pass_whatever_their_header_says() {
    // Setup
    let checkout = Checkout::new().expect("checkout");
    let person = "Pair on notes\n\nCo-Authored-By: Ada Lovelace <ada@example.com>";

    for identity in checkout.identities() {
        for check in [refusing(), AttributionCheck::Skipped] {
            let agent = wrap_with_identity(git_commit(), &identity, &check).expect("wrap");

            // Execute
            let unconventional = checkout.commit(&agent, &["-m", "Add notes"]).expect("git runs");
            let credited = checkout.commit(&agent, &["-m", person]).expect("git runs");

            // Assert
            assert!(unconventional.status.success(), "{}", stderr(&unconventional));
            assert!(credited.status.success(), "{}", stderr(&credited));
        }
    }
}

#[test]
fn an_agent_allowed_model_attribution_commits_it_even_under_a_hook_inherited_from_its_parent() {
    // Setup
    let checkout = Checkout::new().expect("checkout");

    let [operator, _] = checkout.identities();
    let child = wrap_with_identity(git_commit(), &operator, &AttributionCheck::Skipped).expect("wrap");
    let under_parent = wrap_with_identity(child.clone(), &operator, &refusing()).expect("wrap");

    // Execute
    let alone = checkout.commit(&child, &["-m", ATTRIBUTED]).expect("git runs");
    let inherited = checkout.commit(&under_parent, &["-m", ATTRIBUTED]).expect("git runs");

    // Assert
    assert!(alone.status.success(), "{}", stderr(&alone));
    assert!(inherited.status.success(), "{}", stderr(&inherited));
}

#[test]
fn the_repositorys_own_commit_msg_hook_runs_beside_the_check() {
    // Setup
    let checkout = Checkout::new().expect("checkout");
    let ran = checkout.home.join("ran");
    let script = format!("echo ran >> '{}'", ran.display());
    write_stand_in(&checkout.root.join(".githooks/commit-msg"), &script).expect("repository hook");
    checkout.git(&["config", "core.hooksPath", ".githooks"]).expect("hooks path");
    let [operator, _] = checkout.identities();
    let agent = wrap_with_identity(git_commit(), &operator, &refusing()).expect("wrap");

    // Execute
    let clean = checkout.commit(&agent, &["-m", "Add notes"]).expect("git runs");
    let attributed = checkout.commit(&agent, &["-m", ATTRIBUTED]).expect("git runs");

    // Assert
    assert!(clean.status.success(), "{}", stderr(&clean));
    assert!(!attributed.status.success(), "the check still refuses");
    assert!(fs::read_to_string(ran).is_ok_and(|log| log.starts_with("ran")), "the repository's hook ran");
}

#[test]
fn git_configuration_the_terminal_already_carries_still_applies_beside_the_check() {
    // Setup
    let checkout = Checkout::new().expect("checkout");
    let [operator, _] = checkout.identities();
    let agent = wrap_with_identity(git_commit(), &operator, &refusing()).expect("wrap");
    let mut inherited = vec!["/usr/bin/env".to_owned()];
    inherited.extend(
        ["GIT_CONFIG_COUNT=1", "GIT_CONFIG_KEY_0=user.name", "GIT_CONFIG_VALUE_0=Inherited Name"].map(str::to_owned),
    );
    inherited.extend(agent);

    // Execute
    let clean = checkout.commit(&inherited, &["-m", "Add notes"]).expect("git runs");
    let attributed = checkout.commit(&inherited, &["-m", ATTRIBUTED]).expect("git runs");

    // Assert
    assert!(clean.status.success(), "{}", stderr(&clean));
    assert!(!attributed.status.success(), "the check still refuses");
    assert_eq!(checkout.git(&["log", "-1", "--format=%an"]).expect("author"), "Inherited Name");
}

#[test]
fn the_commit_msg_hook_refuses_attribution_in_a_message_file_and_in_a_payload_unless_the_terminal_allows_it() {
    // Setup
    let checkout = Checkout::new().expect("checkout");
    let message_file = checkout.home.join("message");
    fs::write(&message_file, ATTRIBUTED).expect("message file");
    let message_file = message_file.display().to_string();
    let payload = serde_json::json!({ "message": ATTRIBUTED }).to_string();
    let hook = |argument: &str, attribution: ModelAttribution| {
        checkout
            .command(EGREGORE)
            .args(["hook", "claude", "commit-msg", argument])
            .env(MODEL_ATTRIBUTION_ENV, attribution.env_value())
            .output()
            .expect("hook runs")
    };

    // Execute
    let refused = [&message_file, &payload].map(|argument| hook(argument, ModelAttribution::Refused));
    let allowed = hook(&message_file, ModelAttribution::Allowed);

    // Assert
    for output in refused {
        assert!(!output.status.success());
        let shown = stderr(&output);
        assert!(shown.contains("`Co-Authored-By: Claude <noreply@anthropic.com>`"), "{shown}");
    }
    assert!(!stderr(&allowed).contains("carries model attribution"), "{}", stderr(&allowed));
}

#[test]
fn diagnose_names_the_version_of_the_git_that_runs_the_commit_check() {
    // Setup
    let checkout = Checkout::new().expect("checkout");
    let version = checkout.git(&["--version"]).expect("git version");

    // Execute
    let output = checkout.command(EGREGORE).arg("diagnose").output().expect("diagnose runs");

    // Assert
    let printed = String::from_utf8_lossy(&output.stdout);
    let line = printed.lines().find(|line| line.contains("git-version")).expect("a git-version line");
    assert!(line.contains(&version), "{line}");
}

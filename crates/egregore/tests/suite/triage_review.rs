//! Runs `egregore triage review` where no forge answers: dry runs on a working tree, and runs that cannot reach one.

use crate::isolated;
use crate::support;

use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use egregore_contracts::model_attribution::{MODEL_ATTRIBUTION_ENV, ModelAttribution};
use egregore_factory_rules::triage::summary::ALLOWED_BY_SETTING;
use egregore_test_support::write_executable;

/// A git checkout with a change for issue 12 on a feature branch, plus a machine config whose default model is a
/// `chorus-decide` that always fails, so a run that reached a classifier could not exit 0 or 1.
static NEXT_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct Checkout {
    root: PathBuf,
}

impl Checkout {
    fn new(name: &str, manifest: &str) -> io::Result<Self> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?.as_nanos();
        let checkout = Self {
            root: std::env::temp_dir().join(format!(
                "egregore-cli-review-{name}-{nanos}-{}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            )),
        };
        checkout.write("repo/.agents/egregore.toml", manifest)?;
        checkout.write("repo/.agents/protected", "Cargo.toml\n")?;
        checkout.write("repo/Cargo.toml", "[package]\nname = \"demo\"\n")?;
        checkout.write("repo/src/lib.rs", "pub fn ok() -> u8 { 1 }\n")?;
        checkout.git(&["init", "--quiet", "--initial-branch=main"])?;
        checkout.git(&["add", "--all"])?;
        checkout.git(&["commit", "--quiet", "-m", "base"])?;
        checkout.git(&["checkout", "--quiet", "-b", "egregore/12-update-ok"])?;
        checkout.write("repo/src/lib.rs", "pub fn ok() -> u8 { 2 }\n")?;
        checkout.write("model.gguf", "weights")?;
        write_executable(&checkout.root.join("chorus-decide"), "#!/bin/sh\necho 'no model in tests' >&2\nexit 3\n")?;
        let machine = format!(
            "[decision]\ndefault = \"fake\"\n[decision.models.fake]\npath = \"{}\"\ncommand = [\"{}\"]\n",
            checkout.root.join("model.gguf").display(),
            checkout.root.join("chorus-decide").display()
        );
        checkout.write("config.toml", &machine)?;
        Ok(checkout)
    }

    fn write(&self, rel: &str, content: &str) -> io::Result<()> {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content)
    }

    fn git(&self, args: &[&str]) -> io::Result<()> {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=Egregore Test",
                "-c",
                "user.email=test@egregore.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            // An agent running these tests carries a git hook that refuses the attributed commits they make.
            .env_remove("GIT_CONFIG_COUNT")
            .current_dir(self.root.join("repo"))
            .status()?;
        if status.success() { Ok(()) } else { Err(io::Error::other(format!("git {} failed", args.join(" ")))) }
    }

    /// Runs the dry run with a GitHub token that reaches nothing.
    fn dry_run(&self, extra: &[&str]) -> io::Result<Output> {
        self.triage_review()?.arg("--dry-run").args(extra).env("GH_TOKEN", "unused").output()
    }

    /// Builds `egregore triage review` on the checkout with no forge credentials, no `gh` login, no Jev key, and the
    /// machine config.
    fn triage_review(&self) -> io::Result<Command> {
        let path = support::gh_on_path(&self.root.join("fake-bin"), "exit 1")?;
        let mut command = isolated::egregore(&self.root);
        command
            .args(["triage", "review", "xarillian/demo", "--repo-path"])
            .arg(self.root.join("repo"))
            .arg("--config")
            .arg(self.root.join("config.toml"))
            .env("PATH", path)
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("LINEAR_API_KEY")
            .env_remove("LINEAR_CLIENT_ID")
            .env_remove("LINEAR_CLIENT_SECRET")
            .env_remove("TYPESAFE_API_KEY");
        Ok(command)
    }
}

impl Drop for Checkout {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.root));
    }
}

fn report(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

const LOCAL: &str = "default_branch = \"main\"\n[classifier]\nbackend = \"local\"\n";
const NO_CLASSIFIER: &str = "default_branch = \"main\"\n[classifier]\nbackend = \"none\"\n";

#[test]
fn local_project_refuses_jev_with_an_error_exit() {
    let checkout = Checkout::new("refuse-jev", LOCAL).expect("checkout");

    let output = checkout.dry_run(&["--decision-model", "jev"]).expect("run dry run");

    assert_eq!(output.status.code(), Some(2), "{}", report(&output));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--decision-model jev is refused"), "{}", report(&output));
}

#[test]
fn uncommitted_protected_edit_exits_one_without_reaching_the_model() {
    let checkout = Checkout::new("protected", LOCAL).expect("checkout");
    checkout.write("repo/Cargo.toml", "[package]\nname = \"renamed\"\n").expect("protected edit");

    let output = checkout.dry_run(&[]).expect("run dry run");

    assert_eq!(output.status.code(), Some(1), "{}", report(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.starts_with("Dry run on the working tree"), "{stdout}");
    assert!(stdout.contains("[FAIL] fixed rules          changes protected files: Cargo.toml"), "{stdout}");
}

#[test]
fn change_passing_fixed_rules_exits_zero_when_no_classifier_runs() {
    let checkout = Checkout::new("fixed-only", NO_CLASSIFIER).expect("checkout");

    let output = checkout.dry_run(&[]).expect("run dry run");

    assert_eq!(output.status.code(), Some(0), "{}", report(&output));
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("Verdict: May merge on its own (fixed rules only)"),
        "{}",
        report(&output)
    );
}

#[test]
fn a_session_allowed_model_attribution_is_told_which_lines_the_dry_run_let_through() {
    // Setup
    let checkout = Checkout::new("attribution-allowed", NO_CLASSIFIER).expect("checkout");
    checkout
        .git(&["commit", "--quiet", "-am", "feat: return 2\n\nCo-Authored-By: Claude <noreply@anthropic.com>"])
        .expect("attributed commit");

    // Execute
    let output = checkout
        .triage_review()
        .expect("command")
        .arg("--dry-run")
        .env("GH_TOKEN", "unused")
        .env(MODEL_ATTRIBUTION_ENV, ModelAttribution::Allowed.env_value())
        .output()
        .expect("run dry run");

    // Assert
    assert_eq!(output.status.code(), Some(0), "{}", report(&output));
    let printed = String::from_utf8_lossy(&output.stdout);
    let mut lines = printed.lines().skip_while(|line| *line != ALLOWED_BY_SETTING).skip(1);
    let named = lines.next().expect("an allowed line");
    assert!(named.ends_with(": Co-Authored-By: Claude <noreply@anthropic.com>"), "{named}");
}

#[test]
fn publishing_without_forge_credentials_fails() {
    let checkout = Checkout::new("no-credentials", NO_CLASSIFIER).expect("checkout");

    let output = checkout.triage_review().expect("command").args(["--pr", "1"]).output().expect("run triage review");

    assert_eq!(output.status.code(), Some(1), "{}", report(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no GitHub token: set GH_TOKEN or GITHUB_TOKEN"),
        "{}",
        report(&output)
    );
}

#[test]
fn change_naming_no_issue_holds_without_tracker_credentials() {
    let manifest = "default_branch = \"main\"\n[tracker]\nkind = \"linear\"\nteam_key = \"ENG\"\n[classifier]\nbackend = \"local\"\n";
    let checkout = Checkout::new("no-issue-linear", manifest).expect("checkout");

    let output = checkout.triage_review().expect("command").arg("--dry-run").output().expect("run dry run");

    assert_eq!(output.status.code(), Some(1), "{}", report(&output));
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("[FAIL] fixed rules          names no tracked issue"),
        "{}",
        report(&output)
    );
}

#[test]
fn a_dry_run_ignores_the_machine_configs_defaults_as_ci_does() {
    // Setup
    let checkout = Checkout::new("no-defaults", NO_CLASSIFIER).expect("checkout");
    let machine = fs::read_to_string(checkout.root.join("config.toml")).expect("machine config");
    let defaults = "[defaults.review]\nmax_diff_lines = 1\nsize_exclude = []\n";
    checkout.write("config.toml", &format!("{machine}{defaults}")).expect("defaults");

    // Execute
    let output = checkout.dry_run(&[]).expect("run dry run");

    // Assert
    assert_eq!(output.status.code(), Some(0), "{}", report(&output));
}

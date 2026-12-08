//! Runs `egregore triage review` where no forge answers: dry runs on a working tree, and runs that cannot reach one.

mod support;

use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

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
        checkout.write("chorus-decide", "#!/bin/sh\necho 'no model in tests' >&2\nexit 3\n")?;
        make_executable(&checkout.root.join("chorus-decide"))?;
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
            .current_dir(self.root.join("repo"))
            .status()?;
        if status.success() { Ok(()) } else { Err(io::Error::other(format!("git {} failed", args.join(" ")))) }
    }

    /// Runs the dry run with a GitHub token that reaches nothing.
    fn dry_run(&self, extra: &[&str]) -> io::Result<Output> {
        support::run(self.triage_review()?.arg("--dry-run").args(extra).env("GH_TOKEN", "unused"))
    }

    /// Builds `egregore triage review` on the checkout with no forge credentials, no `gh` login, no Jev key, and the
    /// machine config.
    fn triage_review(&self) -> io::Result<Command> {
        let path = support::gh_on_path(&self.root.join("fake-bin"), "exit 1")?;
        let mut command = Command::new(env!("CARGO_BIN_EXE_egregore"));
        command
            .args(["triage", "review", "xarillian/demo", "--repo-path"])
            .arg(self.root.join("repo"))
            .arg("--config")
            .arg(self.root.join("config.toml"))
            .env("XDG_CONFIG_HOME", self.root.join("xdg"))
            .env("HOME", &self.root)
            .env("PATH", path)
            .env_remove("XDG_STATE_HOME")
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

#[cfg(unix)]
fn make_executable(path: &std::path::Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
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
fn publishing_without_forge_credentials_fails() {
    let checkout = Checkout::new("no-credentials", NO_CLASSIFIER).expect("checkout");

    let output =
        support::run(checkout.triage_review().expect("command").args(["--pr", "1"])).expect("run triage review");

    assert_eq!(output.status.code(), Some(1), "{}", report(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("set GH_TOKEN or GITHUB_TOKEN, or log in with `gh auth login`"),
        "{}",
        report(&output)
    );
}

#[test]
fn change_naming_no_issue_holds_without_tracker_credentials() {
    let manifest = "default_branch = \"main\"\n[tracker]\nkind = \"linear\"\nteam_key = \"ENG\"\n[classifier]\nbackend = \"local\"\n";
    let checkout = Checkout::new("no-issue-linear", manifest).expect("checkout");

    let output = support::run(checkout.triage_review().expect("command").arg("--dry-run")).expect("run dry run");

    assert_eq!(output.status.code(), Some(1), "{}", report(&output));
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("[FAIL] fixed rules          names no tracked issue"),
        "{}",
        report(&output)
    );
}

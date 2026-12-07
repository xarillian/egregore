//! Runs the `egregore lint` binary against a temporary checkout judged by a fake local decision model.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

const LINT: &str =
    "instructions: Does a comment restate the code?\ncriteria:\n  clean: No.\n  restates: Yes.\nmerges_on: [clean]\n";

/// A git checkout of a `backend = "local"` project with one lint and an uncommitted change, plus a machine config
/// whose default model is a fake `chorus-decide` running `decide`.
struct Checkout {
    root: PathBuf,
}

impl Checkout {
    fn new(name: &str, decide: &str) -> io::Result<Self> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?.as_nanos();
        let root = std::env::temp_dir().join(format!("egregore-cli-lint-{name}-{nanos}"));
        let checkout = Self { root };
        checkout.write("repo/.agents/egregore.toml", "[classifier]\nbackend = \"local\"\n")?;
        checkout.write("repo/.agents/lints/comments.yml", LINT)?;
        checkout.write("repo/src/lib.rs", "pub fn base() {}\n")?;
        checkout.git(&["init", "--quiet", "--initial-branch=main"])?;
        checkout.git(&["add", "--all"])?;
        checkout.git(&["commit", "--quiet", "-m", "base"])?;
        checkout.git(&["update-ref", "refs/remotes/origin/main", "HEAD"])?;
        checkout.write("repo/src/lib.rs", "pub fn base() {}\n// returns nothing\n")?;
        checkout.write("model.gguf", "weights")?;
        checkout.write("chorus-decide", &format!("#!/bin/sh\ncat > /dev/null\n{decide}\n"))?;
        make_executable(&checkout.root.join("chorus-decide"))?;
        let machine = format!(
            "[decision]\ndefault = \"fake\"\n[decision.models.fake]\npath = \"{}\"\ncommand = [\"{}\"]\n",
            checkout.root.join("model.gguf").display(),
            checkout.root.join("chorus-decide").display()
        );
        checkout.write("config.toml", &machine)?;
        checkout.write("xdg/egregore/config.toml", &machine)?;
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

    /// Runs `egregore lint` with no Jev key in reach, so a run that tried Jev could not pass.
    fn lint(&self, extra: &[&str]) -> io::Result<Output> {
        Command::new(env!("CARGO_BIN_EXE_egregore"))
            .args(["lint", "--repo-path"])
            .arg(self.root.join("repo"))
            .arg("--config")
            .arg(self.root.join("config.toml"))
            .args(extra)
            .env_remove("TYPESAFE_API_KEY")
            .output()
    }
}

impl Checkout {
    /// Runs the Claude `preflight` hook on a valid body, with the fake model as the machine default, since the hook
    /// takes no `--config`.
    fn preflight_hook(&self) -> io::Result<Output> {
        let payload = serde_json::json!({
            "cwd": self.root.join("repo"),
            "head_ref": "egregore/9-feature",
            "body": "Closes #9\n\n# Description\nAdd a feature.\n\n## Differences from the issue\nNone.\n\n# Reversion\nRevert the merge commit.\n",
        });
        Command::new(env!("CARGO_BIN_EXE_egregore"))
            .args(["hook", "claude", "preflight"])
            .arg(payload.to_string())
            .env("XDG_CONFIG_HOME", self.root.join("xdg"))
            .env("HOME", &self.root)
            .env_remove("TYPESAFE_API_KEY")
            .output()
    }
}

impl Drop for Checkout {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.root));
    }
}

#[cfg(unix)]
fn make_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

fn answering(clean: f64) -> String {
    format!(
        "echo '{{\"answers\":{{\"comments\":{{\"choice\":\"clean\",\"probabilities\":{{\"clean\":{clean},\"restates\":{}}}}}}}}}'",
        1.0 - clean
    )
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn passing_lints_exit_zero_judged_by_the_local_model() {
    let checkout = Checkout::new("pass", &answering(0.9)).expect("checkout");

    let output = checkout.lint(&[]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(0), "{}{}", stdout(&output), stderr(&output));
    assert!(stdout(&output).contains("[PASS] comments             clean; passing choices 0.90"), "{}", stdout(&output));
    assert!(stdout(&output).contains("judged by chorus:fake"), "{}", stdout(&output));
}

#[test]
fn failing_lint_exits_one() {
    let checkout = Checkout::new("fail", &answering(0.2)).expect("checkout");

    let output = checkout.lint(&[]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(1), "{}{}", stdout(&output), stderr(&output));
    assert!(
        stdout(&output).contains("[FAIL] comments             clean; passing choices 0.20, needs 0.80"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn model_failure_exits_two_rather_than_failing_a_lint() {
    let checkout = Checkout::new("model-error", "echo 'model would not load' >&2\nexit 3").expect("checkout");

    let output = checkout.lint(&[]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(2), "{}{}", stdout(&output), stderr(&output));
    assert!(stderr(&output).starts_with("Error: "), "{}", stderr(&output));
    assert!(stdout(&output).is_empty(), "{}", stdout(&output));
}

#[test]
fn local_project_refuses_jev_with_an_error_exit() {
    let checkout = Checkout::new("refuse-jev", &answering(0.9)).expect("checkout");

    let output = checkout.lint(&["--decision-model", "jev"]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(2), "{}{}", stdout(&output), stderr(&output));
    assert!(stderr(&output).contains("--decision-model jev is refused"), "{}", stderr(&output));
}

#[test]
fn checkout_without_lints_exits_zero_saying_so() {
    let checkout = Checkout::new("no-lints", "exit 3").expect("checkout");
    fs::remove_dir_all(checkout.root.join("repo/.agents/lints")).expect("remove lints");

    let output = checkout.lint(&[]).expect("run egregore lint");

    assert_eq!(output.status.code(), Some(0), "{}{}", stdout(&output), stderr(&output));
    assert!(stdout(&output).contains("no .agents/lints/ directory"), "{}", stdout(&output));
}

#[test]
fn preflight_hook_refuses_a_pull_request_whose_lint_fails() {
    let checkout = Checkout::new("hook-fail", &answering(0.2)).expect("checkout");

    let output = checkout.preflight_hook().expect("run preflight hook");

    assert_eq!(output.status.code(), Some(2), "{}{}", stdout(&output), stderr(&output));
    assert!(
        stderr(&output).contains("[FAIL] comments             clean; passing choices 0.20, needs 0.80"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn preflight_hook_allows_a_pull_request_whose_lints_pass() {
    let checkout = Checkout::new("hook-pass", &answering(0.9)).expect("checkout");

    let output = checkout.preflight_hook().expect("run preflight hook");

    assert_eq!(output.status.code(), Some(0), "{}{}", stdout(&output), stderr(&output));
}

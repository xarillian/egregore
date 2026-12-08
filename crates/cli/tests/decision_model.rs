//! Runs `egregore triage` as a subprocess to check which decision model it chooses.
//!
//! Each run stops before any network call, so the error it stops on shows which classifier was built: Jev needs
//! `TYPESAFE_API_KEY`, while a local model needs nothing and lets triage go on to ask for a GitHub token.

mod support;

use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Output};

const NEEDS_JEV_KEY: &str = "TYPESAFE_API_KEY must be set";
const NEEDS_GITHUB_TOKEN: &str = "set GH_TOKEN or GITHUB_TOKEN, or log in with `gh auth login`";

/// Holds a project checkout and machine config unique to one test, removed on drop even when the test fails.
struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn new(name: &str, classifier: &str) -> io::Result<Self> {
        let path = env::temp_dir().join(format!("egregore-cli-{name}-{}", std::process::id()));
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        fs::create_dir_all(path.join(".agents"))?;
        fs::write(path.join(".agents/egregore.toml"), format!("default_branch = \"main\"\n{classifier}"))?;
        let machine = format!(
            "[decision]\ndefault = \"t-decision\"\n\n[decision.models.t-decision]\npath = \"{}\"\n",
            path.join("t-decision.gguf").display()
        );
        fs::write(path.join("config.toml"), machine)?;
        Ok(Self { path })
    }

    /// Runs `egregore triage issue` against this checkout with no credentials in the environment or the `gh` login.
    fn triage_issue(&self, extra: &[&str]) -> io::Result<Output> {
        let path = support::gh_on_path(&self.path.join("fake-bin"), "exit 1")?;
        let mut command = Command::new(env!("CARGO_BIN_EXE_egregore"));
        command
            .args(["triage", "issue", "acme/widgets", "7", "--repo-path"])
            .arg(&self.path)
            .arg("--config")
            .arg(self.path.join("config.toml"))
            .args(extra)
            .env("PATH", path)
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("TYPESAFE_API_KEY");
        support::run(&mut command)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _cleanup: io::Result<()> = fs::remove_dir_all(&self.path);
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn machine_default_picks_the_local_model_for_a_silent_project() {
    let dir = ScratchDir::new("decision-default", "").expect("scratch dir");

    let output = dir.triage_issue(&[]).expect("run egregore");

    assert!(!output.status.success());
    assert!(stderr(&output).contains(NEEDS_GITHUB_TOKEN), "{}", stderr(&output));
}

#[test]
fn decision_model_flag_beats_the_machine_default() {
    let dir = ScratchDir::new("decision-flag", "").expect("scratch dir");

    let output = dir.triage_issue(&["--decision-model", "jev"]).expect("run egregore");

    assert!(!output.status.success());
    assert!(stderr(&output).contains(NEEDS_JEV_KEY), "{}", stderr(&output));
}

#[test]
fn project_that_names_its_backend_beats_the_machine_default() {
    let dir = ScratchDir::new("decision-project", "\n[classifier]\nbackend = \"jev\"\n").expect("scratch dir");

    let output = dir.triage_issue(&[]).expect("run egregore");

    assert!(!output.status.success());
    assert!(stderr(&output).contains(NEEDS_JEV_KEY), "{}", stderr(&output));
}

#[test]
fn unknown_decision_model_names_the_known_ones() {
    let dir = ScratchDir::new("decision-unknown", "").expect("scratch dir");

    let output = dir.triage_issue(&["--decision-model", "t-decison"]).expect("run egregore");

    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("unknown decision model `t-decison`; known models: jev, t-decision"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn doctor_fails_a_local_model_whose_file_is_missing() {
    let dir = ScratchDir::new("decision-doctor", "").expect("scratch dir");

    let output = Command::new(env!("CARGO_BIN_EXE_egregore"))
        .args(["diagnose", "--repo-path"])
        .arg(&dir.path)
        .arg("--config")
        .arg(dir.path.join("config.toml"))
        .output()
        .expect("run egregore");

    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let missing =
        format!("[FAIL] decision:t-decision  model file {} is missing", dir.path.join("t-decision.gguf").display());
    assert!(stdout.contains(&missing), "{stdout}");
}

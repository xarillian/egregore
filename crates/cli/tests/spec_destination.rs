//! Runs `egregore spec submit` and `egregore diagnose` as subprocesses against projects whose `[spec]` destination is
//! right or wrong.

mod isolated;

use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Output};

/// Holds a git checkout unique to one test and removes it on drop, even when the test fails.
struct Project(PathBuf);

impl Project {
    fn new(name: &str, spec_table: &str) -> io::Result<Self> {
        let path = env::temp_dir().join(format!("egregore-cli-spec-destination-{name}-{}", std::process::id()));
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        fs::create_dir_all(path.join(".agents"))?;
        fs::write(path.join(".agents/egregore.toml"), format!("[spec]\nenabled = true\n{spec_table}"))?;
        fs::write(path.join("spec.md"), "1. Do the thing.\n")?;
        for args in [&["init", "--quiet"][..], &["remote", "add", "origin", "https://github.com/acme/app.git"]] {
            let status = Command::new("git").args(args).current_dir(&path).status()?;
            assert!(status.success(), "git {args:?}");
        }
        Ok(Self(path))
    }

    fn egregore(&self, args: &[&str]) -> io::Result<Output> {
        let mut command = isolated::egregore(&self.0);
        command.args(args).current_dir(&self.0).env("GH_TOKEN", "token");
        command.output()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _cleanup: io::Result<()> = fs::remove_dir_all(&self.0);
    }
}

fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

#[test]
fn spec_submit_refuses_a_file_destination_without_a_dir_and_writes_nothing() {
    let project = Project::new("no-dir", "destination = \"file\"\n").expect("project");

    let output = project.egregore(&["spec", "submit", "21", "--file", "spec.md"]).expect("run egregore");

    assert!(!output.status.success(), "{output:?}");
    assert!(text(&output).contains("spec.dir is required when spec.destination is \"file\""), "{}", text(&output));
    assert!(!project.0.join("docs").exists());
}

#[test]
fn spec_submit_refuses_an_absolute_dir() {
    let project = Project::new("absolute-dir", "destination = \"both\"\ndir = \"/tmp/specs\"\n").expect("project");

    let output = project.egregore(&["spec", "submit", "21", "--file", "spec.md"]).expect("run egregore");

    assert!(!output.status.success(), "{output:?}");
    assert!(text(&output).contains("spec.dir must be relative to the main checkout"), "{}", text(&output));
}

#[test]
fn diagnose_reports_where_specs_go_and_fails_the_manifest_for_an_unknown_destination() {
    let good = Project::new("diagnose-good", "destination = \"both\"\ndir = \"docs/specs\"\n").expect("project");
    let bad = Project::new("diagnose-bad", "destination = \"wiki\"\n").expect("project");

    let reported = text(&good.egregore(&["diagnose"]).expect("diagnose good"));
    let refused = text(&bad.egregore(&["diagnose"]).expect("diagnose bad"));

    assert!(
        reported.contains("spec") && reported.contains("enabled; destination issue and file in docs/specs"),
        "{reported}"
    );
    assert!(refused.contains("spec.destination must be \"issue\", \"file\", or \"both\""), "{refused}");
}

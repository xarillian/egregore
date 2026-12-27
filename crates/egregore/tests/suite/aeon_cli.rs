use crate::isolated;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Output;

/// Holds a scratch home unique to one test, removed on drop even when the test fails.
struct ScratchHome(PathBuf);

impl ScratchHome {
    fn new(name: &str) -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!("egregore-{name}-{}", std::process::id()));
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn egregore(&self, args: &[&str]) -> io::Result<Output> {
        isolated::egregore(&self.0).args(args).current_dir(&self.0).output()
    }
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

const REMOVED_DEMIURGE_HARNESS: &str = "[demiurge]\nharness = \"pi\"\n";

#[test]
fn cli_exposes_spec_review_decisions_record_and_diagnose_fails_on_a_removed_demiurge_key() {
    // Setup
    let home = ScratchHome::new("diagnose-pi").expect("scratch home");
    let cfg_path = home.0.join("daemon.toml");
    fs::write(&cfg_path, REMOVED_DEMIURGE_HARNESS).expect("write cfg");

    // Execute
    let spec_help = home.egregore(&["spec", "review", "--help"]).expect("spec review help");
    let rec_help = home.egregore(&["divine", "record", "--help"]).expect("record help");
    let diag = home.egregore(&["diagnose", "--config", &cfg_path.display().to_string()]).expect("diagnose");

    // Assert

    assert!(spec_help.status.success());
    let spec_out = String::from_utf8_lossy(&spec_help.stdout);
    assert!(spec_out.contains("--approve") && spec_out.contains("--revise"), "{spec_out}");

    assert!(rec_help.status.success());
    let rec_out = String::from_utf8_lossy(&rec_help.stdout);
    assert!(rec_out.contains("--question") && rec_out.contains("--answer"), "{rec_out}");

    assert!(!diag.status.success(), "diagnose must fail on a removed key");
    let diag_out = String::from_utf8_lossy(&diag.stdout);
    assert!(diag_out.contains("[FAIL] machine-config") && diag_out.contains("egregore config migrate"), "{diag_out}");
}

#[test]
fn diagnose_without_config_reads_the_machine_config_in_its_scratch_home() {
    // Setup
    let home = ScratchHome::new("diagnose-scratch-home").expect("scratch home");
    fs::create_dir_all(home.0.join(".config/egregore")).expect("config dir");
    fs::write(home.0.join(".config/egregore/config.toml"), REMOVED_DEMIURGE_HARNESS).expect("write cfg");

    // Execute
    let diag = home.egregore(&["diagnose"]).expect("diagnose");

    // Assert
    let diag_out = String::from_utf8_lossy(&diag.stdout);
    assert!(diag_out.contains("[FAIL] machine-config"), "{diag_out}");
}

#[test]
fn help_includes_brief_explainer_and_commands() {
    let home = ScratchHome::new("help-explainer").expect("scratch home");

    let help = home.egregore(&["--help"]).expect("help");

    assert!(help.status.success());
    let out = String::from_utf8_lossy(&help.stdout);
    assert!(out.contains("Egregore is a software factory for agent-driven development"), "{out}");
    assert!(out.contains("Usage: egregore"), "{out}");
}

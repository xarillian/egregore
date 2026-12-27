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
fn diagnose_fails_on_a_removed_demiurge_key() {
    // Setup
    let home = ScratchHome::new("diagnose-pi").expect("scratch home");
    let cfg_path = home.0.join("daemon.toml");
    fs::write(&cfg_path, REMOVED_DEMIURGE_HARNESS).expect("write cfg");

    // Execute
    let diag = home.egregore(&["diagnose", "--config", &cfg_path.display().to_string()]).expect("diagnose");

    // Assert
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

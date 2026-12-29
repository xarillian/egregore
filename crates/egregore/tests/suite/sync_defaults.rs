//! Runs `egregore sync` over the machine config's `[defaults]`.

use crate::isolated;

use std::fs;

#[test]
fn sync_writes_the_triage_environment_the_machine_config_defaults_to() {
    // Setup
    let home = std::env::temp_dir().join(format!("egregore-sync-defaults-{}", std::process::id()));
    drop(fs::remove_dir_all(&home));
    let config = home.join(".config/egregore");
    fs::create_dir_all(&config).expect("config directory");
    fs::write(config.join("config.toml"), "[defaults.triage]\nenvironment = \"Prod\"\n").expect("machine config");
    let repo = home.join("app");
    fs::create_dir_all(repo.join(".agents")).expect("manifest directory");
    fs::write(repo.join(".agents/egregore.toml"), "[review]\nruns = \"ci\"\n").expect("manifest");

    // Execute
    let synced = isolated::egregore(&home).args(["sync", "--workflows-only", "--repo-path"]).arg(&repo).output();

    // Assert
    let synced = synced.expect("sync");
    assert!(synced.status.success(), "{}", String::from_utf8_lossy(&synced.stderr));
    let stub = fs::read_to_string(repo.join(".github/workflows/egregore.yml")).expect("workflow stub");
    drop(fs::remove_dir_all(&home));
    assert!(stub.contains("environment: \"Prod\""), "{stub}");
}

#[test]
fn sync_writes_no_workflow_for_a_project_that_the_daemon_judges() {
    // Setup
    let home = std::env::temp_dir().join(format!("egregore-sync-daemon-{}", std::process::id()));
    drop(fs::remove_dir_all(&home));
    let repo = home.join("app");
    fs::create_dir_all(repo.join(".agents")).expect("manifest directory");
    fs::write(repo.join(".agents/egregore.toml"), "").expect("manifest");

    // Execute
    let synced = isolated::egregore(&home).args(["sync", "--workflows-only", "--repo-path"]).arg(&repo).output();

    // Assert
    let synced = synced.expect("sync");
    let wrote_workflow = repo.join(".github").exists();
    drop(fs::remove_dir_all(&home));
    assert!(synced.status.success(), "{}", String::from_utf8_lossy(&synced.stderr));
    assert!(!wrote_workflow);
    let said = String::from_utf8_lossy(&synced.stdout);
    assert!(said.contains("Review workflow: skipped"), "{said}");
}

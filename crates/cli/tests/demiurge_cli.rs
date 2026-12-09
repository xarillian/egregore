use std::fs;
use std::process::Command;

#[test]
fn cli_exposes_spec_review_decisions_record_and_diagnose_fails_on_pi_without_models() {
    let bin = env!("CARGO_BIN_EXE_egregore");

    let spec_help = Command::new(bin).args(["spec", "review", "--help"]).output().expect("spec review help");
    assert!(spec_help.status.success());
    let spec_out = String::from_utf8_lossy(&spec_help.stdout);
    assert!(spec_out.contains("--approve") && spec_out.contains("--revise"), "{spec_out}");

    let rec_help = Command::new(bin).args(["decisions", "record", "--help"]).output().expect("record help");
    assert!(rec_help.status.success());
    let rec_out = String::from_utf8_lossy(&rec_help.stdout);
    assert!(rec_out.contains("--question") && rec_out.contains("--answer"), "{rec_out}");

    let dir = std::env::temp_dir().join(format!("egregore-diagnose-pi-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("mkdir");
    let cfg_path = dir.join("daemon.toml");
    fs::write(&cfg_path, "[demiurge]\nharness = \"pi\"\n").expect("write cfg");
    let diag =
        Command::new(bin).args(["diagnose", "--config", &cfg_path.display().to_string()]).output().expect("diagnose");
    drop(fs::remove_dir_all(&dir));

    assert!(!diag.status.success(), "diagnose must fail when pi has no [demiurge.models]");
    let diag_out = String::from_utf8_lossy(&diag.stdout);
    assert!(diag_out.contains("[FAIL] demiurge"), "{diag_out}");
}

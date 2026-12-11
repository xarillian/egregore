mod isolated;

use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Output;

/// Holds a scratch home outside any git checkout, with a machine config and a manifest in it.
struct ScratchHome(PathBuf);

impl ScratchHome {
    fn new(name: &str) -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!("egregore-{name}-{}", std::process::id()));
        drop(fs::remove_dir_all(&path));
        fs::create_dir_all(path.join(".config/egregore"))?;
        Ok(Self(path))
    }

    fn show(&self, args: &[&str]) -> io::Result<Output> {
        let manifest = self.0.join("egregore.toml");
        isolated::egregore(&self.0)
            .args(["config", "show"])
            .args(args)
            .arg("--manifest")
            .arg(manifest)
            .current_dir(&self.0)
            .output()
    }
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

const MACHINE: &str = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"opus\"\n\n\
                       [demiurge]\neffort = \"low\"\n\n\
                       [[role_slots]]\nrole = \"demiurge\"\nharness = \"claude\"\nmodel = \"sonnet\"\n\
                       daytime_slots = 1\nnighttime_slots = 1\n";

#[test]
fn show_names_the_demiurge_chain_and_where_each_value_comes_from() {
    // Setup
    let home = ScratchHome::new("config-show").expect("scratch home");
    fs::write(home.0.join(".config/egregore/config.toml"), MACHINE).expect("machine config");
    fs::write(home.0.join("egregore.toml"), "[review]\nmax_diff_lines = 900\n").expect("manifest");

    // Execute
    let demiurge = home.show(&["demiurge"]).expect("show demiurge");
    let review = home.show(&["manifest.review"]).expect("show review");

    // Assert
    let demiurge_out = String::from_utf8_lossy(&demiurge.stdout);
    assert!(demiurge.status.success(), "{demiurge_out}");
    assert!(demiurge_out.contains("machine.demiurge.effort = \"low\""), "{demiurge_out}");
    assert!(demiurge_out.contains("~/.config/egregore/config.toml:7"), "{demiurge_out}");
    assert!(demiurge_out.contains("machine.demiurge.watch_minutes = 15"), "{demiurge_out}");
    assert!(demiurge_out.contains("resolved.roles.demiurge[0] = claude/sonnet, effort low"), "{demiurge_out}");
    let review_out = String::from_utf8_lossy(&review.stdout);
    assert!(review_out.contains("manifest.review.max_diff_lines = 900"), "{review_out}");
    assert!(review_out.contains("manifest.review.thorough_priorities = [\"p0\"]"), "{review_out}");
    assert!(!review_out.contains("machine."), "a namespaced prefix keeps to its namespace: {review_out}");
}

#[test]
fn show_fails_on_a_prefix_no_key_starts_with() {
    // Setup
    let home = ScratchHome::new("config-show-none").expect("scratch home");
    fs::write(home.0.join(".config/egregore/config.toml"), MACHINE).expect("machine config");
    fs::write(home.0.join("egregore.toml"), "").expect("manifest");

    // Execute
    let unknown = home.show(&["demiurge_x"]).expect("show");

    // Assert
    let out = String::from_utf8_lossy(&unknown.stdout);
    assert!(!unknown.status.success(), "{out}");
    assert!(out.contains("No key starts with demiurge_x."), "{out}");
}

#[test]
fn show_prints_only_the_headers_when_it_reads_no_file() {
    // Setup
    let home = ScratchHome::new("config-show-empty").expect("scratch home");

    // Execute
    let show = home.show(&[]).expect("show");

    // Assert
    let out = String::from_utf8_lossy(&show.stdout);
    assert!(show.status.success(), "{out}");
    assert!(out.contains("# machine config: none at"), "{out}");
    assert!(out.contains("# project manifest: none at"), "{out}");
    assert!(out.lines().all(|line| line.starts_with('#')), "{out}");
}

#[test]
fn show_prints_machine_keys_without_pools_when_the_machine_config_does_not_load() {
    // Setup
    let home = ScratchHome::new("config-show-removed").expect("scratch home");
    fs::write(home.0.join(".config/egregore/config.toml"), "digest_hour = 7\n").expect("machine config");

    // Execute
    let show = home.show(&[]).expect("show");

    // Assert
    let out = String::from_utf8_lossy(&show.stdout);
    assert!(show.status.success(), "{out}");
    assert!(out.contains("\nmachine."), "{out}");
    assert!(out.contains("# resolved pools: none, because the machine config does not load"), "{out}");
    assert!(!out.contains("resolved."), "{out}");
}

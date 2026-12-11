mod isolated;

use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::Output;

/// Holds a scratch home outside any git checkout, so `config migrate` finds only the machine config.
struct ScratchHome(PathBuf);

impl ScratchHome {
    fn new(name: &str) -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!("egregore-{name}-{}", std::process::id()));
        drop(fs::remove_dir_all(&path));
        fs::create_dir_all(path.join(".config/egregore"))?;
        Ok(Self(path))
    }

    fn migrate(&self, args: &[&str]) -> io::Result<Output> {
        isolated::egregore(&self.0).args(["config", "migrate"]).args(args).current_dir(&self.0).output()
    }
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

const OLD_CONFIG: &str =
    "digest_hour = 6\n\n[[harnesses]]\nname = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n";

#[test]
fn migrate_prints_the_changes_and_writes_them_through_the_dotfiles_link_only_with_write() {
    // Setup
    let home = ScratchHome::new("config-migrate").expect("scratch home");
    let kept = home.0.join("dotfiles-config.toml");
    let link = home.0.join(".config/egregore/config.toml");
    fs::write(&kept, OLD_CONFIG).expect("kept config");
    symlink(&kept, &link).expect("link");

    // Execute
    let preview = home.migrate(&[]).expect("preview");
    let after_preview = fs::read_to_string(&kept).expect("kept config");
    let written = home.migrate(&["--write"]).expect("write");
    let again = home.migrate(&[]).expect("again");

    // Assert
    let preview_out = String::from_utf8_lossy(&preview.stdout);
    assert!(preview.status.success(), "{preview_out}");
    assert!(preview_out.contains("Moved digest_hour to [digest].hour."), "{preview_out}");
    assert!(preview_out.contains("Moved the [[harnesses]] entry for claude to [harnesses.claude]."), "{preview_out}");
    assert!(preview_out.contains("Nothing was written."), "{preview_out}");
    assert_eq!(after_preview, OLD_CONFIG, "a preview writes nothing");

    assert!(written.status.success(), "{}", String::from_utf8_lossy(&written.stdout));
    assert!(fs::symlink_metadata(&link).expect("link").file_type().is_symlink(), "the link stays a link");
    let migrated = fs::read_to_string(&kept).expect("kept config");
    assert!(migrated.contains("[harnesses.claude]") && migrated.contains("[digest]\nhour = 6"), "{migrated}");

    let again_out = String::from_utf8_lossy(&again.stdout);
    assert!(again_out.contains("Nothing to migrate."), "{again_out}");
}

#[test]
fn migrate_with_write_moves_manifest_paths_on_the_machine_into_the_machine_config() {
    // Setup
    let home = ScratchHome::new("config-migrate-both").expect("scratch home");
    let config = home.0.join(".config/egregore/config.toml");
    let manifest = home.0.join("repo/.agents/egregore.toml");
    fs::write(&config, OLD_CONFIG).expect("config");
    fs::create_dir_all(manifest.parent().expect("manifest directory")).expect("manifest directory");
    fs::write(
        &manifest,
        "default_branch = \"main\"\n\n[agents.spec]\nskills = [\"skills/truesight\"]\n\
         context_files = [\"~/.agents/build/AGENTS.md\"]\n",
    )
    .expect("manifest");

    // Execute
    let written = home.migrate(&["--write", "--manifest", manifest.to_str().expect("utf8 path")]).expect("write");

    // Assert
    let out = String::from_utf8_lossy(&written.stdout);
    assert!(written.status.success(), "{out}");
    let migrated_config = fs::read_to_string(&config).expect("config");
    let migrated_manifest = fs::read_to_string(&manifest).expect("manifest");
    assert!(
        migrated_config.contains("[harnesses.claude]")
            && migrated_config.contains("[agents.spec]\ncontext_files = [\"~/.agents/build/AGENTS.md\"]"),
        "{migrated_config}"
    );
    assert!(
        migrated_manifest.contains("[agents.spec]\nskills = [\"skills/truesight\"]\n")
            && !migrated_manifest.contains("~/.agents/build/AGENTS.md"),
        "{migrated_manifest}"
    );
}

#[test]
fn a_config_that_cannot_migrate_fails_and_is_left_alone() {
    // Setup
    let home = ScratchHome::new("config-migrate-refused").expect("scratch home");
    let config = home.0.join(".config/egregore/config.toml");
    let old = "[harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 1\n\n[demiurge]\nharness = \"pi\"\n";
    fs::write(&config, old).expect("config");

    // Execute
    let refused = home.migrate(&["--write"]).expect("migrate");

    // Assert
    let out = String::from_utf8_lossy(&refused.stdout);
    assert!(!refused.status.success(), "{out}");
    assert!(out.contains("Cannot migrate") && out.contains("selects harness `pi` without models"), "{out}");
    assert_eq!(fs::read_to_string(&config).expect("config"), old);
}

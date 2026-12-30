use crate::isolated;
use std::fs;
use std::io;
use std::os::unix::fs::{PermissionsExt as _, symlink};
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

    fn machine_config(&self) -> PathBuf {
        self.0.join(".config/egregore/config.toml")
    }

    /// Writes a machine config that moves `ci_repair_delay_minutes = 20` and lists a project at each of `projects`.
    fn list_projects(&self, projects: &[&str]) -> io::Result<String> {
        let mut text = "ci_repair_delay_minutes = 20\n".to_owned();
        for project in projects {
            let path = self.0.join(project);
            text.push_str(&format!("\n[projects.\"acme/{project}\"]\npath = \"{}\"\n", path.display()));
        }
        fs::write(self.machine_config(), &text)?;
        Ok(text)
    }

    /// Creates the project directory `name` with an empty manifest, and returns the manifest's path.
    fn project_with_manifest(&self, name: &str) -> io::Result<PathBuf> {
        let manifest = self.0.join(name).join(".agents/egregore.toml");
        fs::create_dir_all(self.0.join(name).join(".agents"))?;
        fs::write(&manifest, "")?;
        Ok(manifest)
    }
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

#[test]
fn migrate_replaces_the_archon_limits_with_the_shares_it_names() {
    // Setup
    let home = ScratchHome::new("config-migrate-limits").expect("scratch home");
    fs::write(home.machine_config(), "[archons.smith]\nmemory_max = \"2G\"\ncpu_quota = \"200%\"\ntasks_max = 8\n")
        .expect("old config");

    // Execute
    let written = home.migrate(&["--write"]).expect("write");
    let config = fs::read_to_string(home.machine_config()).expect("config");

    // Assert
    let out = String::from_utf8_lossy(&written.stdout);
    assert!(written.status.success(), "{out}");
    assert!(out.contains("Set memory_share to give smith") && out.contains("Set cpu_share to give smith"), "{out}");
    assert!(!["memory_max", "cpu_quota", "tasks_max"].iter().any(|key| config.contains(key)), "{config}");
}

const OLD_CONFIG: &str =
    "worktree_base_dir = \"/w\"\n\n[[harnesses]]\nname = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n";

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
    assert!(preview_out.contains("Deleted worktree_base_dir, which no code read."), "{preview_out}");
    assert!(preview_out.contains("Moved the [[harnesses]] entry for claude to [harnesses.claude]."), "{preview_out}");
    assert!(preview_out.contains("Nothing was written."), "{preview_out}");
    assert_eq!(after_preview, OLD_CONFIG, "a preview writes nothing");

    assert!(written.status.success(), "{}", String::from_utf8_lossy(&written.stdout));
    assert!(fs::symlink_metadata(&link).expect("link").file_type().is_symlink(), "the link stays a link");
    let migrated = fs::read_to_string(&kept).expect("kept config");
    assert!(migrated.contains("[harnesses.claude]") && !migrated.contains("worktree_base_dir"), "{migrated}");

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

#[test]
fn migrate_finds_the_manifest_of_each_listed_project() {
    // Setup
    let home = ScratchHome::new("config-migrate-listed").expect("scratch home");
    let green = home.project_with_manifest("green").expect("green");
    let red = home.project_with_manifest("red").expect("red");
    home.list_projects(&["green", "red"]).expect("machine config");

    // Execute
    let preview = home.migrate(&[]).expect("preview");

    // Assert
    let out = String::from_utf8_lossy(&preview.stdout);
    assert!(preview.status.success(), "{out}");
    for manifest in [&green, &red] {
        assert!(out.contains(&format!("{}\n  Added [ci] repair_delay_minutes = 20", manifest.display())), "{out}");
    }
}

#[test]
fn a_manifest_reached_by_two_paths_migrates_once() {
    // Setup
    let home = ScratchHome::new("config-migrate-dedupe").expect("scratch home");
    home.project_with_manifest("green").expect("green");
    symlink(home.0.join("green"), home.0.join("green-link")).expect("link");
    home.list_projects(&["green"]).expect("machine config");
    let linked = home.0.join("green-link/.agents/egregore.toml");

    // Execute
    let preview = home.migrate(&["--manifest", &linked.display().to_string()]).expect("preview");

    // Assert
    let out = String::from_utf8_lossy(&preview.stdout);
    assert!(preview.status.success(), "{out}");
    assert_eq!(out.matches("Added [ci] repair_delay_minutes = 20").count(), 1, "{out}");
}

#[test]
fn write_moves_a_setting_into_every_listed_manifest_and_out_of_the_machine_config() {
    // Setup
    let home = ScratchHome::new("config-migrate-write-all").expect("scratch home");
    let green = home.project_with_manifest("green").expect("green");
    let red = home.project_with_manifest("red").expect("red");
    home.list_projects(&["green", "red"]).expect("machine config");

    // Execute
    let written = home.migrate(&["--write"]).expect("write");

    // Assert
    assert!(written.status.success(), "{}", String::from_utf8_lossy(&written.stdout));
    for manifest in [&green, &red] {
        let text = fs::read_to_string(manifest).expect("manifest");
        let (schema, body) = text.split_once('\n').expect("a schema line above the settings");
        assert!(schema.starts_with("#:schema "), "{}: {text}", manifest.display());
        assert_eq!(body, "[ci]\nrepair_delay_minutes = 20\n", "{}", manifest.display());
    }
    let machine = fs::read_to_string(home.machine_config()).expect("machine config");
    assert!(!machine.contains("ci_repair_delay_minutes"), "{machine}");
}

#[test]
fn a_listed_project_without_a_manifest_stops_a_setting_from_moving() {
    // Setup
    let home = ScratchHome::new("config-migrate-missing").expect("scratch home");
    let green = home.project_with_manifest("green").expect("green");
    let old = home.list_projects(&["green", "red"]).expect("machine config");
    let red = home.0.join("red");

    // Execute
    let refused = home.migrate(&["--write"]).expect("migrate");

    // Assert
    let out = String::from_utf8_lossy(&refused.stdout);
    assert!(!refused.status.success(), "{out}");
    let named = format!("{} (looked for {})", red.display(), red.join(".agents/egregore.toml").display());
    assert!(out.contains(&named), "{out}");
    assert!(out.contains("Nothing was written."), "{out}");
    assert_eq!(fs::read_to_string(&green).expect("green"), "");
    assert_eq!(fs::read_to_string(home.machine_config()).expect("machine config"), old);
}

#[test]
fn a_manifest_that_cannot_be_written_leaves_the_setting_in_the_machine_config() {
    // Setup
    let home = ScratchHome::new("config-migrate-unwritable").expect("scratch home");
    let green = home.project_with_manifest("green").expect("green");
    let old = home.list_projects(&["green"]).expect("machine config");
    let agents = home.0.join("green/.agents");
    fs::set_permissions(&agents, fs::Permissions::from_mode(0o555)).expect("read-only");

    // Execute
    let failed = home.migrate(&["--write"]).expect("migrate");

    // Assert
    fs::set_permissions(&agents, fs::Permissions::from_mode(0o755)).expect("writable again");
    assert!(!failed.status.success(), "{}", String::from_utf8_lossy(&failed.stdout));
    assert_eq!(fs::read_to_string(&green).expect("green"), "");
    assert_eq!(fs::read_to_string(home.machine_config()).expect("machine config"), old);
}

#[test]
fn a_machine_config_that_cannot_be_written_leaves_every_manifest_unchanged() {
    // Setup
    let home = ScratchHome::new("config-migrate-unwritable-machine").expect("scratch home");
    let green = home.project_with_manifest("green").expect("green");
    let red = home.project_with_manifest("red").expect("red");
    let old = home.list_projects(&["green", "red"]).expect("machine config");
    let machine_dir = home.0.join(".config/egregore");
    fs::set_permissions(&machine_dir, fs::Permissions::from_mode(0o555)).expect("read-only");

    // Execute
    let failed = home.migrate(&["--write"]).expect("migrate");

    // Assert
    fs::set_permissions(&machine_dir, fs::Permissions::from_mode(0o755)).expect("writable again");
    assert!(!failed.status.success(), "{}", String::from_utf8_lossy(&failed.stdout));
    for manifest in [&green, &red] {
        assert_eq!(fs::read_to_string(manifest).expect("manifest"), "", "{}", manifest.display());
        let agents = manifest.parent().expect("agents dir");
        assert_eq!(fs::read_dir(agents).expect("agents dir").count(), 1, "no staged copy is left behind");
    }
    assert_eq!(fs::read_to_string(home.machine_config()).expect("machine config"), old);
}

#[test]
fn migrate_deletes_spec_destination_from_manifest_and_keeps_custom_dir() {
    // Setup
    let home = ScratchHome::new("config-migrate-spec-dest").expect("scratch home");
    let manifest = home.0.join("repo/.agents/egregore.toml");
    fs::create_dir_all(manifest.parent().expect("manifest dir")).expect("manifest dir");
    fs::write(&manifest, "[spec]\nenabled = true\ndestination = \"both\"\ndir = \"docs/specs\"\n").expect("manifest");
    let manifest_arg = manifest.to_str().expect("utf8 path");

    // Execute
    let preview = home.migrate(&["--manifest", manifest_arg]).expect("preview");
    let written = home.migrate(&["--write", "--manifest", manifest_arg]).expect("write");
    let again = home.migrate(&["--manifest", manifest_arg]).expect("again");

    // Assert
    let preview_out = String::from_utf8_lossy(&preview.stdout);
    assert!(preview.status.success(), "{preview_out}");
    assert!(preview_out.contains("Deleted [spec] destination = \"both\""), "{preview_out}");
    assert!(written.status.success(), "{}", String::from_utf8_lossy(&written.stdout));
    let migrated = fs::read_to_string(&manifest).expect("manifest");
    assert!(!migrated.contains("destination"), "{migrated}");
    assert!(migrated.contains("dir = \"docs/specs\""), "{migrated}");
    assert!(String::from_utf8_lossy(&again.stdout).contains("Nothing to migrate."));
}

#[test]
fn migrate_accepts_role_slots_that_name_an_archon_file() {
    // Setup
    let home = ScratchHome::new("config-migrate-archon-file").expect("scratch home");
    let folder = home.0.join(".config/egregore/archons");
    fs::create_dir_all(&folder).expect("archon folder");
    fs::write(folder.join("smith.toml"), "").expect("smith");
    let slots = "\n[[role_slots]]\nrole = \"smith\"\nharness = \"claude\"\nmodel = \"opus\"\ndaytime_slots = 1\nnighttime_slots = 1\n";
    fs::write(home.machine_config(), format!("{OLD_CONFIG}{slots}")).expect("old config");

    // Execute
    let written = home.migrate(&["--write"]).expect("write");

    // Assert
    let config = fs::read_to_string(home.machine_config()).expect("config");
    assert!(written.status.success(), "{}", String::from_utf8_lossy(&written.stderr));
    assert!(config.contains("[harnesses.claude]") && config.contains("role = \"smith\""), "{config}");
}

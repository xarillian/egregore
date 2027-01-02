use crate::isolated;
use egregore_contracts::xdg::MANIFEST_DEFAULTS_ENV;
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

    fn explain(&self, key: &str) -> io::Result<Output> {
        let manifest = self.0.join("egregore.toml");
        isolated::egregore(&self.0)
            .args(["config", "explain", key, "--manifest"])
            .arg(manifest)
            .current_dir(&self.0)
            .output()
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
                       [aeon]\neffort = \"low\"\n\n\
                       [[role_slots]]\nrole = \"aeon\"\nharness = \"claude\"\nmodel = \"sonnet\"\n\
                       daytime_slots = 1\nnighttime_slots = 1\n";

#[test]
fn show_names_the_aeon_chain_and_where_each_value_comes_from() {
    // Setup
    let home = ScratchHome::new("config-show").expect("scratch home");
    fs::write(home.0.join(".config/egregore/config.toml"), MACHINE).expect("machine config");
    fs::write(home.0.join("egregore.toml"), "[review]\nmax_diff_lines = 900\n").expect("manifest");

    // Execute
    let aeon = home.show(&["aeon"]).expect("show aeon");
    let review = home.show(&["manifest.review"]).expect("show review");

    // Assert
    let aeon_out = String::from_utf8_lossy(&aeon.stdout);
    assert!(aeon.status.success(), "{aeon_out}");
    assert!(aeon_out.contains("machine.aeon.effort = \"low\""), "{aeon_out}");
    assert!(aeon_out.contains("~/.config/egregore/config.toml:7"), "{aeon_out}");
    assert!(aeon_out.contains("machine.aeon.watch_minutes = 15"), "{aeon_out}");
    assert!(aeon_out.contains("resolved.roles.aeon[0] = claude/sonnet, effort low"), "{aeon_out}");
    let review_out = String::from_utf8_lossy(&review.stdout);
    assert!(review_out.contains("manifest.review.max_diff_lines = 900"), "{review_out}");
    assert!(!review_out.contains("thorough_priorities"), "its default depends on the project: {review_out}");
    assert!(!review_out.contains("machine."), "a namespaced prefix keeps to its namespace: {review_out}");
}

#[test]
fn show_fails_on_a_prefix_no_key_starts_with() {
    // Setup
    let home = ScratchHome::new("config-show-none").expect("scratch home");
    fs::write(home.0.join(".config/egregore/config.toml"), MACHINE).expect("machine config");
    fs::write(home.0.join("egregore.toml"), "").expect("manifest");

    // Execute
    let unknown = home.show(&["aeon_x"]).expect("show");

    // Assert
    let out = String::from_utf8_lossy(&unknown.stdout);
    assert!(!unknown.status.success(), "{out}");
    assert!(out.contains("No key starts with aeon_x."), "{out}");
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
    fs::write(home.0.join(".config/egregore/config.toml"), "worktree_base_dir = \"/w\"\n").expect("machine config");

    // Execute
    let show = home.show(&[]).expect("show");

    // Assert
    let out = String::from_utf8_lossy(&show.stdout);
    assert!(show.status.success(), "{out}");
    assert!(out.contains("\nmachine."), "{out}");
    assert!(out.contains("# resolved pools: none, because the machine config does not load"), "{out}");
    assert!(!out.contains("resolved."), "{out}");
}

#[test]
fn show_and_explain_name_the_machine_configs_line_for_an_inherited_key() {
    // Setup
    let home = ScratchHome::new("config-show-inherited").expect("scratch home");
    let machine = format!("{MACHINE}\n[defaults.review]\nmax_diff_lines = 900\n");
    fs::write(home.0.join(".config/egregore/config.toml"), machine).expect("machine config");
    fs::write(home.0.join("egregore.toml"), "[spec]\nenabled = true\n").expect("manifest");

    // Execute
    let show = home.show(&["manifest"]).expect("show");
    let explain = home.explain("review.max_diff_lines").expect("explain");

    // Assert
    let show = String::from_utf8_lossy(&show.stdout);
    let line = |key: &str| show.lines().find(|line| line.starts_with(key)).unwrap_or_default();
    let inherited = line("manifest.review.max_diff_lines = 900");
    assert!(inherited.ends_with("# ~/.config/egregore/config.toml:17"), "{show}");
    assert!(line("manifest.spec.enabled = true").ends_with("egregore.toml:2"), "{show}");
    assert!(line("manifest.spec.dir = ").ends_with("# default"), "{show}");
    assert!(!show.contains("# [defaults]: "), "{show}");
    let explain = String::from_utf8_lossy(&explain.stdout);
    let in_force = "In force: review.max_diff_lines = 900  # ~/.config/egregore/config.toml:17";
    assert!(explain.contains(in_force), "{explain}");
}

#[test]
fn show_and_explain_in_a_sandbox_name_the_line_of_the_defaults_the_daemon_handed_over() {
    // Setup
    let home = ScratchHome::new("config-handed-over").expect("scratch home");
    let handed_over = home.0.join("manifest_defaults.toml");
    fs::write(&handed_over, "[defaults.review]\nmax_diff_lines = 900\n").expect("handed-over defaults");
    fs::write(home.0.join("egregore.toml"), "").expect("manifest");
    let run = |args: &[&str]| {
        isolated::egregore(&home.0)
            .args(args)
            .arg("--manifest")
            .arg(home.0.join("egregore.toml"))
            .env(MANIFEST_DEFAULTS_ENV, &handed_over)
            .output()
    };

    // Execute
    let show = run(&["config", "show", "manifest.review.max_diff_lines"]).expect("show");
    let explain = run(&["config", "explain", "review.max_diff_lines"]).expect("explain");

    // Assert
    let named = format!("# [defaults]: {}", handed_over.display());
    assert!(String::from_utf8_lossy(&show.stdout).contains(&named));
    for output in [show, explain] {
        let out = String::from_utf8_lossy(&output.stdout);
        assert!(out.contains("review.max_diff_lines = 900"), "{out}");
        assert!(out.contains("# ~/manifest_defaults.toml:2"), "{out}");
    }
}

#[test]
fn show_leaves_out_the_defaults_of_a_manifest_that_does_not_load_on_its_own() {
    // Setup
    let home = ScratchHome::new("config-show-refused-manifest").expect("scratch home");
    let defaults = "[defaults.snags]\ntarget = \"github\"\nrepo = \"acme/snags\"\n";
    fs::write(home.0.join(".config/egregore/config.toml"), defaults).expect("machine config");
    fs::write(home.0.join("egregore.toml"), "[snags]\nrepo = \"acme/other\"\n").expect("manifest");

    // Execute
    let show = home.show(&["manifest.snags"]).expect("show");

    // Assert
    let out = String::from_utf8_lossy(&show.stdout);
    assert!(out.contains("# [defaults]: not shown, because the project manifest does not load: "), "{out}");
    assert!(!out.contains("acme/snags"), "{out}");
}

#[test]
fn explain_prints_the_documentation_and_why_there_is_no_value_when_a_file_does_not_load() {
    // Setup
    let home = ScratchHome::new("config-explain-broken").expect("scratch home");
    fs::write(home.0.join(".config/egregore/config.toml"), "poll_interval_secs = 0\n").expect("machine config");
    fs::write(home.0.join("egregore.toml"), "").expect("manifest");

    // Execute
    let explain = home.explain("review.max_diff_lines").expect("explain");

    // Assert
    let out = String::from_utf8_lossy(&explain.stdout);
    assert!(explain.status.success(), "{out}");
    assert!(out.contains("review.max_diff_lines (project manifest, integer)"), "{out}");
    assert!(out.contains("No value, because the machine config does not load: "), "{out}");
}

#[test]
fn explain_prints_the_value_of_the_named_entry_alone() {
    // Setup
    let home = ScratchHome::new("config-explain-entry").expect("scratch home");
    let projects = "[projects.\"acme/app\"]\npath = \"/srv/app\"\n[projects.\"acme/other\"]\npath = \"/srv/other\"\n";
    fs::write(home.0.join(".config/egregore/config.toml"), projects).expect("machine config");
    fs::write(home.0.join("egregore.toml"), "").expect("manifest");

    // Execute
    let explain = home.explain("projects.\"acme/app\".path").expect("explain");

    // Assert
    let out = String::from_utf8_lossy(&explain.stdout);
    assert!(out.contains("= \"/srv/app\""), "{out}");
    assert!(!out.contains("/srv/other"), "{out}");
}

#[test]
fn explain_prints_no_value_for_a_table_itself() {
    // Setup
    let home = ScratchHome::new("config-explain-table").expect("scratch home");
    fs::write(home.0.join("egregore.toml"), "").expect("manifest");

    // Execute
    let explain = home.explain("review").expect("explain");

    // Assert
    let out = String::from_utf8_lossy(&explain.stdout);
    let table = out.split("\n\n").next().unwrap_or_default();
    assert!(table.starts_with("review (project manifest, table)"), "{out}");
    assert!(!table.contains("No value") && !table.contains("In force"), "{out}");
}

#[test]
fn show_and_explain_name_the_file_and_line_of_each_archon_and_a_broken_file_hides_no_other() {
    // Setup
    let home = ScratchHome::new("config-archon-files").expect("scratch home");
    let checkout = home.0.join("app");
    let folders = [home.0.join(".config/egregore/archons"), checkout.join(".agents/archons")];
    for folder in &folders {
        fs::create_dir_all(folder).expect("archon folder");
    }
    let machine = format!("{MACHINE}[projects.\"acme/app\"]\npath = \"{}\"\n", checkout.display());
    fs::write(home.0.join(".config/egregore/config.toml"), machine).expect("machine config");
    fs::write(folders[0].join("smith.toml"), "\nharness = \"claude\"\nmodel = \"sonnet\"\n").expect("smith");
    fs::write(folders[0].join("broken.toml"), "moddel = \"sonnet\"\n").expect("broken");
    fs::write(folders[1].join("docs.toml"), "effort = \"low\"\n").expect("docs");

    // Execute
    let show = home.show(&[]).expect("show");
    let smith = home.show(&["smith"]).expect("show smith");
    let explain = home.explain("archons.smith.model").expect("explain");

    // Assert
    let show = String::from_utf8_lossy(&show.stdout);
    let line = |key: &str| show.lines().find(|line| line.starts_with(key)).unwrap_or_default();
    assert!(show.contains("# machine archon: "), "{show}");
    assert!(show.contains("# archon not shown: ") && show.contains("archons/broken.toml: "), "{show}");
    let smith_file = "# ~/.config/egregore/archons/smith.toml";
    assert!(line("machine.archons.smith.model = \"sonnet\"").ends_with(&format!("{smith_file}:3")), "{show}");
    assert!(line("resolved.roles.smith[0] = claude/sonnet, ").ends_with(&format!("{smith_file}:2")), "{show}");
    let docs = line("project.archons.acme__app__docs.effort = \"low\"");
    assert!(docs.ends_with("# ~/app/.agents/archons/docs.toml:1"), "{show}");
    let readable = format!("project.archons.acme__app__docs.read_only_paths = [\"{}\"]", checkout.display());
    assert!(line(&readable).ends_with("# default"), "{show}");
    let harness = line("resolved.roles.acme__app__docs[0] = claude/opus, effort low");
    assert!(harness.ends_with("# ~/.config/egregore/config.toml:1"), "{show}");
    assert!(String::from_utf8_lossy(&smith.stdout).contains("resolved.roles.smith[0]"));
    let explain = String::from_utf8_lossy(&explain.stdout);
    assert!(explain.contains(&format!("In force: archons.smith.model = \"sonnet\"  {smith_file}:3")), "{explain}");
}

#[test]
fn a_manifest_inherits_defaults_from_a_machine_config_whose_role_slots_name_an_archon_file() {
    // Setup
    let home = ScratchHome::new("config-archon-defaults").expect("scratch home");
    let folder = home.0.join(".config/egregore/archons");
    fs::create_dir_all(&folder).expect("archon folder");
    fs::write(folder.join("smith.toml"), "").expect("smith");
    let slots = MACHINE.replace("role = \"aeon\"", "role = \"smith\"");
    let machine = format!("{slots}[defaults.review]\nmax_diff_lines = 900\n");
    fs::write(home.0.join(".config/egregore/config.toml"), machine).expect("machine config");
    fs::write(home.0.join("egregore.toml"), "").expect("manifest");

    // Execute
    let show = home.show(&["manifest.review.max_diff_lines"]).expect("show");

    // Assert
    let out = String::from_utf8_lossy(&show.stdout);
    assert!(out.contains("review.max_diff_lines = 900"), "{out}");
}

#[test]
fn handed_over_defaults_load_without_the_archon_files_of_the_machine() {
    // Setup
    let home = ScratchHome::new("config-archon-handed-over").expect("scratch home");
    let folder = home.0.join(".config/egregore/archons");
    fs::create_dir_all(&folder).expect("archon folder");
    fs::write(folder.join("smith.toml"), "harness = \"claude\"\nmodel = \"sonnet\"\n").expect("smith");
    fs::write(home.0.join(".config/egregore/config.toml"), MACHINE).expect("machine config");
    let handed_over = home.0.join("manifest_defaults.toml");
    fs::write(&handed_over, "[defaults.review]\nmax_diff_lines = 900\n").expect("handed-over defaults");
    fs::write(home.0.join("egregore.toml"), "").expect("manifest");

    // Execute
    let show = isolated::egregore(&home.0)
        .args(["config", "show", "manifest.review.max_diff_lines", "--manifest"])
        .arg(home.0.join("egregore.toml"))
        .env(MANIFEST_DEFAULTS_ENV, &handed_over)
        .output()
        .expect("show");

    // Assert
    let out = String::from_utf8_lossy(&show.stdout);
    assert!(out.contains("review.max_diff_lines = 900"), "{out}");
}

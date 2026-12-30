use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::json;

use super::{ArchonFiles, MachineText, archon_paths, archons_dir};
use crate::changes::{Change, plan};
use crate::edit::Step;
use crate::machine::DaemonConfig;
use crate::migration::{ConfigFile, ConfigText, migrate};
use crate::persistent::{ArchonConfig, ArchonSource};
use crate::places::{Listing, MachineFiles, Texts, places};

const HARNESSES: &str = "\
[harnesses.claude]
daytime_slots = 1
nighttime_slots = 0
default_model = \"sonnet\"
default_effort = \"low\"
[harnesses.pi]
daytime_slots = 1
nighttime_slots = 1
default_model = \"qwen\"
";

/// A folder with a machine config, removed when the test ends.
struct Machine(PathBuf);

impl Machine {
    fn with(config: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("egregore-archon-files-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).expect("scratch directory");
        let machine = Self(fs::canonicalize(dir).expect("canonical scratch directory"));
        fs::write(machine.config(), config).expect("config");
        machine
    }

    fn config(&self) -> PathBuf {
        self.0.join("config.toml")
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join("archons").join(name)
    }

    fn write(&self, name: &str, text: &str) {
        fs::create_dir_all(self.0.join("archons")).expect("folder");
        fs::write(self.file(name), text).expect("archon file");
    }

    fn load(&self) -> crate::error::Result<DaemonConfig> {
        DaemonConfig::load(&self.config())
    }

    fn refusal(&self) -> String {
        self.load().expect_err("refused").to_string()
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

fn names(config: &DaemonConfig) -> Vec<&str> {
    config.archons.iter().map(|archon| archon.name.as_str()).collect()
}

#[test]
fn an_archon_file_loads_as_the_same_table_in_the_machine_config_does() {
    // Setup
    let keys = "harness = \"claude\"\nmodel = \"opus\"\neffort = \"high\"\nnetwork = \"host\"\n\
                prompt_file = \"/prompts/docs.md\"\nread_only_paths = [\"~/notes\"]\nidle_ttl_secs = 60\n\
                context_limit = 200000\nswarm_grants = [\"observe\"]\nagent_wakes_per_day = 10\n";
    let table = format!(
        "{HARNESSES}[archons.docs]\n{keys}[archons.docs.schedule]\ndaily_hours = [9]\n\
         [archons.docs.wake]\nsettle_secs = 5\n[archons.docs.watch.factory]\nevents = [\"pr_merged\"]\n"
    );
    let file = format!(
        "{keys}[schedule]\ndaily_hours = [9]\n[wake]\nsettle_secs = 5\n[watch.factory]\nevents = [\"pr_merged\"]\n"
    );
    let machine = Machine::with(HARNESSES);
    machine.write("docs.toml", &file);
    machine.write("docs.md", "Tend the docs.\n");

    // Execute
    let from_table = DaemonConfig::parse(&table).expect("table").archons;
    let from_file = machine.load().expect("file").archons;

    // Assert
    assert_eq!(from_file[0].source, ArchonSource::MachineFile(machine.file("docs.toml")));
    let same = ArchonConfig { source: ArchonSource::Table, ..from_file[0].clone() };
    assert_eq!((from_file.len(), &[same][..]), (1, from_table.as_slice()));
}

#[test]
fn a_relative_prompt_starts_at_the_folder_of_the_machine_file_and_one_under_the_home_stays() {
    // Setup
    let machine = Machine::with("");
    machine.write("docs.toml", "prompt_file = \"prompts/docs.md\"\n");
    machine.write("home.toml", "prompt_file = \"~/home.md\"\n");

    // Execute
    let config = machine.load().expect("config");

    // Assert
    let prompts: Vec<Option<&Path>> = config.archons.iter().map(|archon| archon.prompt_file.as_deref()).collect();
    assert_eq!(prompts, [Some(machine.file("prompts/docs.md").as_path()), Some(Path::new("~/home.md"))]);
}

#[test]
fn a_name_in_the_machine_config_and_in_a_file_is_refused_with_both_paths() {
    // Setup
    let machine = Machine::with("[archons.docs]\n");
    machine.write("docs.toml", "");

    // Execute
    let refusal = machine.refusal();

    // Assert
    let expected = format!(
        "archon `docs` is defined twice: in [archons.docs] of {} and in {}. Remove one of them",
        machine.config().display(),
        machine.file("docs.toml").display()
    );
    assert!(refusal.ends_with(&expected), "{refusal}");
}

#[test]
fn an_invalid_archon_file_is_refused_with_its_path() {
    let cases = [
        ("docs.toml", "[schedule]\ndaily_hours = [24]\n", "[schedule] daily_hours entry 24"),
        ("docs.toml", "[wake]\nsettle_secs = 9\nmax_wait_secs = 1\n", "[wake] settle_secs"),
        ("docs.toml", "surprise = 1\n", "surprise"),
        ("docs.toml", "sandbox = \"workspace\"\n", "sandbox"),
        ("docs.toml", "model = \"opus\"\n", "sets model without harness"),
        ("docs.toml", "harness = \"codex\"\n", "names harness codex, which no [harnesses.codex] table lists"),
        ("docs.toml", "read_only_paths = [\"notes\"]\n", "must be absolute"),
        ("docs.toml", "implement_in = [\"acme/app\"]\n", "acme/app"),
        ("docs.toml", "[harness\n", "TOML"),
        ("My Docs.toml", "", "My Docs"),
        ("aeon.toml", "", "reserved"),
    ];
    for (name, text, reason) in cases {
        // Setup
        let machine = Machine::with(HARNESSES);
        machine.write(name, text);

        // Execute
        let refusal = machine.refusal();

        // Assert
        let path = machine.file(name).display().to_string();
        assert!(refusal.starts_with(&format!("Configuration error: {path}")) && refusal.contains(reason), "{refusal}");
    }
}

#[test]
fn a_context_limit_that_a_file_sets_is_refused_with_its_path() {
    // Setup
    let machine = Machine::with(HARNESSES);
    machine.write("docs.toml", "harness = \"claude\"\ncontext_limit = 60000\n");

    // Execute
    let refusal = machine.refusal();

    // Assert
    assert!(refusal.contains(&format!("context_limit of {}", machine.file("docs.toml").display())), "{refusal}");
}

#[test]
fn a_folder_that_cannot_be_read_is_an_error_and_a_missing_one_holds_no_archon() {
    // Setup
    let missing = Machine::with("");
    let unreadable = Machine::with("");
    fs::write(unreadable.0.join("archons"), "a file in its place").expect("file");

    // Execute
    let none = missing.load().expect("no folder");
    let refusal = unreadable.refusal();

    // Assert
    assert_eq!(names(&none), Vec::<&str>::new());
    assert!(refusal.contains(&unreadable.0.join("archons").display().to_string()), "{refusal}");
}

#[test]
fn only_toml_files_right_in_the_folder_are_archons_in_the_order_of_their_names() {
    // Setup
    let machine = Machine::with("[archons.zed]\n");
    for name in ["scribe.toml", "docs.toml", "docs.md", "docs.toml.bak"] {
        machine.write(name, "");
    }
    fs::create_dir_all(machine.file("nested.toml")).expect("folder");
    machine.write("nested.toml/inner.toml", "");

    // Execute
    let config = machine.load().expect("config");

    // Assert
    assert_eq!(names(&config), ["zed", "docs", "scribe"]);
}

#[test]
fn a_hidden_file_such_as_the_lock_of_an_editor_is_no_archon() {
    // Setup
    let machine = Machine::with("");
    machine.write("docs.toml", "");
    machine.write("._docs.toml", "not toml");
    symlink("nowhere", machine.file(".#docs.toml")).expect("dangling lock");

    // Execute
    let config = machine.load().expect("config");

    // Assert
    assert_eq!(names(&config), ["docs"]);
}

#[test]
fn a_broken_archon_file_refuses_no_edit_of_the_machine_config_or_of_a_manifest() {
    // Setup
    let machine = Machine::with("");
    let manifest = machine.0.join("app/.agents/egregore.toml");
    fs::create_dir_all(manifest.parent().expect("parent")).expect("directory");
    fs::write(&manifest, "default_branch = \"main\"\n").expect("manifest");
    let text = format!("poll_interval_secs = 60\n[projects.\"acme/app\"]\npath = {:?}\n", machine.0.join("app"));
    fs::write(machine.config(), text).expect("config");
    machine.write("docs.toml", "moddel = \"opus\"\n");
    let files = MachineFiles { config: machine.config(), home: machine.0.join("home") };
    let edit = |path: PathBuf, key: &str, value| {
        let change = Change::Value { path, key: vec![Step::Key(key.to_owned())], value: Some(value) };
        plan(&files, &[change]).expect("plan").refusals.len()
    };

    // Execute
    let of_manifest = edit(manifest, "default_branch", json!("trunk"));
    let of_machine = edit(machine.config(), "poll_interval_secs", json!(90));

    // Assert
    assert_eq!((of_manifest, of_machine), (0, 0));
}

#[test]
fn the_place_of_the_machine_config_says_which_archon_file_does_not_load() {
    // Setup
    let machine = Machine::with("");
    machine.write("docs.toml", "moddel = \"opus\"\n");
    let files = MachineFiles { config: machine.config(), home: machine.0.join("home") };

    // Execute
    let shown = places(&files, &Texts::default(), Listing::Fresh).expect("places");

    // Assert
    let error = shown[0].error.as_deref().unwrap_or_default();
    assert!(error.contains("archons/docs.toml") && error.contains("moddel"), "{error}");
}

#[test]
fn an_archon_runs_on_its_role_slots_then_its_own_harness_then_every_harness() {
    // Setup
    let slots = "[[role_slots]]\nrole = \"docs\"\nharness = \"pi\"\ndaytime_slots = 1\nnighttime_slots = 1\n";
    let chosen = "harness = \"claude\"\nmodel = \"opus\"\neffort = \"high\"\n";
    let chain = |config: &str, file: &str| {
        let machine = Machine::with(config);
        machine.write("docs.toml", file);
        let chain = machine.load().expect("config").archon_chain("docs");
        chain.into_iter().map(|run| (run.harness, run.model, run.effort)).collect::<Vec<_>>()
    };

    // Execute
    let by_slots = chain(&format!("{HARNESSES}{slots}"), chosen);
    let by_file = chain(HARNESSES, chosen);
    let by_harness_defaults = chain(HARNESSES, "harness = \"claude\"\n");
    let by_none = chain(HARNESSES, "");

    // Assert
    let run = |harness: &str, model: &str, effort: &str| (harness.to_owned(), model.to_owned(), effort.to_owned());
    assert_eq!(by_slots, [run("pi", "qwen", "high")]);
    assert_eq!(by_file, [run("claude", "opus", "high")]);
    assert_eq!(by_harness_defaults, [run("claude", "sonnet", "low")]);
    assert_eq!(by_none, [run("claude", "sonnet", "low"), run("pi", "qwen", "")]);
}

#[test]
fn an_archon_waits_while_its_harness_has_no_slots_at_the_hour() {
    // Setup
    let machine = Machine::with(HARNESSES);
    machine.write("docs.toml", "harness = \"claude\"\n");
    let config = machine.load().expect("config");

    // Execute
    let open = [12, 2].map(|hour| config.archon_candidates("docs", hour).len());

    // Assert
    assert_eq!(open, [1, 0]);
}

#[test]
fn role_slots_may_name_a_file_archon_in_every_check_of_the_text() {
    // Setup
    let text = format!(
        "{HARNESSES}[[role_slots]]\nrole = \"docs\"\nharness = \"pi\"\ndaytime_slots = 1\nnighttime_slots = 1\n\
         [agents.docs]\nno_context = true\n"
    );
    let machine = Machine::with(&text);
    machine.write("docs.toml", "");
    let files = MachineFiles { config: machine.config(), home: machine.0.join("home") };
    let archons = ArchonFiles::beside(&machine.config()).expect("archon files");
    let key = vec![Step::Key("poll_interval_secs".to_owned())];
    let change = Change::Value { path: machine.config(), key, value: Some(json!(90)) };
    let config = ConfigText { file: ConfigFile::Machine, name: "config.toml", text: &text };

    // Execute
    let edited = plan(&files, &[change]).expect("plan");
    let shown = places(&files, &Texts::default(), Listing::Fresh).expect("places");
    let loaded = MachineText { text: &text, archons: &archons }.parse();
    let migrated = migrate(&[config], &[], &archons);

    // Assert
    assert!(DaemonConfig::parse(&text).is_err(), "the text alone names an unknown role");
    assert_eq!((edited.refusals, edited.files.len()), (Vec::new(), 1));
    assert_eq!(shown[0].error, None);
    assert!(loaded.is_ok(), "{loaded:?}");
    assert!(migrated.is_ok(), "{migrated:?}");
}

#[test]
fn the_archon_files_of_a_folder_are_the_toml_files_in_it_sorted() {
    // Setup
    let machine = Machine::with("");
    let dir = archons_dir(&machine.config());
    fs::create_dir_all(&dir).expect("folder");
    for name in ["notes.toml", "docs.toml", "docs.md"] {
        fs::write(dir.join(name), "").expect("file");
    }

    // Execute
    let found = archon_paths(&dir).expect("reads");

    // Assert
    assert_eq!(found, [dir.join("docs.toml"), dir.join("notes.toml")]);
}

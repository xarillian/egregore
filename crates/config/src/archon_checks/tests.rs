use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use super::CheckedArchons;
use crate::persistent::ArchonConfig;
use crate::schema::{ArchonPool, Setting, Source, archon_fields, archon_pool};

const HARNESSES: &str = "\
[harnesses.claude]
daytime_slots = 1
nighttime_slots = 1
default_model = \"opus\"
";

/// A machine config that lists a checkout of `acme/app`, removed when the test ends.
struct Machine(PathBuf);

impl Machine {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("egregore-archon-checks-{}-{id}", std::process::id()));
        fs::create_dir_all(dir.join("archons")).expect("machine folder");
        fs::create_dir_all(dir.join("app/.agents/archons")).expect("project folder");
        Self(fs::canonicalize(dir).expect("canonical scratch directory"))
    }

    fn checkout(&self) -> PathBuf {
        self.0.join("app")
    }

    /// Writes an archon file at `path`, from the folder of the machine config.
    fn write(&self, path: &str, text: &str) -> PathBuf {
        let path = self.0.join(path);
        fs::write(&path, text).expect("archon file");
        path
    }

    fn text(&self, extra: &str) -> String {
        format!("{HARNESSES}{extra}[projects.\"acme/app\"]\npath = {:?}\n", self.checkout())
    }

    fn check(&self, text: &str) -> CheckedArchons {
        CheckedArchons::read(&self.0.join("config.toml"), text)
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

/// Returns the pool of the archon `name` that runs under `text`.
fn pool(checked: &CheckedArchons, name: &str, text: &str) -> ArchonPool {
    let config = checked.config.as_ref().expect("config");
    let archon = config.archons.iter().find(|archon| archon.name == name).expect(name);
    archon_pool(config, archon, text).expect("pool")
}

/// Returns the first line of `pool` as its key, its value, and its source.
fn first(pool: &ArchonPool) -> (&str, &str, Source) {
    let Setting { key, value, source } = pool.settings.first().expect("candidate");
    (key, value, *source)
}

#[test]
fn a_file_that_does_not_load_hides_no_other_file_of_either_scope() {
    // Setup
    let machine = Machine::new();
    let files = [
        machine.write("archons/broken.toml", "moddel = \"opus\"\n"),
        machine.write("archons/smith.toml", ""),
        machine.write("app/.agents/archons/broken.toml", "moddel = \"opus\"\n"),
        machine.write("app/.agents/archons/docs.toml", ""),
    ];

    // Execute
    let checked = machine.check(&machine.text(""));

    // Assert
    let loaded = checked.files.iter().map(|file| (file.path.clone(), file.archon.is_ok()));
    assert_eq!(loaded.collect::<Vec<_>>(), files.into_iter().zip([false, true, false, true]).collect::<Vec<_>>());
    let config = checked.config.expect("config");
    let names: Vec<&str> = config.archons.iter().map(|archon| archon.name.as_str()).collect();
    assert_eq!(names, ["smith", "acme__app__docs"]);
}

#[test]
fn the_fields_of_an_archon_file_show_its_lines_and_the_defaults_that_its_project_gives_it() {
    // Setup
    let machine = Machine::new();
    let text = "effort = \"low\"\n[watch.factory]\nevents = [\"pr_merged\"]\n";
    machine.write("app/.agents/archons/docs.toml", text);
    let checked = machine.check(&machine.text(""));
    let docs: &ArchonConfig = checked.files[0].archon.as_ref().expect("docs");

    // Execute
    let fields = archon_fields(docs, text).expect("fields");

    // Assert
    let setting = |key: &str| {
        let key = format!("archons.acme__app__docs.{key}");
        let field = fields.iter().find(|field| field.setting.key == key).expect(&key);
        (field.setting.value.clone(), field.setting.source)
    };
    assert_eq!(setting("effort"), ("\"low\"".to_owned(), Source::Line(1)));
    assert_eq!(setting("read_only_paths"), (format!("[{:?}]", machine.checkout()), Source::Default));
    assert_eq!(setting("watch.factory.repos"), ("[\"acme/app\"]".to_owned(), Source::Default));
    assert_eq!(setting("agent_wakes_per_day").1, Source::Default);
    assert_ne!(setting("agent_wakes_per_day").0, "");
}

#[test]
fn the_pool_of_an_archon_names_its_role_slots_or_its_harness_or_the_harness_table() {
    // Setup
    let machine = Machine::new();
    let file = machine.write("archons/smith.toml", "\nharness = \"claude\"\nmodel = \"sonnet\"\n");
    machine.write("archons/docs.toml", "");
    let table = "[archons.herald]\nharness = \"claude\"\nmodel = \"haiku\"\n";
    let slots = "[[role_slots]]\nrole = \"smith\"\nharness = \"claude\"\nmodel = \"opus\"\ndaytime_slots = 1\n\
                 nighttime_slots = 1\n";
    let (plain, with_slots) = (machine.text(table), machine.text(slots));

    // Execute
    let checked = machine.check(&plain);
    let [smith, docs, herald] = ["smith", "docs", "herald"].map(|name| pool(&checked, name, &plain));
    let slotted = pool(&machine.check(&with_slots), "smith", &with_slots);

    // Assert
    let value = |model: &str| format!("claude/{model}, effort unset, context_limit 400000");
    assert_eq!(first(&smith), ("roles.smith[0]", value("sonnet").as_str(), Source::Line(2)));
    assert_eq!(first(&docs), ("roles.docs[0]", value("opus").as_str(), Source::Line(1)));
    assert_eq!(first(&herald), ("roles.herald[0]", value("haiku").as_str(), Source::Line(6)));
    assert_eq!(first(&slotted), ("roles.smith[0]", value("opus").as_str(), Source::Line(5)));
    assert_eq!([smith.file, docs.file, herald.file, slotted.file], [Some(file), None, None, None]);
}

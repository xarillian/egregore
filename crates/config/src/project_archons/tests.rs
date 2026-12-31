use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use proptest::prelude::*;

use super::{names_archon_of, project_archon_name, require_bindable_socket, require_settled_paths};
use crate::error::Result;
use crate::machine::{DaemonConfig, ProjectEntry};
use crate::persistent::{ArchonConfig, SwarmCapabilityConfig};

/// A machine config that lists the checkout of `acme/app`, removed when the test ends.
struct Machine(PathBuf);

impl Machine {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("egregore-project-archons-{}-{id}", std::process::id()));
        fs::create_dir_all(dir.join("app/.agents/archons")).expect("scratch directory");
        let machine = Self(fs::canonicalize(dir).expect("canonical scratch directory"));
        machine.configure("");
        machine
    }

    fn checkout(&self) -> PathBuf {
        self.0.join("app")
    }

    fn docs(&self) -> PathBuf {
        self.checkout().join(".agents/archons/docs.toml")
    }

    /// Writes the machine config with `extra` after the table of the project.
    fn configure(&self, extra: &str) {
        let app = self.checkout();
        self.write(&self.0.join("config.toml"), &format!("[projects.\"acme/app\"]\npath = {app:?}\n{extra}"));
    }

    fn write(&self, path: &Path, text: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        fs::write(path, text).expect("file");
    }

    fn load(&self) -> Result<DaemonConfig> {
        DaemonConfig::load_with_projects(&self.0.join("config.toml"))
    }

    /// Returns the one archon of the config when `docs.toml` holds `text`.
    fn archon(&self, text: &str) -> Result<ArchonConfig> {
        self.write(&self.docs(), text);
        self.load().map(|mut config| config.archons.remove(0))
    }

    fn refusal(&self, text: &str) -> String {
        self.archon(text).expect_err(text).to_string()
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

#[test]
fn a_project_archon_reads_its_checkout_and_watches_its_repository_by_default() {
    // Setup
    let machine = Machine::new();

    // Execute
    let bare = machine.archon("").expect("no key");
    let watching = ["[watch.factory]\n", "[watch.factory]\nrepos = []\n", "[watch.factory]\nrepos = [\"Acme/App\"]\n"]
        .map(|text| machine.archon(text).expect(text).watch.factory.expect("watch").repos);

    // Assert
    assert_eq!(bare.name, "acme__app__docs");
    assert_eq!(bare.read_only_paths, [machine.checkout()]);
    assert_eq!((bare.watch.factory, bare.implement_in), (None, Vec::new()));
    assert_eq!(watching, [["acme/app"], ["acme/app"], ["acme/app"]]);
}

#[test]
fn a_project_archon_reads_narrower_paths_and_a_prompt_beside_its_file() {
    // Setup
    let machine = Machine::new();
    machine.write(&machine.checkout().join("docs/guide.md"), "");
    machine.write(&machine.docs().with_file_name("docs.md"), "Tend the docs.\n");

    // Execute
    let archon = machine
        .archon("read_only_paths = [\"docs\"]\nprompt_file = \"docs.md\"\nimplement_in = [\"acme/app\"]\n")
        .expect("archon");

    // Assert
    assert_eq!(archon.read_only_paths, [machine.checkout().join("docs")]);
    assert_eq!(archon.prompt_file, Some(machine.docs().with_file_name("docs.md")));
    assert!(archon.may_change("acme/app"));
}

#[test]
fn a_project_archon_cannot_reach_outside_its_checkout() {
    // Setup
    let machine = Machine::new();
    machine.write(&machine.0.join("private/notes.md"), "");
    machine.write(&machine.checkout().join("prompt.md"), "");
    symlink(machine.0.join("private"), machine.checkout().join("link")).expect("link");
    let cases = [
        ("read_only_paths = [\"../private\"]\n", ".."),
        ("read_only_paths = [\"link\"]\n", "leads out of the checkout"),
        ("read_only_paths = [\"\"]\n", "empty"),
        ("prompt_file = \"../../prompt.md\"\n", "prompt_file"),
        ("prompt_file = \"/etc/hostname\"\n", "prompt_file"),
        ("[watch.factory]\nrepos = [\"acme/other\"]\n", "acme/other"),
        ("implement_in = [\"acme/other\"]\n", "acme/other"),
    ];

    // Execute
    let refusals = cases.map(|(text, reason)| (machine.refusal(text), reason));

    // Assert
    for (refusal, reason) in refusals {
        assert!(refusal.contains(&machine.docs().display().to_string()) && refusal.contains(reason), "{refusal}");
    }
}

#[test]
fn a_link_in_place_of_an_archon_file_or_its_folder_is_refused() {
    // Setup
    let linked_file = Machine::new();
    let outside = linked_file.0.join("outside.toml");
    linked_file.write(&outside, "");
    symlink(&outside, linked_file.docs()).expect("link");
    let linked_folder = Machine::new();
    let folder = linked_folder.docs().parent().expect("folder").to_path_buf();
    linked_folder.write(&linked_folder.checkout().join("elsewhere/docs.toml"), "");
    fs::remove_dir(&folder).expect("empty folder");
    symlink(linked_folder.checkout().join("elsewhere"), &folder).expect("link");

    // Execute
    let refusals = [&linked_file, &linked_folder].map(|machine| machine.load().expect_err("a link").to_string());

    // Assert
    assert!(refusals[0].contains(&linked_file.docs().display().to_string()), "{}", refusals[0]);
    assert!(refusals[1].contains(&folder.display().to_string()), "{}", refusals[1]);
}

#[test]
fn a_settled_path_that_became_a_link_or_is_gone_is_refused_before_a_start() {
    // Setup
    let machine = Machine::new();
    let (notes, prompt) = (machine.checkout().join("notes"), machine.docs().with_file_name("docs.md"));
    machine.write(&notes.join("a.md"), "");
    machine.write(&prompt, "");
    let outside = machine.0.join("outside");
    machine.write(&outside.join("key"), "");
    let archon = machine.archon("read_only_paths = [\"notes\"]\nprompt_file = \"docs.md\"\n").expect("archon");

    // Execute
    let settled = require_settled_paths(&archon);
    fs::remove_file(&prompt).expect("remove");
    let gone = require_settled_paths(&archon);
    symlink(outside.join("key"), &prompt).expect("link");
    let linked_prompt = require_settled_paths(&archon);
    fs::remove_file(&prompt).expect("remove");
    machine.write(&prompt, "");
    fs::remove_dir_all(&notes).expect("remove");
    symlink(&outside, &notes).expect("link");
    let linked_folder = require_settled_paths(&archon);

    // Assert
    assert!(settled.is_ok(), "{settled:?}");
    for (refused, path) in [(gone, &prompt), (linked_prompt, &prompt), (linked_folder, &notes)] {
        let refusal = refused.expect_err("moved").to_string();
        assert!(refusal.contains(&path.display().to_string()), "{refusal}");
    }
}

#[test]
fn a_grant_or_host_path_needs_an_approval_that_covers_it() {
    // Setup
    let machine = Machine::new();
    let notes = machine.0.join("notes");
    machine.write(&notes.join("work/today.md"), "");
    symlink("/etc", notes.join("etc")).expect("link");
    let approve = |keys: &str| machine.configure(&format!("[projects.\"acme/app\".archons.docs]\n{keys}\n"));
    let grants = "swarm_grants = [\"observe\", \"logs\"]\n";
    let below = format!("read_only_paths = [{:?}]\n", notes.join("work"));

    // Execute
    let unapproved = [machine.refusal(grants), machine.refusal(&below)];
    approve("swarm_grants = [\"observe\"]\nread_only_paths = [\"/nowhere\"]");
    let too_small = [machine.refusal(grants), machine.refusal(&below)];
    approve(&format!("swarm_grants = [\"logs\", \"observe\"]\nread_only_paths = [{notes:?}]"));
    let covered = [grants, &below, &format!("read_only_paths = [{notes:?}]\n")].map(|text| machine.archon(text));
    let through_a_link = machine.refusal(&format!("read_only_paths = [{:?}]\n", notes.join("etc")));
    let climbing = machine.refusal(&format!("read_only_paths = [{:?}]\n", notes.join("work/../..")));
    let asking_for_nothing = machine.archon("").expect("archon");

    // Assert
    let table = "[projects.\"acme/app\".archons.docs]";
    for (refusals, grant) in [(unapproved, "`observe`"), (too_small, "`logs`")] {
        assert!(refusals[0].contains(grant) && refusals[0].contains("swarm_grants in"), "{}", refusals[0]);
        assert!(refusals[1].contains("read_only_paths in"), "{}", refusals[1]);
        assert!(refusals.iter().all(|refusal| refusal.ends_with(table)), "{refusals:?}");
    }
    let [granted, below, exact] = covered.map(|archon| archon.expect("covered"));
    assert_eq!(granted.swarm_grants, [SwarmCapabilityConfig::Observe, SwarmCapabilityConfig::Logs]);
    assert_eq!([below.read_only_paths, exact.read_only_paths], [[notes.join("work")], [notes]]);
    assert!(through_a_link.ends_with(table), "{through_a_link}");
    assert!(climbing.contains(".."), "{climbing}");
    assert_eq!(asking_for_nothing.swarm_grants, [], "an approval grants nothing by itself");
}

#[test]
fn an_approval_with_a_relative_path_or_a_name_no_file_can_have_is_refused() {
    // Setup
    let machine = Machine::new();
    let configs = [".archons.docs]\nread_only_paths = [\"notes\"]\n", ".archons.\"My Docs\"]\n"];

    // Execute
    let refusals = configs.map(|config| {
        machine.configure(&format!("[projects.\"acme/app\"{config}"));
        machine.load().expect_err(config).to_string()
    });

    // Assert
    assert!(refusals[0].contains("`notes`"), "{}", refusals[0]);
    assert!(refusals[1].contains("My Docs"), "{}", refusals[1]);
}

#[test]
fn two_repositories_that_map_to_one_archon_name_are_refused_with_both_files() {
    // Setup
    let machine = Machine::new();
    let twin = machine.0.join("twin");
    machine.write(&machine.checkout().join(".agents/archons/docs.toml"), "");
    machine.write(&twin.join(".agents/archons/docs.toml"), "");
    machine.configure(&format!("[projects.\"Acme/App\"]\npath = {twin:?}\n"));

    // Execute
    let refusal = machine.load().expect_err("one name").to_string();

    // Assert
    assert!(refusal.contains("archon `acme__app__docs` is defined twice"), "{refusal}");
    for file in [machine.docs(), twin.join(".agents/archons/docs.toml")] {
        assert!(refusal.contains(&file.display().to_string()), "{refusal}");
    }
}

#[test]
fn a_role_of_a_project_archon_without_a_file_does_not_stop_the_machine_config() {
    // Setup
    let machine = Machine::new();
    let slots = |role: &str, count: usize| {
        format!(
            "[harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 1\n[[role_slots]]\nrole = \"{role}\"\n\
             harness = \"pi\"\ndaytime_slots = {count}\nnighttime_slots = 0\n[agents.{role}]\nno_context = true\n"
        )
    };

    // Execute
    machine.configure(&slots("acme__app__docs", 1));
    let gone = machine.load();
    machine.configure(&slots("acme__site__docs", 1));
    let unlisted = machine.load().expect_err("no such project").to_string();
    machine.configure(&slots("acme__app__docs", 0));
    let without_slots = machine.load().expect_err("no slots").to_string();

    // Assert
    assert_eq!(gone.expect("loads").archons, []);
    assert!(unlisted.contains("unknown role `acme__site__docs`"), "{unlisted}");
    assert!(without_slots.contains("zero slots in both windows"), "{without_slots}");
}

#[test]
fn a_missing_checkout_has_no_archons() {
    // Setup
    let machine = Machine::new();
    fs::remove_dir_all(machine.checkout()).expect("remove checkout");

    // Execute
    let config = machine.load().expect("config");

    // Assert
    assert_eq!(config.archons, []);
}

#[test]
fn a_project_archon_is_named_after_its_repository_and_file_within_64_characters() {
    // Execute
    let named = [("acme/app.js", "docs"), ("Group/Sub/App", "docs"), ("acme/my_app", "docs")]
        .map(|(repo, stem)| project_archon_name(repo, stem).expect(repo));
    let repo = format!("acme/{}", "a".repeat(50));
    let longest = project_archon_name(&repo, "docste").expect("64 characters");
    let refusal = project_archon_name(&repo, "docster").expect_err("65 characters").to_string();

    // Assert
    assert_eq!(named, ["acme__app___2e-js__docs", "group__sub__app__docs", "acme__my_app__docs"]);
    assert_eq!(longest.len(), 64);
    assert!(refusal.contains("65 characters") && refusal.contains("Shorten the file's name"), "{refusal}");
}

#[test]
fn a_socket_path_over_107_bytes_is_refused_with_how_much_to_shorten_the_name() {
    // Setup
    let machine = Machine::new();
    let archon = machine.archon("").expect("archon");
    let socket = |bytes: usize| PathBuf::from("/".to_owned() + &"r".repeat(bytes - 1));

    // Execute
    let longest = require_bindable_socket(&archon, &socket(107));
    let refused = require_bindable_socket(&archon, &socket(110));

    // Assert
    assert!(longest.is_ok(), "{longest:?}");
    let refusal = refused.expect_err("too long").to_string();
    assert!(refusal.contains("docs.toml") && refusal.contains("by 3 characters"), "{refusal}");
}

/// The repository and the file of an archon, from few characters, so that two of them are often almost the same.
fn a_project_and_a_file() -> impl Strategy<Value = (String, String)> {
    ("[ab._-]{1,4}(/[ab._-]{1,4}){1,2}", "[ab25][ab25e_-]{0,6}")
}

proptest! {
    #[test]
    fn two_archons_of_different_projects_or_files_never_share_a_name(
        first in a_project_and_a_file(),
        second in a_project_and_a_file(),
        (owner, repo, stem) in ("[ab]{1,3}", "[ab._-]{1,4}", "[ab][ab_]{0,4}"),
    ) {
        // Setup: the same text cut in two places, beside two pairs that are independent.
        let cut_early = (format!("{owner}/{repo}"), format!("{stem}__docs"));
        let cut_late = (format!("{owner}/{repo}__{stem}"), "docs".to_owned());
        let deeper = (format!("{owner}/{repo}/{stem}"), "docs".to_owned());
        let archons = [first, second, cut_early, cut_late, deeper];

        // Execute
        let names = archons.each_ref().map(|(repo, stem)| project_archon_name(repo, stem).ok());

        // Assert
        for (at, name) in names.iter().enumerate().filter(|(_, name)| name.is_some()) {
            for (other_at, other) in names.iter().enumerate().skip(at + 1) {
                prop_assert_eq!(name == other, archons[at] == archons[other_at], "{:?} {:?}", archons, names);
            }
        }
    }

    #[test]
    fn a_name_belongs_to_the_one_project_whose_file_gives_it(
        (own, stem) in a_project_and_a_file(),
        (other, _) in a_project_and_a_file(),
    ) {
        // Setup
        let project = |repo: &str| ProjectEntry { repo: repo.to_owned(), ..Machine::new().load().expect("config").projects.remove(0) };
        let Ok(name) = project_archon_name(&own, &stem) else { return Ok(()) };

        // Execute
        let (of_own, of_other) = (names_archon_of(&project(&own), &name), names_archon_of(&project(&other), &name));

        // Assert
        prop_assert!(of_own, "{name}");
        prop_assert_eq!(of_other, own == other, "{} {}", name, other);
    }

    #[test]
    fn every_name_of_a_project_archon_is_safe_in_a_path_and_a_unit(
        repo in "[^\\s/]{1,30}(/[^\\s/]{1,30}){1,2}",
        stem in "[a-z0-9][a-z0-9_-]{0,31}",
    ) {
        // Execute
        let name = project_archon_name(&repo, &stem);

        // Assert
        if let Ok(name) = name {
            prop_assert!(name.len() <= 64, "{name}");
            prop_assert!(name.chars().all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_' | '-')), "{name}");
        }
    }

    #[test]
    fn no_relative_path_settles_outside_the_checkout(
        parts in proptest::collection::vec(proptest::sample::select(vec!["..", ".", "docs", "link", "inner"]), 1..6),
    ) {
        // Setup
        let machine = Machine::new();
        fs::create_dir_all(machine.checkout().join("docs/inner")).expect("folder");
        fs::create_dir_all(machine.0.join("docs/inner")).expect("folder beside the checkout");
        symlink(&machine.0, machine.checkout().join("link")).expect("link");
        let path: PathBuf = parts.iter().collect();

        // Execute
        let settled = machine.archon(&format!("read_only_paths = [{path:?}]\n"));

        // Assert
        if let Ok(archon) = settled {
            prop_assert!(!path.components().any(|part| part == Component::ParentDir), "{path:?}");
            prop_assert!(archon.read_only_paths[0].starts_with(machine.checkout()), "{archon:?}");
        }
    }
}

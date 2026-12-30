//! Shares compiled dependencies between worktrees that the pinned toolchain builds.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime};

use egregore_harness_env::shared_units::{store_units, take_units};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// A unit of the package `common`, which the worktrees may share.
const UNIT: &str = "common-0123456789abcdef";

/// A directory below `target/` that holds worktrees and the directory they share, removed when it drops.
struct Lab {
    root: PathBuf,
}

impl Lab {
    fn new() -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!("shared-units-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    fn shared(&self) -> PathBuf {
        self.root.join("shared")
    }

    fn write(&self, relative: &str, content: &str) -> io::Result<()> {
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().ok_or_else(|| io::Error::other("no parent"))?)?;
        fs::write(path, content)
    }

    /// Writes a package named after the last part of `directory`.
    fn package(&self, directory: &str, manifest: &str, source: &str) -> io::Result<()> {
        let name = directory.rsplit('/').next().unwrap_or(directory);
        let header = format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
        self.write(&format!("{directory}/Cargo.toml"), &format!("{header}{manifest}"))?;
        self.write(&format!("{directory}/src/lib.rs"), source)
    }

    fn commit(&self, directory: &str) -> io::Result<()> {
        let directory = self.root.join(directory);
        let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"];
        for args in [&["init", "--quiet"][..], &["add", "--all"], &["commit", "--quiet", "--message", "base"]] {
            succeed(Command::new("git").args(identity).args(args).current_dir(&directory))?;
        }
        Ok(())
    }

    /// Writes the dependencies of every worktree: `common`, whose build script writes a file that it includes, and
    /// `dependent`, which depends on the package that each worktree patches.
    fn publish_dependencies(&self) -> io::Result<()> {
        self.package("patched", "", "pub const WORD: &str = \"upstream\";")?;
        self.commit("patched")?;
        let common = "pub const WORD: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/word\"));";
        self.package("common", "", common)?;
        let build =
            "fn main() { std::fs::write(std::env::var(\"OUT_DIR\").unwrap() + \"/word\", \"common\").unwrap(); }";
        self.write("common/build.rs", build)?;
        self.commit("common")?;
        let patched = format!("[dependencies]\n{}", self.git_dependency("patched"));
        self.package("dependent", &patched, "pub use patched::WORD;")?;
        self.commit("dependent")
    }

    fn git_dependency(&self, name: &str) -> String {
        format!("{name} = {{ git = \"{}\" }}\n", self.git_url(name))
    }

    fn git_url(&self, name: &str) -> String {
        format!("file://{}", self.root.join(name).display())
    }

    /// Writes a worktree whose build script, macro, patched package, and program all say `name`, with a second
    /// workspace in `window/` that depends on a package outside of it.
    fn worktree(&self, name: &str) -> io::Result<PathBuf> {
        let patch = format!("[patch.\"{}\"]\npatched = {{ path = \"patched\" }}\n", self.git_url("patched"));
        let workspace = format!("[workspace]\nmembers = [\"macros\"]\nexclude = [\"patched\", \"window\"]\n{patch}");
        let (common, dependent) = (self.git_dependency("common"), self.git_dependency("dependent"));
        let app = format!("[dependencies]\nmacros = {{ path = \"macros\" }}\n{common}{dependent}{workspace}");
        self.package(&format!("{name}/app"), &app, "")?;
        // The package at the root of the worktree is `app`.
        let root = self.root.join(name);
        fs::rename(root.join("app/Cargo.toml"), root.join("Cargo.toml"))?;
        fs::remove_dir_all(root.join("app"))?;
        let words = "[env!(\"BUILT_IN\"), macros::word!(), dependent::WORD, common::WORD]";
        let program = format!("fn main() {{ println!(\"{name} {{}}\", {words}.join(\" \")); }}\n");
        let test = "#[test] fn a_test() { main(); }\n";
        self.write(&format!("{name}/src/main.rs"), &format!("{program}{test}"))?;
        let build = format!("fn main() {{ println!(\"cargo::rustc-env=BUILT_IN={name}\"); }}");
        self.write(&format!("{name}/build.rs"), &build)?;
        let word_macro = format!(
            "#[proc_macro] pub fn word(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{ \"\\\"{name}\\\"\".parse().unwrap() }}"
        );
        self.package(&format!("{name}/macros"), "[lib]\nproc-macro = true\n", &word_macro)?;
        self.package(&format!("{name}/patched"), "", &format!("pub const WORD: &str = \"{name}\";"))?;
        let window = format!("[workspace]\n[dependencies]\nmacros = {{ path = \"../macros\" }}\n{common}");
        self.package(&format!("{name}/window"), &window, "")?;
        self.write(
            &format!("{name}/window/src/main.rs"),
            "fn main() { println!(\"{} {}\", macros::word!(), common::WORD); }",
        )?;
        self.write(&format!("{name}/.gitignore"), "target/\n")?;
        for workspace in [root.clone(), root.join("window")] {
            succeed(self.cargo(&workspace).arg("generate-lockfile"))?;
        }
        self.commit(name)?;
        Ok(root)
    }

    fn cargo(&self, workspace: &Path) -> Command {
        let mut cargo = Command::new(env!("CARGO"));
        cargo.current_dir(workspace).env("CARGO_HOME", self.root.join("cargo-home"));
        for inherited in ["CARGO_TARGET_DIR", "CARGO_BUILD_BUILD_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_TARGET"] {
            cargo.env_remove(inherited);
        }
        cargo
    }

    /// Runs `cargo` with `args` in `workspace`.
    fn build(&self, workspace: &Path, args: &[&str]) -> io::Result<Build> {
        let output = succeed(self.cargo(workspace).args(args))?;
        let progress = String::from_utf8_lossy(&output.stderr);
        let compiled = progress.lines().filter_map(|line| line.trim_start().strip_prefix("Compiling "));
        Ok(Build {
            compiled: compiled.filter_map(|unit| unit.split(' ').next()).map(str::to_owned).collect(),
            said: String::from_utf8_lossy(&output.stdout).into_owned(),
        })
    }

    /// Writes a worktree that has compiled [`UNIT`], as Cargo leaves it, without running Cargo.
    fn compiled_worktree(&self, name: &str) -> io::Result<PathBuf> {
        let lockfile = "[[package]]\nname = \"common\"\nversion = \"0.1.0\"\nsource = \"registry\"\n";
        self.write(&format!("{name}/Cargo.lock"), lockfile)?;
        self.commit(name)?;
        let profile = format!("{name}/target/debug");
        self.write(&format!("{profile}/.fingerprint/{UNIT}/lib-common"), "0123456789abcdef")?;
        self.write(&format!("{profile}/.fingerprint/{UNIT}/lib-common.json"), "{}")?;
        self.write(&format!("{profile}/deps/libcommon-0123456789abcdef.rlib"), "compiled")?;
        Ok(self.root.join(name))
    }

    /// Writes a worktree with the packages of [`Lab::compiled_worktree`] and no `target/`.
    fn fresh_worktree(&self, name: &str) -> io::Result<PathBuf> {
        let worktree = self.compiled_worktree(name)?;
        fs::remove_dir_all(worktree.join("target"))?;
        Ok(worktree)
    }

    fn stored_units(&self) -> io::Result<Vec<String>> {
        names(&self.shared().join("store/target/debug/units"))
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.root));
    }
}

struct Build {
    compiled: BTreeSet<String>,
    said: String,
}

fn succeed(command: &mut Command) -> io::Result<Output> {
    let output = command.output()?;
    if output.status.success() {
        return Ok(output);
    }
    Err(io::Error::other(format!("{command:?}: {}", String::from_utf8_lossy(&output.stderr))))
}

fn names(directory: &Path) -> io::Result<Vec<String>> {
    match fs::read_dir(directory) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        entries => entries?.map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned())).collect(),
    }
}

fn packages(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn has_unit(worktree: &Path) -> bool {
    let profile = worktree.join("target/debug");
    profile.join(".fingerprint").join(UNIT).join("lib-common").is_file()
        && fs::read(profile.join("deps/libcommon-0123456789abcdef.rlib")).is_ok_and(|unit| unit == b"compiled")
}

#[test]
fn a_worktree_reuses_dependencies_from_another_and_runs_only_what_its_own_sources_built() -> TestResult {
    // Setup
    let lab = Lab::new()?;
    lab.publish_dependencies()?;
    let (one, two) = (lab.worktree("one")?, lab.worktree("two")?);
    let first = lab.build(&one, &["test"])?;
    lab.build(&one.join("window"), &["run"])?;
    store_units(&one, &lab.shared())?;

    // Execute
    take_units(&two, &lab.shared())?;

    // Assert
    let test = lab.build(&two, &["test", "--", "--nocapture"])?;
    let run = lab.build(&two, &["run"])?;
    let window = lab.build(&two.join("window"), &["run"])?;
    assert_eq!(first.compiled, packages(&["app", "common", "dependent", "macros", "patched"]));
    assert_eq!(test.compiled, packages(&["app", "dependent", "macros", "patched"]));
    assert!(test.said.contains("two two two two common"), "{}", test.said);
    assert_eq!(run.said, "two two two two common\n");
    assert_eq!(window.compiled, packages(&["macros", "window"]));
    assert_eq!(window.said, "two common\n");
    Ok(())
}

#[test]
fn a_release_build_for_a_named_target_is_shared_too() -> TestResult {
    // Setup
    let lab = Lab::new()?;
    lab.publish_dependencies()?;
    let (one, two) = (lab.worktree("one")?, lab.worktree("two")?);
    let version = succeed(Command::new("rustc").arg("-vV"))?.stdout;
    let version = String::from_utf8(version)?;
    let host = version.lines().find_map(|line| line.strip_prefix("host: ")).ok_or("no host")?;
    let release = ["run", "--release", "--target", host];
    lab.build(&one.join("window"), &release)?;
    store_units(&one, &lab.shared())?;

    // Execute
    take_units(&two, &lab.shared())?;

    // Assert
    let build = lab.build(&two.join("window"), &release)?;
    assert_eq!(build.compiled, packages(&["macros", "window"]));
    assert_eq!(build.said, "two common\n");
    Ok(())
}

#[test]
fn worktrees_that_store_the_same_unit_at_once_store_it_whole() -> TestResult {
    // Setup
    let lab = Lab::new()?;
    let worktrees: Vec<PathBuf> = (0..8).map(|n| lab.compiled_worktree(&format!("w{n}"))).collect::<io::Result<_>>()?;
    let fresh = lab.fresh_worktree("fresh")?;

    // Execute
    let shared = lab.shared();
    let stored: Vec<_> = thread::scope(|scope| {
        let stores: Vec<_> = worktrees.iter().map(|worktree| scope.spawn(|| store_units(worktree, &shared))).collect();
        stores.into_iter().map(|store| store.join().expect("no panic")).collect()
    });

    // Assert
    assert!(stored.iter().all(Result::is_ok), "{stored:?}");
    assert_eq!(lab.stored_units()?, [UNIT]);
    assert!(names(&lab.shared().join("store/target/debug/partial"))?.is_empty());
    take_units(&fresh, &lab.shared())?;
    assert!(has_unit(&fresh));
    Ok(())
}

#[test]
fn a_copy_that_was_cut_off_is_done_again() -> TestResult {
    // Setup
    let lab = Lab::new()?;
    let (one, two) = (lab.compiled_worktree("one")?, lab.fresh_worktree("two")?);
    lab.write(&format!("shared/store/target/debug/partial/{UNIT}.1/deps/libcommon-0123456789abcdef.rlib"), "comp")?;
    lab.write("two/target/debug/deps/libcommon-0123456789abcdef.rlib", "comp")?;
    lab.write("two/target/debug/.egregore-partial/leftover", "")?;

    // Execute
    take_units(&two, &lab.shared())?;
    let taken_from_partial_copy = has_unit(&two);
    store_units(&one, &lab.shared())?;
    take_units(&two, &lab.shared())?;

    // Assert
    assert!(!taken_from_partial_copy);
    assert!(has_unit(&two));
    assert!(!two.join("target/debug/.fingerprint").join(UNIT).join("leftover").exists());
    Ok(())
}

#[test]
fn a_unit_that_cargo_has_not_finished_or_that_has_no_artifacts_is_not_stored() -> TestResult {
    // Setup
    let lab = Lab::new()?;
    let (unfinished, documented) = (lab.compiled_worktree("unfinished")?, lab.compiled_worktree("documented")?);
    lab.write(&format!("unfinished/target/debug/.fingerprint/{UNIT}/lib-common"), "")?;
    fs::remove_dir_all(documented.join("target/debug/deps"))?;

    // Execute
    store_units(&unfinished, &lab.shared())?;
    store_units(&documented, &lab.shared())?;

    // Assert
    assert!(lab.stored_units()?.is_empty());

    // The next call stores the unit that Cargo has finished by then.
    lab.write(&format!("unfinished/target/debug/.fingerprint/{UNIT}/lib-common"), "0123456789abcdef")?;
    store_units(&unfinished, &lab.shared())?;
    assert_eq!(lab.stored_units()?, [UNIT]);
    Ok(())
}

#[test]
fn a_target_directory_that_cargo_builds_in_is_left_alone_until_the_build_ends() -> TestResult {
    // Setup
    let lab = Lab::new()?;
    let (one, two) = (lab.compiled_worktree("one")?, lab.fresh_worktree("two")?);
    lab.write("two/target/debug/.cargo-lock", "")?;
    let [building_one, building_two] = [&one, &two].map(|tree| File::create(tree.join("target/debug/.cargo-lock")));
    let (building_one, building_two) = (building_one?, building_two?);
    // Cargo 1.99 takes a shared lock here.
    building_one.lock_shared()?;
    building_two.lock_shared()?;

    // Execute
    store_units(&one, &lab.shared())?;
    let stored_during_build = lab.stored_units()?;
    building_one.unlock()?;
    store_units(&one, &lab.shared())?;
    take_units(&two, &lab.shared())?;
    let taken_during_build = has_unit(&two);
    building_two.unlock()?;
    take_units(&two, &lab.shared())?;

    // Assert
    assert!(stored_during_build.is_empty());
    assert!(!taken_during_build);
    assert!(has_unit(&two));
    Ok(())
}

#[test]
fn a_store_is_emptied_after_two_weeks_and_copies_in_worktrees_do_not_fill_it_again() -> TestResult {
    // Setup
    let lab = Lab::new()?;
    let (one, two) = (lab.compiled_worktree("one")?, lab.fresh_worktree("two")?);
    store_units(&one, &lab.shared())?;
    let age_store = |age: Duration| {
        let started = lab.shared().join("store/started");
        File::open(started)?.set_modified(SystemTime::now().checked_sub(age).ok_or(io::ErrorKind::InvalidInput)?)
    };
    lab.write("shared/expired/left-by-an-interrupted-deletion", "")?;

    // Execute
    age_store(DAY * 13)?;
    take_units(&two, &lab.shared())?;
    let kept = lab.stored_units()?;
    age_store(DAY * 15)?;
    take_units(&two, &lab.shared())?;
    store_units(&two, &lab.shared())?;

    // Assert
    assert_eq!(kept, [UNIT]);
    assert!(has_unit(&two));
    assert!(lab.stored_units()?.is_empty());
    assert!(!lab.shared().join("expired").exists());
    Ok(())
}

#[test]
fn a_project_without_cargo_shares_nothing_and_does_not_fail() -> TestResult {
    // Setup
    let lab = Lab::new()?;
    lab.write("site/index.html", "")?;
    lab.write("site/target/debug/.fingerprint/note", "")?;
    lab.commit("site")?;
    let site = lab.root.join("site");

    // Execute
    store_units(&site, &lab.shared())?;
    take_units(&site, &lab.shared())?;

    // Assert
    assert!(!lab.shared().exists());
    Ok(())
}

#[test]
fn a_store_that_cannot_be_written_is_an_error_and_leaves_the_worktree_as_it_was() -> TestResult {
    // Setup
    let lab = Lab::new()?;
    let one = lab.compiled_worktree("one")?;
    lab.write("shared", "a file, so nothing can be stored below it")?;

    // Execute
    let stored = store_units(&one, &lab.shared());

    // Assert
    assert!(stored.is_err());
    assert!(has_unit(&one));
    Ok(())
}

//! Shares compiled dependencies between worktrees that the pinned toolchain builds.

use std::collections::BTreeSet;
use std::fs::{self, File, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::{Duration, SystemTime};

use egregore_harness_env::shared_units::{store_units, take_units};
use egregore_test_support::compiled_unit::{LOCKFILE, UNIT, has_unit, write_unit};
use egregore_test_support::git::TempRepo;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Longer than any test copies.
const NO_LIMIT: Duration = Duration::from_secs(600);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// A directory below `target/` that holds worktrees and the directory they share.
struct Lab(TempRepo);

impl Lab {
    fn new() -> io::Result<Self> {
        TempRepo::below(Path::new(env!("CARGO_TARGET_TMPDIR")), "shared-units").map(Self)
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.0.path.join(relative)
    }

    fn shared(&self) -> PathBuf {
        self.path("shared")
    }

    fn write(&self, relative: &str, content: &str) -> io::Result<()> {
        self.0.write(relative, content)
    }

    fn commit(&self, directory: &str) -> io::Result<()> {
        for args in [&["init", "--quiet"][..], &["add", "--all"], &["commit", "--quiet", "--message", "base"]] {
            self.0.git(&[&["-C", directory], args].concat())?;
        }
        Ok(())
    }

    fn manifest(&self, directory: &str, name: &str, body: &str) -> io::Result<()> {
        let package = format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
        self.write(&format!("{directory}/Cargo.toml"), &format!("{package}{body}"))
    }

    /// Writes a package named after the last part of `directory`.
    fn package(&self, directory: &str, manifest: &str, source: &str) -> io::Result<()> {
        let name = directory.rsplit('/').next().unwrap_or(directory);
        self.manifest(directory, name, manifest)?;
        self.write(&format!("{directory}/src/lib.rs"), source)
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
        format!("file://{}", self.path(name).display())
    }

    /// Writes a worktree whose build script, macro, patched package, and program all say `name`, with a second
    /// workspace in `window/` that depends on a package outside of it.
    fn worktree(&self, name: &str) -> io::Result<PathBuf> {
        let patch = format!("[patch.\"{}\"]\npatched = {{ path = \"patched\" }}\n", self.git_url("patched"));
        let workspace = format!("[workspace]\nmembers = [\"macros\"]\nexclude = [\"patched\", \"window\"]\n{patch}");
        let (common, dependent) = (self.git_dependency("common"), self.git_dependency("dependent"));
        let app = format!("[dependencies]\nmacros = {{ path = \"macros\" }}\n{common}{dependent}{workspace}");
        self.manifest(name, "app", &app)?;
        let root = self.path(name);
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
        cargo.current_dir(workspace).env("CARGO_HOME", self.path("cargo-home")).env("CARGO_TERM_COLOR", "never");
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

    /// Writes a worktree that has compiled [`UNIT`], without running Cargo.
    fn compiled_worktree(&self, name: &str) -> io::Result<PathBuf> {
        self.write(&format!("{name}/Cargo.lock"), LOCKFILE)?;
        self.commit(name)?;
        write_unit(&self.path(name))?;
        Ok(self.path(name))
    }

    /// Writes a worktree whose compiled [`UNIT`] ran a build script, which printed `printed` and wrote `written` to
    /// `file` in its output directory. `{profile}` in either stands for the worktree's `target/debug`.
    fn built_worktree(&self, name: &str, printed: &str, [file, written]: [&str; 2]) -> io::Result<PathBuf> {
        let worktree = self.compiled_worktree(name)?;
        let profile = worktree.join("target/debug").display().to_string();
        let build = format!("{name}/target/debug/build/{UNIT}");
        self.write(&format!("{build}/out/{file}"), &written.replace("{profile}", &profile))?;
        self.write(&format!("{build}/output"), &printed.replace("{profile}", &profile))?;
        Ok(worktree)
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
    take_units(&two, &lab.shared(), NO_LIMIT)?;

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
    take_units(&two, &lab.shared(), NO_LIMIT)?;

    // Assert
    let build = lab.build(&two.join("window"), &release)?;
    assert_eq!(build.compiled, packages(&["macros", "window"]));
    assert_eq!(build.said, "two common\n");
    Ok(())
}

#[test]
fn a_dependency_that_one_worktree_compiled_after_its_dependent_in_another_leaves_both_reusable() -> TestResult {
    // Setup
    let lab = Lab::new()?;
    lab.package("base", "", "pub const WORD: &str = \"base\";")?;
    lab.commit("base")?;
    let on_base = format!("[dependencies]\n{}", lab.git_dependency("base"));
    lab.package("above", &on_base, "pub use base::WORD;")?;
    lab.commit("above")?;
    let app = format!("{on_base}{}[workspace]\n", lab.git_dependency("above"));
    let worktrees = ["one", "two", "three"].map(|name| -> io::Result<PathBuf> {
        lab.manifest(name, "app", &app)?;
        lab.write(&format!("{name}/src/main.rs"), "fn main() { println!(\"{}\", above::WORD); }")?;
        succeed(lab.cargo(&lab.path(name)).arg("generate-lockfile"))?;
        lab.commit(name)?;
        Ok(lab.path(name))
    });
    let [one, two, three] = worktrees;
    let (one, two, three) = (one?, two?, three?);
    lab.build(&one, &["build"])?;
    lab.build(&two, &["build", "--package", "base"])?;
    store_units(&two, &lab.shared())?;
    store_units(&one, &lab.shared())?;

    // Execute
    take_units(&three, &lab.shared(), NO_LIMIT)?;

    // Assert
    assert_eq!(lab.build(&three, &["build"])?.compiled, packages(&["app"]));
    Ok(())
}

#[test]
fn a_build_script_result_that_names_the_worktree_it_ran_in_is_not_stored() -> TestResult {
    // Setup
    let own = format!("cargo::metadata=root={{profile}}/build/{UNIT}/out");
    let another = "cargo::rustc-link-search={profile}/build/other-0123456789abcdef/out";
    let cases = [
        (own.as_str(), ["word", "text"], true),
        (own.as_str(), ["rules.rs", "// Made from {profile}/rules"], true),
        (another, ["word", "text"], false),
        (own.as_str(), ["lib/pkgconfig/common.pc", "prefix={profile}"], false),
    ];

    for (printed, written, is_stored) in cases {
        let lab = Lab::new()?;
        let one = lab.built_worktree("one", printed, written)?;

        // Execute
        store_units(&one, &lab.shared())?;

        // Assert
        assert_eq!(lab.stored_units()? == [UNIT], is_stored, "{printed} {written:?}");
    }
    Ok(())
}

#[test]
fn a_build_script_result_is_not_taken_once_a_file_that_it_watches_has_changed() -> TestResult {
    for instruction in ["cargo:rerun-if-changed", "cargo::rerun-if-changed"] {
        // Setup
        let lab = Lab::new()?;
        lab.write("header.h", "")?;
        let header = lab.path("header.h");
        let one = lab.built_worktree("one", &format!("{instruction}={}\n", header.display()), ["word", "text"])?;
        let (two, three) = (lab.fresh_worktree("two")?, lab.fresh_worktree("three")?);
        store_units(&one, &lab.shared())?;

        // Execute
        take_units(&two, &lab.shared(), NO_LIMIT)?;
        File::options().write(true).open(&header)?.set_modified(SystemTime::now() + DAY)?;
        take_units(&three, &lab.shared(), NO_LIMIT)?;

        // Assert
        assert!(has_unit(&two), "{instruction}");
        assert!(!has_unit(&three), "{instruction}");
    }
    Ok(())
}

#[test]
fn a_call_without_time_left_takes_nothing_and_the_next_call_takes_the_rest() -> TestResult {
    // Setup
    let lab = Lab::new()?;
    let (one, two) = (lab.compiled_worktree("one")?, lab.fresh_worktree("two")?);
    store_units(&one, &lab.shared())?;

    // Execute
    take_units(&two, &lab.shared(), Duration::ZERO)?;
    let taken_without_time = has_unit(&two);
    take_units(&two, &lab.shared(), NO_LIMIT)?;

    // Assert
    assert!(!taken_without_time);
    assert!(has_unit(&two));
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
    take_units(&fresh, &lab.shared(), NO_LIMIT)?;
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
    take_units(&two, &lab.shared(), NO_LIMIT)?;
    let taken_from_partial_copy = has_unit(&two);
    store_units(&one, &lab.shared())?;
    take_units(&two, &lab.shared(), NO_LIMIT)?;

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
fn a_unit_is_stored_with_its_own_artifacts_only() -> TestResult {
    // Setup
    let lab = Lab::new()?;
    let one = lab.compiled_worktree("one")?;
    lab.write("one/target/debug/deps/libapp-fedcba9876543210.rlib", "the worktree's own")?;

    // Execute
    store_units(&one, &lab.shared())?;

    // Assert
    let stored = names(&lab.shared().join("store/target/debug/units").join(UNIT).join("deps"))?;
    assert_eq!(stored, ["libcommon-0123456789abcdef.rlib"]);
    Ok(())
}

#[test]
fn a_target_directory_with_an_unreadable_entry_is_an_error() -> TestResult {
    for entry in [".fingerprint", ".egregore-settled-units", &format!("build/{UNIT}/output")] {
        // Setup
        let lab = Lab::new()?;
        let one = lab.built_worktree("one", "", ["word", "text"])?;
        lab.write("one/target/debug/.egregore-settled-units", "")?;
        let entry = one.join("target/debug").join(entry);
        fs::set_permissions(&entry, Permissions::from_mode(0o200))?;

        // Execute
        let stored = store_units(&one, &lab.shared());

        // Assert
        fs::set_permissions(&entry, Permissions::from_mode(0o700))?;
        assert!(stored.is_err(), "{}", entry.display());
    }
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
    take_units(&two, &lab.shared(), NO_LIMIT)?;
    let taken_during_build = has_unit(&two);
    building_two.unlock()?;
    take_units(&two, &lab.shared(), NO_LIMIT)?;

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

    // Execute
    age_store(DAY * 13)?;
    take_units(&two, &lab.shared(), NO_LIMIT)?;
    let kept = lab.stored_units()?;
    age_store(DAY * 15)?;
    take_units(&two, &lab.shared(), NO_LIMIT)?;
    let deleted_at_start = !lab.shared().join("expired").exists();
    store_units(&two, &lab.shared())?;

    // Assert
    assert!(!deleted_at_start);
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
    let site = lab.path("site");

    // Execute
    store_units(&site, &lab.shared())?;
    take_units(&site, &lab.shared(), NO_LIMIT)?;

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

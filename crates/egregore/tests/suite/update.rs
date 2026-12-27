//! Runs `egregore update` from a copy of the binary in a scratch `bin` directory, with fake `git` and `cargo` first on
//! `PATH`.

use crate::isolated;
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use egregore_test_support::{checkout_commit, write_executable};

const HEAD_OF_MAIN: &str = "0123456789abcdef0123456789abcdef01234567";
const OLD_COMMIT: &str = "fedcba9876543210fedcba9876543210fedcba98";

/// Installs a package the way `cargo install --root <root> --rev <rev> <package>` does: it moves a fresh binary into
/// `<root>/bin`, which here holds a script that reports the revision it was built from.
const CARGO_INSTALLS: &str = r#"
while [ $# -gt 1 ]; do
  case "$1" in
    --root) root="$2" ;;
    --rev) rev="$2" ;;
  esac
  shift
done
mkdir -p "$root/bin"
case ":$PATH:" in *":$root/bin:"*) ;; *) echo "warning: be sure to add $root/bin to your PATH" >&2 ;; esac
printf '#!/bin/sh\necho "%s 0.1.0 (%s)"\n' "$1" "$rev" > "$root/bin/$1.new" && chmod +x "$root/bin/$1.new" && mv "$root/bin/$1.new" "$root/bin/$1"
"#;

/// Returns a fake `cargo` that fails to build when its arguments match the shell pattern `arguments`, and installs
/// otherwise.
fn cargo_failing_on(arguments: &str) -> String {
    format!(
        "case \"$*\" in {arguments}) echo 'error[E0425]: cannot find value `queue` in this scope' >&2; exit 101 ;; esac\n\
         {CARGO_INSTALLS}"
    )
}

/// A scratch install root whose `bin/egregore` is a copy of the binary under test, removed on drop.
struct Install {
    root: PathBuf,
}

impl Install {
    /// Builds an install root where `git ls-remote` reports `head` and `cargo` logs its arguments, then runs `cargo`.
    fn new(name: &str, head: &str, cargo: &str) -> io::Result<Self> {
        let root = env::temp_dir().join(format!("egregore-cli-update-{name}-{}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        let install = Self { root };
        fs::create_dir_all(install.root.join("bin"))?;
        fs::create_dir_all(install.root.join("fakes"))?;
        fs::create_dir_all(install.temp_dir())?;
        copy_binary(Path::new(env!("CARGO_BIN_EXE_egregore")), &install.egregore())?;
        install.fake("git", &format!("printf '%s\\trefs/heads/main\\n' {head}"))?;
        install.fake("cargo", &format!("echo \"$@\" >> '{}'\n{cargo}", install.cargo_log().display()))?;
        Ok(install)
    }

    fn egregore(&self) -> PathBuf {
        self.root.join("bin/egregore")
    }

    fn oneironautics(&self) -> PathBuf {
        self.root.join("bin/oneironautics")
    }

    /// Installs an `oneironautics` whose `--version` prints `version`.
    fn add_oneironautics(&self, version: &str) -> io::Result<()> {
        write_executable(&self.oneironautics(), &format!("#!/bin/sh\necho '{version}'\n"))
    }

    /// Installs an `oneironautics` built from `commit`.
    fn add_oneironautics_at(&self, commit: &str) -> io::Result<()> {
        self.add_oneironautics(&format!("oneironautics 0.1.0 ({commit})"))
    }

    /// Returns the bytes of `egregore` and `oneironautics`.
    fn binaries(&self) -> io::Result<[Vec<u8>; 2]> {
        Ok([fs::read(self.egregore())?, fs::read(self.oneironautics())?])
    }

    fn update(&self) -> io::Result<Output> {
        let path = format!("{}:/usr/bin:/bin", self.root.join("fakes").display());
        isolated::binary(self.egregore(), &self.root)
            .arg("update")
            .env("PATH", path)
            .env("TMPDIR", self.temp_dir())
            .output()
    }

    /// Returns each `cargo` call's arguments, one call per entry, or none when `cargo` never ran.
    fn cargo_calls(&self) -> io::Result<Vec<String>> {
        match fs::read_to_string(self.cargo_log()) {
            Ok(log) => Ok(log.lines().map(str::to_owned).collect()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(err) => Err(err),
        }
    }

    /// Returns each `cargo` call as the package it names and whether it installs into this root.
    fn cargo_targets(&self) -> io::Result<Vec<(String, Target)>> {
        let real = format!("--root {} ", self.root.display());
        let targets = self.cargo_calls()?.into_iter().map(|call| {
            let package = call.rsplit(' ').next().map_or_else(String::new, str::to_owned);
            (package, if call.contains(&real) { Target::Installed } else { Target::Scratch })
        });
        Ok(targets.collect())
    }

    fn temp_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }

    fn cargo_log(&self) -> PathBuf {
        self.root.join("cargo.log")
    }

    fn fake(&self, name: &str, body: &str) -> io::Result<()> {
        write_executable(&self.root.join("fakes").join(name), &format!("#!/bin/sh\n{body}\n"))
    }
}

impl Drop for Install {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.root));
    }
}

/// Where one `cargo install` call puts its binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Scratch,
    Installed,
}

fn calls<const N: usize>(calls: [(&str, Target); N]) -> Vec<(String, Target)> {
    calls.into_iter().map(|(package, target)| (package.to_owned(), target)).collect()
}

/// Copies `source` to `target` from a child `cp`, leaving no descriptor here open for writing on the copy.
fn copy_binary(source: &Path, target: &Path) -> io::Result<()> {
    let copied = Command::new("cp").arg(source).arg(target).status()?;
    if copied.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("could not copy {} to {}", source.display(), target.display())))
    }
}

/// Returns `egregore --version` from the binary under test.
fn version() -> io::Result<String> {
    // `--version` reads and writes nothing under its home, so the home need not exist.
    let home = env::temp_dir().join(format!("egregore-cli-version-{}", std::process::id()));
    let output = isolated::egregore(&home).arg("--version").output()?;
    Ok(text(&output.stdout))
}

/// Returns the commit the binary under test was built from, as `egregore --version` names it.
fn built_commit() -> io::Result<String> {
    let version = version()?;
    let commit = version.trim().strip_suffix(')').and_then(|rest| rest.rsplit_once(" (")).map(|(_, commit)| commit);
    commit.map(str::to_owned).ok_or_else(|| io::Error::other(format!("no commit in `{version}`")))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn holds(binary: &Path, commit: &str) -> bool {
    fs::read_to_string(binary).is_ok_and(|body| body.contains(commit))
}

#[test]
fn version_names_the_commit_it_was_built_from() {
    // Setup
    let commit = checkout_commit(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("run git");

    // Execute
    let version = version().expect("run egregore");

    // Assert
    assert_eq!(version, format!("egregore 0.1.0 ({commit})\n"));
}

#[test]
fn update_installs_the_head_of_main_over_the_running_binary() {
    // Setup
    let install = Install::new("installs", HEAD_OF_MAIN, CARGO_INSTALLS).expect("install root");
    let commit = built_commit().expect("commit");

    // Execute
    let output = install.update().expect("run egregore");

    // Assert
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(holds(&install.egregore(), HEAD_OF_MAIN));
    let ran = install.cargo_calls().expect("cargo log");
    let source = format!("--git https://github.com/xarillian/egregore --rev {HEAD_OF_MAIN}");
    assert!(ran.iter().all(|call| call.contains(&source)), "{ran:?}");
    let said = text(&output.stdout);
    assert!(said.contains(&format!("Replaced {commit} with {HEAD_OF_MAIN}")), "{said}");
}

#[test]
fn update_without_oneironautics_does_not_install_it() {
    // Setup
    let install = Install::new("alone", HEAD_OF_MAIN, CARGO_INSTALLS).expect("install root");

    // Execute
    let output = install.update().expect("run egregore");

    // Assert
    assert!(output.status.success(), "{}", text(&output.stderr));
    let expected = calls([("egregore", Target::Scratch), ("egregore", Target::Installed)]);
    assert_eq!(install.cargo_targets().expect("cargo log"), expected);
    assert!(!install.oneironautics().exists());
}

#[test]
fn update_builds_both_packages_before_it_installs_either() {
    // Setup
    let install = Install::new("both", HEAD_OF_MAIN, CARGO_INSTALLS).expect("install root");
    install.add_oneironautics_at(OLD_COMMIT).expect("oneironautics");

    // Execute
    let output = install.update().expect("run egregore");

    // Assert
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(holds(&install.egregore(), HEAD_OF_MAIN) && holds(&install.oneironautics(), HEAD_OF_MAIN));
    let expected = calls([
        ("egregore", Target::Scratch),
        ("oneironautics", Target::Scratch),
        ("egregore", Target::Installed),
        ("oneironautics", Target::Installed),
    ]);
    assert_eq!(install.cargo_targets().expect("cargo log"), expected);
    let ran = install.cargo_calls().expect("cargo log");
    let target_dirs: Vec<_> =
        ran.iter().filter_map(|call| call.split("--target-dir ").nth(1)?.split(' ').next()).collect();
    assert_eq!(target_dirs.len(), ran.len(), "{ran:?}");
    assert!(target_dirs.iter().all(|dir| *dir == target_dirs[0]), "{ran:?}");
    assert!(Path::new(target_dirs[0]).starts_with(install.temp_dir()), "{ran:?}");
    assert_eq!(fs::read_dir(install.temp_dir()).expect("temp dir").count(), 0, "scratch left behind");
    let stderr = text(&output.stderr);
    assert!(!stderr.contains(&format!("add {}", install.temp_dir().display())), "{stderr}");
}

#[test]
fn update_replaces_only_a_stale_oneironautics() {
    for (name, version) in
        [("stale", format!("oneironautics 0.1.0 ({OLD_COMMIT})")), ("unnamed", "oneironautics 0.1.0".to_owned())]
    {
        // Setup
        let commit = built_commit().expect("commit");
        let install = Install::new(name, &commit, CARGO_INSTALLS).expect("install root");
        install.add_oneironautics(&version).expect("oneironautics");
        let egregore = fs::read(install.egregore()).expect("binary");

        // Execute
        let output = install.update().expect("run egregore");

        // Assert
        assert!(output.status.success(), "{}", text(&output.stderr));
        assert!(holds(&install.oneironautics(), &commit), "{name}");
        assert_eq!(fs::read(install.egregore()).expect("binary"), egregore, "{name}");
        let expected = calls([("oneironautics", Target::Scratch), ("oneironautics", Target::Installed)]);
        assert_eq!(install.cargo_targets().expect("cargo log"), expected, "{name}");
    }
}

#[test]
fn update_replaces_an_oneironautics_whose_version_check_fails() {
    // Setup
    let install = Install::new("broken", HEAD_OF_MAIN, CARGO_INSTALLS).expect("install root");
    let broken = format!("#!/bin/sh\necho 'oneironautics 0.1.0 ({HEAD_OF_MAIN})'\nexit 1\n");
    write_executable(&install.oneironautics(), &broken).expect("oneironautics");

    // Execute
    let output = install.update().expect("run egregore");

    // Assert
    assert!(output.status.success(), "{}", text(&output.stderr));
    let ran = install.cargo_targets().expect("cargo log");
    assert!(ran.contains(&("oneironautics".to_owned(), Target::Installed)), "{ran:?}");
}

#[test]
fn update_leaves_an_oneironautics_at_the_head_of_main_alone() {
    // Setup
    let install = Install::new("behind", HEAD_OF_MAIN, CARGO_INSTALLS).expect("install root");
    install.add_oneironautics_at(HEAD_OF_MAIN).expect("oneironautics");

    // Execute
    let output = install.update().expect("run egregore");

    // Assert
    assert!(output.status.success(), "{}", text(&output.stderr));
    let expected = calls([("egregore", Target::Scratch), ("egregore", Target::Installed)]);
    assert_eq!(install.cargo_targets().expect("cargo log"), expected);
}

#[test]
fn update_at_the_head_of_main_builds_nothing() {
    // Setup
    let commit = built_commit().expect("commit");
    let install = Install::new("current", &commit, CARGO_INSTALLS).expect("install root");
    install.add_oneironautics_at(&commit).expect("oneironautics");

    // Execute
    let output = install.update().expect("run egregore");

    // Assert
    assert!(output.status.success(), "{}", text(&output.stderr));
    let said = text(&output.stdout);
    for package in ["egregore", "oneironautics"] {
        assert!(said.contains(&format!("{package} {commit} is already at")), "{said}");
    }
    assert_eq!(install.cargo_calls().expect("cargo log"), Vec::<String>::new());
}

#[test]
fn a_failed_build_of_either_package_changes_no_binary_and_names_it() {
    for package in ["egregore", "oneironautics"] {
        // Setup
        let cargo = cargo_failing_on(&format!("*\" {package}\""));
        let install = Install::new(&format!("fails-{package}"), HEAD_OF_MAIN, &cargo).expect("install root");
        install.add_oneironautics_at(OLD_COMMIT).expect("oneironautics");
        let before = install.binaries().expect("binaries");

        // Execute
        let output = install.update().expect("run egregore");

        // Assert
        assert!(!output.status.success());
        let stderr = text(&output.stderr);
        assert!(stderr.contains("cannot find value `queue`"), "{stderr}");
        assert!(stderr.contains(&format!("Could not build {package};")), "{stderr}");
        assert_eq!(install.binaries().expect("binaries"), before, "{package}");
        assert_eq!(fs::read_dir(install.temp_dir()).expect("temp dir").count(), 0, "scratch left behind");
    }
}

#[test]
fn a_failed_install_names_the_package_and_exits_non_zero() {
    // Setup
    let install = Install::new("uninstallable", HEAD_OF_MAIN, CARGO_INSTALLS).expect("install root");
    install.add_oneironautics_at(OLD_COMMIT).expect("oneironautics");
    let cargo = cargo_failing_on(&format!("*\"--root {} \"*\" oneironautics\"", install.root.display()));
    install.fake("cargo", &cargo).expect("cargo");

    // Execute
    let output = install.update().expect("run egregore");

    // Assert
    assert!(!output.status.success());
    let stderr = text(&output.stderr);
    assert!(stderr.contains("Could not install oneironautics;"), "{stderr}");
    assert!(holds(&install.egregore(), HEAD_OF_MAIN));
    assert!(holds(&install.oneironautics(), OLD_COMMIT));
}

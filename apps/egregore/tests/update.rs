//! Runs `egregore update` from a copy of the binary in a scratch `bin` directory, with fake `git` and `cargo` first on
//! `PATH`.

mod isolated;

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use egregore_test_support::write_executable;

const HEAD_OF_MAIN: &str = "0123456789abcdef0123456789abcdef01234567";

/// Installs the new commit the way `cargo install --root <root> --rev <rev>` does: it moves a fresh binary into
/// `<root>/bin`, which here holds a script that reports the revision it was built from.
const CARGO_INSTALLS: &str = r#"
while [ $# -gt 0 ]; do
  case "$1" in
    --root) root="$2" ;;
    --rev) rev="$2" ;;
  esac
  shift
done
printf '#!/bin/sh\necho "egregore 0.1.0 (%s)"\n' "$rev" > "$root/bin/egregore.new" && chmod +x "$root/bin/egregore.new" && mv "$root/bin/egregore.new" "$root/bin/egregore"
"#;

const CARGO_FAILS: &str = "echo 'error[E0425]: cannot find value `queue` in this scope' >&2\nexit 101";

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
        copy_binary(Path::new(env!("CARGO_BIN_EXE_egregore")), &install.binary())?;
        install.fake("git", &format!("printf '%s\\trefs/heads/main\\n' {head}"))?;
        install.fake("cargo", &format!("echo \"$@\" >> '{}'\n{cargo}", install.cargo_log().display()))?;
        Ok(install)
    }

    fn binary(&self) -> PathBuf {
        self.root.join("bin/egregore")
    }

    fn update(&self) -> io::Result<Output> {
        let path = format!("{}:/usr/bin:/bin", self.root.join("fakes").display());
        isolated::binary(self.binary(), &self.root).arg("update").env("PATH", path).output()
    }

    /// Returns each `cargo` call's arguments, one call per line.
    fn cargo_calls(&self) -> io::Result<String> {
        fs::read_to_string(self.cargo_log())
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

/// Returns the commit of the checkout these tests run in, or `unknown` outside a git checkout.
fn checkout_commit() -> io::Result<String> {
    let output = Command::new("git").args(["rev-parse", "HEAD"]).current_dir(env!("CARGO_MANIFEST_DIR")).output()?;
    Ok(if output.status.success() { text(&output.stdout).trim().to_owned() } else { "unknown".to_owned() })
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn version_names_the_commit_it_was_built_from() {
    let commit = checkout_commit().expect("run git");

    let version = version().expect("run egregore");

    assert_eq!(version, format!("egregore 0.1.0 ({commit})\n"));
}

#[test]
fn update_installs_the_head_of_main_over_the_running_binary() {
    let install = Install::new("installs", HEAD_OF_MAIN, CARGO_INSTALLS).expect("install root");

    let output = install.update().expect("run egregore");

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(fs::read_to_string(install.binary()).expect("binary").contains(HEAD_OF_MAIN));
    let calls = install.cargo_calls().expect("cargo ran");
    assert!(calls.contains(&format!("--git https://github.com/xarillian/egregore --rev {HEAD_OF_MAIN}")), "{}", calls);
    assert!(
        text(&output.stdout).contains(&format!("Replaced {} with {HEAD_OF_MAIN}", built_commit().expect("commit"))),
        "{}",
        text(&output.stdout)
    );
}

#[test]
fn update_at_the_head_of_main_builds_nothing() {
    let install = Install::new("current", &built_commit().expect("commit"), CARGO_INSTALLS).expect("install root");

    let output = install.update().expect("run egregore");

    assert!(output.status.success(), "{}", text(&output.stderr));
    let said = text(&output.stdout);
    assert!(said.contains(&format!("egregore {} is already at", built_commit().expect("commit"))), "{said}");
    assert!(!install.cargo_log().exists(), "cargo ran");
}

#[test]
fn failed_build_keeps_the_installed_binary_and_exits_non_zero() {
    let install = Install::new("fails", HEAD_OF_MAIN, CARGO_FAILS).expect("install root");
    let before = fs::read(install.binary()).expect("binary");

    let output = install.update().expect("run egregore");

    assert!(!output.status.success());
    assert!(text(&output.stderr).contains("cannot find value `queue`"), "{}", text(&output.stderr));
    assert_eq!(fs::read(install.binary()).expect("binary"), before);
}

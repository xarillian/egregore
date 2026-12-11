//! Runs egregore with a stand-in `gh` on `PATH` to check where it gets its GitHub token.

mod isolated;
mod support;

use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Output;

const STUB_TOKEN: &str = "gho_stubbed";
const PRINTS_TOKEN: &str = "printf '%s\\n' gho_stubbed";
const PRINTS_NOTHING: &str = "exit 0";
const LOGGED_OUT: &str = "echo 'no oauth token found for github.com' >&2\nexit 1";

/// Holds a project checkout, machine config, and stand-in `gh` unique to one test, removed on drop.
struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> io::Result<Self> {
        let path = env::temp_dir().join(format!("egregore-cli-gh-{name}-{}", std::process::id()));
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        fs::create_dir_all(path.join(".agents"))?;
        fs::write(path.join(".agents/egregore.toml"), "default_branch = \"main\"\n\n[pickup]\nunfiltered = true\n")?;
        fs::write(path.join("config.toml"), "")?;
        fs::write(path.join("body.md"), "Body.\n")?;
        Ok(Self { path })
    }

    /// Runs egregore with only the token variables in `vars` set and a `gh` that logs its arguments, then runs `gh`.
    fn egregore(&self, gh: &str, vars: &[(&str, &str)], args: &[&str]) -> io::Result<Output> {
        let script = format!("echo \"$*\" >> '{}'\n{gh}", self.gh_log().display());
        let path = support::gh_on_path(&self.path.join("fake-bin"), &script)?;
        let mut command = isolated::egregore(&self.path);
        command
            .current_dir(&self.path)
            .args(args)
            .env("PATH", path)
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .envs(vars.iter().copied());
        support::run(&mut command)
    }

    fn diagnose(&self, gh: &str, vars: &[(&str, &str)]) -> io::Result<Output> {
        let (repo, config) = (self.arg(""), self.arg("config.toml"));
        self.egregore(gh, vars, &["diagnose", "--repo-path", &repo, "--config", &config])
    }

    fn arg(&self, relative: &str) -> String {
        self.path.join(relative).display().to_string()
    }

    fn gh_log(&self) -> PathBuf {
        self.path.join("gh-calls.log")
    }

    /// Returns each `gh` call's arguments, one per line, or `None` when egregore never ran `gh`.
    fn gh_calls(&self) -> Option<String> {
        fs::read_to_string(self.gh_log()).ok()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _cleanup: io::Result<()> = fs::remove_dir_all(&self.path);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn assert_names_every_source(message: &str) {
    for source in ["GH_TOKEN", "GITHUB_TOKEN", "`gh auth login`"] {
        assert!(message.contains(source), "{source} missing from: {message}");
    }
}

#[test]
fn diagnose_names_gh_auth_token_when_no_variable_is_set() {
    let scratch = Scratch::new("from-gh").expect("scratch");

    let output = scratch.diagnose(PRINTS_TOKEN, &[]).expect("run egregore");

    let stdout = text(&output.stdout);
    assert!(stdout.contains("[PASS] github-token         read from gh auth token"), "{stdout}");
    assert!(!stdout.contains(STUB_TOKEN), "{stdout}");
    assert_eq!(scratch.gh_calls().as_deref(), Some("auth token --hostname github.com\n"));
}

fn assert_variable_wins_over_gh(var: &str) -> io::Result<()> {
    let scratch = Scratch::new(&format!("wins-{var}"))?;

    let output = scratch.diagnose(PRINTS_TOKEN, &[(var, "from-env")])?;

    let stdout = text(&output.stdout);
    assert!(stdout.contains(&format!("[PASS] github-token         read from {var}")), "{stdout}");
    assert!(!stdout.contains("from-env"), "{stdout}");
    assert_eq!(scratch.gh_calls(), None, "gh ran although {var} was set");
    Ok(())
}

#[test]
fn gh_token_wins_over_gh() {
    assert_variable_wins_over_gh("GH_TOKEN").expect("run egregore");
}

#[test]
fn github_token_wins_over_gh() {
    assert_variable_wins_over_gh("GITHUB_TOKEN").expect("run egregore");
}

#[test]
fn diagnose_says_no_token_was_found_when_gh_prints_nothing() {
    let scratch = Scratch::new("prints-nothing").expect("scratch");

    let output = scratch.diagnose(PRINTS_NOTHING, &[]).expect("run egregore");

    let stdout = text(&output.stdout);
    let line = stdout.lines().find(|line| line.contains("github-token")).unwrap_or_default();
    assert!(line.starts_with("[SKIP] github-token"), "{stdout}");
    assert_names_every_source(line);
}

#[test]
fn filing_an_issue_fails_naming_every_source_when_gh_is_logged_out() {
    let scratch = Scratch::new("file-logged-out").expect("scratch");
    let (body, repo) = (scratch.arg("body.md"), scratch.arg(""));

    let output = scratch
        .egregore(
            LOGGED_OUT,
            &[],
            &["issue", "create", "acme/widgets", "--title", "t", "--body-file", &body, "--repo-path", &repo],
        )
        .expect("run egregore");

    assert!(!output.status.success());
    assert_names_every_source(&text(&output.stderr));
    assert!(!text(&output.stderr).contains("no oauth token"), "gh's own stderr stays hidden");
}

#[test]
fn the_daemon_asks_gh_for_the_token_at_startup() {
    let scratch = Scratch::new("run-logged-out").expect("scratch");
    let config = format!("[[projects]]\nrepo = \"acme/widgets\"\npath = \"{}\"\n", scratch.path.display());
    fs::write(scratch.path.join("daemon.toml"), config).expect("daemon config");
    let (config, ledger) = (scratch.arg("daemon.toml"), scratch.arg("ledger.db"));

    let output = scratch
        .egregore(LOGGED_OUT, &[], &["daemon", "run", "--once", "--config", &config, "--ledger", &ledger])
        .expect("run");

    assert!(!output.status.success());
    assert_names_every_source(&text(&output.stderr));
    assert_eq!(scratch.gh_calls().as_deref(), Some("auth token --hostname github.com\n"), "gh runs once per process");
}

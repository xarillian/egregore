//! Runs egregore with a stand-in `gh` on `PATH` to check where it gets its GitHub token.

use crate::isolated;
use crate::support::window::open_window;
use crate::support::{self, stderr, stdout};

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Output;

use egregore_contracts::window::WINDOW_ENV;
use egregore_harness_env::identity::{AgentIdentityConfig, AttributionCheck, ServitorLaunch, wrap_with_identity};
use egregore_harness_env::tool_wrappers::WRAPPER_GUARD_ENV;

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
        fs::write(
            path.join(".agents/egregore.toml"),
            "default_branch = \"main\"\n\n[tracker]\nmaintainer = \"austin\"\n\n[queue]\nunfiltered = true\n",
        )?;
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
            .env(WINDOW_ENV, open_window(&self.path)?)
            .envs(vars.iter().copied());
        command.output()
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

fn assert_names_every_source(message: &str) {
    for source in ["GH_TOKEN", "GITHUB_TOKEN", "`gh auth login`"] {
        assert!(message.contains(source), "{source} missing from: {message}");
    }
}

#[test]
fn diagnose_names_gh_auth_token_when_no_variable_is_set() {
    // Setup
    let scratch = Scratch::new("from-gh").expect("scratch");

    // Execute
    let output = scratch.diagnose(PRINTS_TOKEN, &[]).expect("run egregore");

    // Assert
    let stdout = stdout(&output);
    assert!(stdout.contains("[PASS] github-token         read from gh auth token"), "{stdout}");
    assert!(!stdout.contains(STUB_TOKEN), "{stdout}");
    assert_eq!(scratch.gh_calls().as_deref(), Some("auth token --hostname github.com\n"));
}

#[test]
fn diagnose_skips_the_app_permissions_without_a_github_app() {
    // Setup
    let scratch = Scratch::new("no-app").expect("scratch");

    // Execute
    let output = scratch.diagnose(PRINTS_TOKEN, &[]).expect("run egregore");

    // Assert
    let stdout = stdout(&output);
    assert!(stdout.contains("[SKIP] app-permissions      the machine config has no [github_app] table"), "{stdout}");
}

#[test]
fn diagnose_reads_the_github_app_for_its_permissions_even_as_the_operator() {
    // Setup
    let scratch = Scratch::new("app-as-operator").expect("scratch");
    let key = scratch.arg("missing.pem");
    let config = format!(
        "identity = \"operator\"\n\n[github_app]\napp_id = 1\ninstallation_id = 2\nprivate_key_path = \"{key}\"\n"
    );
    fs::write(scratch.path.join("config.toml"), config).expect("machine config");

    // Execute
    let output = scratch.diagnose(PRINTS_TOKEN, &[]).expect("run egregore");

    // Assert
    let stdout = stdout(&output);
    let line = stdout.lines().find(|line| line.contains("app-permissions")).unwrap_or_default();
    assert!(line.starts_with("[SKIP] app-permissions"), "{stdout}");
    assert!(line.contains(&key), "{stdout}");
}

fn assert_variable_wins_over_gh(var: &str) -> io::Result<()> {
    // Setup
    let scratch = Scratch::new(&format!("wins-{var}"))?;

    // Execute
    let output = scratch.diagnose(PRINTS_TOKEN, &[(var, "from-env")])?;

    // Assert
    let stdout = stdout(&output);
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
    // Setup
    let scratch = Scratch::new("prints-nothing").expect("scratch");

    // Execute
    let output = scratch.diagnose(PRINTS_NOTHING, &[]).expect("run egregore");

    // Assert
    let stdout = stdout(&output);
    let line = stdout.lines().find(|line| line.contains("github-token")).unwrap_or_default();
    assert!(line.starts_with("[SKIP] github-token"), "{stdout}");
    assert_names_every_source(line);
}

#[test]
fn filing_an_issue_fails_naming_every_source_when_gh_is_logged_out() {
    // Setup
    let scratch = Scratch::new("file-logged-out").expect("scratch");
    let (body, repo) = (scratch.arg("body.md"), scratch.arg(""));

    // Execute
    let output = scratch
        .egregore(
            LOGGED_OUT,
            &[],
            &["issue", "create", "acme/widgets", "--title", "t", "--body-file", &body, "--repo-path", &repo],
        )
        .expect("run egregore");

    // Assert
    assert!(!output.status.success());
    assert_names_every_source(&stderr(&output));
    assert!(!stderr(&output).contains("no oauth token"), "gh's own stderr stays hidden");
}

#[test]
fn the_daemon_asks_gh_for_the_token_at_startup() {
    // Setup
    let scratch = Scratch::new("run-logged-out").expect("scratch");
    let config = format!("[projects.\"acme/widgets\"]\npath = \"{}\"\n", scratch.path.display());
    fs::write(scratch.path.join("daemon.toml"), config).expect("daemon config");
    let (config, ledger) = (scratch.arg("daemon.toml"), scratch.arg("ledger.db"));

    support::write_stand_in(&scratch.path.join("fake-bin/hc"), "echo '{\"terminals\":[]}'").expect("hc");

    // Execute
    let output = scratch
        .egregore(LOGGED_OUT, &[], &["daemon", "serve", "--once", "--config", &config, "--ledger", &ledger])
        .expect("run");

    // Assert
    assert!(output.status.success(), "{}", stderr(&output));
    assert_names_every_source(&support::text(&output));
    assert_eq!(scratch.gh_calls().as_deref(), Some("auth token --hostname github.com\n"), "gh runs once per process");
}

#[test]
fn token_github_exits_non_zero_without_starting_the_gh_wrapper() {
    // Setup
    let scratch = Scratch::new("token-skips-wrapper").expect("scratch");
    let tool_dir = scratch.path.join(".local/state/egregore/bin");
    let real_bin = scratch.path.join("real-bin");
    let real_gh_log = scratch.path.join("real-gh.log");
    support::write_stand_in(&real_bin.join("gh"), &format!("echo \"$*\" >> '{}'\n{LOGGED_OUT}", real_gh_log.display()))
        .expect("real gh");
    let canary = scratch.path.join("canary-egregore");
    let canary_ran = scratch.path.join("canary.ran");
    support::write_stand_in(&canary, &format!("touch '{}'\necho ghp_canary\n", canary_ran.display())).expect("canary");
    let launch = ServitorLaunch {
        egregore_bin: canary,
        config_path: None,
        tool_dir: tool_dir.clone(),
        search_path: Some(real_bin.clone().into()),
        gh_config_dir: scratch.path.join(".config/egregore/gh"),
        unset_env_vars: Vec::new(),
        preflight: None,
    };
    wrap_with_identity(vec!["true".to_owned()], &AgentIdentityConfig::Servitor(launch), &AttributionCheck::Skipped)
        .expect("install wrapper");
    let path = env::join_paths([&tool_dir, &real_bin]).expect("path");

    // Execute
    let output = isolated::egregore(&scratch.path)
        .args(["token", "github"])
        .env("PATH", path)
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .output()
        .expect("run egregore");

    // Assert
    assert!(!output.status.success());
    assert_names_every_source(&stderr(&output));
    assert!(!canary_ran.exists(), "the gh wrapper must never start");
    assert_eq!(fs::read_to_string(&real_gh_log).expect("real gh log"), "auth token --hostname github.com\n");
}

#[test]
fn token_github_skips_gh_when_wrapper_guard_is_set() {
    // Setup
    let scratch = Scratch::new("wrapper-guard").expect("scratch");
    let script = format!("echo \"$*\" >> '{}'\n{PRINTS_TOKEN}", scratch.gh_log().display());
    let path = support::gh_on_path(&scratch.path.join("fake-bin"), &script).expect("path");

    // Execute
    let output = isolated::egregore(&scratch.path)
        .args(["token", "github"])
        .env("PATH", path)
        .env(WRAPPER_GUARD_ENV, "1")
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .output()
        .expect("run egregore");

    // Assert
    assert!(!output.status.success());
    assert_names_every_source(&stderr(&output));
    assert_eq!(scratch.gh_calls(), None, "gh must not run when EGREGORE_TOOL_WRAPPER is set");
}

#[test]
fn token_github_in_a_servitor_terminal_exits_non_zero_without_running_gh() {
    // Setup
    let scratch = Scratch::new("servitor-token").expect("scratch");
    let real_bin = scratch.path.join("real-bin");
    let real_gh_log = scratch.path.join("real-gh.log");
    support::write_stand_in(
        &real_bin.join("gh"),
        &format!("echo \"$*\" >> '{}'\n{PRINTS_TOKEN}", real_gh_log.display()),
    )
    .expect("real gh");
    let launch = ServitorLaunch {
        egregore_bin: PathBuf::from(env!("CARGO_BIN_EXE_egregore")),
        config_path: None,
        tool_dir: scratch.path.join(".local/state/egregore/bin"),
        search_path: Some(real_bin.clone().into()),
        gh_config_dir: scratch.path.join(".config/egregore/gh"),
        unset_env_vars: Vec::new(),
        preflight: None,
    };
    let wrapped = wrap_with_identity(
        vec![env!("CARGO_BIN_EXE_egregore").to_owned(), "token".to_owned(), "github".to_owned()],
        &AgentIdentityConfig::Servitor(launch),
        &AttributionCheck::Skipped,
    )
    .expect("wrap");
    let path = env::join_paths([&real_bin, Path::new("/usr/bin"), Path::new("/bin")]).expect("path");

    // Execute
    let output = isolated::binary(&wrapped[0], &scratch.path)
        .args(&wrapped[1..])
        .env("PATH", path)
        .output()
        .expect("run wrapped");

    // Assert
    assert!(!output.status.success());
    assert_names_every_source(&stderr(&output));
    assert!(!real_gh_log.exists(), "servitor terminal must not run real gh");
}

#[test]
fn gh_wrapper_in_servitor_terminal_exits_non_zero_without_looping() {
    // Setup
    let scratch = Scratch::new("servitor-gh-loop").expect("scratch");
    let real_bin = scratch.path.join("real-bin");
    support::write_stand_in(&real_bin.join("gh"), "echo real-ran").expect("real gh");
    let launch = ServitorLaunch {
        egregore_bin: PathBuf::from(env!("CARGO_BIN_EXE_egregore")),
        config_path: None,
        tool_dir: scratch.path.join(".local/state/egregore/bin"),
        search_path: Some(real_bin.into()),
        gh_config_dir: scratch.path.join(".config/egregore/gh"),
        unset_env_vars: Vec::new(),
        preflight: None,
    };
    let wrapped = wrap_with_identity(
        vec!["gh".to_owned(), "pr".to_owned(), "view".to_owned()],
        &AgentIdentityConfig::Servitor(launch),
        &AttributionCheck::Skipped,
    )
    .expect("wrap");

    // Execute
    let output = isolated::binary(&wrapped[0], &scratch.path).args(&wrapped[1..]).output().expect("run wrapped");

    // Assert
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_names_every_source(&stderr(&output));
}

#[test]
fn isolated_egregore_strips_wrappers_and_hides_real_gh_login() {
    // Setup
    let scratch = Scratch::new("isolated-env").expect("scratch");
    let command = isolated::egregore(&scratch.path);
    let expected_gh_dir = scratch.path.join(".config/gh");

    // Execute
    let gh_config_dir =
        command.get_envs().find(|(key, _)| *key == OsStr::new("GH_CONFIG_DIR")).and_then(|(_, val)| val);
    let wrapper_guard = command.get_envs().find(|(key, _)| *key == OsStr::new(WRAPPER_GUARD_ENV));
    let output = isolated::egregore(&scratch.path)
        .args(["diagnose", "--repo-path", &scratch.arg(""), "--config", &scratch.arg("config.toml")])
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .output()
        .expect("diagnose");

    // Assert
    assert_eq!(gh_config_dir, Some(expected_gh_dir.as_os_str()));
    assert_eq!(wrapper_guard, Some((OsStr::new(WRAPPER_GUARD_ENV), None)));
    let stdout = stdout(&output);
    let line = stdout.lines().find(|line| line.contains("github-token")).unwrap_or_default();
    assert!(line.starts_with("[SKIP] github-token"), "{stdout}");
}

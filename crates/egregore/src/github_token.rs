//! Finds the operator's GitHub token: a token variable, then egregore's own secrets, then the `gh` login.

use std::env;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::secrets::Secret;
use egregore_harness_env::identity::{default_gh_config_dir, default_tool_dir};
use egregore_harness_env::tool_wrappers::{WRAPPER_GUARD_ENV, find_program, is_wrapper};

use crate::credentials::{keys_revision, why_unread};

/// How long a lookup that found no token counts, so that `gh auth login` takes effect without a restart.
const NO_TOKEN_FOR: Duration = Duration::from_secs(5);

/// Names every place egregore looks for a GitHub token, since the fix is the same whichever one came up empty.
pub(crate) const NO_GITHUB_TOKEN: &str = "no GitHub token: set GH_TOKEN or GITHUB_TOKEN in the environment or \
     ~/.config/egregore/secrets.env, or log in with `gh auth login`";

const TOKEN_VARIABLES: [(&str, TokenSource); 2] =
    [("GH_TOKEN", TokenSource::GhTokenVar), ("GITHUB_TOKEN", TokenSource::GithubTokenVar)];

/// Where egregore found its GitHub token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokenSource {
    GhTokenVar,
    GithubTokenVar,
    EgregoreSecrets,
    GhLogin,
}

impl fmt::Display for TokenSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::GhTokenVar => "GH_TOKEN",
            Self::GithubTokenVar => "GITHUB_TOKEN",
            Self::EgregoreSecrets => "GH_TOKEN in egregore's secrets file or keyring",
            Self::GhLogin => "gh auth token",
        })
    }
}

/// A GitHub token and its source. It has no `Debug`, so the token cannot slip into a log line.
#[derive(Clone)]
struct GitHubToken {
    value: String,
    source: TokenSource,
}

/// Returns the GitHub token, or an error naming every place egregore looks for one.
pub(crate) fn require_github_token() -> Result<String> {
    cached()?.map(|token| token.value).ok_or_else(|| {
        Error::Config(why_unread(Secret::GitHubToken).map_or_else(
            || NO_GITHUB_TOKEN.to_owned(),
            |why| format!("{why} You can also log in with `gh auth login`."),
        ))
    })
}

/// Returns where the GitHub token came from, or `None` when no source holds one.
pub(crate) fn github_token_source() -> Result<Option<TokenSource>> {
    Ok(cached()?.map(|token| token.source))
}

/// What a lookup found, and when.
struct Looked {
    revision: u64,
    at: Instant,
    found: std::result::Result<Option<GitHubToken>, String>,
}

impl Looked {
    fn still_holds(&self, revision: u64) -> bool {
        self.revision == revision && (matches!(self.found, Ok(Some(_))) || self.at.elapsed() < NO_TOKEN_FOR)
    }
}

/// Looks the token up once for each revision of the keys, so a daemon pass runs `gh` at most once. Looks again soon
/// after it found none.
fn cached() -> Result<Option<GitHubToken>> {
    static LOOKED: Mutex<Option<Looked>> = Mutex::new(None);
    let mut looked = LOOKED.lock().unwrap_or_else(PoisonError::into_inner);
    let revision = keys_revision();
    let found = match looked.take().filter(|last| last.still_holds(revision)) {
        Some(last) => looked.insert(last),
        None => {
            let stored = || crate::credentials::secret(Secret::GitHubToken).map_err(|err| err.to_string());
            let found = resolve(|name| env::var(name).ok(), stored, gh_auth_token);
            looked.insert(Looked { revision, at: Instant::now(), found })
        }
    };
    found.found.clone().map_err(Error::Config)
}

/// Takes the first token variable that holds more than whitespace, then egregore's own secrets, and asks `gh` only
/// when neither has one.
fn resolve(
    var: impl Fn(&str) -> Option<String>,
    stored: impl FnOnce() -> std::result::Result<Option<String>, String>,
    gh: impl FnOnce() -> Option<String>,
) -> std::result::Result<Option<GitHubToken>, String> {
    let from_variable = TOKEN_VARIABLES.into_iter().find_map(|(name, source)| {
        var(name).filter(|value| !value.trim().is_empty()).map(|value| GitHubToken { value, source })
    });
    if from_variable.is_some() {
        return Ok(from_variable);
    }
    if let Some(value) = stored()? {
        return Ok(Some(GitHubToken { value, source: TokenSource::EgregoreSecrets }));
    }
    Ok(gh().map(|value| GitHubToken { value, source: TokenSource::GhLogin }))
}

fn gh_auth_token() -> Option<String> {
    if is_wrapper_guard_set(env::var_os(WRAPPER_GUARD_ENV).as_deref())
        || is_isolated_gh_config(env::var_os("GH_CONFIG_DIR").as_deref(), default_gh_config_dir().ok().as_deref())
    {
        return None;
    }
    token_from_program("gh")
}

fn is_wrapper_guard_set(value: Option<&OsStr>) -> bool {
    value.is_some_and(|v| !v.is_empty())
}

fn is_isolated_gh_config(configured: Option<&OsStr>, isolated: Option<&Path>) -> bool {
    configured.zip(isolated).is_some_and(|(c, i)| Path::new(c) == i)
}

fn resolve_program(program: &OsStr, search_path: Option<&OsStr>, tool_dir: Option<&Path>) -> Option<PathBuf> {
    let path = Path::new(program);
    if !path.is_absolute() && path.components().count() == 1 {
        return find_program(program.to_str()?, search_path, tool_dir);
    }
    if is_wrapper(path) || tool_dir.is_some_and(|skip| path.parent() == Some(skip)) {
        return None;
    }
    Some(path.to_path_buf())
}

/// Runs `<program> auth token` for github.com and returns what it prints, or `None` when it cannot run, fails, or
/// prints nothing.
///
/// The host is pinned because egregore only calls `api.github.com`, while `GH_HOST` or an enterprise login can make
/// another host gh's default.
fn token_from_program(program: impl AsRef<OsStr>) -> Option<String> {
    let resolved =
        resolve_program(program.as_ref(), env::var_os("PATH").as_deref(), default_tool_dir().ok().as_deref())?;
    let output = Command::new(resolved)
        .args(["auth", "token", "--hostname", "github.com"])
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned()).filter(|token| !token.is_empty())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn vars(set: &[(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| set.iter().find(|(var, _)| *var == name).map(|(_, value)| (*value).to_owned())
    }

    fn found(token: std::result::Result<Option<GitHubToken>, String>) -> Option<(String, TokenSource)> {
        token.expect("resolves").map(|token| (token.value, token.source))
    }

    fn none_stored() -> std::result::Result<Option<String>, String> {
        Ok(None)
    }

    #[test]
    fn gh_token_wins_and_gh_never_runs() {
        // Setup
        let gh_ran = Cell::new(false);

        // Execute
        let token = resolve(vars(&[("GH_TOKEN", "a"), ("GITHUB_TOKEN", "b")]), none_stored, || {
            gh_ran.set(true);
            Some("c".to_owned())
        });

        // Assert
        assert_eq!(found(token), Some(("a".to_owned(), TokenSource::GhTokenVar)));
        assert!(!gh_ran.get());
    }

    #[test]
    fn github_token_is_used_when_gh_token_is_unset() {
        // Execute
        let token = resolve(vars(&[("GITHUB_TOKEN", "b")]), none_stored, || Some("c".to_owned()));

        // Assert
        assert_eq!(found(token), Some(("b".to_owned(), TokenSource::GithubTokenVar)));
    }

    #[test]
    fn a_blank_gh_token_falls_through_to_github_token() {
        // Execute
        let token = resolve(vars(&[("GH_TOKEN", "  "), ("GITHUB_TOKEN", "b")]), none_stored, || None);

        // Assert
        assert_eq!(found(token), Some(("b".to_owned(), TokenSource::GithubTokenVar)));
    }

    #[test]
    fn gh_supplies_the_token_when_no_variable_is_set() {
        // Execute
        let token = resolve(vars(&[]), none_stored, || Some("c".to_owned()));

        // Assert
        assert_eq!(found(token), Some(("c".to_owned(), TokenSource::GhLogin)));
    }

    #[test]
    fn no_token_anywhere_finds_none() {
        // Execute & Assert
        assert_eq!(found(resolve(vars(&[("GITHUB_TOKEN", "")]), none_stored, || None)), None);
    }

    #[test]
    fn egregore_secrets_come_before_the_gh_login() {
        // Setup
        let stored = || Ok(Some("from-secrets".to_owned()));

        // Execute
        let token = resolve(vars(&[]), stored, || Some("c".to_owned()));

        // Assert
        assert_eq!(found(token), Some(("from-secrets".to_owned(), TokenSource::EgregoreSecrets)));
    }

    #[test]
    fn an_unreadable_secrets_file_is_an_error_not_a_missing_token() {
        // Setup
        let stored = || Err("secrets file line 3: it is not NAME=value".to_owned());

        // Execute
        let token = resolve(vars(&[]), stored, || Some("c".to_owned()));

        // Assert
        assert_eq!(token.err().as_deref(), Some("secrets file line 3: it is not NAME=value"));
    }

    #[test]
    fn program_output_is_trimmed_and_carries_the_pinned_host() {
        // Execute & Assert
        assert_eq!(token_from_program("echo").as_deref(), Some("auth token --hostname github.com"));
    }

    #[test]
    fn a_failing_program_gives_no_token() {
        // Execute & Assert
        assert_eq!(token_from_program("false"), None);
    }

    #[test]
    fn a_program_that_prints_nothing_gives_no_token() {
        // Execute & Assert
        assert_eq!(token_from_program("true"), None);
    }

    #[test]
    fn a_missing_program_gives_no_token() {
        // Execute & Assert
        assert_eq!(token_from_program("egregore-test-no-such-gh"), None);
    }

    #[test]
    fn sources_display_as_the_names_users_set() {
        // Execute
        let names = [TokenSource::GhTokenVar, TokenSource::GithubTokenVar, TokenSource::GhLogin].map(|s| s.to_string());

        // Assert
        assert_eq!(names, ["GH_TOKEN", "GITHUB_TOKEN", "gh auth token"]);
        assert_eq!(TokenSource::EgregoreSecrets.to_string(), "GH_TOKEN in egregore's secrets file or keyring");
    }

    #[test]
    fn resolve_program_skips_wrapper_dir_and_egregore_wrappers_on_path() {
        // Setup
        let dir = env::temp_dir().join(format!("egregore-github-token-resolve-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        let tool_dir = dir.join("tool-dir");
        let other_dir = dir.join("other-wrappers");
        let real_bin = dir.join("real-bin");
        let real_gh = real_bin.join("gh");
        egregore_test_support::write_executable(&tool_dir.join("gh"), "#!/bin/sh\necho tool-dir\n").expect("write");
        egregore_test_support::write_executable(
            &other_dir.join("gh"),
            &format!("{}\necho foreign\n", egregore_harness_env::tool_wrappers::WRAPPER_HEADER),
        )
        .expect("write");
        egregore_test_support::write_executable(&real_gh, "#!/bin/sh\necho real\n").expect("write");
        let path = env::join_paths([&tool_dir, &other_dir, &real_bin]).expect("path");

        // Execute
        let resolved = resolve_program(OsStr::new("gh"), Some(&path), Some(&tool_dir));

        // Assert
        assert_eq!(resolved, Some(real_gh));
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn token_from_program_refuses_a_direct_path_to_a_wrapper() {
        // Setup
        let dir = env::temp_dir().join(format!("egregore-github-token-direct-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        let wrapper = dir.join("gh");
        let marker = dir.join("ran");
        egregore_test_support::write_executable(
            &wrapper,
            &format!(
                "{} runs gh\ntouch '{}'\necho ghp_should_not_run\n",
                egregore_harness_env::tool_wrappers::WRAPPER_HEADER,
                marker.display()
            ),
        )
        .expect("write");

        // Execute
        let token = token_from_program(&wrapper);

        // Assert
        assert_eq!(token, None);
        assert!(!marker.exists(), "wrapper should never be executed");
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn wrapper_guard_and_isolated_gh_config_detect_servitor_context() {
        // Setup
        let isolated = Path::new("/tmp/egregore/gh");

        // Execute & Assert
        assert!(!is_wrapper_guard_set(None));
        assert!(!is_wrapper_guard_set(Some(OsStr::new(""))));
        assert!(is_wrapper_guard_set(Some(OsStr::new("1"))));

        assert!(!is_isolated_gh_config(None, Some(isolated)));
        assert!(!is_isolated_gh_config(Some(OsStr::new("/tmp/other/gh")), Some(isolated)));
        assert!(is_isolated_gh_config(Some(OsStr::new("/tmp/egregore/gh")), Some(isolated)));
    }

    #[test]
    fn a_found_token_counts_until_a_key_changes_and_a_missing_one_is_looked_for_again_after_a_while() {
        let now = Instant::now();
        let long_ago = now.checked_sub(NO_TOKEN_FOR * 2).expect("the machine is up for longer");
        let token = || Ok(Some(GitHubToken { value: "a".to_owned(), source: TokenSource::GhLogin }));
        for (found, at, looked_at, expected) in [
            (token(), long_ago, 3, true),
            (token(), now, 2, false),
            (Ok(None), now, 3, true),
            (Ok(None), long_ago, 3, false),
            (Err("Bitwarden is locked".to_owned()), long_ago, 3, false),
        ] {
            // Setup
            let looked = Looked { revision: looked_at, at, found };

            // Execute
            let still_holds = looked.still_holds(3);

            // Assert
            assert_eq!(still_holds, expected, "at revision {looked_at}, {:?} ago", at.elapsed());
        }
    }
}

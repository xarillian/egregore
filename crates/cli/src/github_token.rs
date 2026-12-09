//! Finds the GitHub token every command shares: a token variable, or else the `gh` login.

use std::env;
use std::fmt;
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};

use egregore_adapters::github::{GitHubAppTokenProvider, GitHubAuth};
use egregore_domain::daemon::GitHubAppConfig;
use egregore_domain::error::{Error, Result};

/// Names every place egregore looks for a GitHub token, since the fix is the same whichever one came up empty.
pub(crate) const NO_GITHUB_TOKEN: &str =
    "no GitHub token: set GH_TOKEN or GITHUB_TOKEN, or log in with `gh auth login`";

const TOKEN_VARIABLES: [(&str, TokenSource); 2] =
    [("GH_TOKEN", TokenSource::GhTokenVar), ("GITHUB_TOKEN", TokenSource::GithubTokenVar)];

/// Where egregore found its GitHub token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokenSource {
    GhTokenVar,
    GithubTokenVar,
    GhLogin,
}

impl fmt::Display for TokenSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::GhTokenVar => "GH_TOKEN",
            Self::GithubTokenVar => "GITHUB_TOKEN",
            Self::GhLogin => "gh auth token",
        })
    }
}

/// A GitHub token and its source. It has no `Debug`, so the token cannot slip into a log line.
struct GitHubToken {
    value: String,
    source: TokenSource,
}

/// Returns GitHub authentication preferring `[github_app]` when configured, falling back to a static token.
pub(crate) fn resolve_github_auth(app_config: Option<&GitHubAppConfig>) -> Result<GitHubAuth> {
    if let Some(cfg) = app_config {
        let provider = GitHubAppTokenProvider::from_config(cfg)?;
        return Ok(GitHubAuth::App(Arc::new(provider)));
    }
    Ok(GitHubAuth::Static(require_github_token()?))
}

/// Returns the GitHub token, or an error naming every place egregore looks for one.
pub(crate) fn require_github_token() -> Result<String> {
    cached().map(|token| token.value.clone()).ok_or_else(|| Error::Config(NO_GITHUB_TOKEN.to_owned()))
}

/// Returns where the GitHub token came from, or `None` when no source holds one.
pub(crate) fn github_token_source() -> Option<TokenSource> {
    cached().map(|token| token.source)
}

/// Looks the token up once per process, failure included, so a daemon pass runs `gh` at most once.
fn cached() -> Option<&'static GitHubToken> {
    static TOKEN: OnceLock<Option<GitHubToken>> = OnceLock::new();
    TOKEN.get_or_init(|| resolve(|name| env::var(name).ok(), gh_auth_token)).as_ref()
}

/// Takes the first token variable that holds more than whitespace, and asks `gh` only when neither does.
fn resolve(var: impl Fn(&str) -> Option<String>, gh: impl FnOnce() -> Option<String>) -> Option<GitHubToken> {
    TOKEN_VARIABLES
        .into_iter()
        .find_map(|(name, source)| {
            var(name).filter(|value| !value.trim().is_empty()).map(|value| GitHubToken { value, source })
        })
        .or_else(|| gh().map(|value| GitHubToken { value, source: TokenSource::GhLogin }))
}

fn gh_auth_token() -> Option<String> {
    token_from_program("gh")
}

/// Runs `<program> auth token` for github.com and returns what it prints, or `None` when it cannot run, fails, or
/// prints nothing.
///
/// The host is pinned because egregore only calls `api.github.com`, while `GH_HOST` or an enterprise login can make
/// another host gh's default.
fn token_from_program(program: &str) -> Option<String> {
    let output = Command::new(program)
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

    fn found(token: Option<GitHubToken>) -> Option<(String, TokenSource)> {
        token.map(|token| (token.value, token.source))
    }

    #[test]
    fn gh_token_wins_and_gh_never_runs() {
        let gh_ran = Cell::new(false);

        let token = resolve(vars(&[("GH_TOKEN", "a"), ("GITHUB_TOKEN", "b")]), || {
            gh_ran.set(true);
            Some("c".to_owned())
        });

        assert_eq!(found(token), Some(("a".to_owned(), TokenSource::GhTokenVar)));
        assert!(!gh_ran.get());
    }

    #[test]
    fn github_token_is_used_when_gh_token_is_unset() {
        let token = resolve(vars(&[("GITHUB_TOKEN", "b")]), || Some("c".to_owned()));

        assert_eq!(found(token), Some(("b".to_owned(), TokenSource::GithubTokenVar)));
    }

    #[test]
    fn a_blank_gh_token_falls_through_to_github_token() {
        let token = resolve(vars(&[("GH_TOKEN", "  "), ("GITHUB_TOKEN", "b")]), || None);

        assert_eq!(found(token), Some(("b".to_owned(), TokenSource::GithubTokenVar)));
    }

    #[test]
    fn gh_supplies_the_token_when_no_variable_is_set() {
        let token = resolve(vars(&[]), || Some("c".to_owned()));

        assert_eq!(found(token), Some(("c".to_owned(), TokenSource::GhLogin)));
    }

    #[test]
    fn no_token_anywhere_finds_none() {
        assert_eq!(found(resolve(vars(&[("GITHUB_TOKEN", "")]), || None)), None);
    }

    #[test]
    fn program_output_is_trimmed_and_carries_the_pinned_host() {
        assert_eq!(token_from_program("echo").as_deref(), Some("auth token --hostname github.com"));
    }

    #[test]
    fn a_failing_program_gives_no_token() {
        assert_eq!(token_from_program("false"), None);
    }

    #[test]
    fn a_program_that_prints_nothing_gives_no_token() {
        assert_eq!(token_from_program("true"), None);
    }

    #[test]
    fn a_missing_program_gives_no_token() {
        assert_eq!(token_from_program("egregore-test-no-such-gh"), None);
    }

    #[test]
    fn sources_display_as_the_names_users_set() {
        let names = [TokenSource::GhTokenVar, TokenSource::GithubTokenVar, TokenSource::GhLogin].map(|s| s.to_string());

        assert_eq!(names, ["GH_TOKEN", "GITHUB_TOKEN", "gh auth token"]);
    }
}

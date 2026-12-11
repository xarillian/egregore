//! `egregore token`: prints a cached GitHub App installation token or speaks the git credential-helper protocol.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use egregore_domain::error::{Error, Result};
use egregore_forge::github::GitHubAppTokenProvider;

use crate::wiring::load_daemon_config;

#[derive(Args)]
pub(crate) struct TokenArgs {
    /// Speak the git credential-helper protocol (`get`, `store`, `erase`) on stdin and stdout.
    #[arg(long)]
    git_credential: bool,
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`).
    #[arg(long)]
    config: Option<PathBuf>,
    /// Git credential-helper operation (`get`, `store`, or `erase`) when `--git-credential` is set.
    action: Option<String>,
}

/// Mints or reuses the configured GitHub App installation token.
pub(crate) fn handle_token(args: &TokenArgs) -> Result<ExitCode> {
    if args.git_credential {
        let action = args.action.as_deref().unwrap_or("get");
        let mut stdin = io::stdin().lock();
        let mut stdout = io::stdout().lock();
        run_git_credential(action, &mut stdin, &mut stdout, || mint_app_token(args.config.as_deref()))?;
        return Ok(ExitCode::SUCCESS);
    }

    if let Some(extra) = &args.action {
        return Err(Error::Validation(format!(
            "unexpected argument `{extra}`; pass `--git-credential` to run as a git credential helper"
        )));
    }
    let token = mint_app_token(args.config.as_deref())?;
    writeln!(io::stdout().lock(), "{token}")?;
    Ok(ExitCode::SUCCESS)
}

fn mint_app_token(config_path: Option<&std::path::Path>) -> Result<String> {
    let daemon_cfg = load_daemon_config(config_path)?;
    let app_cfg = daemon_cfg.github_app.as_ref().ok_or_else(|| {
        Error::Config(
            "no [github_app] table configured in ~/.config/egregore/config.toml; add app_id, installation_id, and \
             private_key_path"
                .to_owned(),
        )
    })?;
    GitHubAppTokenProvider::from_config(app_cfg)?.token()
}

/// Implements git's credential-helper protocol, returning `x-access-token` credentials for `github.com` only.
pub(crate) fn run_git_credential(
    action: &str,
    input: &mut impl BufRead,
    output: &mut impl Write,
    fetch_token: impl FnOnce() -> Result<String>,
) -> Result<()> {
    match action {
        "store" | "erase" => Ok(()),
        "get" => {
            let request = parse_credential_input(input)?;
            if !request.is_github_https() {
                return Ok(());
            }
            let token = fetch_token()?;
            writeln!(output, "protocol=https")?;
            writeln!(output, "host=github.com")?;
            writeln!(output, "username=x-access-token")?;
            writeln!(output, "password={token}")?;
            Ok(())
        }
        other => Err(Error::Validation(format!(
            "unsupported git credential action `{other}`; expected `get`, `store`, or `erase`"
        ))),
    }
}

#[derive(Default)]
struct CredentialRequest {
    protocol: Option<String>,
    host: Option<String>,
}

impl CredentialRequest {
    fn is_github_https(&self) -> bool {
        let host_ok = self.host.as_deref().is_some_and(|h| h.eq_ignore_ascii_case("github.com"));
        let protocol_ok = self.protocol.as_deref().is_none_or(|p| p.eq_ignore_ascii_case("https"));
        host_ok && protocol_ok
    }
}

fn parse_credential_input(input: &mut impl BufRead) -> Result<CredentialRequest> {
    let mut request = CredentialRequest::default();
    let mut line = String::new();
    loop {
        line.clear();
        let read = input.read_line(&mut line)?;
        if read == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            match key {
                "protocol" => request.protocol = Some(value.to_owned()),
                "host" => request.host = Some(value.to_owned()),
                _ => {}
            }
        }
    }
    Ok(request)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io::Cursor;

    use super::run_git_credential;

    #[test]
    fn git_credential_get_returns_app_token_for_github_com() {
        let mut input = Cursor::new("protocol=https\nhost=github.com\npath=xarillian/egregore.git\n\n");
        let mut out = Vec::new();

        run_git_credential("get", &mut input, &mut out, || Ok("ghs_secret_123".to_owned())).expect("credential");

        assert_eq!(
            String::from_utf8(out).expect("utf8"),
            "protocol=https\nhost=github.com\nusername=x-access-token\npassword=ghs_secret_123\n"
        );
    }

    #[test]
    fn git_credential_get_ignores_other_hosts_without_minting_a_token() {
        let called = Cell::new(false);
        let mut input = Cursor::new("protocol=https\nhost=gitlab.com\n\n");
        let mut out = Vec::new();

        run_git_credential("get", &mut input, &mut out, || {
            called.set(true);
            Ok("unused".to_owned())
        })
        .expect("ignored host");

        assert!(!called.get());
        assert!(out.is_empty());
    }

    #[test]
    fn git_credential_store_and_erase_are_silent_noops() {
        for action in ["store", "erase"] {
            let mut input = Cursor::new("protocol=https\nhost=github.com\n\n");
            let mut out = Vec::new();
            run_git_credential(action, &mut input, &mut out, || Ok("unused".to_owned())).expect("noop");
            assert!(out.is_empty(), "{action}");
        }
    }
}

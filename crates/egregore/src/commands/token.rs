//! `egregore token`: prints the credential an agent's tool acts with, or speaks the git credential-helper protocol.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, ValueEnum};

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::secrets::Credential;

use crate::credentials::credential;
use crate::wiring::load_optional_daemon_config;

#[derive(Args)]
pub(crate) struct TokenArgs {
    /// The credential to print.
    #[arg(value_enum, default_value = "github")]
    credential: CredentialArg,
    /// Speak the git credential-helper protocol for GitHub: `get` (the default), `store`, or `erase`.
    #[arg(long, value_name = "ACTION", num_args = 0..=1, default_missing_value = "get")]
    git_credential: Option<String>,
    /// Print the credential as the JSON headers an MCP client's `headersHelper` reads.
    #[arg(long, conflicts_with = "git_credential")]
    mcp_headers: bool,
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`).
    #[arg(long)]
    config: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum CredentialArg {
    Github,
    Linear,
    Gitlab,
    Forgejo,
}

impl From<CredentialArg> for Credential {
    fn from(arg: CredentialArg) -> Self {
        match arg {
            CredentialArg::Github => Self::GitHub,
            CredentialArg::Linear => Self::Linear,
            CredentialArg::Gitlab => Self::GitLab,
            CredentialArg::Forgejo => Self::Forgejo,
        }
    }
}

/// Prints the credential, made by the daemon when one is serving and from this machine's secrets otherwise.
pub(crate) fn handle_token(args: &TokenArgs) -> Result<ExitCode> {
    let machine = load_optional_daemon_config(args.config.as_deref())?;
    let fetch = |wanted: Credential| credential(wanted, machine.as_ref());
    if let Some(action) = &args.git_credential {
        let mut stdin = io::stdin().lock();
        let mut stdout = io::stdout().lock();
        run_git_credential(action, &mut stdin, &mut stdout, || fetch(Credential::GitHub))?;
        return Ok(ExitCode::SUCCESS);
    }
    let wanted = Credential::from(args.credential);
    let value = fetch(wanted)?;
    let mut stdout = io::stdout().lock();
    if args.mcp_headers {
        writeln!(stdout, "{}", serde_json::json!({ "Authorization": authorization(wanted, value) }))?;
    } else {
        writeln!(stdout, "{value}")?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Returns the `Authorization` header value for `value`. Linear's credential already is one.
fn authorization(credential: Credential, value: String) -> String {
    match credential {
        Credential::Linear => value,
        Credential::GitHub | Credential::GitLab => format!("Bearer {value}"),
        Credential::Forgejo => format!("token {value}"),
    }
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

    use clap::Parser;

    use super::{TokenArgs, authorization, run_git_credential};
    use egregore_factory_rules::secrets::Credential;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        token: TokenArgs,
    }

    #[test]
    fn git_runs_the_helper_with_its_action_after_the_flag() {
        // Execute
        let cli = Cli::try_parse_from(["token", "--config", "/c.toml", "--git-credential", "get"]).expect("parses");

        // Assert
        assert_eq!(cli.token.git_credential.as_deref(), Some("get"));
        assert_eq!(Credential::from(cli.token.credential), Credential::GitHub);
    }

    #[test]
    fn a_credential_is_named_by_its_word() {
        // Execute
        let cli = Cli::try_parse_from(["token", "linear", "--mcp-headers"]).expect("parses");

        // Assert
        assert_eq!(Credential::from(cli.token.credential), Credential::Linear);
        assert!(cli.token.mcp_headers);
    }

    #[test]
    fn mcp_headers_carry_a_bearer_token_except_linear_which_is_already_a_header() {
        // Execute
        let github = authorization(Credential::GitHub, "ghs_x".to_owned());
        let linear = authorization(Credential::Linear, "Bearer lin_oauth_y".to_owned());

        // Assert
        assert_eq!(github, "Bearer ghs_x");
        assert_eq!(linear, "Bearer lin_oauth_y");
    }

    #[test]
    fn git_credential_get_returns_app_token_for_github_com() {
        // Setup
        let mut input = Cursor::new("protocol=https\nhost=github.com\npath=xarillian/egregore.git\n\n");
        let mut out = Vec::new();

        // Execute
        run_git_credential("get", &mut input, &mut out, || Ok("ghs_secret_123".to_owned())).expect("credential");

        // Assert
        assert_eq!(
            String::from_utf8(out).expect("utf8"),
            "protocol=https\nhost=github.com\nusername=x-access-token\npassword=ghs_secret_123\n"
        );
    }

    #[test]
    fn git_credential_get_ignores_other_hosts_without_minting_a_token() {
        // Setup
        let called = Cell::new(false);
        let mut input = Cursor::new("protocol=https\nhost=gitlab.com\n\n");
        let mut out = Vec::new();

        // Execute
        run_git_credential("get", &mut input, &mut out, || {
            called.set(true);
            Ok("unused".to_owned())
        })
        .expect("ignored host");

        // Assert
        assert!(!called.get());
        assert!(out.is_empty());
    }

    #[test]
    fn git_credential_store_and_erase_are_silent_noops() {
        // Setup
        let request = "protocol=https\nhost=github.com\n\n";

        // Execute
        let printed = ["store", "erase"].map(|action| {
            let mut out = Vec::new();
            run_git_credential(action, &mut Cursor::new(request), &mut out, || Ok("unused".to_owned())).expect("noop");
            out
        });

        // Assert
        assert_eq!(printed, [Vec::<u8>::new(), Vec::new()]);
    }
}

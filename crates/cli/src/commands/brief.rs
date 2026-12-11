//! `egregore brief`: builds or sends the morning digest email.

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use egregore_domain::error::{Error, Result};
use egregore_engine::digest::{build_digest, send_digest};
use egregore_engine::time::epoch_secs_to_iso;
use egregore_runtime::email::ResendEmailAdapter;

use crate::wiring::{digest_addresses, load_optional_daemon_config, now_epoch_secs, open_ledger, resolve_secret};

#[derive(Args)]
pub(crate) struct BriefArgs {
    /// Send via Resend instead of printing the digest to stdout.
    #[arg(long)]
    send: bool,
    /// Recipient email (defaults to `[digest].to` or `$EGREGORE_DIGEST_TO`).
    #[arg(long)]
    to: Option<String>,
    /// Sender email (defaults to `[digest].from`, `$EGREGORE_DIGEST_FROM`, or `egregore@resend.dev`).
    #[arg(long)]
    from: Option<String>,
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`) that holds `[digest]` settings.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

pub(crate) fn handle_brief(args: BriefArgs) -> Result<ExitCode> {
    let daemon_cfg = load_optional_daemon_config(args.config.as_deref())?;
    let ledger_conn = open_ledger(args.ledger.as_deref())?;
    let now_iso = epoch_secs_to_iso(now_epoch_secs());
    let (recipient, sender_addr) = digest_addresses(daemon_cfg.as_ref(), args.to, args.from);

    if args.send {
        let recipient = recipient.filter(|addr| addr != "dry-run@localhost").ok_or_else(|| {
            Error::Config("--to, [digest].to, or EGREGORE_DIGEST_TO must be set with --send".to_owned())
        })?;
        let api_key = resolve_secret("RESEND_API_KEY").ok_or_else(|| {
            Error::Config(
                "RESEND_API_KEY must be set in env or system keyring (`service egregore key RESEND_API_KEY`) with --send"
                    .to_owned(),
            )
        })?;
        let adapter = ResendEmailAdapter::new(api_key);
        let email = send_digest(&ledger_conn, &adapter, &recipient, &sender_addr, &now_iso)?;
        writeln!(io::stdout().lock(), "Sent digest `{}` to {recipient}.", email.subject)?;
    } else {
        let recipient = recipient.as_deref().unwrap_or("dry-run@localhost");
        let email = build_digest(&ledger_conn, recipient, &sender_addr, &now_iso)?;
        writeln!(io::stdout().lock(), "Subject: {}\n\n{}", email.subject, email.text_body)?;
    }
    Ok(ExitCode::SUCCESS)
}

//! `egregore brief`: builds or sends the morning digest email, including a zero-token persistent-agent summary.

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use egregore_contracts::EmailSender as _;
use egregore_contracts::time::rfc3339_utc;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::LedgerStore as _;
use egregore_factory_workflows::digest::{DigestSection, build_digest_with_sections};
use egregore_swarm_runtime::email::ResendEmailAdapter;
use egregore_swarm_store::SwarmStore;
use jiff::Timestamp;
use jiff::tz::TimeZone;

use egregore_factory_rules::secrets::Secret;

use crate::credentials::require_secret;
use crate::wiring::{digest_addresses, load_optional_daemon_config, now_epoch_secs, open_ledger, resolve_ledger_path};

const SECONDS_PER_DAY: u64 = 86_400;
const EXPIRING_BRIEF_WINDOW_SECS: u64 = 7 * SECONDS_PER_DAY;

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
    let db_path = resolve_ledger_path(args.ledger.as_deref())?;
    let ledger_conn = open_ledger(Some(&db_path))?;
    let swarm_store = SwarmStore::open(&db_path)?;
    let now = now_epoch_secs();
    let now_iso = rfc3339_utc(now)?;
    let (recipient, sender_addr) = digest_addresses(daemon_cfg.as_ref(), args.to, args.from);
    let extra_sections: Vec<DigestSection> = persistent_digest_section(&swarm_store, now)?.into_iter().collect();

    if args.send {
        let recipient = recipient.filter(|addr| addr != "dry-run@localhost").ok_or_else(|| {
            Error::Config("--to, [digest].to, or EGREGORE_DIGEST_TO must be set with --send".to_owned())
        })?;
        let api_key = require_secret(Secret::ResendApiKey)?;
        let adapter = ResendEmailAdapter::new(api_key);
        let email = build_digest_with_sections(&ledger_conn, &recipient, &sender_addr, &now_iso, &extra_sections)?;
        adapter.send(&email)?;
        ledger_conn.record_digest_sent(&now_iso, &now_iso)?;
        writeln!(io::stdout().lock(), "Sent digest `{}` to {recipient}.", email.subject)?;
    } else {
        let recipient = recipient.as_deref().unwrap_or("dry-run@localhost");
        let email = build_digest_with_sections(&ledger_conn, recipient, &sender_addr, &now_iso, &extra_sections)?;
        writeln!(io::stdout().lock(), "Subject: {}\n\n{}", email.subject, email.text_body)?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Builds a shared zero-token persistent-agent digest section for both plain-text and HTML emails
/// sent by `egregore brief` and the daemon's scheduled digest.
pub(crate) fn persistent_digest_section(store: &SwarmStore, now_secs: u64) -> Result<Option<DigestSection>> {
    let agents = store.list_agents()?;
    if agents.is_empty() {
        return Ok(None);
    }
    let since = now_secs.saturating_sub(SECONDS_PER_DAY);
    let expiry_horizon = now_secs.saturating_add(EXPIRING_BRIEF_WINDOW_SECS);
    let mut items = Vec::with_capacity(agents.len());
    for agent in &agents {
        let batches = store.recent_batches(&agent.name, 200)?;
        let mut wakes = 0_u32;
        let mut answered = 0_u32;
        let mut declined = 0_u32;
        let mut abstained = 0_u32;
        let mut untouched = 0_u32;
        for batch in batches.iter().filter(|b| b.fired_at >= since) {
            wakes = wakes.saturating_add(1);
            answered = answered.saturating_add(batch.answered_count);
            declined = declined.saturating_add(batch.declined_count);
            abstained = abstained.saturating_add(batch.abstained_count);
            untouched = untouched.saturating_add(batch.untouched_count);
        }
        let pending = store.count_pending_by_priority(&agent.name)?;
        let held_total = pending.waking.saturating_add(pending.passive);
        let mut line = format!(
            "{} ({}, {}): {} wakes | {} answered, {} declined, {} abstained, {} untouched | {} pending | {} refused today",
            agent.name,
            agent.lifecycle,
            agent.state,
            wakes,
            answered,
            declined,
            abstained,
            untouched,
            held_total,
            agent.refused_wakes_today
        );
        let briefings = store.list_active_briefings(&agent.name, now_secs)?;
        for brief in briefings.iter().filter(|b| b.expires_at.is_some_and(|exp| exp <= expiry_horizon)) {
            if let Some(exp) = brief.expires_at {
                line.push_str(&format!(
                    "\n  expiring briefing `{}` (until {}): {}",
                    brief.brief_key,
                    utc_date(exp),
                    brief.body
                ));
            }
        }
        items.push(line);
    }
    Ok(Some(DigestSection { heading: "Persistent agents (last 24h)".to_owned(), items }))
}

fn utc_date(epoch_secs: u64) -> String {
    let Ok(secs) = i64::try_from(epoch_secs) else {
        return "1970-01-01".to_owned();
    };
    let Ok(ts) = Timestamp::from_second(secs) else {
        return "1970-01-01".to_owned();
    };
    TimeZone::UTC.to_datetime(ts).date().to_string()
}

#[cfg(test)]
mod tests {
    use egregore_factory_ledger::SqliteLedger;
    use egregore_factory_workflows::digest::build_digest_with_sections;
    use egregore_swarm_core::{AgentLifecycle, BatchOutcome, MailboxPriority, TriggerKind};
    use egregore_swarm_store::{FinishWakeBatch, NewMailboxItem, NewWakeBatch, SwarmStore};

    use super::persistent_digest_section;

    #[test]
    fn persistent_digest_renders_in_both_plain_text_and_html_bodies() {
        // Setup
        let store = SwarmStore::open_in_memory().expect("store");
        let ledger = SqliteLedger::open_in_memory().expect("ledger");
        let now = 1_797_638_400_u64;
        drop(store.ensure_agent("herald", AgentLifecycle::OnDemand, now - 1_000).expect("ensure"));
        let batch = store
            .start_batch(&NewWakeBatch {
                agent_name: "herald".to_owned(),
                trigger_kind: TriggerKind::Mailbox,
                fired_at: now - 600,
                attempt: 1,
            })
            .expect("start");
        drop(
            store
                .finish_batch(
                    &batch.batch_id,
                    &FinishWakeBatch {
                        finished_at: now - 580,
                        outcome: BatchOutcome::Completed,
                        answered_count: 2,
                        declined_count: 1,
                        abstained_count: 1,
                        untouched_count: 0,
                        input_tokens: 1_000,
                        cache_read_tokens: 500,
                        output_tokens: 100,
                        cost_microusd: 25,
                        error_text: None,
                    },
                )
                .expect("finish"),
        );
        let _refusals: u32 = store.record_refused_wake("herald", "2026-12-19", now - 300).expect("refuse");
        drop(
            store
                .enqueue_item(&NewMailboxItem {
                    agent_name: "herald".to_owned(),
                    source: "sensor".to_owned(),
                    dedupe_key: "held-1".to_owned(),
                    priority: MailboxPriority::Waking,
                    peer_id: None,
                    peer_role: None,
                    thread_id: None,
                    reply_channel: None,
                    title: "Held".to_owned(),
                    body: "Pending".to_owned(),
                    payload_json: "{}".to_owned(),
                    arrived_at: now - 100,
                    next_eligible_at: now + 600,
                })
                .expect("enqueue"),
        );
        drop(store.set_briefing("herald", "focus", "watch <PR 476>", Some(now + 86_400), now - 50).expect("brief"));

        // Execute
        let section = persistent_digest_section(&store, now).expect("section").expect("some");
        let email = build_digest_with_sections(
            &ledger,
            "op@example.com",
            "egregore@example.com",
            "2026-12-19T12:00:00Z",
            &[section],
        )
        .expect("email");

        // Assert
        assert!(
            email.text_body.contains(
                "herald (on_demand, sleeping): 1 wakes | 2 answered, 1 declined, 1 abstained, 0 untouched | 1 pending | 1 refused today"
            ),
            "{}",
            email.text_body
        );
        assert!(email.text_body.contains("expiring briefing `focus` (until 2026-12-20): watch <PR 476>"));
        assert!(email.html_body.contains("<h3>Persistent agents (last 24h)</h3>"), "{}", email.html_body);
        assert!(email.html_body.contains("herald (on_demand, sleeping): 1 wakes"), "{}", email.html_body);
        assert!(email.html_body.contains("watch &lt;PR 476&gt;"), "HTML must escape angle brackets");
        assert!(email.html_body.ends_with("</body></html>"));
    }
}

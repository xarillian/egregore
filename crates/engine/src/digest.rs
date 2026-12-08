//! Morning digest formatting and delivery over [`EmailSender`].

use std::fmt;

use egregore_domain::daemon::DaemonConfig;
use egregore_domain::error::Result;
use egregore_domain::ports::{DigestEmail, DigestSnapshot, EmailSender, LedgerStore};

/// Resolved email transport and addresses for sending a morning digest.
pub struct DigestDelivery {
    pub sender: Box<dyn EmailSender>,
    pub to: String,
    pub from: String,
}

impl fmt::Debug for DigestDelivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DigestDelivery").field("to", &self.to).field("from", &self.from).finish_non_exhaustive()
    }
}

/// Converts Unix epoch seconds to an RFC 3339 UTC timestamp string.
#[must_use]
pub fn epoch_secs_to_iso(epoch_secs: u64) -> String {
    let secs_i = i64::try_from(epoch_secs).unwrap_or(0);
    let days = secs_i.div_euclid(86_400);
    let secs_of_day = secs_i.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Sends the morning digest when enabled, `regina_hour` matches `[digest].hour`, and no digest was sent today.
///
/// Checks `ledger.last_digest_cursor` before calling `connect`, so passes outside the window or after a send avoid
/// resolving credentials.
///
/// # Errors
///
/// Returns an error if querying `ledger`, sending email, or recording the digest cursor fails.
pub fn send_due_digest(
    config: &DaemonConfig,
    ledger: &dyn LedgerStore,
    regina_hour: u8,
    now_epoch_secs: u64,
    connect: impl FnOnce() -> Option<DigestDelivery>,
) -> Result<Option<DigestEmail>> {
    if !config.digest.enabled || config.effective_digest_hour() != Some(regina_hour) {
        return Ok(None);
    }
    let now_iso = epoch_secs_to_iso(now_epoch_secs);
    let today = now_iso.get(..10).unwrap_or("");
    if ledger.last_digest_cursor()?.as_deref().and_then(|s| s.get(..10)) == Some(today) {
        return Ok(None);
    }
    let Some(delivery) = connect() else {
        return Ok(None);
    };
    send_digest(ledger, delivery.sender.as_ref(), &delivery.to, &delivery.from, &now_iso).map(Some)
}

/// Builds plain-text and HTML morning digest bodies from the ledger without advancing the cursor.
///
/// # Errors
///
/// Returns [`egregore_domain::error::Error::Database`] if querying ledger metrics fails.
pub fn build_digest(ledger: &dyn LedgerStore, to: &str, from: &str, now_iso: &str) -> Result<DigestEmail> {
    let since = ledger.last_digest_cursor()?;
    let snapshot = ledger.digest_snapshot(since.as_deref())?;
    let date_label = now_iso.get(..10).unwrap_or(now_iso);
    let subject = format!(
        "Egregore Digest ({date_label}): {} runs, {} repairs, {} overrides",
        snapshot.runs_started,
        snapshot.ci_repairs,
        snapshot.override_stats.iter().map(|s| s.overrides).sum::<u64>()
    );

    let text_body = render_text_digest(&snapshot);
    let html_body = render_html_digest(&snapshot);
    Ok(DigestEmail { to: to.to_owned(), from: from.to_owned(), subject, text_body, html_body })
}

/// Builds, delivers, and records a morning digest email in `ledger`.
///
/// # Errors
///
/// Returns an error if querying `ledger`, sending email, or updating the digest cursor fails.
pub fn send_digest(
    ledger: &dyn LedgerStore,
    sender: &dyn EmailSender,
    to: &str,
    from: &str,
    now_iso: &str,
) -> Result<DigestEmail> {
    let email = build_digest(ledger, to, from, now_iso)?;
    sender.send(&email)?;
    ledger.record_digest_sent(now_iso, now_iso)?;
    Ok(email)
}

fn render_text_digest(snap: &DigestSnapshot) -> String {
    let window = snap.since.as_deref().unwrap_or("all time");
    let mut out = format!(
        "Egregore Morning Digest (since {window})\n\n\
Activity\n\
- Runs started: {}\n\
- Issue triages: {}\n\
- Review triages: {}\n\
- Total CI repair attempts: {}\n\n\
Factory Tuning (most overridden classifiers)\n",
        snap.runs_started, snap.issue_triages, snap.review_triages, snap.ci_repairs
    );

    if snap.override_stats.is_empty() {
        out.push_str("- No review classifier holds recorded yet.\n");
    } else {
        for row in &snap.override_stats {
            let pct = override_pct(row.overrides, row.holds);
            out.push_str(&format!(
                "- {} / {}: {} overrides / {} holds ({pct:.1}%)\n",
                row.repo, row.classifier, row.overrides, row.holds
            ));
        }
    }

    out.push_str("\nRecent Snags & Self-Reports\n");
    if snap.recent_snags.is_empty() {
        out.push_str("- None recorded.\n");
    } else {
        for s in &snap.recent_snags {
            let issue_str = s.github_issue_number.map_or_else(|| "local-only".to_owned(), |n| format!("#{n}"));
            out.push_str(&format!(
                "- [{} x{}] {} ({}, {}): {}\n",
                s.kind.as_str(),
                s.occurrences,
                s.repo,
                s.model,
                issue_str,
                s.summary
            ));
        }
    }
    out
}

fn render_html_digest(snap: &DigestSnapshot) -> String {
    let window = escape_html(snap.since.as_deref().unwrap_or("all time"));
    let mut out = format!(
        "<html><body style=\"font-family:sans-serif;max-width:720px;margin:auto;\">\
<h2>Egregore Morning Digest</h2><p>Window: since <code>{window}</code></p>\
<ul><li>Runs started: <strong>{}</strong></li><li>Issue triages: <strong>{}</strong></li>\
<li>Review triages: <strong>{}</strong></li><li>CI repairs: <strong>{}</strong></li></ul>\
<h3>Factory Tuning (Classifier Overrides)</h3>",
        snap.runs_started, snap.issue_triages, snap.review_triages, snap.ci_repairs
    );

    if snap.override_stats.is_empty() {
        out.push_str("<p>No review classifier holds recorded yet.</p>");
    } else {
        out.push_str("<table border=\"1\" cellpadding=\"6\" cellspacing=\"0\"><tr><th>Repo</th><th>Classifier</th><th>Overrides</th><th>Holds</th><th>Rate</th></tr>");
        for row in &snap.override_stats {
            let pct = override_pct(row.overrides, row.holds);
            out.push_str(&format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{pct:.1}%</td></tr>",
                escape_html(&row.repo),
                escape_html(&row.classifier),
                row.overrides,
                row.holds
            ));
        }
        out.push_str("</table>");
    }

    out.push_str("<h3>Recent Snags &amp; Self-Reports</h3>");
    if snap.recent_snags.is_empty() {
        out.push_str("<p>None recorded.</p>");
    } else {
        out.push_str("<ul>");
        for s in &snap.recent_snags {
            let issue_str = s.github_issue_number.map_or_else(|| "local-only".to_owned(), |n| format!("#{n}"));
            out.push_str(&format!(
                "<li><code>[{} x{}]</code> {} ({}, {}): {}</li>",
                s.kind.as_str(),
                s.occurrences,
                escape_html(&s.repo),
                escape_html(&s.model),
                issue_str,
                escape_html(&s.summary)
            ));
        }
        out.push_str("</ul>");
    }
    out.push_str("</body></html>");
    out
}

fn override_pct(overrides: u64, holds: u64) -> f64 {
    if holds == 0 {
        return 0.0;
    }
    let o = f64::from(u32::try_from(overrides).unwrap_or(u32::MAX));
    let h = f64::from(u32::try_from(holds).unwrap_or(u32::MAX));
    (o / h) * 100.0
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::epoch_secs_to_iso;

    #[test]
    fn epoch_secs_to_iso_formats_epoch_target_date_and_leap_day() {
        assert_eq!(epoch_secs_to_iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(epoch_secs_to_iso(1_796_601_600), "2026-12-07T00:00:00Z");
        assert_eq!(epoch_secs_to_iso(1_709_210_096), "2024-02-29T12:34:56Z");
    }
}

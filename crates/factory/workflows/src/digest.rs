//! Morning digest formatting and delivery over [`EmailSender`].

use std::fmt;

use egregore_contracts::time::rfc3339_utc;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{DigestEmail, DigestSnapshot, EmailSender, LedgerStore};

/// Additional zero-token section appended to both plain-text and HTML morning digests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestSection {
    pub heading: String,
    pub items: Vec<String>,
}

/// Resolved email transport and addresses for sending a morning digest.
pub struct DigestDelivery {
    pub sender: Box<dyn EmailSender>,
    pub to: String,
    pub from: String,
    pub extra_sections: Vec<DigestSection>,
}

impl fmt::Debug for DigestDelivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DigestDelivery").field("to", &self.to).field("from", &self.from).finish_non_exhaustive()
    }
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
    if !config.digest.enabled || config.digest.hour != Some(regina_hour) {
        return Ok(None);
    }
    let now_iso = rfc3339_utc(now_epoch_secs)?;
    let today = now_iso.get(..10).unwrap_or("");
    if ledger.last_digest_cursor()?.as_deref().and_then(|s| s.get(..10)) == Some(today) {
        return Ok(None);
    }
    let Some(delivery) = connect() else {
        return Ok(None);
    };
    send_digest_with_sections(
        ledger,
        delivery.sender.as_ref(),
        &delivery.to,
        &delivery.from,
        &now_iso,
        &delivery.extra_sections,
    )
    .map(Some)
}

/// Builds plain-text and HTML morning digest bodies from the ledger without advancing the cursor.
///
/// # Errors
///
/// Returns [`egregore_factory_rules::error::Error::Database`] if querying ledger metrics fails.
pub fn build_digest(ledger: &dyn LedgerStore, to: &str, from: &str, now_iso: &str) -> Result<DigestEmail> {
    build_digest_with_sections(ledger, to, from, now_iso, &[])
}

/// Builds plain-text and HTML morning digest bodies from the ledger and appends `extra_sections` to
/// both formats without advancing the cursor.
///
/// # Errors
///
/// Returns [`egregore_factory_rules::error::Error::Database`] if querying ledger metrics fails.
pub fn build_digest_with_sections(
    ledger: &dyn LedgerStore,
    to: &str,
    from: &str,
    now_iso: &str,
    extra_sections: &[DigestSection],
) -> Result<DigestEmail> {
    let since = ledger.last_digest_cursor()?;
    let snapshot = ledger.digest_snapshot(since.as_deref())?;
    let date_label = now_iso.get(..10).unwrap_or(now_iso);
    let subject = format!(
        "Egregore Digest ({date_label}): {} runs, {} repairs, {} overrides",
        snapshot.runs_started,
        snapshot.ci_repairs,
        snapshot.override_stats.iter().map(|s| s.overrides).sum::<u64>()
    );

    let text_body = render_text_digest(&snapshot, extra_sections);
    let html_body = render_html_digest(&snapshot, extra_sections);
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
    send_digest_with_sections(ledger, sender, to, from, now_iso, &[])
}

/// Builds, delivers, and records a morning digest email with `extra_sections` in `ledger`.
///
/// # Errors
///
/// Returns an error if querying `ledger`, sending email, or updating the digest cursor fails.
pub fn send_digest_with_sections(
    ledger: &dyn LedgerStore,
    sender: &dyn EmailSender,
    to: &str,
    from: &str,
    now_iso: &str,
    extra_sections: &[DigestSection],
) -> Result<DigestEmail> {
    let email = build_digest_with_sections(ledger, to, from, now_iso, extra_sections)?;
    sender.send(&email)?;
    ledger.record_digest_sent(now_iso, now_iso)?;
    Ok(email)
}

fn render_text_digest(snap: &DigestSnapshot, extra_sections: &[DigestSection]) -> String {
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

    for section in extra_sections {
        if section.items.is_empty() {
            continue;
        }
        out.push('\n');
        out.push_str(&section.heading);
        out.push('\n');
        for item in &section.items {
            out.push_str("- ");
            out.push_str(item);
            out.push('\n');
        }
    }
    out
}

fn render_html_digest(snap: &DigestSnapshot, extra_sections: &[DigestSection]) -> String {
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
    for section in extra_sections {
        if section.items.is_empty() {
            continue;
        }
        out.push_str(&format!("<h3>{}</h3><ul>", escape_html(&section.heading)));
        for item in &section.items {
            out.push_str(&format!("<li>{}</li>", escape_html(item).replace('\n', "<br>")));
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
    use std::sync::Mutex;

    use egregore_contracts::Result;
    use egregore_factory_ledger::SqliteLedger;

    use super::{DigestDelivery, DigestEmail, DigestSection, EmailSender, build_digest_with_sections, send_due_digest};

    struct RecordingSender {
        sent: Mutex<Vec<DigestEmail>>,
    }

    impl EmailSender for RecordingSender {
        fn send(&self, email: &DigestEmail) -> Result<()> {
            self.sent.lock().map_err(|err| egregore_contracts::Error::Config(err.to_string()))?.push(email.clone());
            Ok(())
        }
    }

    #[test]
    fn build_and_send_due_digest_renders_text_html_and_extra_sections() {
        // Setup
        let cfg =
            egregore_factory_rules::daemon::DaemonConfig::parse("[digest]\nenabled = true\nhour = 7\n").expect("cfg");
        let ledger = SqliteLedger::open_in_memory().expect("ledger");
        let sections = vec![DigestSection {
            heading: "Archons".to_owned(),
            items: vec!["herald: 2 wakes <ok> & steady".to_owned()],
        }];
        let sender = RecordingSender { sent: Mutex::new(Vec::new()) };

        // Execute
        let built = build_digest_with_sections(
            &ledger,
            "ops@example.com",
            "egregore@example.com",
            "2026-12-24T08:00:00Z",
            &sections,
        )
        .expect("build");
        let delivery = DigestDelivery {
            sender: Box::new(sender),
            to: "ops@example.com".to_owned(),
            from: "egregore@example.com".to_owned(),
            extra_sections: sections,
        };
        let sent = send_due_digest(&cfg, &ledger, 7, 1_798_100_000, || Some(delivery)).expect("send");

        // Assert
        assert!(built.text_body.contains("Egregore Morning Digest"), "{}", built.text_body);
        assert!(built.text_body.contains("Archons\n- herald: 2 wakes <ok> & steady"), "{}", built.text_body);
        assert!(built.html_body.contains("<h2>Egregore Morning Digest</h2>"), "{}", built.html_body);
        assert!(built.html_body.contains("<h3>Archons</h3>"), "{}", built.html_body);
        assert!(built.html_body.contains("herald: 2 wakes &lt;ok&gt; &amp; steady"), "{}", built.html_body);
        assert!(sent.is_some());
    }
}

//! Morning digest formatting and delivery over [`EmailSender`].

use std::fmt;

use egregore_domain::daemon::DaemonConfig;
use egregore_domain::error::Result;
use egregore_domain::ports::{DigestEmail, DigestSnapshot, EmailSender, LedgerStore};

/// Resolved email transport and addresses for sending a scheduled morning digest.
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
    use std::cell::Cell;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use egregore_domain::daemon::DaemonConfig;
    use egregore_domain::daemon::effect::EffectKey;
    use egregore_domain::error::{Error, Result};
    use egregore_domain::ports::{
        ClassifierOverrideStat, DigestEmail, DigestSnapshot, EmailSender, LedgerStore, OverrideRecord,
        ProjectMirrorState, RepoId, RunRecord, SnagInput, SnagRecord, StatusVerdict, TriageVerdictRecord,
    };

    use super::{DigestDelivery, epoch_secs_to_iso, send_due_digest};

    struct StubLedger {
        cursor: Mutex<Option<String>>,
    }

    impl StubLedger {
        fn new(cursor: Option<&str>) -> Self {
            Self { cursor: Mutex::new(cursor.map(str::to_owned)) }
        }
    }

    impl LedgerStore for StubLedger {
        fn record_triage_verdict(&self, _: &TriageVerdictRecord) -> Result<()> {
            Ok(())
        }
        fn record_override(&self, _: &OverrideRecord) -> Result<()> {
            Ok(())
        }
        fn held_classifiers_for_sha(&self, _: &str, _: u64, _: &str) -> Result<Option<String>> {
            Ok(None)
        }
        fn classifier_override_stats(&self) -> Result<Vec<ClassifierOverrideStat>> {
            Ok(Vec::new())
        }
        fn record_run_start(&self, _: &RunRecord) -> Result<()> {
            Ok(())
        }
        fn is_harness_in_cooldown(&self, _: &str, _: u64) -> Result<bool> {
            Ok(false)
        }
        fn set_harness_cooldown(&self, _: &str, _: u64, _: &str) -> Result<()> {
            Ok(())
        }
        fn ci_repair_attempts(&self, _: &str, _: u64, _: &str) -> Result<u32> {
            Ok(0)
        }
        fn record_ci_repair_attempt(&self, _: &str, _: u64, _: &str, _: &str, _: &str) -> Result<u32> {
            Ok(0)
        }
        fn handed_over_verdict(&self, _: &str, _: u64, _: &str) -> Result<Option<StatusVerdict>> {
            Ok(None)
        }
        fn record_handed_over_verdict(&self, _: &str, _: u64, _: &str, _: &StatusVerdict) -> Result<()> {
            Ok(())
        }
        fn is_effect_applied(&self, _: &EffectKey) -> Result<bool> {
            Ok(false)
        }
        fn record_effect(&self, _: &EffectKey, _: u64) -> Result<()> {
            Ok(())
        }
        fn count_effects(&self, _: &str, _: &str) -> Result<u64> {
            Ok(0)
        }
        fn load_project_mirror(&self, _: &RepoId) -> Result<ProjectMirrorState> {
            Ok(ProjectMirrorState::default())
        }
        fn save_project_mirror(&self, _: &RepoId, _: &ProjectMirrorState) -> Result<()> {
            Ok(())
        }
        fn upsert_snag(&self, _: &str, _: &SnagInput) -> Result<SnagRecord> {
            Err(Error::Database("unused".to_owned()))
        }
        fn link_snag_issue(&self, _: &str, _: u64) -> Result<()> {
            Ok(())
        }
        fn list_recent_snags(&self, _: usize) -> Result<Vec<SnagRecord>> {
            Ok(Vec::new())
        }
        fn last_digest_cursor(&self) -> Result<Option<String>> {
            let guard = self.cursor.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            Ok(guard.clone())
        }
        fn record_digest_sent(&self, _: &str, cursor_at: &str) -> Result<()> {
            let mut guard = self.cursor.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = Some(cursor_at.to_owned());
            Ok(())
        }
        fn digest_snapshot(&self, since_iso: Option<&str>) -> Result<DigestSnapshot> {
            Ok(DigestSnapshot { since: since_iso.map(str::to_owned), ..DigestSnapshot::default() })
        }
    }

    struct ToggleSender {
        fail: Arc<AtomicBool>,
        sent: Arc<Mutex<Vec<DigestEmail>>>,
    }

    impl EmailSender for ToggleSender {
        fn send(&self, email: &DigestEmail) -> Result<()> {
            if self.fail.load(Ordering::Relaxed) {
                return Err(Error::Http("resend outage".to_owned()));
            }
            self.sent.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(email.clone());
            Ok(())
        }
    }

    #[test]
    fn epoch_secs_to_iso_formats_epoch_target_date_and_leap_day() {
        assert_eq!(epoch_secs_to_iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(epoch_secs_to_iso(1_796_601_600), "2026-12-07T00:00:00Z");
        // 2024-02-29T12:34:56Z = 1709210096
        assert_eq!(epoch_secs_to_iso(1_709_210_096), "2024-02-29T12:34:56Z");
    }

    #[test]
    fn send_due_digest_skips_connect_when_not_due_and_retries_after_send_failure() {
        let disabled = DaemonConfig::parse("[digest]\nenabled = false\nhour = 8\n").expect("cfg");
        let ledger = StubLedger::new(None);
        let connect_called = Cell::new(false);
        let res = send_due_digest(&disabled, &ledger, 8, 1_796_601_600, || {
            connect_called.set(true);
            None
        })
        .expect("disabled");
        assert!(res.is_none());
        assert!(!connect_called.get());

        let enabled = DaemonConfig::parse("[digest]\nenabled = true\nhour = 8\n").expect("cfg");
        let wrong_hour = send_due_digest(&enabled, &ledger, 9, 1_796_601_600, || {
            connect_called.set(true);
            None
        })
        .expect("wrong hour");
        assert!(wrong_hour.is_none());
        assert!(!connect_called.get());

        let already_sent = StubLedger::new(Some("2026-12-07T14:00:00Z"));
        let sent_today = send_due_digest(&enabled, &already_sent, 8, 1_796_601_600, || {
            connect_called.set(true);
            None
        })
        .expect("already sent");
        assert!(sent_today.is_none());
        assert!(!connect_called.get());

        let no_creds = send_due_digest(&enabled, &ledger, 8, 1_796_601_600, || {
            connect_called.set(true);
            None
        })
        .expect("no creds");
        assert!(no_creds.is_none());
        assert!(connect_called.get());

        let fail = Arc::new(AtomicBool::new(true));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let make_delivery = || {
            Some(DigestDelivery {
                sender: Box::new(ToggleSender { fail: Arc::clone(&fail), sent: Arc::clone(&sent) }),
                to: "dev@example.com".to_owned(),
                from: "egregore@resend.dev".to_owned(),
            })
        };

        let err = send_due_digest(&enabled, &ledger, 8, 1_796_601_600, make_delivery).expect_err("send fails");
        assert!(err.to_string().contains("resend outage"), "{err}");
        assert_eq!(ledger.last_digest_cursor().expect("cursor"), None);

        fail.store(false, Ordering::Relaxed);
        let delivered = send_due_digest(&enabled, &ledger, 8, 1_796_601_660, make_delivery)
            .expect("retry succeeds")
            .expect("email");
        assert_eq!(delivered.to, "dev@example.com");
        assert_eq!(ledger.last_digest_cursor().expect("cursor").as_deref(), Some("2026-12-07T00:01:00Z"));
        assert_eq!(sent.lock().expect("lock").len(), 1);
    }
}

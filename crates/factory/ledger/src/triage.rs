use std::collections::BTreeMap;

use rusqlite::{OptionalExtension as _, params};

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    ClassifierOverrideStat, IssueReadiness, OverrideRecord, RepoId, ReviewVerdicts, SentBackIssue, StatusSource,
    StatusVerdict, StoredReviewVerdict, TriageVerdict, TriageVerdictRecord,
};
use egregore_factory_rules::triage::review_rules::CheckConclusion;

use super::{DbResult as _, SqliteLedger, pr_number_from_sql, pr_number_param, sql_to_epoch};

/// `verdict_handovers.source` of a verdict read from a commit status.
const FORGE_SOURCE: &str = "forge";
/// `verdict_handovers.source` of a verdict read from this ledger.
const LEDGER_SOURCE: &str = "ledger";

impl SqliteLedger {
    pub(crate) fn do_record_triage_verdict(&self, record: &TriageVerdictRecord) -> Result<()> {
        let VerdictColumns { kind, target_number, head_sha, verdict, sent_back_by, description } =
            verdict_columns(&record.verdict);
        self.conn
            .execute(
                "INSERT INTO triage_verdicts (kind, repo, target_number, head_sha, verdict, reasons_json, classifiers_json, description, sent_back_by)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    kind,
                    record.repo.to_string(),
                    pr_number_param(target_number)?,
                    head_sha,
                    verdict,
                    encode_names(&record.reasons)?,
                    encode_names(&record.classifiers)?,
                    description,
                    sent_back_by,
                ],
            )
            .db()?;
        Ok(())
    }

    pub(crate) fn do_review_verdicts(&self, repo: &RepoId) -> Result<ReviewVerdicts> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT target_number, head_sha, verdict, description, reasons_json,
                        CAST(strftime('%s', created_at) AS INTEGER)
                 FROM triage_verdicts
                 WHERE id IN (SELECT MAX(id) FROM triage_verdicts
                              WHERE kind = 'review' AND repo = ?1 AND head_sha IS NOT NULL
                              GROUP BY target_number, head_sha)",
            )
            .db()?;
        let rows = stmt
            .query_map(params![repo.to_string()], |r| {
                let head: (i64, String) = (r.get(0)?, r.get(1)?);
                let verdict: (String, String, String, i64) = (r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?);
                Ok((head, verdict))
            })
            .db()?;
        rows.map(|row| {
            let ((number, head_sha), (verdict, description, reasons, recorded_at)) = row.db()?;
            let number = u64::try_from(number)
                .map_err(|err| Error::Database(format!("pull request number {number} in triage_verdicts: {err}")))?;
            let conclusion = [CheckConclusion::Success, CheckConclusion::ActionRequired]
                .into_iter()
                .find(|conclusion| conclusion.as_str() == verdict)
                .ok_or_else(|| Error::Database(format!("unknown review verdict `{verdict}` in triage_verdicts")))?;
            let stored = StoredReviewVerdict {
                conclusion,
                description,
                reasons: decode_names(&reasons, "triage_verdicts")?,
                recorded_at_epoch_secs: sql_to_epoch(recorded_at)?,
            };
            Ok(((number, head_sha), stored))
        })
        .collect()
    }

    pub(crate) fn do_issues_sent_back(&self, repo: &RepoId) -> Result<BTreeMap<u64, SentBackIssue>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT target_number, reasons_json, CAST(strftime('%s', created_at) AS INTEGER)
                 FROM triage_verdicts
                 WHERE verdict = 'not_ready' AND sent_back_by IS NULL
                   AND id IN (SELECT MAX(id) FROM triage_verdicts WHERE kind = 'issue' AND repo = ?1
                              GROUP BY target_number)",
            )
            .db()?;
        let rows = stmt
            .query_map(params![repo.to_string()], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
            })
            .db()?;
        rows.map(|row| {
            let (number, reasons, recorded_at) = row.db()?;
            let sent_back = SentBackIssue {
                reasons: decode_names(&reasons, "triage_verdicts")?,
                recorded_at_epoch_secs: sql_to_epoch(recorded_at)?,
            };
            Ok((pr_number_from_sql(number)?, sent_back))
        })
        .collect()
    }

    pub(crate) fn do_record_override(&self, record: &OverrideRecord) -> Result<()> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO overrides (repo, pr_number, head_sha, method, classifiers_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    record.repo.to_string(),
                    pr_number_param(record.pr_number)?,
                    record.head_sha,
                    record.method,
                    encode_names(&record.classifiers)?
                ],
            )
            .db()?;
        Ok(())
    }

    pub(crate) fn do_held_classifiers_for_sha(
        &self,
        repo: &RepoId,
        pr_number: u64,
        head_sha: &str,
    ) -> Result<Option<Vec<String>>> {
        let held: Option<String> = self
            .conn
            .query_row(
                "SELECT classifiers_json
                 FROM triage_verdicts
                 WHERE kind = 'review' AND repo = ?1 AND target_number = ?2 AND head_sha = ?3 AND verdict = 'action_required'
                 ORDER BY id DESC
                 LIMIT 1",
                params![repo.to_string(), pr_number_param(pr_number)?, head_sha],
                |r| r.get(0),
            )
            .optional()
            .db()?;
        held.map(|raw| decode_names(&raw, "triage_verdicts")).transpose()
    }

    pub(crate) fn do_classifier_override_stats(&self) -> Result<Vec<ClassifierOverrideStat>> {
        let mut counts: BTreeMap<(String, String), (u64, u64)> = BTreeMap::new();
        let holds = self.classifiers_by_repo(
            "SELECT repo, classifiers_json FROM triage_verdicts WHERE kind = 'review' AND verdict = 'action_required'",
            "triage_verdicts",
        )?;
        for (repo, held) in holds {
            for classifier in held {
                counts.entry((repo.clone(), classifier)).or_default().0 += 1;
            }
        }
        for (repo, held) in self.classifiers_by_repo("SELECT repo, classifiers_json FROM overrides", "overrides")? {
            for classifier in held {
                counts.entry((repo.clone(), classifier)).or_default().1 += 1;
            }
        }

        let mut stats: Vec<ClassifierOverrideStat> = counts
            .into_iter()
            .map(|((repo, classifier), (holds, overrides))| ClassifierOverrideStat {
                repo,
                classifier,
                holds,
                overrides,
            })
            .collect();
        stats.sort_by(|a, b| b.overrides.cmp(&a.overrides).then_with(|| b.holds.cmp(&a.holds)));
        Ok(stats)
    }

    /// Returns each row's repository with the classifier names decoded from its `classifiers_json` column.
    fn classifiers_by_repo(&self, sql: &str, table: &str) -> Result<Vec<(String, Vec<String>)>> {
        let mut stmt = self.conn.prepare(sql).db()?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).db()?;
        rows.map(|row| {
            let (repo, raw_json) = row.db()?;
            Ok((repo, decode_names(&raw_json, table)?))
        })
        .collect()
    }

    pub(crate) fn do_handed_over_verdict(
        &self,
        repo: &RepoId,
        pr_number: u64,
        head_sha: &str,
    ) -> Result<Option<StatusVerdict>> {
        let row: Option<(String, String, Option<String>, String)> = self
            .conn
            .query_row(
                "SELECT state, description, creator, source FROM verdict_handovers WHERE repo = ?1 AND pr_number = ?2 AND head_sha = ?3",
                params![repo.to_string(), pr_number_param(pr_number)?, head_sha],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .db()?;
        row.map(|(state, description, creator, source)| {
            let source = match source.as_str() {
                FORGE_SOURCE => StatusSource::Forge(creator),
                LEDGER_SOURCE => StatusSource::Ledger,
                other => return Err(Error::Database(format!("unknown source `{other}` in verdict_handovers"))),
            };
            Ok(StatusVerdict { state, description, source })
        })
        .transpose()
    }

    pub(crate) fn do_record_handed_over_verdict(
        &self,
        repo: &RepoId,
        pr_number: u64,
        head_sha: &str,
        verdict: &StatusVerdict,
    ) -> Result<()> {
        let (source, creator) = match &verdict.source {
            StatusSource::Forge(login) => (FORGE_SOURCE, login.as_deref()),
            StatusSource::Ledger => (LEDGER_SOURCE, None),
        };
        self.conn
            .execute(
                "INSERT INTO verdict_handovers (repo, pr_number, head_sha, state, description, creator, source)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(repo, pr_number, head_sha) DO UPDATE SET
                     state = excluded.state,
                     description = excluded.description,
                     creator = excluded.creator,
                     source = excluded.source,
                     handed_over_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
                params![
                    repo.to_string(),
                    pr_number_param(pr_number)?,
                    head_sha,
                    verdict.state,
                    verdict.description,
                    creator,
                    source
                ],
            )
            .db()?;
        Ok(())
    }
}

/// The columns of `triage_verdicts` that a [`TriageVerdict`] fills.
struct VerdictColumns<'a> {
    kind: &'static str,
    target_number: u64,
    head_sha: Option<&'a str>,
    verdict: &'static str,
    /// Who sent an issue back when triage did not decide it.
    sent_back_by: Option<&'static str>,
    description: &'a str,
}

/// The `kind` of a verdict of issue triage. A verdict of review triage has the kind `review`.
pub(crate) const ISSUE_KIND: &str = "issue";

fn verdict_columns(verdict: &TriageVerdict) -> VerdictColumns<'_> {
    match verdict {
        TriageVerdict::Issue { number, readiness } => {
            let (verdict, sent_back_by) = match readiness {
                IssueReadiness::Ready => ("ready", None),
                IssueReadiness::NotReady => ("not_ready", None),
                IssueReadiness::SentBackByOperator => ("not_ready", Some("operator")),
            };
            VerdictColumns {
                kind: ISSUE_KIND,
                target_number: *number,
                head_sha: None,
                verdict,
                sent_back_by,
                description: "",
            }
        }
        TriageVerdict::Review { number, head_sha, conclusion, description } => VerdictColumns {
            kind: "review",
            target_number: *number,
            head_sha: Some(head_sha),
            verdict: conclusion.as_str(),
            sent_back_by: None,
            description,
        },
    }
}

/// Encodes reason or classifier `names` as the JSON array a `*_json` column holds.
fn encode_names(names: &[String]) -> Result<String> {
    serde_json::to_string(names).map_err(|err| Error::Database(format!("JSON error: {err}")))
}

/// Decodes the JSON array of names a `*_json` column of `table` holds.
fn decode_names(raw: &str, table: &str) -> Result<Vec<String>> {
    serde_json::from_str(raw).map_err(|err| Error::Database(format!("corrupt classifiers_json in {table}: {err}")))
}

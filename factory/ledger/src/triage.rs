use std::collections::BTreeMap;

use rusqlite::{OptionalExtension as _, params};

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{ClassifierOverrideStat, OverrideRecord, StatusVerdict, TriageVerdictRecord};

use super::{SqliteLedger, pr_number_param};

impl SqliteLedger {
    pub(crate) fn do_record_triage_verdict(&self, record: &TriageVerdictRecord) -> Result<()> {
        let target_number = i64::try_from(record.target_number)
            .map_err(|err| Error::Validation(format!("target number out of range: {err}")))?;
        self.conn
            .execute(
                "INSERT INTO triage_verdicts (kind, repo, target_number, head_sha, verdict, reasons_json, classifiers_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    record.kind,
                    record.repo,
                    target_number,
                    record.head_sha,
                    record.verdict,
                    record.reasons_json,
                    record.classifiers_json,
                ],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    pub(crate) fn do_record_override(&self, record: &OverrideRecord) -> Result<()> {
        let pr_number = i64::try_from(record.pr_number)
            .map_err(|err| Error::Validation(format!("PR number out of range: {err}")))?;
        self.conn
            .execute(
                "INSERT OR IGNORE INTO overrides (repo, pr_number, head_sha, method, classifiers_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![record.repo, pr_number, record.head_sha, record.method, record.classifiers_json],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    pub(crate) fn do_held_classifiers_for_sha(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
    ) -> Result<Option<String>> {
        let pr_i64 =
            i64::try_from(pr_number).map_err(|err| Error::Validation(format!("PR number out of range: {err}")))?;
        let mut stmt = self
            .conn
            .prepare(
                "SELECT classifiers_json
                 FROM triage_verdicts
                 WHERE kind = 'review' AND repo = ?1 AND target_number = ?2 AND head_sha = ?3 AND verdict = 'action_required'
                 ORDER BY id DESC
                 LIMIT 1",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut rows = stmt.query(params![repo, pr_i64, head_sha]).map_err(|err| Error::Database(err.to_string()))?;
        match rows.next().map_err(|err| Error::Database(err.to_string()))? {
            Some(row) => Ok(Some(row.get(0).map_err(|err| Error::Database(err.to_string()))?)),
            None => Ok(None),
        }
    }

    pub(crate) fn do_classifier_override_stats(&self) -> Result<Vec<ClassifierOverrideStat>> {
        let mut counts: BTreeMap<(String, String), (u64, u64)> = BTreeMap::new();

        let mut verdict_stmt = self
            .conn
            .prepare(
                "SELECT repo, classifiers_json FROM triage_verdicts WHERE kind = 'review' AND verdict = 'action_required'",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut verdict_rows = verdict_stmt.query([]).map_err(|err| Error::Database(err.to_string()))?;
        while let Some(row) = verdict_rows.next().map_err(|err| Error::Database(err.to_string()))? {
            let repo: String = row.get(0).map_err(|err| Error::Database(err.to_string()))?;
            let raw_json: String = row.get(1).map_err(|err| Error::Database(err.to_string()))?;
            let held: Vec<String> = serde_json::from_str(&raw_json)
                .map_err(|err| Error::Database(format!("corrupt classifiers_json in triage_verdicts: {err}")))?;
            for classifier in held {
                let entry = counts.entry((repo.clone(), classifier)).or_insert((0, 0));
                entry.0 += 1;
            }
        }

        let mut override_stmt = self
            .conn
            .prepare("SELECT repo, classifiers_json FROM overrides")
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut override_rows = override_stmt.query([]).map_err(|err| Error::Database(err.to_string()))?;
        while let Some(row) = override_rows.next().map_err(|err| Error::Database(err.to_string()))? {
            let repo: String = row.get(0).map_err(|err| Error::Database(err.to_string()))?;
            let raw_json: String = row.get(1).map_err(|err| Error::Database(err.to_string()))?;
            let held: Vec<String> = serde_json::from_str(&raw_json)
                .map_err(|err| Error::Database(format!("corrupt classifiers_json in overrides: {err}")))?;
            for classifier in held {
                let entry = counts.entry((repo.clone(), classifier)).or_insert((0, 0));
                entry.1 += 1;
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

    pub(crate) fn do_handed_over_verdict(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
    ) -> Result<Option<StatusVerdict>> {
        self.conn
            .query_row(
                "SELECT state, description, creator FROM verdict_handovers WHERE repo = ?1 AND pr_number = ?2 AND head_sha = ?3",
                params![repo, pr_number_param(pr_number)?, head_sha],
                |r| Ok(StatusVerdict { state: r.get(0)?, description: r.get(1)?, creator: r.get(2)? }),
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))
    }

    pub(crate) fn do_record_handed_over_verdict(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        verdict: &StatusVerdict,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO verdict_handovers (repo, pr_number, head_sha, state, description, creator)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(repo, pr_number, head_sha) DO UPDATE SET
                     state = excluded.state,
                     description = excluded.description,
                     creator = excluded.creator,
                     handed_over_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
                params![
                    repo,
                    pr_number_param(pr_number)?,
                    head_sha,
                    verdict.state,
                    verdict.description,
                    verdict.creator
                ],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }
}

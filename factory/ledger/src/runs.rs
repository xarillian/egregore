use rusqlite::{OptionalExtension as _, params};

use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{IssueId, RepoId, Resolution, RunRecord};

use super::{DbResult as _, SqliteLedger, epoch_to_sql, issue_tracker_kind, pr_number_param};

impl SqliteLedger {
    pub(crate) fn do_record_run_start(&self, record: &RunRecord) -> Result<()> {
        let issue_num = i64::try_from(record.issue_number)
            .map_err(|err| Error::Validation(format!("issue number out of range: {err}")))?;
        self.conn
            .execute(
                "INSERT INTO runs (repo, issue_number, harness, model, effort, worktree, branch, started_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, strftime('%Y-%m-%dT%H:%M:%SZ', ?8, 'unixepoch'))",
                params![
                    record.repo.to_string(),
                    issue_num,
                    record.harness,
                    record.model,
                    record.effort,
                    record.worktree,
                    record.branch,
                    epoch_to_sql(record.started_at)?,
                ],
            )
            .db()?;
        Ok(())
    }

    pub(crate) fn do_record_fingerprint(
        &self,
        repo: &RepoId,
        issue: &IssueId,
        fingerprint: &Fingerprint,
    ) -> Result<Fingerprint> {
        let (repo, tracker, issue) = (repo.to_string(), issue_tracker_kind(issue).as_str(), issue.to_string());
        self.conn
            .execute(
                "INSERT INTO fingerprints (repo, tracker_kind, issue, fingerprint) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(repo, tracker_kind, issue) DO NOTHING",
                params![repo, tracker, issue, fingerprint.as_str()],
            )
            .db()?;
        let stored: String = self
            .conn
            .query_row(
                "SELECT fingerprint FROM fingerprints WHERE repo = ?1 AND tracker_kind = ?2 AND issue = ?3",
                params![repo, tracker, issue],
                |r| r.get(0),
            )
            .db()?;
        parse_fingerprint(&stored)
    }

    pub(crate) fn do_fingerprints(&self, repo: &RepoId, tracker: TrackerKind) -> Result<Vec<(IssueId, Fingerprint)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT issue, fingerprint FROM fingerprints WHERE repo = ?1 AND tracker_kind = ?2 ORDER BY issue")
            .db()?;
        let rows = stmt
            .query_map(params![repo.to_string(), tracker.as_str()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .db()?;
        let mut fingerprints = Vec::new();
        for row in rows {
            let (issue, fingerprint) = row.db()?;
            fingerprints.push((IssueId::parse_for_tracker(&issue, tracker)?, parse_fingerprint(&fingerprint)?));
        }
        Ok(fingerprints)
    }

    pub(crate) fn do_ci_repair_attempts(&self, repo: &RepoId, pr_number: u64, head_sha: &str) -> Result<u32> {
        let count: Option<i64> = self
            .conn
            .query_row(
                "SELECT repair_attempts FROM ci_failures WHERE repo = ?1 AND pr_number = ?2 AND head_sha = ?3",
                params![repo.to_string(), pr_number_param(pr_number)?, head_sha],
                |r| r.get(0),
            )
            .optional()
            .db()?;
        Ok(count.and_then(|v| u32::try_from(v).ok()).unwrap_or(0))
    }

    pub(crate) fn do_record_ci_repair_attempt(
        &self,
        repo: &RepoId,
        pr_number: u64,
        head_sha: &str,
        workflow_name: &str,
        failed_at: u64,
    ) -> Result<u32> {
        let updated: i64 = self
            .conn
            .query_row(
                "INSERT INTO ci_failures (repo, pr_number, head_sha, workflow_name, failed_at, repair_attempts)
                 VALUES (?1, ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%SZ', ?5, 'unixepoch'), 1)
                 ON CONFLICT(repo, pr_number, head_sha) DO UPDATE SET
                     repair_attempts = ci_failures.repair_attempts + 1,
                     failed_at = excluded.failed_at
                 RETURNING repair_attempts",
                params![
                    repo.to_string(),
                    pr_number_param(pr_number)?,
                    head_sha,
                    workflow_name,
                    epoch_to_sql(failed_at)?
                ],
                |r| r.get(0),
            )
            .db()?;
        u32::try_from(updated).map_err(|err| Error::Database(format!("repair attempt count overflow: {err}")))
    }

    pub(crate) fn do_record_resolution(&self, resolution: &Resolution) -> Result<()> {
        let Resolution { repo, issue, episode, branch } = resolution;
        let episode =
            i64::try_from(*episode).map_err(|err| Error::Database(format!("claim episode overflow: {err}")))?;
        self.conn
            .execute(
                "INSERT INTO resolutions (repo, issue, episode, branch) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(repo, issue, episode) DO UPDATE SET
                     branch = excluded.branch,
                     resolved_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
                params![repo.to_string(), issue.to_string(), episode, branch],
            )
            .db()?;
        Ok(())
    }

    pub(crate) fn do_resolution_on_branch(
        &self,
        repo: &RepoId,
        branch: &str,
        tracker: TrackerKind,
    ) -> Result<Option<Resolution>> {
        let row: Option<(String, i64)> = self
            .conn
            .query_row(
                "SELECT issue, episode FROM resolutions WHERE repo = ?1 AND branch = ?2
                 ORDER BY resolved_at DESC, episode DESC LIMIT 1",
                params![repo.to_string(), branch],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .db()?;
        let Some((issue, episode)) = row else {
            return Ok(None);
        };
        let episode =
            u64::try_from(episode).map_err(|err| Error::Database(format!("negative claim episode: {err}")))?;
        Ok(Some(Resolution {
            repo: repo.clone(),
            issue: IssueId::parse_for_tracker(&issue, tracker)?,
            episode,
            branch: branch.to_owned(),
        }))
    }
}

fn parse_fingerprint(raw: &str) -> Result<Fingerprint> {
    Fingerprint::parse(raw).ok_or_else(|| Error::Database(format!("stored fingerprint `{raw}` does not parse")))
}

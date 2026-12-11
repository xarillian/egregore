use rusqlite::{OptionalExtension as _, params};

use egregore_domain::config::TrackerKind;
use egregore_domain::error::{Error, Result};
use egregore_domain::fingerprint::Fingerprint;
use egregore_domain::ports::{IssueId, RepoId, Resolution, RunRecord, SpecSubmission};

use super::SqliteLedger;
use super::decisions::issue_tracker_kind;

impl SqliteLedger {
    pub(crate) fn do_record_run_start(&self, record: &RunRecord) -> Result<()> {
        let issue_num = i64::try_from(record.issue_number)
            .map_err(|err| Error::Validation(format!("issue number out of range: {err}")))?;
        self.conn
            .execute(
                "INSERT INTO runs (repo, issue_number, harness, model, effort, worktree, branch, started_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    record.repo,
                    issue_num,
                    record.harness,
                    record.model,
                    record.effort,
                    record.worktree,
                    record.branch,
                    record.started_at,
                ],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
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
            .map_err(|err| Error::Database(err.to_string()))?;
        let stored: String = self
            .conn
            .query_row(
                "SELECT fingerprint FROM fingerprints WHERE repo = ?1 AND tracker_kind = ?2 AND issue = ?3",
                params![repo, tracker, issue],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        parse_fingerprint(&stored)
    }

    pub(crate) fn do_fingerprints(&self, repo: &RepoId, tracker: TrackerKind) -> Result<Vec<(IssueId, Fingerprint)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT issue, fingerprint FROM fingerprints WHERE repo = ?1 AND tracker_kind = ?2 ORDER BY issue")
            .map_err(|err| Error::Database(err.to_string()))?;
        let rows = stmt
            .query_map(params![repo.to_string(), tracker.as_str()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut fingerprints = Vec::new();
        for row in rows {
            let (issue, fingerprint) = row.map_err(|err| Error::Database(err.to_string()))?;
            fingerprints.push((IssueId::parse_for_tracker(&issue, tracker)?, parse_fingerprint(&fingerprint)?));
        }
        Ok(fingerprints)
    }

    pub(crate) fn do_is_harness_in_cooldown(&self, harness: &str, now_epoch_secs: u64) -> Result<bool> {
        let mut stmt = self
            .conn
            .prepare("SELECT cooldown_until FROM harness_state WHERE harness = ?1")
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut rows = stmt.query(params![harness]).map_err(|err| Error::Database(err.to_string()))?;
        let Some(row) = rows.next().map_err(|err| Error::Database(err.to_string()))? else {
            return Ok(false);
        };
        let until: Option<String> = row.get(0).map_err(|err| Error::Database(err.to_string()))?;
        Ok(until.and_then(|s| s.parse::<u64>().ok()).is_some_and(|deadline| now_epoch_secs < deadline))
    }

    pub(crate) fn do_set_harness_cooldown(&self, harness: &str, until_epoch_secs: u64, reason: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO harness_state (harness, active_slots, cooldown_until, last_error)
                 VALUES (?1, 0, ?2, ?3)
                 ON CONFLICT(harness) DO UPDATE SET cooldown_until = excluded.cooldown_until, last_error = excluded.last_error",
                params![harness, until_epoch_secs.to_string(), reason],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    pub(crate) fn do_ci_repair_attempts(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<u32> {
        let pr_i64 =
            i64::try_from(pr_number).map_err(|err| Error::Validation(format!("PR number out of range: {err}")))?;
        let count: Option<i64> = self
            .conn
            .query_row(
                "SELECT repair_attempts FROM ci_failures WHERE repo = ?1 AND pr_number = ?2 AND head_sha = ?3",
                params![repo, pr_i64, head_sha],
                |r| r.get(0),
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(count.and_then(|v| u32::try_from(v).ok()).unwrap_or(0))
    }

    pub(crate) fn do_record_ci_repair_attempt(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        workflow_name: &str,
        failed_at: &str,
    ) -> Result<u32> {
        let pr_i64 =
            i64::try_from(pr_number).map_err(|err| Error::Validation(format!("PR number out of range: {err}")))?;
        let updated: i64 = self
            .conn
            .query_row(
                "INSERT INTO ci_failures (repo, pr_number, head_sha, workflow_name, failed_at, repair_attempts)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1)
                 ON CONFLICT(repo, pr_number, head_sha) DO UPDATE SET
                     repair_attempts = ci_failures.repair_attempts + 1,
                     failed_at = excluded.failed_at
                 RETURNING repair_attempts",
                params![repo, pr_i64, head_sha, workflow_name, failed_at],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        u32::try_from(updated).map_err(|err| Error::Database(format!("repair attempt count overflow: {err}")))
    }

    pub(crate) fn do_record_spec_submission(&self, submission: &SpecSubmission) -> Result<()> {
        let SpecSubmission { repo, issue, episode, commit } = submission;
        let episode =
            i64::try_from(*episode).map_err(|err| Error::Database(format!("claim episode overflow: {err}")))?;
        self.conn
            .execute(
                "INSERT INTO spec_submissions (repo, issue, episode, commit_sha) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(repo, issue, episode) DO UPDATE SET
                     commit_sha = excluded.commit_sha,
                     submitted_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
                params![repo.to_string(), issue.to_string(), episode, commit],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    pub(crate) fn do_spec_submitted(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool> {
        let episode =
            i64::try_from(episode).map_err(|err| Error::Database(format!("claim episode overflow: {err}")))?;
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM spec_submissions WHERE repo = ?1 AND issue = ?2 AND episode = ?3)",
                params![repo.to_string(), issue.to_string(), episode],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))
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
            .map_err(|err| Error::Database(err.to_string()))?;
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
            .map_err(|err| Error::Database(err.to_string()))?;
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

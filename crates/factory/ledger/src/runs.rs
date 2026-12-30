use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension as _, params};

use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{ArchonWorktree, IssueId, RepoId, Resolution};

use super::{DbResult as _, SqliteLedger, epoch_to_sql, issue_tracker_kind, pr_number_from_sql, pr_number_param};

impl SqliteLedger {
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

    pub(crate) fn do_record_pull_request_fingerprint(
        &self,
        repo: &RepoId,
        pr_number: u64,
        fingerprint: &Fingerprint,
    ) -> Result<Fingerprint> {
        let (repo, pr_number) = (repo.to_string(), pr_number_param(pr_number)?);
        self.conn
            .execute(
                "INSERT INTO pull_request_fingerprints (repo, pr_number, fingerprint) VALUES (?1, ?2, ?3)
                 ON CONFLICT(repo, pr_number) DO NOTHING",
                params![repo, pr_number, fingerprint.as_str()],
            )
            .db()?;
        let stored: String = self
            .conn
            .query_row(
                "SELECT fingerprint FROM pull_request_fingerprints WHERE repo = ?1 AND pr_number = ?2",
                params![repo, pr_number],
                |r| r.get(0),
            )
            .db()?;
        parse_fingerprint(&stored)
    }

    pub(crate) fn do_pull_request_fingerprints(&self, repo: &RepoId) -> Result<Vec<(u64, Fingerprint)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT pr_number, fingerprint FROM pull_request_fingerprints WHERE repo = ?1 ORDER BY pr_number")
            .db()?;
        let rows =
            stmt.query_map(params![repo.to_string()], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).db()?;
        let mut fingerprints = Vec::new();
        for row in rows {
            let (pr_number, fingerprint) = row.db()?;
            fingerprints.push((pr_number_from_sql(pr_number)?, parse_fingerprint(&fingerprint)?));
        }
        Ok(fingerprints)
    }

    pub(crate) fn do_record_archon_worktree(&self, worktree: &ArchonWorktree) -> Result<()> {
        let ArchonWorktree { repo, branch, archon, path, fingerprint } = worktree;
        self.conn
            .execute(
                "INSERT OR REPLACE INTO archon_worktrees (repo, branch, archon, path, fingerprint)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![repo.to_string(), branch, archon, path_text(path)?, fingerprint.as_str()],
            )
            .db()?;
        Ok(())
    }

    pub(crate) fn do_archon_worktrees(&self) -> Result<Vec<ArchonWorktree>> {
        let mut stmt = self
            .conn
            .prepare("SELECT repo, branch, archon, path, fingerprint FROM archon_worktrees ORDER BY repo, branch")
            .db()?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .db()?;
        let mut worktrees = Vec::new();
        for row in rows {
            let (repo, branch, archon, path, fingerprint) = row.db()?;
            let (repo, fingerprint) = (RepoId::parse(&repo)?, parse_fingerprint(&fingerprint)?);
            worktrees.push(ArchonWorktree { repo, branch, archon, path: PathBuf::from(path), fingerprint });
        }
        Ok(worktrees)
    }

    pub(crate) fn do_forget_archon_worktree(&self, repo: &RepoId, branch: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM archon_worktrees WHERE repo = ?1 AND branch = ?2", params![repo.to_string(), branch])
            .db()?;
        Ok(())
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

fn path_text(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| Error::Database(format!("{} is not UTF-8", path.display())))
}

fn parse_fingerprint(raw: &str) -> Result<Fingerprint> {
    Fingerprint::parse(raw).ok_or_else(|| Error::Database(format!("stored fingerprint `{raw}` does not parse")))
}

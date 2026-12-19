use rusqlite::{OptionalExtension as _, params};

use egregore_factory_rules::daemon::effect::{AppliedEffect, EffectKey, RecordedEffect};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{BranchUpdate, DaemonPollingState, RepoId, StackedBase};

use super::{SqliteLedger, epoch_to_sql, pr_number_param, sql_to_epoch};

impl SqliteLedger {
    pub(crate) fn do_is_effect_applied(&self, key: &EffectKey) -> Result<bool> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM daemon_actions WHERE kind = ?1 AND subject = ?2 AND event = ?3)",
                params![key.kind, key.subject, key.event],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))
    }

    pub(crate) fn do_record_effect(&self, key: &EffectKey, applied_at: u64) -> Result<()> {
        let applied_at = epoch_to_sql(applied_at)?;
        self.conn
            .execute(
                "INSERT OR IGNORE INTO daemon_actions (kind, subject, event, applied_at) VALUES (?1, ?2, ?3, ?4)",
                params![key.kind, key.subject, key.event, applied_at],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    pub(crate) fn do_applied_effects(&self, kind: &str, subject: &str) -> Result<Vec<AppliedEffect>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT event, applied_at FROM daemon_actions WHERE kind = ?1 AND subject = ?2 ORDER BY applied_at, event",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let rows = stmt
            .query_map(params![kind, subject], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut effects = Vec::new();
        for row in rows {
            let (event, applied_at) = row.map_err(|err| Error::Database(err.to_string()))?;
            effects.push(AppliedEffect { event, applied_at: sql_to_epoch(applied_at)? });
        }
        Ok(effects)
    }

    pub(crate) fn do_count_effects(&self, kind: &str, subject: &str) -> Result<u64> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM daemon_actions WHERE kind = ?1 AND subject = ?2",
                params![kind, subject],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        u64::try_from(count).map_err(|err| Error::Database(format!("negative effect count: {err}")))
    }

    pub(crate) fn do_record_branch_update(&self, repo: &RepoId, update: &BranchUpdate) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO branch_updates (repo, pr_number, old_head_sha, default_tip_sha, updated_at, was_approved)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(repo, pr_number, old_head_sha) DO UPDATE SET
                     default_tip_sha = excluded.default_tip_sha,
                     updated_at = excluded.updated_at,
                     was_approved = excluded.was_approved",
                params![
                    repo.to_string(),
                    pr_number_param(update.pr_number)?,
                    update.old_head_sha,
                    update.default_tip_sha,
                    epoch_to_sql(update.updated_at)?,
                    i64::from(update.was_approved)
                ],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    pub(crate) fn do_latest_branch_updates(&self, repo: &RepoId) -> Result<Vec<BranchUpdate>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT pr_number, old_head_sha, default_tip_sha, updated_at, was_approved FROM branch_updates AS b
                 WHERE repo = ?1 AND rowid = (
                     SELECT rowid FROM branch_updates
                     WHERE repo = b.repo AND pr_number = b.pr_number
                     ORDER BY updated_at DESC, rowid DESC LIMIT 1
                 )
                 ORDER BY pr_number",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let rows = stmt
            .query_map(params![repo.to_string()], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })
            .map_err(|err| Error::Database(err.to_string()))?;
        rows.map(|row| {
            let (number, old_head_sha, default_tip_sha, at, approved) =
                row.map_err(|err| Error::Database(err.to_string()))?;
            let pr_number = u64::try_from(number).map_err(|err| Error::Database(format!("PR number error: {err}")))?;
            let updated_at = u64::try_from(at).map_err(|err| Error::Database(format!("negative timestamp: {err}")))?;
            Ok(BranchUpdate { pr_number, old_head_sha, default_tip_sha, updated_at, was_approved: approved != 0 })
        })
        .collect()
    }

    pub(crate) fn do_record_stacked_base(
        &self,
        repo: &RepoId,
        pr_number: u64,
        base_ref: &str,
        recorded_at: u64,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO stacked_pull_requests (repo, pr_number, base_ref, recorded_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![repo.to_string(), pr_number_param(pr_number)?, base_ref, epoch_to_sql(recorded_at)?],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    pub(crate) fn do_stacked_bases(&self, repo: &RepoId) -> Result<Vec<StackedBase>> {
        let mut stmt = self
            .conn
            .prepare("SELECT pr_number, base_ref FROM stacked_pull_requests WHERE repo = ?1 ORDER BY pr_number, recorded_at, base_ref")
            .map_err(|err| Error::Database(err.to_string()))?;
        let rows = stmt
            .query_map(params![repo.to_string()], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .map_err(|err| Error::Database(err.to_string()))?;
        rows.map(|row| {
            let (number, base_ref) = row.map_err(|err| Error::Database(err.to_string()))?;
            let pr_number = u64::try_from(number).map_err(|err| Error::Database(format!("PR number error: {err}")))?;
            Ok(StackedBase { pr_number, base_ref })
        })
        .collect()
    }

    pub(crate) fn do_effects_of_kind(&self, kind: &str) -> Result<Vec<RecordedEffect>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT subject, event, applied_at FROM daemon_actions WHERE kind = ?1
                 ORDER BY applied_at ASC, subject ASC, event ASC",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let rows = stmt
            .query_map(params![kind], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut effects = Vec::new();
        for row in rows {
            let (subject, event, applied_at) = row.map_err(|err| Error::Database(err.to_string()))?;
            effects.push(RecordedEffect { subject, event, applied_at: sql_to_epoch(applied_at)? });
        }
        Ok(effects)
    }

    pub(crate) fn load_daemon_polling_state(&self) -> Result<DaemonPollingState> {
        let polling: Option<i64> = self
            .conn
            .query_row("SELECT polling FROM daemon_state WHERE id = 1", [], |r| r.get(0))
            .optional()
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(match polling {
            Some(0) => DaemonPollingState::Paused,
            Some(_) | None => DaemonPollingState::Polling,
        })
    }

    pub(crate) fn store_daemon_polling_state(&self, state: DaemonPollingState, updated_at: u64) -> Result<()> {
        let polling: i64 = match state {
            DaemonPollingState::Polling => 1,
            DaemonPollingState::Paused => 0,
        };
        let updated = epoch_to_sql(updated_at)?;
        self.conn
            .execute(
                "INSERT INTO daemon_state (id, polling, updated_at) VALUES (1, ?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET polling = excluded.polling, updated_at = excluded.updated_at",
                params![polling, updated],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }
}

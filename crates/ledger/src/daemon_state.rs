use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension as _, params};

use egregore_domain::daemon::effect::{AppliedEffect, EffectKey, RecordedEffect};
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{
    ActivityMark, BranchUpdate, HeldMessage, IssueId, LedgerStore, ObservedPr, ProjectMirrorState, RepoId,
    SpecReviewOutcome, StackedBase, StatusVerdict, WatchedState,
};

use egregore_domain::ports::DaemonPollingState;

use super::{SqliteLedger, epoch_to_sql, pr_number_param, sql_to_epoch, sql_to_opt_epoch, to_json};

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

    pub(crate) fn do_load_agent_activity(&self) -> Result<Vec<ActivityMark>> {
        let mut stmt = self
            .conn
            .prepare("SELECT terminal, state, status_message, foreground, since FROM agent_activity ORDER BY terminal")
            .map_err(|err| Error::Database(err.to_string()))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    ActivityMark {
                        terminal: r.get(0)?,
                        state: r.get(1)?,
                        status_message: r.get(2)?,
                        foreground: r.get(3)?,
                        since: 0,
                    },
                    r.get::<_, i64>(4)?,
                ))
            })
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut marks = Vec::new();
        for row in rows {
            let (mark, since) = row.map_err(|err| Error::Database(err.to_string()))?;
            marks.push(ActivityMark { since: sql_to_epoch(since)?, ..mark });
        }
        Ok(marks)
    }

    pub(crate) fn do_save_agent_activity(&self, marks: &[ActivityMark]) -> Result<()> {
        let tx = self.conn.unchecked_transaction().map_err(|err| Error::Database(err.to_string()))?;
        tx.execute("DELETE FROM agent_activity", []).map_err(|err| Error::Database(err.to_string()))?;
        for mark in marks {
            tx.execute(
                "INSERT INTO agent_activity (terminal, state, status_message, foreground, since) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![mark.terminal, mark.state, mark.status_message, mark.foreground, epoch_to_sql(mark.since)?],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        }
        tx.commit().map_err(|err| Error::Database(err.to_string()))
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

    pub(crate) fn do_load_project_mirror(&self, repo: &RepoId) -> Result<ProjectMirrorState> {
        let repo_key = repo.to_string();
        let cursors: Option<(Option<i64>, Option<i64>)> = self
            .conn
            .query_row(
                "SELECT comments_cursor, closed_prs_cursor FROM mirror_cursors WHERE repo = ?1",
                params![repo_key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))?;
        let (comments_cursor, closed_prs_cursor) = match cursors {
            Some((c, p)) => (sql_to_opt_epoch(c)?, sql_to_opt_epoch(p)?),
            None => (None, None),
        };

        let mut stmt = self
            .conn
            .prepare(
                "SELECT pr_number, head_sha, head_ref, base_ref, ci_key, review_triage_state, review_triage_description, review_triage_creator
                 FROM observed_prs WHERE repo = ?1 ORDER BY pr_number",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut rows = stmt.query(params![repo_key]).map_err(|err| Error::Database(err.to_string()))?;
        let mut observed_prs = Vec::new();
        while let Some(row) = rows.next().map_err(|err| Error::Database(err.to_string()))? {
            let number_i64: i64 = row.get(0).map_err(|err| Error::Database(err.to_string()))?;
            let number = u64::try_from(number_i64).map_err(|err| Error::Database(format!("PR number error: {err}")))?;
            let state: Option<String> = row.get(5).map_err(|err| Error::Database(err.to_string()))?;
            let description: Option<String> = row.get(6).map_err(|err| Error::Database(err.to_string()))?;
            let creator: Option<String> = row.get(7).map_err(|err| Error::Database(err.to_string()))?;
            let review_triage =
                state.map(|state| StatusVerdict { state, description: description.unwrap_or_default(), creator });
            observed_prs.push(ObservedPr {
                number,
                head_sha: row.get(1).map_err(|err| Error::Database(err.to_string()))?,
                head_ref: row.get(2).map_err(|err| Error::Database(err.to_string()))?,
                base_ref: row.get(3).map_err(|err| Error::Database(err.to_string()))?,
                ci_key: row.get(4).map_err(|err| Error::Database(err.to_string()))?,
                review_triage,
            });
        }

        let watched = self.load_watched_state(&repo_key)?;
        Ok(ProjectMirrorState { comments_cursor, closed_prs_cursor, observed_prs, watched })
    }

    pub(crate) fn do_save_project_mirror(&self, repo: &RepoId, state: &ProjectMirrorState) -> Result<()> {
        let repo_key = repo.to_string();
        let comments_cursor = state.comments_cursor.map(epoch_to_sql).transpose()?;
        let closed_prs_cursor = state.closed_prs_cursor.map(epoch_to_sql).transpose()?;
        let tx = self.conn.unchecked_transaction().map_err(|err| Error::Database(err.to_string()))?;
        tx.execute(
            "INSERT INTO mirror_cursors (repo, comments_cursor, closed_prs_cursor) VALUES (?1, ?2, ?3)
             ON CONFLICT(repo) DO UPDATE SET
                 comments_cursor = excluded.comments_cursor,
                 closed_prs_cursor = excluded.closed_prs_cursor",
            params![repo_key, comments_cursor, closed_prs_cursor],
        )
        .map_err(|err| Error::Database(err.to_string()))?;
        tx.execute("DELETE FROM observed_prs WHERE repo = ?1", params![repo_key])
            .map_err(|err| Error::Database(err.to_string()))?;
        for pr in &state.observed_prs {
            let number =
                i64::try_from(pr.number).map_err(|err| Error::Validation(format!("PR number overflow: {err}")))?;
            let triage_state = pr.review_triage.as_ref().map(|v| v.state.as_str());
            let triage_desc = pr.review_triage.as_ref().map(|v| v.description.as_str());
            let triage_creator = pr.review_triage.as_ref().and_then(|v| v.creator.as_deref());
            tx.execute(
                "INSERT INTO observed_prs (
                    repo, pr_number, head_sha, head_ref, base_ref, ci_key, review_triage_state, review_triage_description, review_triage_creator
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    repo_key,
                    number,
                    pr.head_sha,
                    pr.head_ref,
                    pr.base_ref,
                    pr.ci_key,
                    triage_state,
                    triage_desc,
                    triage_creator
                ],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        }
        save_watched_state(&tx, &repo_key, state.watched.as_ref())?;
        tx.commit().map_err(|err| Error::Database(err.to_string()))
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

    pub(crate) fn do_replace_held_messages(&self, repo: &str, held: &[HeldMessage], at_epoch_secs: u64) -> Result<()> {
        let held_since: BTreeMap<(String, String), u64> = self
            .held_messages(repo)?
            .into_iter()
            .map(|(message, held_at)| ((message.terminal, message.about), held_at))
            .collect();
        let tx = self.conn.unchecked_transaction().map_err(|err| Error::Database(err.to_string()))?;
        tx.execute("DELETE FROM held_messages WHERE repo = ?1", params![repo])
            .map_err(|err| Error::Database(err.to_string()))?;
        for message in held {
            let key = (message.terminal.clone(), message.about.clone());
            let held_at = held_since.get(&key).copied().unwrap_or(at_epoch_secs);
            tx.execute(
                "INSERT INTO held_messages (repo, terminal, about, reason, held_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![repo, message.terminal, message.about, message.reason, epoch_to_sql(held_at)?],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        }
        tx.commit().map_err(|err| Error::Database(err.to_string()))
    }

    pub(crate) fn do_held_messages(&self, repo: &str) -> Result<Vec<(HeldMessage, u64)>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT terminal, about, reason, held_at FROM held_messages WHERE repo = ?1
                 ORDER BY held_at, terminal, about",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let rows = stmt
            .query_map(params![repo], |r| {
                let message = HeldMessage { terminal: r.get(0)?, about: r.get(1)?, reason: r.get(2)? };
                Ok((message, r.get::<_, i64>(3)?))
            })
            .map_err(|err| Error::Database(err.to_string()))?;
        rows.map(|row| {
            let (message, held_at) = row.map_err(|err| Error::Database(err.to_string()))?;
            let held_at =
                u64::try_from(held_at).map_err(|err| Error::Database(format!("negative timestamp: {err}")))?;
            Ok((message, held_at))
        })
        .collect()
    }

    pub(crate) fn do_open_pull_request_on_branch(&self, repo: &RepoId, branch: &str) -> Result<Option<u64>> {
        let number: Option<i64> = self
            .conn
            .query_row(
                "SELECT pr_number FROM observed_prs WHERE repo = ?1 AND head_ref = ?2 ORDER BY pr_number DESC LIMIT 1",
                params![repo.to_string(), branch],
                |r| r.get(0),
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))?;
        number.map(|n| u64::try_from(n).map_err(|err| Error::Database(format!("invalid PR number: {err}")))).transpose()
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

    pub(crate) fn do_is_model_in_cooldown(&self, harness: &str, model: &str, now_epoch_secs: u64) -> Result<bool> {
        let until: Option<i64> = self
            .conn
            .query_row(
                "SELECT cooldown_until FROM model_cooldowns WHERE harness = ?1 AND model = ?2",
                params![harness, model],
                |r| r.get(0),
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(until.is_some_and(|ts| u64::try_from(ts.max(0)).unwrap_or(0) > now_epoch_secs))
    }

    pub(crate) fn do_set_model_cooldown(
        &self,
        harness: &str,
        model: &str,
        until_epoch_secs: u64,
        reason: &str,
    ) -> Result<()> {
        let until = epoch_to_sql(until_epoch_secs)?;
        self.conn
            .execute(
                "INSERT INTO model_cooldowns (harness, model, cooldown_until, last_error)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(harness, model) DO UPDATE SET
                     cooldown_until = excluded.cooldown_until,
                     last_error = excluded.last_error",
                params![harness, model, until, reason],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    pub(crate) fn do_record_spec_review(
        &self,
        repo: &RepoId,
        issue: &IssueId,
        episode: u64,
        outcome: SpecReviewOutcome,
        reviewed_at_epoch_secs: u64,
    ) -> Result<()> {
        let ep = i64::try_from(episode).map_err(|err| Error::Validation(format!("episode out of range: {err}")))?;
        let reviewed_at = epoch_to_sql(reviewed_at_epoch_secs)?;
        self.conn
            .execute(
                "INSERT INTO spec_reviews (repo, issue, episode, outcome, reviewed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(repo, issue, episode) DO UPDATE SET
                     outcome = excluded.outcome,
                     reviewed_at = excluded.reviewed_at",
                params![repo.to_string(), issue.to_string(), ep, outcome.as_str(), reviewed_at],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    pub(crate) fn do_spec_reviewed(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool> {
        let ep = i64::try_from(episode).map_err(|err| Error::Validation(format!("episode out of range: {err}")))?;
        let outcome: Option<String> = self
            .conn
            .query_row(
                "SELECT outcome FROM spec_reviews WHERE repo = ?1 AND issue = ?2 AND episode = ?3",
                params![repo.to_string(), issue.to_string(), ep],
                |r| r.get(0),
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))?;
        if let Some(raw) = outcome {
            let _outcome = SpecReviewOutcome::parse(&raw)?;
            return Ok(true);
        }
        Ok(false)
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

fn save_watched_state(conn: &Connection, repo_key: &str, watched: Option<&WatchedState>) -> Result<()> {
    let Some(watched) = watched else {
        conn.execute("DELETE FROM observed_watch WHERE repo = ?1", params![repo_key])
            .map_err(|err| Error::Database(err.to_string()))?;
        return Ok(());
    };
    conn.execute(
        "INSERT INTO observed_watch (repo, issue_labels, pr_labels, agent_states) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(repo) DO UPDATE SET
             issue_labels = excluded.issue_labels,
             pr_labels = excluded.pr_labels,
             agent_states = excluded.agent_states",
        params![
            repo_key,
            to_json(&watched.issue_labels)?,
            to_json(&watched.pr_labels)?,
            to_json(&watched.agent_states)?
        ],
    )
    .map_err(|err| Error::Database(err.to_string()))?;
    Ok(())
}

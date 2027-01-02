use rusqlite::{OptionalExtension as _, params};

use egregore_factory_rules::daemon::effect::{AppliedEffect, EffectKey, EffectKind};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    Approval, BranchUpdate, DaemonPollingState, RepoId, StackedBase, StopRequest, TerminalInfo,
};

use super::{
    DbResult as _, SqliteLedger, epoch_to_sql, pr_number_from_sql, pr_number_param, sql_to_epoch, write_transaction,
};

impl SqliteLedger {
    pub(crate) fn do_is_effect_applied(&self, key: &EffectKey) -> Result<bool> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM daemon_actions WHERE kind = ?1 AND subject = ?2 AND event = ?3)",
                params![effect_kind_label(key.kind), key.subject, key.event],
                |r| r.get(0),
            )
            .db()
    }

    pub(crate) fn do_renew_effect(&self, key: &EffectKey, applied_at: u64, detail: &str) -> Result<()> {
        let applied_at = epoch_to_sql(applied_at)?;
        self.conn
            .execute(
                "INSERT INTO daemon_actions (kind, subject, event, applied_at, detail) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (kind, subject, event)
                 DO UPDATE SET applied_at = excluded.applied_at, detail = excluded.detail",
                params![effect_kind_label(key.kind), key.subject, key.event, applied_at, detail],
            )
            .db()?;
        Ok(())
    }

    pub(crate) fn do_forget_effect(&self, key: &EffectKey) -> Result<()> {
        self.conn
            .execute(
                "DELETE FROM daemon_actions WHERE kind = ?1 AND subject = ?2 AND event = ?3",
                params![effect_kind_label(key.kind), key.subject, key.event],
            )
            .db()?;
        Ok(())
    }

    pub(crate) fn do_record_effect(&self, key: &EffectKey, applied_at: u64) -> Result<()> {
        let applied_at = epoch_to_sql(applied_at)?;
        self.conn
            .execute(
                "INSERT OR IGNORE INTO daemon_actions (kind, subject, event, applied_at) VALUES (?1, ?2, ?3, ?4)",
                params![effect_kind_label(key.kind), key.subject, key.event, applied_at],
            )
            .db()?;
        Ok(())
    }

    pub(crate) fn do_applied_effects(&self, kind: EffectKind, subject: &str) -> Result<Vec<AppliedEffect>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT event, applied_at, detail FROM daemon_actions
                 WHERE kind = ?1 AND subject = ?2 ORDER BY applied_at, event",
            )
            .db()?;
        let rows = stmt
            .query_map(params![effect_kind_label(kind), subject], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?))
            })
            .db()?;
        let mut effects = Vec::new();
        for row in rows {
            let (event, applied_at, detail) = row.db()?;
            effects.push(AppliedEffect { event, applied_at: sql_to_epoch(applied_at)?, detail });
        }
        Ok(effects)
    }

    pub(crate) fn do_count_effects(&self, kind: EffectKind, subject: &str) -> Result<u64> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM daemon_actions WHERE kind = ?1 AND subject = ?2",
                params![effect_kind_label(kind), subject],
                |r| r.get(0),
            )
            .db()?;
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
                    approval_to_sql(update.prior_approval)
                ],
            )
            .db()?;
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
            .db()?;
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
            .db()?;
        rows.map(|row| {
            let (number, old_head_sha, default_tip_sha, at, approved) = row.db()?;
            Ok(BranchUpdate {
                pr_number: pr_number_from_sql(number)?,
                old_head_sha,
                default_tip_sha,
                updated_at: sql_to_epoch(at)?,
                prior_approval: approval_from_sql(approved),
            })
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
            .db()?;
        Ok(())
    }

    pub(crate) fn do_stacked_bases(&self, repo: &RepoId) -> Result<Vec<StackedBase>> {
        let mut stmt = self
            .conn
            .prepare("SELECT pr_number, base_ref FROM stacked_pull_requests WHERE repo = ?1 ORDER BY pr_number, recorded_at, base_ref")
            .db()?;
        let rows =
            stmt.query_map(params![repo.to_string()], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).db()?;
        rows.map(|row| {
            let (number, base_ref) = row.db()?;
            Ok(StackedBase { pr_number: pr_number_from_sql(number)?, base_ref })
        })
        .collect()
    }

    pub(crate) fn load_daemon_polling_state(&self) -> Result<DaemonPollingState> {
        let row: Option<(i64, i64)> = self
            .conn
            .query_row("SELECT polling, stopped FROM daemon_state WHERE id = 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .db()?;
        Ok(match row {
            Some((0, 0)) => DaemonPollingState::Paused,
            Some((0, _)) => DaemonPollingState::Stopped,
            Some(_) | None => DaemonPollingState::Polling,
        })
    }

    pub(crate) fn store_daemon_polling_state(&self, state: DaemonPollingState, updated_at: u64) -> Result<()> {
        // A stopped daemon keeps `polling` at 0, so a build without `stopped` reads it as paused and starts no work.
        let (polling, stopped): (i64, i64) = match state {
            DaemonPollingState::Polling => (1, 0),
            DaemonPollingState::Paused => (0, 0),
            DaemonPollingState::Stopped => (0, 1),
        };
        let updated = epoch_to_sql(updated_at)?;
        let tx = write_transaction(&self.conn)?;
        tx.execute(
            "INSERT INTO daemon_state (id, polling, stopped, updated_at) VALUES (1, ?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET
                 polling = excluded.polling, stopped = excluded.stopped, updated_at = excluded.updated_at",
            params![polling, stopped, updated],
        )
        .db()?;
        tx.execute("DELETE FROM stop_requests WHERE resumed_at IS NOT NULL", []).db()?;
        tx.commit().db()
    }

    pub(crate) fn do_stop_requests(&self) -> Result<Vec<StopRequest>> {
        let mut stmt = self
            .conn
            .prepare("SELECT terminal, agent, asked_at, resumed_at FROM stop_requests ORDER BY asked_at, terminal")
            .db()?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, Option<i64>>(3)?))
            })
            .db()?;
        rows.map(|row| {
            let (terminal, agent, asked_at, resumed_at) = row.db()?;
            let resumed_at = resumed_at.map(sql_to_epoch).transpose()?;
            Ok(StopRequest { terminal, agent, asked_at: sql_to_epoch(asked_at)?, resumed_at })
        })
        .collect()
    }

    pub(crate) fn do_record_stop_request(&self, request: &StopRequest) -> Result<()> {
        let StopRequest { terminal, agent, asked_at, resumed_at } = request;
        self.conn
            .execute(
                "INSERT OR IGNORE INTO stop_requests (terminal, agent, asked_at, resumed_at) VALUES (?1, ?2, ?3, ?4)",
                params![terminal, agent, epoch_to_sql(*asked_at)?, resumed_at.map(epoch_to_sql).transpose()?],
            )
            .db()?;
        Ok(())
    }

    pub(crate) fn do_clear_stop_request(&self, terminal: &str) -> Result<()> {
        self.conn.execute("DELETE FROM stop_requests WHERE terminal = ?1", [terminal]).db()?;
        Ok(())
    }

    pub(crate) fn do_mark_stop_request_resumed(&self, terminal: &str, resumed_at: u64) -> Result<()> {
        self.conn
            .execute(
                "UPDATE stop_requests SET resumed_at = ?2 WHERE terminal = ?1",
                params![terminal, epoch_to_sql(resumed_at)?],
            )
            .db()?;
        Ok(())
    }

    pub(crate) fn do_drop_closed_stop_requests(&self, live: &[TerminalInfo]) -> Result<()> {
        let mut closed = self.do_stop_requests()?.into_iter().filter(|request| !live.iter().any(|t| request.is_for(t)));
        closed.try_for_each(|request| self.do_clear_stop_request(&request.terminal))
    }
}

/// Returns the `daemon_actions.kind` label `kind` is stored under. The labels key effects recorded by earlier releases,
/// so they never change.
const fn effect_kind_label(kind: EffectKind) -> &'static str {
    match kind {
        EffectKind::AeonLaunch => "aeon-launch",
        EffectKind::AeonWatch => "aeon-watch",
        EffectKind::BoardMail => "board-mail",
        EffectKind::BranchUpdateNotice => "branch-update-notice",
        EffectKind::IssueQuestion => "issue-question",
        EffectKind::LintHold => "lint-hold",
        EffectKind::Claim => "claim",
        EffectKind::Comment => "comment",
        EffectKind::Conflict => "conflict",
        EffectKind::CooldownEnded => "cooldown-ended",
        EffectKind::Handover => "handover",
        EffectKind::Launch => "launch",
        EffectKind::MemoryStop => "memory-stop",
        EffectKind::MentionNotice => "mention-notice",
        EffectKind::Merge => "merge",
        EffectKind::Nudge => "nudge",
        EffectKind::OfferIssue => "offer-issue",
        EffectKind::OperatorSendBack => "operator-send-back",
        EffectKind::Pause => "pause",
        EffectKind::ReapprovalNotice => "reapproval-notice",
        EffectKind::Release => "release",
        EffectKind::RemoveWorktree => "remove-worktree",
        EffectKind::Reopen => "reopen",
        EffectKind::Repair => "repair",
        EffectKind::RepairWait => "repair-wait",
        EffectKind::Return => "return",
        EffectKind::SendBack => "send-back",
        EffectKind::SpecReviewRequest => "spec-review-request",
        EffectKind::SpecReturn => "spec-return",
        EffectKind::Stack => "stack",
        EffectKind::Stop => "stop",
        EffectKind::ReviewJudgement => "review-judgement",
        EffectKind::ReviewPost => "review-post",
        EffectKind::TriageDispatch => "triage-dispatch",
        EffectKind::TriageRun => "triage-run",
        EffectKind::UpdateBranch => "update-branch",
        EffectKind::UsageLimit => "usage-limit",
    }
}

/// Stores `approval` in the `branch_updates.was_approved` column.
fn approval_to_sql(approval: Approval) -> i64 {
    match approval {
        Approval::None => 0,
        Approval::Maintainer => 1,
    }
}

fn approval_from_sql(was_approved: i64) -> Approval {
    if was_approved == 0 { Approval::None } else { Approval::Maintainer }
}

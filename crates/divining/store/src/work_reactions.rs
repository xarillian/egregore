//! Reads and writes of `work_reactions`: the operator's pins and dismissals of work that is not on the board.

use egregore_contracts::error::{Error, Result};
use egregore_contracts::time::UndoTime;
use egregore_divining_domain::{WorkReaction, WorkReactionKind};
use rusqlite::{Connection, params};

use crate::held::undo_until;
use crate::{DbResult, DiviningStore, to_i64, to_u64, write_transaction};

impl DiviningStore {
    /// Records a reaction to `work` at `revision`, which can be undone for the time of `undo`, and returns its id. It
    /// replaces an earlier `kind` reaction to `work`, so one undo takes back a reaction that was given twice.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `work` is empty, and [`Error::Database`] on SQLite failure.
    pub fn react_to_work(&self, work: &str, revision: &str, kind: WorkReactionKind, undo: UndoTime) -> Result<u64> {
        if work.is_empty() {
            return Err(Error::Validation("a reaction to work needs the id of the work".to_owned()));
        }
        let tx = write_transaction(&self.conn)?;
        take_off(&tx, work, kind)?;
        tx.execute(
            "INSERT INTO work_reactions (work, revision, kind, undo_until_ms, undo_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![work, revision, kind.as_str(), undo_until(undo)?, to_i64(undo.length_ms, "undo_ms")?],
        )
        .db()?;
        let id = to_u64(tx.last_insert_rowid(), "work_reactions.id")?;
        tx.commit().db()?;
        Ok(id)
    }

    /// Takes the reaction `id` back.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if there is none or its undo time ended before `now_ms`, and [`Error::Database`] on
    /// SQLite failure.
    pub fn undo_work_reaction(&self, id: u64, now_ms: u64) -> Result<()> {
        let undone = self
            .conn
            .execute(
                "DELETE FROM work_reactions WHERE id = ?1 AND undo_until_ms > ?2",
                params![to_i64(id, "id")?, to_i64(now_ms, "now_ms")?],
            )
            .db()?;
        if undone == 0 {
            return Err(Error::Validation("This can no longer be undone.".to_owned()));
        }
        Ok(())
    }

    /// Takes every `kind` reaction off `work`, whether or not its undo time has ended. Succeeds when there is none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn remove_work_reaction(&self, work: &str, kind: WorkReactionKind) -> Result<()> {
        take_off(&self.conn, work, kind)
    }

    /// Lists every reaction to work, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure or a stored kind that does not parse.
    pub fn work_reactions(&self) -> Result<Vec<WorkReaction>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, work, revision, kind, undo_until_ms, undo_ms FROM work_reactions ORDER BY id")
            .db()?;
        let rows = stmt
            .query_map([], |r| {
                let times: (i64, i64) = (r.get(4)?, r.get(5)?);
                Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get(2)?, r.get::<_, String>(3)?, times))
            })
            .db()?;
        rows.map(|row| {
            let (id, work, revision, kind, (undo_until_ms, undo_ms)) = row.db()?;
            let kind = WorkReactionKind::parse(&kind)
                .ok_or_else(|| Error::Database(format!("unknown reaction `{kind}` in work_reactions")))?;
            Ok(WorkReaction {
                id: to_u64(id, "work_reactions.id")?,
                work,
                revision,
                kind,
                undo_until_ms: to_u64(undo_until_ms, "undo_until_ms")?,
                undo_ms: to_u64(undo_ms, "undo_ms")?,
            })
        })
        .collect()
    }
}

fn take_off(conn: &Connection, work: &str, kind: WorkReactionKind) -> Result<()> {
    conn.execute("DELETE FROM work_reactions WHERE work = ?1 AND kind = ?2", params![work, kind.as_str()]).db()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use egregore_contracts::time::UndoTime;
    use egregore_divining_domain::WorkReactionKind;

    use crate::DiviningStore;

    const PERIOD: UndoTime = UndoTime { from_ms: 10_000, length_ms: 8_000 };
    const ITEM: &str = "issue:acme/app#4";

    fn reactions(store: &DiviningStore) -> Vec<(String, WorkReactionKind)> {
        let stored = store.work_reactions().expect("reactions");
        stored.into_iter().map(|reaction| (reaction.revision, reaction.kind)).collect()
    }

    #[test]
    fn a_reaction_is_undone_within_its_undo_time_and_stays_after_it() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let undone = store.react_to_work(ITEM, "a", WorkReactionKind::Dismiss, PERIOD).expect("dismiss");
        let kept = store.react_to_work(ITEM, "a", WorkReactionKind::Pin, PERIOD).expect("pin");

        // Execute
        let in_time = store.undo_work_reaction(undone, 17_999);
        let twice = store.undo_work_reaction(undone, 17_999);
        let late = store.undo_work_reaction(kept, 18_000);

        // Assert
        assert!(in_time.is_ok(), "{in_time:?}");
        for refused in [twice, late] {
            assert!(refused.is_err_and(|err| err.to_string().contains("This can no longer be undone.")));
        }
        assert_eq!(reactions(&store), [("a".to_owned(), WorkReactionKind::Pin)]);
    }

    #[test]
    fn one_undo_takes_back_a_reaction_that_was_given_twice() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        store.react_to_work(ITEM, "a", WorkReactionKind::Pin, PERIOD).expect("pin");
        store.react_to_work(ITEM, "a", WorkReactionKind::Dismiss, PERIOD).expect("dismiss");

        // Execute
        let again = store.react_to_work(ITEM, "a", WorkReactionKind::Pin, PERIOD).expect("pin again");
        store.undo_work_reaction(again, 17_999).expect("undo");

        // Assert
        assert_eq!(reactions(&store), [("a".to_owned(), WorkReactionKind::Dismiss)]);
    }

    #[test]
    fn removing_a_pin_takes_it_off_the_item_alone_and_succeeds_when_there_is_none() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        store.react_to_work(ITEM, "a", WorkReactionKind::Pin, PERIOD).expect("pin");
        store.react_to_work(ITEM, "b", WorkReactionKind::Dismiss, PERIOD).expect("dismiss");
        store.react_to_work("issue:acme/app#5", "c", WorkReactionKind::Pin, PERIOD).expect("pin another");

        // Execute
        let removed = store.remove_work_reaction(ITEM, WorkReactionKind::Pin);
        let again = store.remove_work_reaction(ITEM, WorkReactionKind::Pin);

        // Assert
        assert!(removed.is_ok() && again.is_ok(), "{removed:?} {again:?}");
        let left = [("b".to_owned(), WorkReactionKind::Dismiss), ("c".to_owned(), WorkReactionKind::Pin)];
        assert_eq!(reactions(&store), left);
    }
}

//! Finds the session a harness kept for a working directory, so a restarted agent picks up where it stopped.

use std::path::Path;

use egregore_contracts::error::{Error, Result};
use egregore_harness_core::HarnessKind;
use egregore_harness_core::launch::{LaunchSpec, PromptDelivery, Resume};
use egregore_harness_env::environment::Machine;
use rusqlite::{Connection, OpenFlags, OptionalExtension as _};

/// Returns `launch` changed to reopen the agent's latest session on `machine`, opening with `message`.
///
/// # Errors
///
/// Returns [`Error::Database`] if agy's conversation summaries exist but cannot be read.
pub fn resumed(mut launch: LaunchSpec, message: &str, machine: &Machine) -> Result<LaunchSpec> {
    launch.resume = latest_session(launch.harness, &launch.cwd, machine.gemini_dir())?;
    launch.prompt = PromptDelivery::InitialMessage(message.to_owned());
    Ok(launch)
}

/// Where agy keeps one summary row per conversation, under its config directory.
const AGY_SUMMARIES: &str = "antigravity-cli/conversation_summaries.db";

/// Returns how to reopen the latest session `harness` kept for `cwd`. Claude Code and pi find it themselves from the
/// working directory. agy's `--continue` takes the latest conversation from any directory, so its conversation is
/// looked up by workspace in the summaries agy keeps under `gemini_dir`. Without one, the launch starts a new session.
///
/// # Errors
///
/// Returns [`Error::Database`] if agy's summaries exist but cannot be read.
pub fn latest_session(harness: HarnessKind, cwd: &Path, gemini_dir: &Path) -> Result<Resume> {
    match harness {
        HarnessKind::Claude | HarnessKind::Pi => Ok(Resume::Latest),
        HarnessKind::Antigravity => {
            let summaries = gemini_dir.join(AGY_SUMMARIES);
            if !summaries.exists() {
                return Ok(Resume::New);
            }
            latest_agy_conversation(&summaries, cwd).map(|id| id.map_or(Resume::New, Resume::Conversation))
        }
    }
}

fn latest_agy_conversation(summaries: &Path, cwd: &Path) -> Result<Option<String>> {
    let db = |err: rusqlite::Error| Error::Database(format!("{}: {err}", summaries.display()));
    let conn = Connection::open_with_flags(summaries, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(db)?;
    // `workspace_uris` holds a JSON array of quoted `file://` URIs, so the quotes keep a parent directory from matching.
    let workspace = format!("\"file://{}\"", cwd.display());
    conn.query_row(
        "SELECT conversation_id FROM conversation_summaries WHERE instr(workspace_uris, ?1) > 0
         ORDER BY last_modified_time DESC LIMIT 1",
        [workspace],
        |row| row.get(0),
    )
    .optional()
    .map_err(db)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use egregore_harness_core::HarnessKind;
    use egregore_harness_core::launch::Resume;
    use rusqlite::Connection;

    use super::{AGY_SUMMARIES, latest_session};

    #[test]
    fn agy_reopens_the_latest_conversation_in_the_worktree_and_others_continue_by_directory() {
        // Setup
        let gemini = std::env::temp_dir().join(format!("egregore-agy-sessions-{}", std::process::id()));
        drop(fs::remove_dir_all(&gemini));
        let summaries = gemini.join(AGY_SUMMARIES);
        fs::create_dir_all(summaries.parent().expect("parent")).expect("dir");
        let conn = Connection::open(&summaries).expect("db");
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (conversation_id TEXT, workspace_uris TEXT, last_modified_time DATETIME);
             INSERT INTO conversation_summaries VALUES
                 ('old', '[\"file:///wt/issue-86\"]', '2026-12-18 10:00:00'),
                 ('new', '[\"file:///wt/issue-86\"]', '2026-12-19 10:00:00'),
                 ('child', '[\"file:///wt/issue-86/sub\"]', '2026-12-19 11:00:00'),
                 ('other', '[\"file:///wt/issue-87\"]', '2026-12-19 12:00:00');",
        )
        .expect("rows");
        let worktree = Path::new("/wt/issue-86");

        // Execute
        let agy = latest_session(HarnessKind::Antigravity, worktree, &gemini).expect("agy");
        let fresh = latest_session(HarnessKind::Antigravity, Path::new("/wt/issue-99"), &gemini).expect("fresh");
        let claude = latest_session(HarnessKind::Claude, worktree, &gemini).expect("claude");

        // Assert
        assert_eq!((agy, fresh, claude), (Resume::Conversation("new".to_owned()), Resume::New, Resume::Latest));
        drop(fs::remove_dir_all(&gemini));
    }
}

//! Takes the sessions that agents run, so that the daemon can read when each agent last acted. Every agent's socket
//! grants a `TranscriptDesk`, and the `start` and `secrets` hooks report to it.

use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use capnp::capability::Rc;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::{divining_capnp as dc, factory_capnp::transcript_desk};
use egregore_harness_core::HarnessKind;
use egregore_swarm_core::{InMemorySwarmState, ReportedSession};

use crate::rpc::call_if_live_within;

/// How long a report waits for the daemon. The harness runs the tool call only once the hook ends.
const TAKEN_WITHIN: Duration = Duration::from_secs(1);

/// Longest transcript path in bytes, which is the longest that Linux opens.
const MAX_PATH_BYTES: usize = 4096;

/// Longest session ID in bytes. Claude Code names a directory after it, and Linux allows no longer name.
const MAX_ID_BYTES: usize = 255;

/// The home that an agent sees in its sandbox, and where that folder is on the host.
#[derive(Debug, Clone)]
pub(crate) struct SandboxHome {
    pub(crate) inside: PathBuf,
    pub(crate) on_host: PathBuf,
}

impl SandboxHome {
    /// Returns where the daemon finds `path`, which an agent in the sandbox named, refusing paths outside the agent's
    /// sandbox home and archon folder.
    fn locate(&self, path: &Path) -> Result<PathBuf> {
        if let Ok(rest) = path.strip_prefix(&self.inside)
            && !rest.as_os_str().is_empty()
        {
            return Ok(self.on_host.join(rest));
        }
        if self.on_host.parent().is_some_and(|folder| path.starts_with(folder) && path != folder) {
            return Ok(path.to_path_buf());
        }
        Err(Error::Validation(format!(
            "a transcript path for a sandboxed home must lie inside {} or its archon folder",
            self.inside.display()
        )))
    }
}

/// Returns the `TranscriptDesk` of `agent`, which keeps each session in `state`. `home` is the agent's own home, when it has
/// one.
pub(crate) fn transcript_desk_client(
    state: InMemorySwarmState,
    agent: &str,
    home: Option<SandboxHome>,
) -> transcript_desk::Client {
    capnp_rpc::new_client(TranscriptDeskServer { state, agent: agent.to_owned(), home })
}

struct TranscriptDeskServer {
    state: InMemorySwarmState,
    agent: String,
    home: Option<SandboxHome>,
}

impl TranscriptDeskServer {
    /// Takes a session that `root_session_id` started, or that the agent runs directly when it is empty, as from an
    /// `egregore` that sends none.
    fn take(&self, harness: &str, session_id: &str, root_session_id: &str, transcript: &str) -> Result<()> {
        let root_session_id = if root_session_id.is_empty() { session_id } else { root_session_id };
        let mut session = checked_session(harness, session_id, root_session_id, transcript)?;
        if let Some(home) = &self.home {
            session.transcript = home.locate(&session.transcript)?;
        }
        self.state.report_session(&self.agent, session)
    }
}

impl transcript_desk::Server for TranscriptDeskServer {
    async fn report(
        self: Rc<Self>,
        params: transcript_desk::ReportParams,
        _results: transcript_desk::ReportResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let harness = params.get_harness()?.to_str()?;
        let session_id = params.get_session_id()?.to_str()?;
        let root_session_id = params.get_root_session_id()?.to_str()?;
        Ok(self.take(harness, session_id, root_session_id, params.get_transcript()?.to_str()?)?)
    }
}

/// Returns the reported session, or refuses one whose files the daemon could not find.
fn checked_session(
    harness: &str,
    session_id: &str,
    root_session_id: &str,
    transcript: &str,
) -> Result<ReportedSession> {
    let refused = |why: String| Err(Error::Validation(why));
    let harness = HarnessKind::require_named(harness)?;
    if !names_a_session(session_id) || !names_a_session(root_session_id) {
        return refused(format!(
            "a session ID has 1 to {MAX_ID_BYTES} letters, digits, `-`, or `_`, and does not start with `-`"
        ));
    }
    let path = Path::new(transcript);
    let has_parent_dir = path.components().any(|component| component == Component::ParentDir);
    if transcript.len() > MAX_PATH_BYTES || transcript.contains('\0') || !path.is_absolute() || has_parent_dir {
        return refused(format!(
            "a transcript path is absolute, contains no `..` or NUL byte, and has at most {MAX_PATH_BYTES} bytes"
        ));
    }
    Ok(ReportedSession {
        harness,
        session_id: session_id.to_owned(),
        root_session_id: root_session_id.to_owned(),
        transcript: PathBuf::from(transcript),
    })
}

fn names_a_session(id: &str) -> bool {
    let is_plain = id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    is_plain && !id.is_empty() && !id.starts_with('-') && id.len() <= MAX_ID_BYTES
}

/// Reports `session` to the daemon at `socket`. Without a daemon, it does nothing.
///
/// # Errors
///
/// Returns [`Error::Config`] when the daemon does not take the report within a second, and the daemon's own error when it
/// refuses it.
pub(crate) fn report_session(socket: &Path, session: &ReportedSession) -> Result<()> {
    call_if_live_within(socket, TAKEN_WITHIN, async |service: dc::divining_service::Client| {
        Ok(send(&service, session).await?)
    })?;
    Ok(())
}

async fn send(service: &dc::divining_service::Client, session: &ReportedSession) -> capnp::Result<()> {
    let desk = service.transcript_desk_request().send().promise.await?.get()?.get_desk()?;
    let mut report = desk.report_request();
    let mut params = report.get();
    params.set_harness(session.harness.as_str());
    params.set_session_id(&session.session_id);
    params.set_root_session_id(&session.root_session_id);
    params.set_transcript(session.transcript.to_string_lossy());
    report.send().promise.await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use egregore_swarm_core::InMemorySwarmState;

    use super::{MAX_ID_BYTES, MAX_PATH_BYTES, SandboxHome, TranscriptDeskServer};

    #[test]
    fn a_session_whose_files_the_daemon_could_not_find_is_refused_and_the_longest_names_are_not() {
        // Setup
        let state = InMemorySwarmState::new();
        let desk = TranscriptDeskServer { state: state.clone(), agent: "ldthmrgp".to_owned(), home: None };
        let long_path = |bytes: usize| format!("/{}", "a".repeat(bytes - 1));
        let long_id = |bytes: usize| "a".repeat(bytes);

        // Execute
        let refused = [
            desk.take("cursor", "s1", "", "/t.jsonl"),
            desk.take("claude", "s1", "", "t.jsonl"),
            desk.take("claude", "s1", "", ""),
            desk.take("claude", "s1", "", "/home/ada/../etc/passwd"),
            desk.take("claude", "s1", "", "/home/ada/s1\0.jsonl"),
            desk.take("claude", "s1", "", &long_path(MAX_PATH_BYTES + 1)),
            desk.take("claude", "", "", "/t.jsonl"),
            desk.take("claude", "../s1", "", "/t.jsonl"),
            desk.take("claude", &long_id(MAX_ID_BYTES + 1), "", "/t.jsonl"),
            desk.take("claude", "s1", "../s0", "/t.jsonl"),
        ];
        let kept_after_refusals = state.reported_sessions().expect("sessions").len();
        let taken = desk.take("claude", &long_id(MAX_ID_BYTES), "", &long_path(MAX_PATH_BYTES));

        // Assert
        assert!(refused.iter().all(Result::is_err), "{refused:?}");
        assert_eq!(kept_after_refusals, 0);
        assert!(taken.is_ok(), "{taken:?}");
        assert_eq!(state.reported_sessions().expect("sessions").len(), 1);
    }

    #[test]
    fn the_transcript_of_an_agent_with_a_home_of_its_own_is_read_from_that_home() {
        // Setup
        let state = InMemorySwarmState::new();
        let home = SandboxHome { inside: "/home/ada".into(), on_host: "/state/archons/herald/home".into() };
        let desk = TranscriptDeskServer { state: state.clone(), agent: "herald".to_owned(), home: Some(home) };

        // Execute
        let transcripts = ["/home/ada/.claude/s1.jsonl", "/state/archons/herald/sessions/s1.jsonl"].map(|reported| {
            desk.take("claude", "s1", "", reported).expect("take");
            state.newest_own_session("herald").expect("read").expect("a session").transcript
        });

        // Assert
        let expected = ["/state/archons/herald/home/.claude/s1.jsonl", "/state/archons/herald/sessions/s1.jsonl"];
        assert_eq!(transcripts, expected.map(PathBuf::from));
    }

    #[test]
    fn a_sandboxed_agent_cannot_report_a_transcript_outside_its_own_home_or_archon_folder() {
        // Setup
        let state = InMemorySwarmState::new();
        let home = SandboxHome { inside: "/home/ada".into(), on_host: "/state/archons/herald/home".into() };
        let desk = TranscriptDeskServer { state: state.clone(), agent: "herald".to_owned(), home: Some(home) };

        // Execute
        let refused = [
            desk.take("claude", "s1", "", "/etc/passwd"),
            desk.take("claude", "s1", "", "/state/archons/other/sessions/s1.jsonl"),
            desk.take("claude", "s1", "", "/home/ada/../other/s1.jsonl"),
            desk.take("claude", "s1", "", "/home/ada"),
            desk.take("claude", "s1", "", "/state/archons/herald"),
        ];

        // Assert
        assert!(refused.iter().all(Result::is_err), "{refused:?}");
        assert!(state.reported_sessions().expect("sessions").is_empty());
    }

    #[test]
    fn a_session_id_has_letters_digits_hyphens_and_underscores_and_starts_with_no_hyphen() {
        // Setup
        let desk = TranscriptDeskServer { state: InMemorySwarmState::new(), agent: "ldthmrgp".to_owned(), home: None };
        let is_taken = |id: &str| {
            let as_session = desk.take("claude", id, "s0", "/t.jsonl").is_ok();
            let as_root = desk.take("claude", "s1", id, "/t.jsonl").is_ok();
            [as_session, as_root]
        };

        // Execute
        let plain = ["01a2c8b5-a085-73d7-b045-f9185442a4df", "agent-a5fe955a", "s_1", "_1"].map(is_taken);
        let other = ["-s1", "--s1", "-", " -s1", "s1 ", "s.1", "sé"].map(is_taken);

        // Assert
        assert_eq!(plain, [[true; 2]; 4]);
        assert_eq!(other, [[false; 2]; 7]);
    }
}

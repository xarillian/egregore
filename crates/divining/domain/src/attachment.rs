//! Typed structured attachments and verdicts replacing separate queues.

use std::path::{Component, Path};

use egregore_contracts::error::{Error, Result};
use serde::{Deserialize, Serialize};

use crate::ids::{AttachmentId, MessageId, Seq, ThreadId};
use crate::model::AuthorRole;
use crate::persisted::persisted_enum;

persisted_enum! {
    /// Discriminant tag for structured attachments.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum AttachmentKind: "attachment kind" {
        FileRequest = "file_request",
        SpecDraft = "spec_draft",
        Poll = "poll",
        Note = "note",
    }
}

/// The largest file, in bytes, that a file request may carry before or after its change.
pub const MAX_REQUESTED_FILE_BYTES: usize = 256 * 1024;

/// One file an agent asks to change inside a [`AttachmentPayload::FileRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestedFile {
    /// The path relative to the agent's worktree.
    pub path: String,
    pub reason: String,
    /// The exact change, absent on requests posted before requests carried their content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<FileChange>,
}

/// The whole file an approval replaces and the whole file it writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    /// The file when the agent asked, or `None` when it did not exist.
    pub before: Option<String>,
    pub after: String,
}

impl FileChange {
    /// Returns the change as one hunk: a `@@ line N` heading, then each removed line after `-` and each added line after
    /// `+`, leaving out the lines both versions start and end with. Returns nothing when both versions are the same.
    ///
    /// Lines that differ only in their ending count as different. A carriage return shows as `\r`, and a last line
    /// without a newline is followed by `\ No newline at end of file`, as in `git diff`.
    #[must_use]
    pub fn diff(&self) -> Vec<String> {
        if self.before.is_none() && self.after.is_empty() {
            return vec!["@@ creates an empty file".to_owned()];
        }
        let before: Vec<&str> = self.before.as_deref().unwrap_or_default().split_inclusive('\n').collect();
        let after: Vec<&str> = self.after.split_inclusive('\n').collect();
        let same_head = before.iter().zip(&after).take_while(|(old, new)| old == new).count();
        let (old_rest, new_rest) =
            (before.get(same_head..).unwrap_or_default(), after.get(same_head..).unwrap_or_default());
        let same_tail = old_rest.iter().rev().zip(new_rest.iter().rev()).take_while(|(old, new)| old == new).count();
        let removed = old_rest.get(..old_rest.len().saturating_sub(same_tail)).unwrap_or_default();
        let added = new_rest.get(..new_rest.len().saturating_sub(same_tail)).unwrap_or_default();
        if removed.is_empty() && added.is_empty() {
            return Vec::new();
        }
        let heading = format!("@@ line {}", same_head.saturating_add(1));
        let removed = removed.iter().flat_map(|line| diff_rows('-', line));
        let added = added.iter().flat_map(|line| diff_rows('+', line));
        std::iter::once(heading).chain(removed).chain(added).collect()
    }
}

/// Returns the row for `line` after `sign`, and a second row when the line has no newline.
fn diff_rows(sign: char, line: &str) -> Vec<String> {
    let row = |text: &str| format!("{sign}{}", text.replace('\r', "\\r"));
    match line.strip_suffix('\n') {
        Some(text) => vec![row(text)],
        None => vec![row(line), "\\ No newline at end of file".to_owned()],
    }
}

impl RequestedFile {
    /// Checks that the file names a path inside the worktree, outside `.git`, and that its change fits the size limit.
    fn validate(&self) -> Result<()> {
        if self.path.trim().is_empty() {
            return Err(Error::Validation("file_request file path must not be empty".to_owned()));
        }
        if self.reason.trim().is_empty() {
            return Err(Error::Validation(format!("file_request for `{}` must give a reason", self.path)));
        }
        let inside =
            Path::new(&self.path).components().all(|part| matches!(part, Component::Normal(name) if name != ".git"));
        if !inside {
            return Err(Error::Validation(format!(
                "file_request path `{}` must stay inside the worktree and outside `.git`",
                self.path
            )));
        }
        let Some(change) = &self.change else { return Ok(()) };
        let largest = change.before.as_ref().map_or(0, String::len).max(change.after.len());
        if largest > MAX_REQUESTED_FILE_BYTES {
            return Err(Error::Validation(format!(
                "file_request for `{}` carries {largest} bytes, over the {MAX_REQUESTED_FILE_BYTES}-byte limit",
                self.path
            )));
        }
        Ok(())
    }
}

/// Structured payload stored as JSON inside the `attachments` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AttachmentPayload {
    FileRequest {
        files: Vec<RequestedFile>,
        /// The fingerprint of the worktree the files are in, absent on requests from before it was asked for. It picks
        /// one of the several worktrees an archon has.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fingerprint: Option<String>,
    },
    SpecDraft {
        repo: String,
        issue: String,
        episode: u64,
        #[serde(default)]
        spec_id: String,
        #[serde(default)]
        revision: u32,
        #[serde(default)]
        spec_path: String,
        #[serde(default)]
        commit_sha: String,
    },
    Poll {
        question: String,
        #[serde(default)]
        why_now: String,
        options: Vec<String>,
        #[serde(default)]
        recommendation: String,
    },
    Note {
        text: String,
        #[serde(default)]
        context: String,
    },
}

impl AttachmentPayload {
    /// Returns the [`AttachmentKind`] matching this payload variant.
    #[must_use]
    pub const fn kind(&self) -> AttachmentKind {
        match self {
            Self::FileRequest { .. } => AttachmentKind::FileRequest,
            Self::SpecDraft { .. } => AttachmentKind::SpecDraft,
            Self::Poll { .. } => AttachmentKind::Poll,
            Self::Note { .. } => AttachmentKind::Note,
        }
    }

    /// Validates payload invariants.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] when required fields are empty or a poll has fewer than two options.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::FileRequest { files, .. } => {
                if files.is_empty() {
                    return Err(Error::Validation("file_request must name at least one file".to_owned()));
                }
                for file in files {
                    file.validate()?;
                }
            }
            Self::SpecDraft { spec_id, spec_path, .. } => {
                if spec_id.trim().is_empty() && spec_path.trim().is_empty() {
                    return Err(Error::Validation("spec_draft must name a spec_id or spec_path".to_owned()));
                }
            }
            Self::Poll { question, options, .. } => {
                if question.trim().is_empty() {
                    return Err(Error::Validation("poll question must not be empty".to_owned()));
                }
                if options.len() < 2 {
                    return Err(Error::Validation("poll must offer at least two options".to_owned()));
                }
                if options.iter().any(|opt| opt.trim().is_empty()) {
                    return Err(Error::Validation("poll options must not be empty".to_owned()));
                }
            }
            Self::Note { text, .. } => {
                if text.trim().is_empty() {
                    return Err(Error::Validation("note text must not be empty".to_owned()));
                }
            }
        }
        Ok(())
    }

    /// Encodes this payload as JSON.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if serialization fails.
    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string(self).map_err(|err| Error::Validation(format!("failed to encode attachment: {err}")))
    }

    /// Decodes an attachment payload from JSON, checking its kind matches `expected_kind`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if JSON decoding fails or the payload kind mismatches.
    pub fn from_json(expected_kind: AttachmentKind, raw: &str) -> Result<Self> {
        let payload: Self = serde_json::from_str(raw)
            .map_err(|err| Error::Validation(format!("invalid {} payload JSON: {err}", expected_kind.as_str())))?;
        if payload.kind() != expected_kind {
            return Err(Error::Validation(format!(
                "attachment kind mismatch: column says `{}`, payload says `{}`",
                expected_kind.as_str(),
                payload.kind().as_str()
            )));
        }
        Ok(payload)
    }
}

persisted_enum! {
    /// Typed resolution verdict on an attachment.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum VerdictKind: "verdict kind" {
        Approve = "approve",
        Refuse = "refuse",
        Revise = "revise",
        Choice = "choice",
        Ack = "ack",
    }
}

/// Checks that `verdict` and optional `choice` are valid for an attachment of `kind`.
///
/// # Errors
///
/// Returns [`Error::Validation`] when the verdict does not apply to `kind` or a `choice` verdict
/// omits the chosen option.
pub fn validate_verdict_for_kind(kind: AttachmentKind, verdict: VerdictKind, choice: Option<&str>) -> Result<()> {
    match (kind, verdict) {
        (AttachmentKind::FileRequest, VerdictKind::Approve | VerdictKind::Refuse)
        | (AttachmentKind::SpecDraft, VerdictKind::Approve | VerdictKind::Refuse | VerdictKind::Revise)
        | (AttachmentKind::Poll, VerdictKind::Ack)
        | (AttachmentKind::Note, VerdictKind::Ack) => Ok(()),
        (AttachmentKind::Poll, VerdictKind::Choice) => {
            if choice.map(str::trim).is_none_or(str::is_empty) {
                return Err(Error::Validation("poll choice verdict must specify a non-empty choice".to_owned()));
            }
            Ok(())
        }
        (AttachmentKind::FileRequest, _) => {
            Err(Error::Validation("file_request accepts only `approve` or `refuse` verdicts".to_owned()))
        }
        (AttachmentKind::SpecDraft, _) => {
            Err(Error::Validation("spec_draft accepts only `approve`, `refuse`, or `revise` verdicts".to_owned()))
        }
        (AttachmentKind::Poll, _) => Err(Error::Validation("poll accepts only `choice` or `ack` verdicts".to_owned())),
        (AttachmentKind::Note, _) => Err(Error::Validation("note accepts only `ack` verdicts".to_owned())),
    }
}

/// Checks that someone in `role` may resolve an attachment of `kind`. Only the operator resolves a file request, since an
/// approval writes past the guardrails, and a spec draft, since it is on the board to get the operator's own approval.
///
/// # Errors
///
/// Returns [`Error::Validation`] when anyone else resolves a file request or a spec draft.
pub fn validate_resolver_for_kind(kind: AttachmentKind, role: AuthorRole) -> Result<()> {
    let for_the_operator = matches!(kind, AttachmentKind::FileRequest | AttachmentKind::SpecDraft);
    if for_the_operator && role != AuthorRole::Operator {
        return Err(Error::Validation(format!("only the operator resolves a {}", kind.as_str())));
    }
    Ok(())
}

/// Resolved verdict stored in `attachment_verdicts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentVerdict {
    pub attachment_id: AttachmentId,
    pub seq: Seq,
    pub actor_id: String,
    pub actor_role: AuthorRole,
    pub verdict: VerdictKind,
    pub choice: Option<String>,
    pub note: String,
    pub message_id: Option<MessageId>,
    pub resolved_at: u64,
}

/// Stored attachment record with its optional resolved verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    pub id: AttachmentId,
    pub thread_id: ThreadId,
    pub message_id: Option<MessageId>,
    pub kind: AttachmentKind,
    pub payload_json: String,
    pub verdict: Option<AttachmentVerdict>,
}

impl Attachment {
    /// Decodes `self.payload_json` as a typed [`AttachmentPayload`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if decoding fails or the kind disagrees with `self.kind`.
    pub fn decode_payload(&self) -> Result<AttachmentPayload> {
        AttachmentPayload::from_json(self.kind, &self.payload_json)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AttachmentKind, AttachmentPayload, FileChange, RequestedFile, VerdictKind, validate_resolver_for_kind,
        validate_verdict_for_kind,
    };
    use crate::model::AuthorRole;

    #[test]
    fn payload_validation_and_json_round_trip() {
        // Setup
        let poll = AttachmentPayload::Poll {
            question: "Which transport?".to_owned(),
            why_now: "Blocking Step 3".to_owned(),
            options: vec!["UDS".to_owned(), "TCP".to_owned()],
            recommendation: "UDS".to_owned(),
        };
        let file_req = AttachmentPayload::FileRequest {
            files: vec![RequestedFile { path: "Cargo.toml".to_owned(), reason: "add crate".to_owned(), change: None }],
            fingerprint: None,
        };
        let bad_poll = AttachmentPayload::Poll {
            question: "Only one?".to_owned(),
            why_now: String::new(),
            options: vec!["A".to_owned()],
            recommendation: "A".to_owned(),
        };

        // Execute
        let encoded_poll = poll.to_json().expect("encode poll");
        let decoded_poll = AttachmentPayload::from_json(AttachmentKind::Poll, &encoded_poll).expect("decode poll");

        // Assert
        poll.validate().expect("valid poll");
        file_req.validate().expect("valid file_request");
        assert!(bad_poll.validate().is_err());
        assert_eq!(decoded_poll, poll);
        assert!(AttachmentPayload::from_json(AttachmentKind::Note, &encoded_poll).is_err());
    }

    #[test]
    fn verdict_validation_enforces_attachment_kind_contracts() {
        // Setup / Execute / Assert
        assert!(validate_verdict_for_kind(AttachmentKind::FileRequest, VerdictKind::Approve, None).is_ok());
        assert!(validate_verdict_for_kind(AttachmentKind::FileRequest, VerdictKind::Refuse, None).is_ok());
        assert!(validate_verdict_for_kind(AttachmentKind::FileRequest, VerdictKind::Revise, None).is_err());

        assert!(validate_verdict_for_kind(AttachmentKind::SpecDraft, VerdictKind::Approve, None).is_ok());
        assert!(validate_verdict_for_kind(AttachmentKind::SpecDraft, VerdictKind::Revise, None).is_ok());
        assert!(validate_verdict_for_kind(AttachmentKind::SpecDraft, VerdictKind::Refuse, None).is_ok());
        assert!(validate_verdict_for_kind(AttachmentKind::SpecDraft, VerdictKind::Ack, None).is_err());

        assert!(validate_verdict_for_kind(AttachmentKind::Poll, VerdictKind::Choice, Some("UDS")).is_ok());
        assert!(validate_verdict_for_kind(AttachmentKind::Poll, VerdictKind::Choice, Some("  ")).is_err());
        assert!(validate_verdict_for_kind(AttachmentKind::Poll, VerdictKind::Ack, None).is_ok());
        assert!(validate_verdict_for_kind(AttachmentKind::Poll, VerdictKind::Approve, None).is_err());

        assert!(validate_verdict_for_kind(AttachmentKind::Note, VerdictKind::Ack, None).is_ok());
        assert!(validate_verdict_for_kind(AttachmentKind::Note, VerdictKind::Refuse, None).is_err());
    }

    fn request(path: &str, after: String) -> AttachmentPayload {
        let change = Some(FileChange { before: None, after });
        AttachmentPayload::FileRequest {
            files: vec![RequestedFile { path: path.to_owned(), reason: "lint".to_owned(), change }],
            fingerprint: None,
        }
    }

    #[test]
    fn a_file_request_stays_inside_the_worktree_and_under_the_size_limit() {
        // Setup
        let requests = [
            request(".agents/lints/new.toml", "x".to_owned()),
            request("../outside", String::new()),
            request(".git/config", String::new()),
            request("/etc/passwd", String::new()),
            request("big.txt", "x".repeat(super::MAX_REQUESTED_FILE_BYTES + 1)),
        ];

        // Execute
        let accepted: Vec<bool> = requests.iter().map(|payload| payload.validate().is_ok()).collect();

        // Assert
        assert_eq!(accepted, [true, false, false, false, false]);
    }

    #[test]
    fn a_change_shows_only_the_lines_between_what_both_versions_share() {
        // Setup
        let change = FileChange {
            before: Some("[lints]\nunwrap = \"deny\"\npanic = \"deny\"\n".to_owned()),
            after: "[lints]\nunwrap = \"warn\"\npanic = \"deny\"\n".to_owned(),
        };
        let unchanged = FileChange { before: Some("same\n".to_owned()), after: "same\n".to_owned() };

        // Execute
        let (diff, none) = (change.diff(), unchanged.diff());

        // Assert
        assert_eq!(diff, ["@@ line 2", "-unwrap = \"deny\"", "+unwrap = \"warn\""]);
        assert!(none.is_empty());
    }

    #[test]
    fn a_change_to_line_endings_or_an_empty_new_file_is_shown() {
        // Setup
        let change = |before: Option<&str>, after: &str| FileChange {
            before: before.map(str::to_owned),
            after: after.to_owned(),
        };

        // Execute
        let dropped_newline = change(Some("a\nb\n"), "a\nb").diff();
        let carriage_return = change(Some("a\n"), "a\r\n").diff();
        let empty_file = change(None, "").diff();

        // Assert
        assert_eq!(dropped_newline, ["@@ line 2", "-b", "+b", "\\ No newline at end of file"]);
        assert_eq!(carriage_return, ["@@ line 1", "-a", "+a\\r"]);
        assert_eq!(empty_file, ["@@ creates an empty file"]);
    }

    #[test]
    fn only_the_operator_resolves_a_file_request_or_a_spec_draft() {
        // Setup
        let roles = [AuthorRole::Operator, AuthorRole::Aeon, AuthorRole::Servitor];

        // Execute
        let allowed = [AttachmentKind::FileRequest, AttachmentKind::SpecDraft, AttachmentKind::Poll]
            .map(|kind| roles.map(|role| validate_resolver_for_kind(kind, role).is_ok()));

        // Assert
        assert_eq!(allowed, [[true, false, false], [true, false, false], [true, true, true]]);
    }
}

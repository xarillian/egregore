//! Typed structured attachments and verdicts replacing separate queues.

use egregore_contracts::error::{Error, Result};
use serde::{Deserialize, Serialize};

use crate::ids::{AttachmentId, MessageId, Seq, ThreadId};
use crate::model::AuthorRole;

/// Discriminant tag for structured attachments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    FileRequest,
    SpecDraft,
    Poll,
    Note,
}

impl AttachmentKind {
    /// Returns the persisted lowercase tag for this attachment kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FileRequest => "file_request",
            Self::SpecDraft => "spec_draft",
            Self::Poll => "poll",
            Self::Note => "note",
        }
    }

    /// Parses a persisted attachment kind tag.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` does not match a known attachment kind.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "file_request" => Ok(Self::FileRequest),
            "spec_draft" => Ok(Self::SpecDraft),
            "poll" => Ok(Self::Poll),
            "note" => Ok(Self::Note),
            other => Err(Error::Validation(format!("unknown attachment kind `{other}`"))),
        }
    }
}

/// One file path and justification inside a [`AttachmentPayload::FileRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestedFile {
    pub path: String,
    pub reason: String,
}

/// Structured payload stored as JSON inside the `attachments` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AttachmentPayload {
    FileRequest {
        files: Vec<RequestedFile>,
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
            Self::FileRequest { files } => {
                if files.is_empty() {
                    return Err(Error::Validation("file_request must name at least one file".to_owned()));
                }
                for file in files {
                    if file.path.trim().is_empty() {
                        return Err(Error::Validation("file_request file path must not be empty".to_owned()));
                    }
                    if file.reason.trim().is_empty() {
                        return Err(Error::Validation(format!("file_request for `{}` must give a reason", file.path)));
                    }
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

/// Typed resolution verdict on an attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictKind {
    Approve,
    Refuse,
    Revise,
    Choice,
    Ack,
}

impl VerdictKind {
    /// Returns the persisted lowercase name for this verdict kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Refuse => "refuse",
            Self::Revise => "revise",
            Self::Choice => "choice",
            Self::Ack => "ack",
        }
    }

    /// Parses a persisted verdict kind.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` does not match a known verdict kind.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "approve" => Ok(Self::Approve),
            "refuse" => Ok(Self::Refuse),
            "revise" => Ok(Self::Revise),
            "choice" => Ok(Self::Choice),
            "ack" => Ok(Self::Ack),
            other => Err(Error::Validation(format!("unknown verdict kind `{other}`"))),
        }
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
        | (AttachmentKind::SpecDraft, VerdictKind::Approve | VerdictKind::Revise)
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
            Err(Error::Validation("spec_draft accepts only `approve` or `revise` verdicts".to_owned()))
        }
        (AttachmentKind::Poll, _) => Err(Error::Validation("poll accepts only `choice` or `ack` verdicts".to_owned())),
        (AttachmentKind::Note, _) => Err(Error::Validation("note accepts only `ack` verdicts".to_owned())),
    }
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
    use super::{AttachmentKind, AttachmentPayload, RequestedFile, VerdictKind, validate_verdict_for_kind};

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
            files: vec![RequestedFile { path: "Cargo.toml".to_owned(), reason: "add crate".to_owned() }],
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
        assert!(validate_verdict_for_kind(AttachmentKind::SpecDraft, VerdictKind::Refuse, None).is_err());

        assert!(validate_verdict_for_kind(AttachmentKind::Poll, VerdictKind::Choice, Some("UDS")).is_ok());
        assert!(validate_verdict_for_kind(AttachmentKind::Poll, VerdictKind::Choice, Some("  ")).is_err());
        assert!(validate_verdict_for_kind(AttachmentKind::Poll, VerdictKind::Ack, None).is_ok());
        assert!(validate_verdict_for_kind(AttachmentKind::Poll, VerdictKind::Approve, None).is_err());

        assert!(validate_verdict_for_kind(AttachmentKind::Note, VerdictKind::Ack, None).is_ok());
        assert!(validate_verdict_for_kind(AttachmentKind::Note, VerdictKind::Refuse, None).is_err());
    }
}

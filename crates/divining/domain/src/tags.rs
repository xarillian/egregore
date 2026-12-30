//! Thread tags: short labels a thread's author chooses, and the ones the board sets itself.

use egregore_contracts::error::{Error, Result};

use crate::attachment::AttachmentPayload;
use crate::model::NewAttachment;

/// The tag the board sets on a thread that waits on the operator's approval, so the operator can list those threads.
pub const APPROVAL_TAG: &str = "approval";
/// The most tags an author gives one thread.
pub const MAX_AUTHOR_TAGS: usize = 8;
const MAX_TAG_CHARS: usize = 32;

/// Checks the tags an author gives a thread: at most [`MAX_AUTHOR_TAGS`], each lowercase letters, digits, and `-`,
/// starting with a letter or digit, and none that the board sets itself.
///
/// # Errors
///
/// Returns [`Error::Validation`] naming the first tag that breaks a rule.
pub fn validate_author_tags(tags: &[String]) -> Result<()> {
    if tags.len() > MAX_AUTHOR_TAGS {
        return Err(Error::Validation(format!("a thread takes at most {MAX_AUTHOR_TAGS} tags, not {}", tags.len())));
    }
    for tag in tags {
        let well_formed = tag.len() <= MAX_TAG_CHARS
            && tag.chars().next().is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
            && tag.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !well_formed {
            return Err(Error::Validation(format!(
                "tag `{tag}` must be up to {MAX_TAG_CHARS} lowercase letters, digits, and `-`"
            )));
        }
        if tag == APPROVAL_TAG {
            return Err(Error::Validation(format!("the board sets `{APPROVAL_TAG}` itself")));
        }
    }
    Ok(())
}

/// Returns the tags the board sets on a thread posted with `attachments`.
#[must_use]
pub fn board_tags(attachments: &[NewAttachment]) -> Vec<String> {
    let waits_on_operator =
        attachments.iter().any(|attachment| matches!(attachment.payload, AttachmentPayload::FileRequest { .. }));
    if waits_on_operator { vec![APPROVAL_TAG.to_owned()] } else { Vec::new() }
}

#[cfg(test)]
mod tests {
    use super::{APPROVAL_TAG, board_tags, validate_author_tags};
    use crate::attachment::{AttachmentPayload, RequestedFile};
    use crate::model::NewAttachment;

    #[test]
    fn an_author_tags_a_thread_with_short_lowercase_words_but_not_approval() {
        // Setup
        let tag_sets = [vec!["ci", "flaky-test", "421"], vec!["CI"], vec!["-x"], vec![APPROVAL_TAG], vec!["a"; 9]];

        // Execute
        let accepted: Vec<bool> = tag_sets
            .iter()
            .map(|tags| validate_author_tags(&tags.iter().map(|tag| (*tag).to_owned()).collect::<Vec<_>>()).is_ok())
            .collect();

        // Assert
        assert_eq!(accepted, [true, false, false, false, false]);
    }

    #[test]
    fn a_file_request_is_tagged_as_waiting_on_approval() {
        // Setup
        let file = RequestedFile { path: "Cargo.toml".to_owned(), reason: "bump".to_owned(), change: None };
        let request = NewAttachment {
            id: None,
            payload: AttachmentPayload::FileRequest { files: vec![file], fingerprint: None },
        };
        let note = NewAttachment {
            id: None,
            payload: AttachmentPayload::Note { text: "fyi".to_owned(), context: String::new() },
        };

        // Execute
        let (tagged, untagged) = (board_tags(&[note.clone(), request]), board_tags(&[note]));

        // Assert
        assert_eq!((tagged, untagged), (vec![APPROVAL_TAG.to_owned()], Vec::new()));
    }
}

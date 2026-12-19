//! Parsing inbound bridge replies into typed attachment verdicts or plain thread replies.

use egregore_contracts::ids::ThreadId;
use egregore_divining_domain::{AttachmentPayload, VerdictKind};

/// Result of parsing a bridge reply against an attachment payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedBridgeReply {
    Verdict { verdict: VerdictKind, choice: Option<String>, note: String },
    Reply { body: String },
}

/// Active external bridge message linked to a `divining` thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedLink {
    pub thread_id: ThreadId,
    pub external_message_id: String,
}

/// Parses `text` as a typed verdict when it matches `payload`'s contract, falling back to a plain reply.
#[must_use]
pub fn parse_reply_for_attachment(payload: &AttachmentPayload, text: &str) -> ParsedBridgeReply {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return ParsedBridgeReply::Reply { body: String::new() };
    }
    let (word, rest) = trimmed.split_once(char::is_whitespace).unwrap_or((trimmed, ""));
    let normalized = word.trim_end_matches(['.', ',', ':', '!']).to_lowercase();
    let note = rest.trim().to_owned();

    match payload {
        AttachmentPayload::FileRequest { .. } => match normalized.as_str() {
            "approve" | "approved" => ParsedBridgeReply::Verdict { verdict: VerdictKind::Approve, choice: None, note },
            "refuse" | "refused" => ParsedBridgeReply::Verdict { verdict: VerdictKind::Refuse, choice: None, note },
            _ => ParsedBridgeReply::Reply { body: trimmed.to_owned() },
        },
        AttachmentPayload::SpecDraft { .. } => match normalized.as_str() {
            "approve" | "approved" => ParsedBridgeReply::Verdict { verdict: VerdictKind::Approve, choice: None, note },
            "revise" | "revised" => ParsedBridgeReply::Verdict { verdict: VerdictKind::Revise, choice: None, note },
            _ => ParsedBridgeReply::Reply { body: trimmed.to_owned() },
        },
        AttachmentPayload::Poll { options, .. } => {
            if let Ok(index) = normalized.parse::<usize>()
                && index >= 1
                && let Some(option) = options.get(index.saturating_sub(1))
            {
                return ParsedBridgeReply::Verdict { verdict: VerdictKind::Choice, choice: Some(option.clone()), note };
            }
            if let Some(option) = options.iter().find(|opt| opt.eq_ignore_ascii_case(trimmed)) {
                return ParsedBridgeReply::Verdict {
                    verdict: VerdictKind::Choice,
                    choice: Some(option.clone()),
                    note: String::new(),
                };
            }
            if let Some(option) = options.iter().find(|opt| opt.eq_ignore_ascii_case(normalized.as_str())) {
                return ParsedBridgeReply::Verdict { verdict: VerdictKind::Choice, choice: Some(option.clone()), note };
            }
            ParsedBridgeReply::Reply { body: trimmed.to_owned() }
        }
        AttachmentPayload::Note { .. } => ParsedBridgeReply::Reply { body: trimmed.to_owned() },
    }
}

/// Matches an inbound bridge message to a tracked thread via reply reference, `#<id>`/`<id>:` prefix,
/// or the sole active thread link in the channel.
#[must_use]
pub fn match_inbound_message(
    reply_to_message_id: Option<&str>,
    content: &str,
    links: &[TrackedLink],
) -> Option<(ThreadId, String)> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(ref_id) = reply_to_message_id
        && let Some(link) = links.iter().find(|l| l.external_message_id == ref_id)
    {
        return Some((link.thread_id.clone(), trimmed.to_owned()));
    }
    if let Some((prefix_id, rest)) = parse_thread_prefix(trimmed)
        && let Some(link) = links.iter().find(|l| l.thread_id.as_str() == prefix_id)
        && !rest.is_empty()
    {
        return Some((link.thread_id.clone(), rest));
    }
    if let [single] = links {
        return Some((single.thread_id.clone(), trimmed.to_owned()));
    }
    None
}

fn parse_thread_prefix(trimmed: &str) -> Option<(&str, String)> {
    if let Some(after_hash) = trimmed.strip_prefix('#') {
        let (id, rest) = after_hash.split_once(char::is_whitespace)?;
        let id = id.trim_end_matches(':');
        if !id.is_empty() {
            return Some((id, rest.trim().to_owned()));
        }
    }
    let (id, rest) = trimmed.split_once(':')?;
    let id = id.trim();
    if !id.is_empty() && !id.chars().any(char::is_whitespace) {
        return Some((id, rest.trim().to_owned()));
    }
    None
}

#[cfg(test)]
mod tests {
    use egregore_contracts::ids::ThreadId;
    use egregore_divining_domain::{AttachmentPayload, RequestedFile, VerdictKind};

    use super::{ParsedBridgeReply, TrackedLink, match_inbound_message, parse_reply_for_attachment};

    #[test]
    fn parses_verdicts_for_file_requests_spec_drafts_polls_and_notes() {
        // Setup
        let file_req = AttachmentPayload::FileRequest {
            files: vec![RequestedFile { path: "Cargo.toml".to_owned(), reason: "dep".to_owned(), change: None }],
        };
        let spec_draft = AttachmentPayload::SpecDraft {
            repo: "acme/app".to_owned(),
            issue: "42".to_owned(),
            episode: 1,
            spec_id: "spec-1".to_owned(),
            revision: 1,
            spec_path: String::new(),
            commit_sha: "abc".to_owned(),
        };
        let poll = AttachmentPayload::Poll {
            question: "Which?".to_owned(),
            why_now: "now".to_owned(),
            options: vec!["Alpha".to_owned(), "Beta".to_owned()],
            recommendation: "Alpha".to_owned(),
        };
        let note = AttachmentPayload::Note { text: "FYI".to_owned(), context: String::new() };

        // Execute / Assert
        assert_eq!(
            parse_reply_for_attachment(&file_req, "Approve. only Cargo.toml"),
            ParsedBridgeReply::Verdict {
                verdict: VerdictKind::Approve,
                choice: None,
                note: "only Cargo.toml".to_owned(),
            }
        );
        assert_eq!(
            parse_reply_for_attachment(&file_req, "refused"),
            ParsedBridgeReply::Verdict { verdict: VerdictKind::Refuse, choice: None, note: String::new() }
        );
        assert_eq!(
            parse_reply_for_attachment(&spec_draft, "revise: tighten scope"),
            ParsedBridgeReply::Verdict { verdict: VerdictKind::Revise, choice: None, note: "tighten scope".to_owned() }
        );
        assert_eq!(
            parse_reply_for_attachment(&poll, "2 sounds safer"),
            ParsedBridgeReply::Verdict {
                verdict: VerdictKind::Choice,
                choice: Some("Beta".to_owned()),
                note: "sounds safer".to_owned(),
            }
        );
        assert_eq!(
            parse_reply_for_attachment(&poll, "Alpha"),
            ParsedBridgeReply::Verdict {
                verdict: VerdictKind::Choice,
                choice: Some("Alpha".to_owned()),
                note: String::new(),
            }
        );
        assert_eq!(
            parse_reply_for_attachment(&note, "approve"),
            ParsedBridgeReply::Reply { body: "approve".to_owned() }
        );
    }

    #[test]
    fn matches_inbound_messages_by_reference_prefix_or_single_link() {
        // Setup
        let t1 = ThreadId::parse("thr-1").expect("t1");
        let t2 = ThreadId::parse("thr-2").expect("t2");
        let links = vec![
            TrackedLink { thread_id: t1.clone(), external_message_id: "m-1".to_owned() },
            TrackedLink { thread_id: t2.clone(), external_message_id: "m-2".to_owned() },
        ];

        // Execute / Assert
        assert_eq!(match_inbound_message(Some("m-2"), "approve", &links), Some((t2.clone(), "approve".to_owned())));
        assert_eq!(match_inbound_message(None, "#thr-1 refuse", &links), Some((t1.clone(), "refuse".to_owned())));
        assert_eq!(match_inbound_message(None, "thr-2: revise please", &links), Some((t2, "revise please".to_owned())));
        assert_eq!(match_inbound_message(None, "ambiguous", &links), None);
        assert_eq!(match_inbound_message(None, "ok", &links[..1]), Some((t1, "ok".to_owned())));
    }
}

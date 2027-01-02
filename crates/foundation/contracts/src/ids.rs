//! Core cross-subsystem identifiers and stream cursor types.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Prefix naming a numbered issue in its branch and worktree slug, as in `issue-12`.
pub const ISSUE_SLUG_PREFIX: &str = "issue-";

/// Prefix of the branch the daemon opens for an issue whose tracker suggests none, as in `egregore/issue-12`.
pub const ISSUE_BRANCH_PREFIX: &str = "egregore/";

/// Validated `owner/repo` identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RepoId {
    pub owner: String,
    pub name: String,
}

impl RepoId {
    /// Parses a repository slug of the form `owner/repo` (or `group/subgroup/repo` on GitLab).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if any path segment is empty or contains whitespace.
    pub fn parse(slug: &str) -> Result<Self> {
        let Some((owner, name)) = slug.rsplit_once('/') else {
            return Err(Error::Validation(format!("repository must be `owner/repo`, got `{slug}`")));
        };
        if owner.is_empty()
            || name.is_empty()
            || name.chars().any(char::is_whitespace)
            || owner.split('/').any(|seg| seg.is_empty() || seg.chars().any(char::is_whitespace))
        {
            return Err(Error::Validation(format!("invalid repository slug `{slug}`")));
        }
        Ok(Self { owner: owner.to_owned(), name: name.to_owned() })
    }

    /// Returns the slug as one folder name, such as `owner__repo`.
    #[must_use]
    pub fn folder_name(&self) -> String {
        self.to_string().replace('/', "__")
    }

    /// Returns the name of the repository's board, such as `owner-repo`.
    #[must_use]
    pub fn board_slug(&self) -> String {
        self.to_string().replace('/', "-")
    }

    /// Parses the repository slug out of a git remote URL such as `https://host/owner/repo.git` or
    /// `git@host:group/repo.git`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the URL has no repository path or the path is not a valid slug.
    pub fn from_remote_url(url: &str) -> Result<Self> {
        let trimmed = url.trim().trim_end_matches('/');
        let without_suffix = trimmed.strip_suffix(".git").unwrap_or(trimmed);
        let path = match without_suffix.split_once("://") {
            Some((_scheme, rest)) => rest.split_once('/').map(|(_host, path)| path),
            None => without_suffix.split_once(':').map(|(_host, path)| path),
        };
        path.ok_or_else(|| Error::Validation(format!("remote `{url}` names no repository path"))).and_then(Self::parse)
    }
}

impl fmt::Display for RepoId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

fn validate_opaque_id(raw: &str, kind: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::Validation(format!("{kind} must not be empty")));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(Error::Validation(format!("{kind} must not contain whitespace, got `{raw}`")));
    }
    Ok(trimmed.to_owned())
}

macro_rules! opaque_id {
    ($(#[$doc:meta])* $name:ident, $label:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// Parses a non-empty opaque identifier without internal whitespace.
            ///
            /// # Errors
            ///
            /// Returns [`Error::Validation`] if `raw` is empty or contains whitespace.
            pub fn parse(raw: &str) -> Result<Self> {
                validate_opaque_id(raw, $label).map(Self)
            }

            /// Returns the underlying identifier string.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl TryFrom<String> for $name {
            type Error = Error;

            fn try_from(raw: String) -> Result<Self> {
                Self::parse(&raw)
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> Self {
                id.0
            }
        }
    };
}

opaque_id!(
    /// Identifier for a `divining` board.
    BoardId,
    "board ID"
);
opaque_id!(
    /// Identifier for a `divining` thread.
    ThreadId,
    "thread ID"
);
opaque_id!(
    /// Identifier for a message within a `divining` thread.
    MessageId,
    "message ID"
);

/// Monotonic event sequence number for cursor-based replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Seq(u64);

impl Seq {
    /// Creates a sequence number from its raw `u64` value.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Returns the raw `u64` sequence value.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

impl fmt::Display for Seq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Exclusive cursor marking the last acknowledged [`Seq`] for stream replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Cursor(u64);

impl Cursor {
    /// Cursor positioned before any event.
    pub const START: Self = Self(0);

    /// Creates a cursor positioned after `after_seq`.
    #[must_use]
    pub const fn new(after_seq: u64) -> Self {
        Self(after_seq)
    }

    /// Creates a cursor positioned immediately after `seq`.
    #[must_use]
    pub const fn after(seq: Seq) -> Self {
        Self(seq.value())
    }

    /// Returns the sequence number this cursor starts after.
    #[must_use]
    pub const fn after_seq(self) -> u64 {
        self.0
    }
}

impl fmt::Display for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::{BoardId, Cursor, MessageId, RepoId, Seq, ThreadId};

    #[test]
    fn a_nested_slug_gives_one_folder_name_and_one_board_name() {
        // Setup
        let nested = RepoId::parse("acme/platform/payments").expect("slug");

        // Execute
        let (folder, board) = (nested.folder_name(), nested.board_slug());

        // Assert
        assert_eq!(folder, "acme__platform__payments");
        assert_eq!(board, "acme-platform-payments");
    }

    #[test]
    fn repo_id_parses_valid_slug_and_rejects_malformed_ones() {
        // Setup
        let valid_simple = "xarillian/egregore";
        let valid_nested = "acme/platform/payments";
        let invalid = ["xarillian", "/egregore", "xarillian/", "acme//payments", "a/b c"];

        // Execute
        let parsed = RepoId::parse(valid_simple).expect("valid slug");
        let nested = RepoId::parse(valid_nested).expect("nested gitlab subgroup");

        // Assert
        assert_eq!(parsed.owner, "xarillian");
        assert_eq!(parsed.name, "egregore");
        assert_eq!(parsed.to_string(), "xarillian/egregore");
        assert_eq!(nested.owner, "acme/platform");
        assert_eq!(nested.name, "payments");
        assert_eq!(nested.to_string(), "acme/platform/payments");
        for slug in invalid {
            assert!(RepoId::parse(slug).is_err(), "expected error for `{slug}`");
        }
    }

    #[test]
    fn repo_id_reads_the_slug_from_https_ssh_and_scp_remotes() {
        // Setup
        let valid = [
            ("https://github.com/acme/widgets.git", "acme/widgets"),
            ("https://gitlab.example.com/platform/billing-service/", "platform/billing-service"),
            ("ssh://git@gitlab.example.com:2222/group/sub/repo.git", "group/sub/repo"),
            ("git@github.com:acme/widgets.git", "acme/widgets"),
        ];
        let invalid = ["/srv/git/widgets", "https://github.com/widgets"];

        // Execute / Assert
        for (url, expected) in valid {
            let repo = RepoId::from_remote_url(url).expect("remote slug");
            assert_eq!(repo.to_string(), expected);
        }
        for url in invalid {
            assert!(RepoId::from_remote_url(url).is_err(), "expected error for `{url}`");
        }
    }

    #[test]
    fn opaque_ids_trim_valid_values_and_reject_empty_or_whitespace() {
        // Setup / Execute
        let board = BoardId::parse(" project-main ").expect("board id");
        let thread = ThreadId::parse("thr_1").expect("thread id");
        let message = MessageId::parse("msg_2").expect("message id");

        // Assert
        assert_eq!(board.as_str(), "project-main");
        assert_eq!(board.to_string(), "project-main");
        assert_eq!(thread.as_str(), "thr_1");
        assert_eq!(message.as_str(), "msg_2");

        assert!(BoardId::parse("").is_err());
        assert!(BoardId::parse("   ").is_err());
        assert!(ThreadId::parse("a b").is_err());
        assert!(MessageId::parse("msg\t1").is_err());
    }

    #[test]
    fn seq_and_cursor_preserve_and_format_values() {
        // Setup
        let seq = Seq::new(42);

        // Execute
        let cursor = Cursor::after(seq);

        // Assert
        assert_eq!(Cursor::START.after_seq(), 0);
        assert_eq!(seq.value(), 42);
        assert_eq!(seq.to_string(), "42");
        assert_eq!(cursor.after_seq(), 42);
        assert_eq!(cursor, Cursor::new(42));
        assert_eq!(cursor.to_string(), "42");
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::{RepoId, ThreadId};

    /// A slug with one owner segment, or several as GitLab subgroups have.
    fn slug() -> impl Strategy<Value = String> {
        prop::collection::vec("[A-Za-z0-9][A-Za-z0-9_-]{0,8}", 2..5).prop_map(|segments| segments.join("/"))
    }

    proptest! {
        #[test]
        fn every_remote_url_form_names_the_same_repository(
            slug in slug(),
            host in "[a-z]{1,8}\\.[a-z]{2,3}",
            suffix in prop::sample::select(vec!["", ".git", "/", ".git/"]),
        ) {
            // Setup
            let urls = [
                format!("https://{host}/{slug}{suffix}"),
                format!("ssh://git@{host}:22/{slug}{suffix}"),
                format!("git@{host}:{slug}{suffix}"),
            ];

            for url in urls {
                // Execute
                let repo = RepoId::from_remote_url(&url).expect("remote URL");

                // Assert
                prop_assert_eq!(repo.to_string(), slug.as_str(), "{}", url);
            }
        }

        #[test]
        fn an_accepted_identifier_parses_back_to_itself(raw in "\\s{0,2}[!-~]{1,12}\\s{0,2}") {
            // Execute
            let id = ThreadId::parse(&raw).expect("identifier");
            let again = ThreadId::parse(id.as_str()).expect("parsed identifier");

            // Assert
            prop_assert_eq!(again, id);
        }
    }
}

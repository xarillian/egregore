//! Fingerprints tie one piece of factory work to its agent, worktree, issue and pull request.
//!
//! The daemon mints a fingerprint once, at the first launch for an issue, and stores it in the ledger. Every agent,
//! worktree and pull request made for that issue carries the same value, so the daemon sends an agent only work that
//! carries its fingerprint, and leaves work with none alone.

use std::fmt;

use crate::ports::{IssueId, RepoId};
use crate::servitor::sigil;

const HASH_DIGITS: usize = 6;
const MARKER_PREFIX: &str = "<!-- egregore:fingerprint ";
const MARKER_SUFFIX: &str = " -->";

/// Identity shared by an issue's agents, worktree and pull request, such as `dmstplch-3f9a2c`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fingerprint(String);

impl Fingerprint {
    /// Mints the fingerprint of `issue` in `repo`: the sigil of `title`, then a short hash of the repository and issue.
    ///
    /// A title without consonants falls back to the issue key, as servitor names do. The hash is FNV-1a, which stays the
    /// same across Rust releases, so the same work mints the same fingerprint after a restart.
    #[must_use]
    pub fn mint(repo: &RepoId, issue: &IssueId, title: &str) -> Self {
        let mut name = sigil(title);
        if name.is_empty() {
            name = issue.to_string().trim_start_matches('#').to_ascii_lowercase();
        }
        let hash = fnv1a_64(format!("{repo}#{issue}").as_bytes()) >> (64 - 4 * HASH_DIGITS);
        Self(format!("{name}-{hash:0width$x}", width = HASH_DIGITS))
    }

    /// Parses a stored fingerprint: lowercase letters, digits and hyphens, a name, a hyphen, then six hex digits.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let (name, hash) = raw.rsplit_once('-')?;
        let well_formed = !name.is_empty()
            && raw.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && hash.len() == HASH_DIGITS
            && hash.bytes().all(|b| b.is_ascii_hexdigit());
        well_formed.then(|| Self(raw.to_owned()))
    }

    /// Returns the hidden marker that carries this fingerprint in a pull request body.
    #[must_use]
    pub fn marker(&self) -> String {
        format!("{MARKER_PREFIX}{self}{MARKER_SUFFIX}")
    }

    /// Returns the fingerprint of the last well-formed marker line in `body`.
    #[must_use]
    pub fn in_body(body: &str) -> Option<Self> {
        body.lines().filter_map(marker_value).filter_map(Self::parse).next_back()
    }

    /// Returns the fingerprint as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Returns `body` without its marker lines and with `fingerprint`'s marker on a line of its own at the end.
#[must_use]
pub fn with_marker(body: &str, fingerprint: &Fingerprint) -> String {
    let kept: Vec<&str> = body.lines().filter(|line| marker_value(line).is_none()).collect();
    let text = kept.join("\n");
    let text = text.trim_end();
    if text.is_empty() { fingerprint.marker() } else { format!("{text}\n\n{}", fingerprint.marker()) }
}

/// Returns the 64-bit FNV-1a hash of `bytes`.
#[must_use]
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn marker_value(line: &str) -> Option<&str> {
    line.trim().strip_prefix(MARKER_PREFIX)?.strip_suffix(MARKER_SUFFIX)
}

#[cfg(test)]
mod tests {
    use super::{Fingerprint, with_marker};
    use crate::ports::{IssueId, RepoId};

    fn repo() -> RepoId {
        RepoId::parse("acme/widgets").expect("repo")
    }

    fn minted() -> Fingerprint {
        Fingerprint::mint(&repo(), &IssueId::GitHub(274), "Fingerprint agents and worktrees")
    }

    #[test]
    fn a_fingerprint_is_the_title_sigil_then_six_hex_digits_of_the_repository_and_issue() {
        let fingerprint = minted();

        let (name, hash) = fingerprint.as_str().rsplit_once('-').expect("hyphen");
        assert_eq!(name, "fngrptsd");
        assert_eq!(hash.len(), 6);
        assert_eq!(Fingerprint::parse(fingerprint.as_str()), Some(fingerprint.clone()));
    }

    #[test]
    fn the_same_work_mints_the_same_fingerprint_every_time() {
        assert_eq!(minted(), minted());
        assert_eq!(minted().as_str(), "fngrptsd-2cac67");
    }

    #[test]
    fn another_issue_in_the_same_repository_hashes_differently() {
        let other = Fingerprint::mint(&repo(), &IssueId::GitHub(275), "Fingerprint agents and worktrees");

        assert_ne!(other, minted());
    }

    #[test]
    fn a_renamed_issue_mints_another_sigil_which_is_why_the_first_is_stored() {
        let renamed = Fingerprint::mint(&repo(), &IssueId::GitHub(274), "Track work to its owner");

        assert_ne!(renamed.as_str().split('-').next(), minted().as_str().split('-').next());
    }

    #[test]
    fn a_title_without_consonants_names_the_fingerprint_after_the_issue_key() {
        let github = Fingerprint::mint(&repo(), &IssueId::GitHub(112), "Aeiou");
        let linear = Fingerprint::mint(&repo(), &IssueId::Linear("VCM-412".to_owned()), "Aeiou");

        assert!(github.as_str().starts_with("112-"), "{github}");
        assert!(linear.as_str().starts_with("vcm-412-"), "{linear}");
        assert_eq!(Fingerprint::parse(linear.as_str()), Some(linear));
    }

    #[test]
    fn parse_refuses_uppercase_spaces_a_missing_name_and_a_malformed_hash() {
        for raw in ["Dmstplch-3f9a2c", "dm stplch-3f9a2c", "-3f9a2c", "dmstplch", "dmstplch-3f9a2", "dmstplch-3f9a2cd"]
        {
            assert_eq!(Fingerprint::parse(raw), None, "{raw}");
        }
        assert_eq!(Fingerprint::parse("dmstplch-3f9a2g"), None);
        assert!(Fingerprint::parse("dmstplch-3f9a2c").is_some());
    }

    #[test]
    fn a_body_carries_the_fingerprint_of_its_last_well_formed_marker() {
        let body = "Closes #274.\n\n<!-- egregore:fingerprint first-aaaaaa -->\n<!-- egregore:fingerprint Bad -->\n  \
                    <!-- egregore:fingerprint last-bbbbbb -->  \n";

        assert_eq!(Fingerprint::in_body(body), Fingerprint::parse("last-bbbbbb"));
    }

    #[test]
    fn a_body_without_a_well_formed_marker_carries_no_fingerprint() {
        assert_eq!(Fingerprint::in_body("Closes #274."), None);
        assert_eq!(Fingerprint::in_body("<!-- egregore:fingerprint NOPE -->"), None);
        assert_eq!(Fingerprint::in_body("text <!-- egregore:fingerprint a-aaaaaa --> text"), None);
    }

    #[test]
    fn marking_a_body_twice_leaves_one_marker_at_the_end() {
        let once = with_marker("Closes #274.\n", &minted());
        let twice = with_marker(&once, &minted());

        assert_eq!(twice, format!("Closes #274.\n\n{}", minted().marker()));
        assert_eq!(with_marker("", &minted()), minted().marker());
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::{Fingerprint, with_marker};
    use crate::ports::{IssueId, RepoId};

    proptest! {
        #[test]
        fn a_minted_fingerprint_always_parses(number in any::<u64>(), title in any::<String>()) {
            let repo = RepoId::parse("acme/widgets").expect("repo");
            let fingerprint = Fingerprint::mint(&repo, &IssueId::GitHub(number), &title);

            prop_assert_eq!(Fingerprint::parse(fingerprint.as_str()), Some(fingerprint));
        }

        #[test]
        fn any_marked_body_carries_its_fingerprint(body in any::<String>(), number in any::<u64>()) {
            let repo = RepoId::parse("acme/widgets").expect("repo");
            let fingerprint = Fingerprint::mint(&repo, &IssueId::GitLab(number), "Repair red pipelines");

            prop_assert_eq!(Fingerprint::in_body(&with_marker(&body, &fingerprint)), Some(fingerprint));
        }
    }
}

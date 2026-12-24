//! Sigil derivation for naming servitors and fingerprinting work.

const SIGIL_LETTERS: usize = 8;

/// Returns the sigil of `title` as its consonants a to z, lowercased, each kept once, cut to eight.
#[must_use]
pub fn sigil(title: &str) -> String {
    let mut out = String::with_capacity(SIGIL_LETTERS);
    for letter in title.chars().map(|c| c.to_ascii_lowercase()).filter(is_consonant) {
        if out.len() == SIGIL_LETTERS {
            break;
        }
        if !out.contains(letter) {
            out.push(letter);
        }
    }
    out
}

/// Returns whether `letter` is an ASCII lowercase consonant.
#[must_use]
pub fn is_consonant(letter: &char) -> bool {
    letter.is_ascii_lowercase() && !matches!(letter, 'a' | 'e' | 'i' | 'o' | 'u')
}

#[cfg(test)]
mod properties {
    use std::collections::BTreeSet;

    use proptest::prelude::*;

    use super::{SIGIL_LETTERS, is_consonant, sigil};

    proptest! {
        #[test]
        fn a_sigil_of_any_title_holds_at_most_eight_distinct_consonants(title in any::<String>()) {
            // Execute
            let letters: Vec<char> = sigil(&title).chars().collect();

            // Assert
            let distinct: BTreeSet<char> = letters.iter().copied().collect();
            prop_assert!(letters.len() <= SIGIL_LETTERS, "{letters:?}");
            prop_assert_eq!(distinct.len(), letters.len());
            prop_assert!(letters.iter().all(is_consonant), "{letters:?}");
        }

        #[test]
        fn letters_after_the_eighth_distinct_consonant_never_change_the_sigil(rest in any::<String>()) {
            // Setup
            let title = "bcdfghjk";

            // Execute
            let longer = sigil(&format!("{title}{rest}"));

            // Assert
            prop_assert_eq!(longer, title);
        }
    }
}

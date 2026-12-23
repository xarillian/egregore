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

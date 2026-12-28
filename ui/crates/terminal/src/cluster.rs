//! Which characters share a cell, and how wide the cell is.
//!
//! A character joins the one before it when Unicode puts both in one grapheme cluster: an accent on
//! its letter, a skin tone on its hand. The width rules are Ghostty's (its mode 2027, always on
//! here), because `hc` lays out the same output with Ghostty.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const TEXT_STYLE: char = '\u{fe0e}';
const EMOJI_STYLE: char = '\u{fe0f}';

/// What a character does to the cluster before it.
#[derive(Debug, PartialEq, Eq)]
pub enum Joins {
    /// It starts a cluster of its own.
    Not,
    /// It belongs there and changes nothing: a style selector after a character with one style.
    Ignored,
    Unchanged,
    Wide,
    Narrow,
}

/// The cells `c` takes when it starts a cluster: 0, 1, or 2.
pub fn width(c: char) -> usize {
    match c {
        '\0'..='\u{ff}' => usize::from(!c.is_control()),
        // One of a flag's two letters. Programs count both cells once the first one arrives.
        '\u{1f1e6}'..='\u{1f1ff}' => 2,
        _ => c.width().unwrap_or(0).min(2),
    }
}

/// Decides whether `c` joins `cluster`, and leaves it there.
pub fn join(cluster: &mut String, c: char) -> Joins {
    let Some(base) = cluster.chars().next_back() else { return Joins::Not };
    cluster.push(c);
    if cluster.graphemes(true).next_back().is_some_and(|last| last.len() == c.len_utf8()) {
        return Joins::Not;
    }
    match c {
        TEXT_STYLE | EMOJI_STYLE if !has_two_styles(base) => Joins::Ignored,
        TEXT_STYLE => Joins::Narrow,
        EMOJI_STYLE => Joins::Wide,
        _ if width(c) > 0 => Joins::Wide,
        _ => Joins::Unchanged,
    }
}

/// Whether `base` is drawn both as text and as an emoji (`emoji-variation-sequences.txt`).
fn has_two_styles(base: char) -> bool {
    let styled = |style| String::from_iter([base, style]).width();
    match width(base) {
        2 => styled(TEXT_STYLE) == 1,
        _ => styled(EMOJI_STYLE) == 2,
    }
}

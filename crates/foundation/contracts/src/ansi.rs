//! Removes terminal escape sequences from text.

use std::borrow::Cow;
use std::iter::Peekable;
use std::str::Chars;

/// Returns `text` without CSI, OSC, and other escape sequences. An OSC sequence never runs past the end of its line.
#[must_use]
pub fn strip_ansi(text: &str) -> Cow<'_, str> {
    if !text.contains('\x1b') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            skip_escape(&mut chars);
        } else {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

/// Skips the rest of an escape sequence whose `ESC` was just read.
fn skip_escape(chars: &mut Peekable<Chars<'_>>) {
    let in_range = |low: char, high: char| move |c: &char| (low..=high).contains(c);
    match chars.peek().copied() {
        Some('[') => {
            chars.next();
            while chars.next_if(in_range('\x30', '\x3f')).is_some() {}
            while chars.next_if(in_range('\x20', '\x2f')).is_some() {}
            chars.next_if(in_range('\x40', '\x7e'));
        }
        Some(']') => {
            chars.next();
            skip_osc(chars);
        }
        Some('\x20'..='\x2f') => {
            while chars.next_if(in_range('\x20', '\x2f')).is_some() {}
            chars.next_if(in_range('\x30', '\x7e'));
        }
        Some('\x30'..='\x7e') => {
            chars.next();
        }
        _ => {}
    }
}

/// Skips an OSC sequence's payload up to and including BEL or `ESC \`, stopping short of a newline.
fn skip_osc(chars: &mut Peekable<Chars<'_>>) {
    while let Some(c) = chars.next_if(|c| *c != '\n') {
        if c == '\x07' {
            return;
        }
        if c == '\x1b' {
            chars.next_if_eq(&'\\');
            return;
        }
    }
}

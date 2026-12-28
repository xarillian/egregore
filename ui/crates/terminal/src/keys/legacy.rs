//! The encoding of traditional terminals, with xterm's modifyOtherKeys and Paul Evans's "fixterms".

use super::{CursorKeys, Key, KeyPress, LegacyModes, Mods, OtherKeys};

pub fn encode(press: &KeyPress, modes: LegacyModes) -> String {
    if let Some(sequence) = function_key(press.key, press.mods.sideless(), modes) {
        match press.key {
            // An input method took the key and typed text with it.
            Key::Backspace if !press.text.is_empty() => return String::new(),
            Key::Enter | Key::Escape if !press.text.is_empty() => {}
            _ => return sequence,
        }
    }

    let sequence = match modes.other_keys {
        OtherKeys::WithModifiers => modified_character(press),
        OtherKeys::Plain => None,
    };
    if let Some(sequence) = sequence {
        return sequence;
    }

    let alt = press.unconsumed().contains(Mods::ALT);
    if let Some(byte) = control_byte(press) {
        let byte = char::from(byte);
        return if alt { format!("\x1b{byte}") } else { byte.to_string() };
    }
    if press.mods.contains(Mods::CTRL)
        && let Some(sequence) = control_character(press)
    {
        return sequence;
    }
    if alt && press.alt_is_alt() {
        return format!("\x1b{}", unmodified_text(press));
    }
    // Command with a key types no text on a Mac.
    if cfg!(target_os = "macos") && press.mods.contains(Mods::SUPER) {
        return String::new();
    }
    press.text.to_owned()
}

/// The text that goes after the escape of an Alt chord.
fn unmodified_text(press: &KeyPress) -> String {
    match press.key {
        // Option can turn the text into another character, so take the key's own.
        Key::Char(c) if press.text.is_empty() || cfg!(target_os = "macos") && press.text.len() > 1 => c.to_string(),
        _ => press.text.to_owned(),
    }
}

/// xterm's "PC-style" sequence for a key that types no character.
fn function_key(key: Key, mods: Mods, modes: LegacyModes) -> Option<String> {
    let code = mods.code();
    let plain = mods.is_empty();
    let letter = |letter: char| match modes.cursor_keys {
        _ if !plain => format!("\x1b[1;{code}{letter}"),
        CursorKeys::Normal => format!("\x1b[{letter}"),
        CursorKeys::Application => format!("\x1bO{letter}"),
    };
    let number = |number: u8| if plain { format!("\x1b[{number}~") } else { format!("\x1b[{number};{code}~") };
    let keypad = |letter: char| if plain { format!("\x1bO{letter}") } else { format!("\x1b[1;{code}{letter}") };

    Some(match key {
        Key::Up => letter('A'),
        Key::Down => letter('B'),
        Key::Right => letter('C'),
        Key::Left => letter('D'),
        Key::Home => letter('H'),
        Key::End => letter('F'),
        Key::Insert => number(2),
        Key::Delete => number(3),
        Key::PageUp => number(5),
        Key::PageDown => number(6),
        Key::Function(1) => keypad('P'),
        Key::Function(2) => keypad('Q'),
        // The modified form of F3 is taken: `CSI 1;2R` is also a cursor position report.
        Key::Function(3) => {
            if plain {
                "\x1bOR".to_owned()
            } else {
                number(13)
            }
        }
        Key::Function(4) => keypad('S'),
        Key::Function(5) => number(15),
        Key::Function(n @ 6..=10) => number(n + 11),
        Key::Function(n @ 11..=12) => number(n + 12),
        Key::Backspace => backspace(mods, modes.other_keys),
        Key::Tab => match (mods, modes.other_keys) {
            (Mods::SHIFT, OtherKeys::Plain) => "\x1b[Z".to_owned(),
            _ => typing_key('\t', mods, modes.other_keys),
        },
        Key::Enter => typing_key('\r', mods, modes.other_keys),
        Key::Escape => typing_key('\x1b', mods, modes.other_keys),
        Key::Function(_) | Key::Char(_) => return None,
    })
}

fn typing_key(c: char, mods: Mods, other_keys: OtherKeys) -> String {
    match (mods, other_keys) {
        (Mods::ALT, OtherKeys::Plain) => format!("\x1b{c}"),
        _ if mods.is_empty() => c.to_string(),
        _ => with_modifiers(c, mods),
    }
}

fn backspace(mods: Mods, other_keys: OtherKeys) -> String {
    let erase = if mods.contains(Mods::CTRL) { '\x08' } else { '\x7f' };
    if mods.is_empty() || mods == Mods::CTRL {
        return erase.to_string();
    }
    match other_keys {
        OtherKeys::WithModifiers => with_modifiers('\x7f', mods),
        OtherKeys::Plain if mods.contains(Mods::ALT) => format!("\x1b{erase}"),
        OtherKeys::Plain => erase.to_string(),
    }
}

fn with_modifiers(c: char, mods: Mods) -> String {
    format!("\x1b[27;{};{}~", mods.code(), u32::from(c))
}

/// The `CSI 27` form of a character with modifiers.
fn modified_character(press: &KeyPress) -> Option<String> {
    let c = press.character()?;
    let mut mods = press.mods.sideless();
    if !press.alt_is_alt() {
        mods.remove(Mods::ALT);
    }
    // Shift alone is in the character already, except for these.
    let shows_shift = matches!(c, '@'..='\x7f' | ' ');
    let modified = if shows_shift { !mods.is_empty() } else { !mods.difference(Mods::SHIFT).is_empty() };
    modified.then(|| with_modifiers(c, mods))
}

/// The C0 byte that Ctrl makes of a character, such as 0x03 for Ctrl+C.
fn control_byte(press: &KeyPress) -> Option<u8> {
    // Alt is a prefix, whatever the byte is.
    let mut mods = press.mods.sideless().difference(Mods::ALT);
    if !mods.contains(Mods::CTRL) {
        return None;
    }
    let unshifted = match press.key {
        Key::Char(c) => u8::try_from(c).ok(),
        _ => None,
    };
    let mut byte = match press.text.as_bytes() {
        [byte] => *byte,
        // The text is missing, or from a layout whose letters are not ASCII. The key can stand for
        // it if Shift does not change what it types.
        _ => unshifted.filter(|byte| byte.is_ascii() && mods == Mods::CTRL)?,
    };
    // Shift went into making the character, except for a letter: Ctrl+Shift+M is not Ctrl+M.
    if !byte.is_ascii_uppercase() && byte != b'@' {
        mods.remove(Mods::SHIFT);
    }
    // Caps Lock makes the letter uppercase and is no modifier.
    if byte.is_ascii_uppercase() {
        byte = unshifted.unwrap_or(byte);
    }
    if mods != Mods::CTRL {
        return None;
    }
    // The bytes Kitty sends. Ctrl with I, M, or [ is not here: fixterms tells them from Tab, Enter,
    // and Escape.
    Some(match byte {
        b' ' | b'2' | b'@' => 0,
        b'a'..=b'h' | b'j'..=b'l' | b'n'..=b'z' => byte - b'a' + 1,
        b'0' | b'1' | b'9' => byte,
        b'3' => 27,
        b'4' | b'\\' => 28,
        b'5' | b']' => 29,
        b'6' | b'^' | b'~' => 30,
        b'7' | b'/' | b'_' => 31,
        b'8' | b'?' => 127,
        _ => return None,
    })
}

/// The fixterms form (`CSI u`) of a character with Ctrl that has no C0 byte.
fn control_character(press: &KeyPress) -> Option<String> {
    let mut c = press.character()?;
    let mut mods = press.mods.sideless().difference(Mods::SUPER);
    // Like Kitty and unlike fixterms, send the lowercase letter, so programs see the Shift.
    if mods.contains(Mods::SHIFT) {
        c = c.to_ascii_lowercase();
    }
    if press.key != Key::Char(c) {
        mods.remove(Mods::SHIFT);
    }
    Some(format!("\x1b[{};{}u", u32::from(c), mods.code()))
}

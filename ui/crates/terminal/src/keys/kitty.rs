//! The Kitty keyboard protocol: <https://sw.kovidgoyal.net/kitty/keyboard-protocol/>.

use vte::ansi::KeyboardModes;

use super::{Key, KeyPress, Mods};

pub fn encode(press: &KeyPress, modes: KeyboardModes) -> String {
    let unconsumed = press.unconsumed();
    // An input method took the key and typed text with it.
    match press.key {
        Key::Enter if !press.text.is_empty() => return press.text.to_owned(),
        Key::Backspace if !press.text.is_empty() => return String::new(),
        _ => {}
    }
    if !modes.contains(KeyboardModes::REPORT_ALL_KEYS_AS_ESC) && unconsumed.is_empty() {
        match press.key {
            // These stay as they are, so a shell works after a program crashed in this mode.
            Key::Enter => return "\r".to_owned(),
            Key::Tab => return "\t".to_owned(),
            Key::Backspace => return "\x7f".to_owned(),
            _ if !press.text.is_empty() => return press.text.to_owned(),
            _ => {}
        }
    }
    let Some((code, last)) = key_code(press.key) else { return press.text.to_owned() };
    match last {
        'u' | '~' => character_sequence(press, modes, code, last),
        _ => letter_sequence(press.mods, modes, last),
    }
}

/// The number of a key and the character that ends its sequence.
fn key_code(key: Key) -> Option<(u32, char)> {
    Some(match key {
        Key::Escape => (27, 'u'),
        Key::Enter => (13, 'u'),
        Key::Tab => (9, 'u'),
        Key::Backspace => (127, 'u'),
        Key::Insert => (2, '~'),
        Key::Delete => (3, '~'),
        Key::PageUp => (5, '~'),
        Key::PageDown => (6, '~'),
        Key::Left => (1, 'D'),
        Key::Right => (1, 'C'),
        Key::Up => (1, 'A'),
        Key::Down => (1, 'B'),
        Key::Home => (1, 'H'),
        Key::End => (1, 'F'),
        Key::Function(1) => (1, 'P'),
        Key::Function(2) => (1, 'Q'),
        Key::Function(3) => (13, '~'),
        Key::Function(4) => (1, 'S'),
        Key::Function(5) => (15, '~'),
        Key::Function(n @ 6..=10) => (u32::from(n) + 11, '~'),
        Key::Function(n @ 11..=12) => (u32::from(n) + 12, '~'),
        Key::Function(_) => return None,
        Key::Char(c) => (u32::from(c), 'u'),
    })
}

fn letter_sequence(mods: Mods, modes: KeyboardModes, last: char) -> String {
    let code = mods.code();
    if modes.contains(KeyboardModes::REPORT_EVENT_TYPES) {
        return format!("\x1b[1;{code}:1{last}");
    }
    if code > 1 { format!("\x1b[1;{code}{last}") } else { format!("\x1b[{last}") }
}

/// `CSI key:shifted-key ; modifiers ; text u`
fn character_sequence(press: &KeyPress, modes: KeyboardModes, code: u32, last: char) -> String {
    let mut sequence = format!("\x1b[{code}");
    if modes.contains(KeyboardModes::REPORT_ALTERNATE_KEYS)
        && press.mods.contains(Mods::SHIFT)
        && let Key::Char(key) = press.key
        && let Some(shifted) = press.text.chars().next().filter(|c| *c != key)
    {
        sequence.push_str(&format!(":{}", u32::from(shifted)));
    }

    let mods = press.mods.code();
    if mods > 1 {
        sequence.push_str(&format!(";{mods}"));
    }
    if modes.contains(KeyboardModes::REPORT_ASSOCIATED_TEXT) && types_text(press) {
        let characters: Vec<String> = press.text.chars().map(|c| u32::from(c).to_string()).collect();
        sequence.push_str(if mods > 1 { ";" } else { ";;" });
        sequence.push_str(&characters.join(":"));
    }
    sequence.push(last);
    sequence
}

fn types_text(press: &KeyPress) -> bool {
    let chord = press.mods.intersects(Mods::CTRL.union(Mods::SUPER));
    !press.text.is_empty() && !chord && !(press.mods.contains(Mods::ALT) && press.alt_is_alt())
}

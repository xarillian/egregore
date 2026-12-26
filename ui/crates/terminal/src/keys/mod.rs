//! What a key press sends to the program. The rules are Ghostty's (`src/input/key_encode.zig` at
//! 291fd05), less the keys and events that the window never sends: the numpad, key releases, and
//! the modifiers on their own.

use bitflags::bitflags;
use vte::ansi::KeyboardModes;

mod kitty;
mod legacy;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Enter,
    Tab,
    Escape,
    Backspace,
    Insert,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    /// F1 to F12.
    Function(u8),
    /// The key that types this character without Shift.
    Char(char),
}

bitflags! {
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Mods: u8 {
        const SHIFT = 1;
        const ALT = 1 << 1;
        const CTRL = 1 << 2;
        const SUPER = 1 << 3;
        /// Set together with `ALT` when the right one is held.
        const RIGHT_ALT = 1 << 4;
    }
}

impl Mods {
    /// The modifiers without which side they are on.
    fn sideless(self) -> Self {
        self.difference(Self::RIGHT_ALT)
    }

    /// The number that stands for the modifiers in an escape sequence.
    fn code(self) -> u8 {
        self.sideless().bits() + 1
    }
}

/// Which Option keys of a Mac act as Alt. The others type the characters printed on the keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OptionAsAlt {
    #[default]
    Neither,
    Left,
    Right,
    Both,
}

#[derive(Clone, Copy, Debug)]
pub struct KeyPress<'a> {
    pub key: Key,
    pub mods: Mods,
    /// The modifiers that went into making `text`: Shift for ":", Option for "ß" on a Mac. Without
    /// it the Kitty protocol reports Shift+; and Neovim never sees ":".
    pub consumed: Mods,
    /// The text the press types, without control characters.
    pub text: &'a str,
    pub option_as_alt: OptionAsAlt,
}

impl<'a> KeyPress<'a> {
    /// A press of `key` that types nothing.
    pub fn new(key: Key, mods: Mods) -> Self {
        Self { key, mods, consumed: Mods::empty(), text: "", option_as_alt: OptionAsAlt::default() }
    }

    pub fn typing(self, text: &'a str, consumed: Mods) -> Self {
        if text.chars().any(char::is_control) { self } else { Self { text, consumed, ..self } }
    }

    /// The modifiers that did not go into the text.
    fn unconsumed(&self) -> Mods {
        if self.text.is_empty() { self.mods.sideless() } else { self.mods.difference(self.consumed).sideless() }
    }

    /// Whether the held Alt is one, and not an Option key that types characters.
    fn alt_is_alt(&self) -> bool {
        if !cfg!(target_os = "macos") {
            return true;
        }
        match self.option_as_alt {
            OptionAsAlt::Neither => false,
            OptionAsAlt::Left => !self.mods.contains(Mods::RIGHT_ALT),
            OptionAsAlt::Right => self.mods.contains(Mods::RIGHT_ALT),
            OptionAsAlt::Both => true,
        }
    }

    /// The text if it is one character.
    fn character(&self) -> Option<char> {
        let mut characters = self.text.chars();
        characters.next().filter(|_| characters.next().is_none())
    }
}

/// How the program wants keys, apart from the Kitty protocol.
#[derive(Clone, Copy, Debug, Default)]
pub struct LegacyModes {
    pub cursor_keys: CursorKeys,
    pub other_keys: OtherKeys,
}

/// DECCKM, mode 1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorKeys {
    #[default]
    Normal,
    Application,
}

/// xterm's modifyOtherKeys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OtherKeys {
    #[default]
    Plain,
    /// Level 2: a key with modifiers arrives as `CSI 27`.
    WithModifiers,
}

pub fn encode(press: &KeyPress, kitty: KeyboardModes, legacy: LegacyModes) -> String {
    if kitty.is_empty() { legacy::encode(press, legacy) } else { kitty::encode(press, kitty) }
}

mod support;

use terminal::{Key, KeyPress, Mods, OptionAsAlt, Vt};

use support::theme;

const NONE: Mods = Mods::empty();
const SHIFT: Mods = Mods::SHIFT;
const ALT: Mods = Mods::ALT;
const CTRL: Mods = Mods::CTRL;

const KITTY: &str = "\x1b[>1u";
const KITTY_ALL_KEYS: &str = "\x1b[>9u";
const OTHER_KEYS: &str = "\x1b[>4;2m";

/// What a program that wrote `setup` receives for a key press.
fn sent(setup: &str, press: KeyPress) -> String {
    let mut vt = Vt::new(20, 3, &theme());
    vt.write(setup.as_bytes());
    String::from_utf8(vt.encode_key(&press)).unwrap()
}

#[test]
fn a_key_without_text_sends_what_ghostty_sends() {
    let keys = [
        // key, modifiers, traditional, Kitty
        (Key::Up, NONE, "\x1b[A", "\x1b[A"),
        (Key::Left, CTRL, "\x1b[1;5D", "\x1b[1;5D"),
        (Key::Home, NONE, "\x1b[H", "\x1b[H"),
        (Key::End, SHIFT, "\x1b[1;2F", "\x1b[1;2F"),
        (Key::Insert, NONE, "\x1b[2~", "\x1b[2~"),
        (Key::Delete, CTRL.union(SHIFT), "\x1b[3;6~", "\x1b[3;6~"),
        (Key::PageUp, NONE, "\x1b[5~", "\x1b[5~"),
        (Key::PageDown, ALT, "\x1b[6;3~", "\x1b[6;3~"),
        (Key::Function(1), NONE, "\x1bOP", "\x1b[P"),
        (Key::Function(2), CTRL, "\x1b[1;5Q", "\x1b[1;5Q"),
        (Key::Function(3), NONE, "\x1bOR", "\x1b[13~"),
        (Key::Function(3), SHIFT, "\x1b[13;2~", "\x1b[13;2~"),
        (Key::Function(4), NONE, "\x1bOS", "\x1b[S"),
        (Key::Function(5), NONE, "\x1b[15~", "\x1b[15~"),
        (Key::Function(6), NONE, "\x1b[17~", "\x1b[17~"),
        (Key::Function(10), NONE, "\x1b[21~", "\x1b[21~"),
        (Key::Function(11), NONE, "\x1b[23~", "\x1b[23~"),
        (Key::Function(12), SHIFT, "\x1b[24;2~", "\x1b[24;2~"),
        (Key::Tab, NONE, "\t", "\t"),
        (Key::Tab, SHIFT, "\x1b[Z", "\x1b[9;2u"),
        (Key::Tab, ALT, "\x1b\t", "\x1b[9;3u"),
        (Key::Tab, CTRL, "\x1b[27;5;9~", "\x1b[9;5u"),
        (Key::Enter, NONE, "\r", "\r"),
        (Key::Enter, SHIFT, "\x1b[27;2;13~", "\x1b[13;2u"),
        (Key::Enter, ALT, "\x1b\r", "\x1b[13;3u"),
        (Key::Escape, NONE, "\x1b", "\x1b[27u"),
        (Key::Escape, ALT, "\x1b\x1b", "\x1b[27;3u"),
        (Key::Backspace, NONE, "\x7f", "\x7f"),
        (Key::Backspace, SHIFT, "\x7f", "\x1b[127;2u"),
        (Key::Backspace, CTRL, "\x08", "\x1b[127;5u"),
        (Key::Backspace, ALT, "\x1b\x7f", "\x1b[127;3u"),
        (Key::Backspace, ALT.union(CTRL), "\x1b\x08", "\x1b[127;7u"),
    ];
    for (key, mods, traditional, kitty) in keys {
        let press = KeyPress::new(key, mods);
        assert_eq!(sent("", press), traditional, "{press:?}");
        assert_eq!(sent(KITTY, press), kitty, "{press:?}");
    }
}

#[test]
fn a_program_that_asks_for_other_keys_gets_every_modifier() {
    let keys = [
        (KeyPress::new(Key::Tab, SHIFT), "\x1b[27;2;9~"),
        (KeyPress::new(Key::Enter, ALT), "\x1b[27;3;13~"),
        (KeyPress::new(Key::Backspace, SHIFT), "\x1b[27;2;127~"),
        (KeyPress::new(Key::Backspace, CTRL), "\x08"),
        (KeyPress::new(Key::Char('i'), CTRL).typing("i", NONE), "\x1b[27;5;105~"),
        (KeyPress::new(Key::Char('a'), SHIFT).typing("A", SHIFT), "\x1b[27;2;65~"),
        (KeyPress::new(Key::Char('1'), SHIFT).typing("!", SHIFT), "!"),
        (KeyPress::new(Key::Char('a'), NONE).typing("a", NONE), "a"),
    ];
    for (press, expected) in keys {
        assert_eq!(sent(OTHER_KEYS, press), expected, "{press:?}");
    }
}

#[test]
fn control_with_a_character_sends_its_control_byte() {
    let keys = [
        ('c', "\x03"),
        ('z', "\x1a"),
        (' ', "\0"),
        ('2', "\0"),
        ('3', "\x1b"),
        ('4', "\x1c"),
        ('5', "\x1d"),
        ('6', "\x1e"),
        ('7', "\x1f"),
        ('8', "\x7f"),
        ('9', "9"),
        ('/', "\x1f"),
        ('\\', "\x1c"),
        (']', "\x1d"),
        // Tab, Enter, and Escape have the bytes of these.
        ('i', "\x1b[105;5u"),
        ('m', "\x1b[109;5u"),
        ('[', "\x1b[91;5u"),
    ];
    for (c, expected) in keys {
        let text = c.to_string();
        let typed = KeyPress::new(Key::Char(c), CTRL).typing(&text, NONE);
        assert_eq!(sent("", typed), expected, "{c}");
    }
    // A layout whose letters are not ASCII still has the key.
    assert_eq!(sent("", KeyPress::new(Key::Char('c'), CTRL).typing("с", NONE)), "\x03");
    assert_eq!(sent("", KeyPress::new(Key::Char('c'), CTRL.union(ALT))), "\x1b\x03");
    assert_eq!(sent("", KeyPress::new(Key::Char('c'), CTRL.union(SHIFT)).typing("C", NONE)), "\x1b[99;6u");
}

#[test]
fn text_from_an_input_method_replaces_the_key() {
    assert_eq!(sent("", KeyPress::new(Key::Enter, NONE).typing("日本", NONE)), "日本");
    assert_eq!(sent(KITTY, KeyPress::new(Key::Enter, NONE).typing("日本", NONE)), "日本");
    assert_eq!(sent("", KeyPress::new(Key::Backspace, NONE).typing("日", NONE)), "");
    assert_eq!(sent(KITTY, KeyPress::new(Key::Backspace, NONE).typing("日", NONE)), "");
}

#[test]
fn kitty_reports_what_the_program_asked_for() {
    let colon = KeyPress::new(Key::Char(';'), SHIFT).typing(":", SHIFT);
    assert_eq!(sent(KITTY, colon), ":");
    assert_eq!(sent(KITTY_ALL_KEYS, colon), "\x1b[59;2u");
    assert_eq!(sent("\x1b[>13u", colon), "\x1b[59:58;2u", "with the shifted key");
    assert_eq!(sent("\x1b[>25u", colon), "\x1b[59;2;58u", "with the text");
    assert_eq!(sent("\x1b[>25u", KeyPress::new(Key::Char('a'), NONE).typing("a", NONE)), "\x1b[97;;97u");
    assert_eq!(
        sent("\x1b[>25u", KeyPress::new(Key::Char('a'), CTRL).typing("a", NONE)),
        "\x1b[97;5u",
        "a chord types nothing"
    );
    assert_eq!(sent("\x1b[>3u", KeyPress::new(Key::Up, NONE)), "\x1b[1;1:1A", "with the kind of event");
}

#[test]
fn arrows_follow_the_cursor_key_mode() {
    assert_eq!(sent("\x1b[?1h", KeyPress::new(Key::Up, NONE)), "\x1bOA");
    assert_eq!(sent("\x1b[?1h", KeyPress::new(Key::Up, SHIFT)), "\x1b[1;2A");
    assert_eq!(sent("\x1b[?1h\x1b[?1l", KeyPress::new(Key::Up, NONE)), "\x1b[A");
}

#[test]
fn an_option_key_that_types_characters_is_not_alt() {
    let press =
        |mods, option_as_alt| KeyPress { option_as_alt, ..KeyPress::new(Key::Char('b'), mods).typing("b", NONE) };
    let right = ALT.union(Mods::RIGHT_ALT);
    let option_types = if cfg!(target_os = "macos") { "b" } else { "\x1bb" };

    assert_eq!(sent("", press(ALT, OptionAsAlt::Both)), "\x1bb");
    assert_eq!(sent("", press(ALT, OptionAsAlt::Left)), "\x1bb");
    assert_eq!(sent("", press(right, OptionAsAlt::Right)), "\x1bb");
    assert_eq!(sent("", press(ALT, OptionAsAlt::Neither)), option_types);
    assert_eq!(sent("", press(ALT, OptionAsAlt::Right)), option_types);
    assert_eq!(sent("", press(right, OptionAsAlt::Left)), option_types);
}

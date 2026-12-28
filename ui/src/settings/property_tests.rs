use super::*;
use proptest::prelude::*;
use proptest::sample::{Index, select};
use serde_json::{Map, Value, json};

fn person() -> impl Strategy<Value = Person> {
    let name = || prop::option::of("[A-Za-z ]{1,12}");
    let look = (name(), name(), prop::option::of(6.0f32..72.0), prop::option::of(100u16..900), ZOOM_MIN..ZOOM_MAX);
    let switches = any::<[bool; 5]>();
    let option_as_alt = select(vec![OptionAsAlt::Auto, OptionAsAlt::Off, OptionAsAlt::On, OptionAsAlt::Left]);
    let appearance = select(vec![Appearance::System, Appearance::Light, Appearance::Dark]);
    let colors = prop::collection::btree_map("[a-z]{3,8}", "#[0-9a-f]{6}", 0..3);
    (look, switches, option_as_alt, appearance, colors).prop_map(
        |((font, ui_font, font_size, font_weight, zoom), switches, option_as_alt, appearance, colors)| {
            let [font_ligatures, terminal_rtl, clipboard_write, copy_on_select, pane_scrollbars] = switches;
            Person {
                font,
                ui_font,
                font_size,
                font_weight,
                zoom,
                font_ligatures,
                terminal_rtl,
                clipboard_write,
                copy_on_select,
                pane_scrollbars,
                option_as_alt,
                appearance,
                colors,
                ..Default::default()
            }
        },
    )
}

proptest! {
    #[test]
    fn saving_settings_changes_them_and_keeps_every_key_this_build_does_not_read(
        before in person(),
        after in person(),
        unread in prop::collection::btree_map("future_[a-z]{1,8}", select(vec![json!(null), json!([1]), json!({ "a": 1 })]), 0..4),
        layouts in select(vec![json!({}), json!({ "herdr": { "rail": true } })]),
    ) {
        // Setup
        let mut file: Map<String, Value> = serde_json::from_value(serde_json::to_value(&before).unwrap()).unwrap();
        file.extend(unread.clone());
        file.insert("layouts".into(), layouts.clone());
        let file = serde_json::to_string(&file).unwrap();

        // Execute
        let saved = person_text(&after, &file).unwrap();

        // Assert
        let mut read = parse_person(&saved).unwrap();
        read.layouts = after.layouts.clone();
        prop_assert_eq!(read, after);
        let saved: Value = serde_json::from_str(&saved).unwrap();
        prop_assert_eq!(&saved["layouts"], &layouts);
        for (key, value) in unread {
            prop_assert_eq!(saved.get(&key), Some(&value));
        }
    }

    #[test]
    fn a_color_written_as_hex_reads_back(color in 0u32..=0xff_ffff, alpha in any::<u8>()) {
        // Setup
        let expected = Rgb((color >> 16) as u8, (color >> 8) as u8, color as u8);

        for text in [hex(color), format!("{}{alpha:02x}", hex(color))] {
            // Execute
            let (paint, cell) = (parse_hex(&text), rgb(&text));

            // Assert
            prop_assert!(paint.is_some(), "{text}");
            prop_assert_eq!(cell, expected);
        }
    }

    #[test]
    fn text_is_a_color_only_when_it_has_six_or_eight_hex_digits(text in "#?[+é-]?[0-9a-fA-Fé]{4,8}") {
        // Setup
        let digits = text.trim_start_matches('#');
        let is_color = matches!(digits.len(), 6 | 8) && digits.bytes().all(|byte| byte.is_ascii_hexdigit());

        // Execute
        let color = parse_hex(&text);
        rgb(&text);

        // Assert
        prop_assert_eq!(color.is_some(), is_color, "{}", text);
    }

    #[test]
    fn mixing_two_colors_stays_between_them(a in 0u32..=0xff_ffff, b in 0u32..=0xff_ffff, share in 0.0f32..=1.0) {
        // Execute
        let mixed = mix(a, b, share);

        // Assert
        prop_assert_eq!((mix(a, b, 0.0), mix(a, b, 1.0)), (a, b));
        for shift in [0, 8, 16] {
            let [a, b, mixed] = [a, b, mixed].map(|color| (color >> shift) & 255);
            prop_assert!((a.min(b)..=a.max(b)).contains(&mixed), "{mixed} is not between {a} and {b}");
        }
    }

    #[test]
    fn a_theme_file_without_named_colors_resolves_every_signal_color_and_any_override_wins(
        colors in prop::collection::vec(0u32..=0xff_ffff, 19),
        name in any::<Index>(),
        over in 0u32..=0xff_ffff,
    ) {
        // Setup
        let colors: Vec<String> = colors.into_iter().map(hex).collect();
        let file = json!({
            "background": colors[0], "foreground": colors[1], "selection": colors[2], "ansi": colors[3..],
        });
        let (palette, _) = parse_theme_file("mine", &file.to_string()).unwrap();

        // Execute
        let theme = resolve(&palette, &BTreeMap::new());
        let names: Vec<&String> = theme.keys().collect();
        let name = name.get(&names).as_str();
        let overridden = resolve(&palette, &BTreeMap::from([(name.to_owned(), hex(over))]));

        // Assert
        for signal in ["red", "yellow", "blue", "red_foreground", "red_text", "yellow_text", "blue_text"] {
            prop_assert!(theme.get(signal).and_then(|color| parse_hex(color)).is_some(), "{signal}");
        }
        prop_assert_eq!(&overridden[name], &hex(over));
    }
}

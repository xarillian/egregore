use super::*;
use proptest::prelude::*;
use proptest::sample::select;

/// Text out of the characters and pieces that links are made of.
fn terminal_text() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        3 => "[a-z0-9]{1,6}",
        3 => select(vec![" ", "/", ".", ":", "~", "$", "-", "(", ")", "[", "]", ",", "#", "%", "=", "\"", "é", "日"])
            .prop_map(str::to_owned),
        1 => select(vec!["https://", "file://", "mailto:", "../", "./", "~/", "$HOME/", "[::1]:80", "main.rs:4:2"])
            .prop_map(str::to_owned),
    ];
    prop::collection::vec(piece, 0..16).prop_map(|pieces| pieces.concat())
}

fn url() -> impl Strategy<Value = String> {
    (
        select(vec!["https", "http", "ftp"]),
        "[a-z][a-z0-9]{0,8}[.](com|ca|dev)",
        prop::option::of(1u16..),
        "(/[a-zA-Z0-9_~-]{1,8}){0,3}/?",
        prop::option::of("[a-z]{1,4}=[a-z0-9%&]{0,6}[a-z0-9]"),
    )
        .prop_map(|(scheme, host, port, path, query)| {
            let port = port.map_or(String::new(), |port| format!(":{port}"));
            let query = query.map_or(String::new(), |query| format!("/?{query}"));
            format!("{scheme}://{host}{port}{path}{query}")
        })
}

proptest! {
    #[test]
    fn a_link_is_the_same_from_every_character_in_it(text in terminal_text()) {
        for (at, _) in text.char_indices() {
            for find in [find, word] {
                // Execute
                let Some(link) = find(&text, at) else { continue };

                // Assert
                prop_assert!(link.contains(&at), "{link:?} is not at {at}");
                for (inside, _) in text[link.clone()].char_indices() {
                    prop_assert_eq!(find(&text, link.start + inside), Some(link.clone()));
                }
            }
        }
    }

    #[test]
    fn a_url_in_a_sentence_is_found_without_the_punctuation_around_it(
        url in url(),
        before in select(vec!["", "see ", "(", "<", "\"", "docs: ", "日本 "]),
        after in select(vec!["", " for more", ")", ">", "\"", ". Then", ", and", ") too", "。"]),
    ) {
        // Setup
        let text = format!("{before}{url}{after}");

        // Execute
        let link = find(&text, before.len()).map(|link| &text[link]);

        // Assert
        prop_assert_eq!(link, Some(url.as_str()));
    }

    #[test]
    fn a_position_after_a_path_splits_into_the_path_the_line_and_the_column(
        path in "(/|[.]{1,2}/|[a-z]+/)[a-z0-9_./-]{0,20}[a-z]",
        line in 1u32..,
        column in 1u32..,
        end in 1u32..,
        ends_a_sentence in any::<bool>(),
    ) {
        for (position, expected) in [
            (String::new(), None),
            (format!(":{line}"), Some((line, None))),
            (format!(":{line}:{column}"), Some((line, Some(column)))),
            (format!(":{line}-{end}"), Some((line, None))),
            (format!("#L{line}"), Some((line, None))),
            (format!("#L{line}-L{end}"), Some((line, None))),
        ] {
            // Setup
            let raw = format!("{path}{position}{}", if ends_a_sentence { "." } else { "" });

            // Execute
            let bare = without_suffix(&raw, true);

            // Assert
            prop_assert_eq!(bare, &path);
            prop_assert_eq!(place(&raw, bare), expected);
        }
    }

    #[test]
    fn a_percent_encoded_path_decodes_to_the_path(path in any::<String>(), escape_all in any::<bool>()) {
        // Setup
        let encoded: String = path
            .bytes()
            .map(|byte| {
                let plain = byte.is_ascii_alphanumeric() && !escape_all;
                if plain { char::from(byte).to_string() } else { format!("%{byte:02X}") }
            })
            .collect();

        // Execute
        let decoded = decode_file_url_path(&encoded);

        // Assert
        prop_assert_eq!(decoded, Some(path));
    }

    #[test]
    fn a_percent_sign_without_two_hex_digits_is_no_path(before in "[a-z/]{0,8}", escape in "[+-]?[0-9a-fg/]{0,2}") {
        // Setup
        prop_assume!(escape.len() < 2 || !escape.bytes().take(2).all(|byte| byte.is_ascii_hexdigit()));

        // Execute
        let decoded = decode_file_url_path(&format!("{before}%{escape}"));

        // Assert
        prop_assert_eq!(decoded, None);
    }
}

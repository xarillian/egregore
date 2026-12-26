//! The terminal of a pane, in the colors of the user's theme.

pub use ::terminal::{
    Cell, CellPosition, ClipboardWrites, CursorShape, Frame, Key, KeyPress, LinkScan, Mods, MouseAction, MouseButton,
    MouseEvent, OptionAsAlt, Rgb, SearchStep, Select, SelectionPositions, SizeReporter, Spans, TextRows, Theme,
    Underline, Vt,
};

/// The terminal colors from settings.json's theme.
pub fn theme() -> Theme {
    use crate::settings::rgb;
    let t = crate::settings::theme();
    let get = |k: &str| rgb(t.get(k).map(String::as_str).unwrap_or("#ff00ff"));
    let mut palette16 = [Rgb::default(); 16];
    for (i, c) in palette16.iter_mut().enumerate() {
        *c = get(&format!("ansi{i}"));
    }
    Theme {
        fg: get("terminal_foreground"),
        bg: get("background"),
        cursor: get("cursor"),
        selection_bg: get("selection"),
        palette16,
        minimum_contrast: crate::settings::get().minimum_contrast,
    }
}

pub fn new(cols: u16, rows: u16) -> Vt {
    Vt::new(cols, rows, &theme())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str, at: usize, _: LinkScan) -> Option<std::ops::Range<usize>> {
        crate::links::find(text, at)
    }

    #[test]
    fn links_follow_wrapped_lines() {
        let mut vt = new(20, 4);
        vt.write(b"go https://example.com/a/long/path ok");
        let hit = vt.link_at(5, 1, found).unwrap();
        assert_eq!(hit.target, "https://example.com/a/long/path");
        assert_eq!(hit.spans, vec![(0, 3, 19), (1, 0, 13)]);
        assert_eq!(vt.link_at(1, 0, found), None);
        assert_eq!(vt.link_at(16, 1, found), None);
    }

    #[test]
    fn links_wrapped_out_of_view_keep_their_whole_text() {
        let mut vt = new(10, 2);
        vt.write(b"https://example.com/abcdefgh");
        // Three rows of link on a two-row screen: the first scrolled away.
        let hit = vt.link_at(2, 0, found).unwrap();
        assert_eq!(hit.target, "https://example.com/abcdefgh");
        assert_eq!(hit.spans, vec![(0, 0, 9), (1, 0, 7)]);
    }

    #[test]
    fn links_join_lines_a_program_broke() {
        let mut vt = new(20, 4);
        // Broken by the program, as Claude Code does: a newline, then indentation.
        vt.write(b"  see /tmp/abc/de\r\n  fg/x.png ok");
        let whole = |text: &str, at: usize, _| {
            let range = crate::links::find(text, at)?;
            (&text[range.clone()] == "/tmp/abc/defg/x.png").then_some(range)
        };
        for (col, row) in [(8, 0), (3, 1)] {
            let hit = vt.link_at(col, row, whole).unwrap();
            assert_eq!(hit.target, "/tmp/abc/defg/x.png");
            assert_eq!(hit.spans, vec![(0, 6, 16), (1, 2, 9)]);
        }
        // A word ending the line above stays out of it.
        let mut vt = new(16, 4);
        vt.write(b"> I think when\r\n  /tmp/abc/de\r\n  fg/x.png ok");
        let hit = vt.link_at(3, 1, whole).unwrap();
        assert_eq!(hit.spans, vec![(1, 2, 12), (2, 2, 9)]);
        assert_eq!(vt.link_at(3, 2, whole).unwrap().target, "/tmp/abc/defg/x.png");
        let mut vt = new(20, 4);
        vt.write(b"  see /tmp/abc/de\r\n  fg/x.png ok");
        // What reads as a link on its own line keeps it unless the join is one.
        let unjoined = |text: &str, at: usize, scan| crate::links::find(text, at).filter(|_| scan == LinkScan::Plain);
        assert_eq!(vt.link_at(8, 0, unjoined).unwrap().target, "/tmp/abc/de");
        assert_eq!(vt.link_at(13, 1, whole), None);
    }

    #[test]
    fn a_resolved_join_wins_over_an_unresolved_match() {
        let mut vt = new(20, 4);
        vt.write(b"  see /tmp/abc/de\r\n  fg/x.png ok");
        let find = |text: &str, at, scan| {
            let range = crate::links::find(text, at)?;
            (scan == LinkScan::Unresolved || &text[range.clone()] == "/tmp/abc/defg/x.png").then_some(range)
        };
        assert_eq!(vt.link_at(8, 0, find).unwrap().target, "/tmp/abc/defg/x.png");
    }

    #[test]
    fn joined_lines_prefer_the_longest_link() {
        // Broken next to slashes: the first rows name folders that exist.
        let mut vt = new(15, 4);
        vt.write(b"  /Users/me/ab\r\n  /Workspace/o\r\n  /x.rs end");
        let exists = |text: &str, at: usize, _| {
            let range = crate::links::find(text, at)?;
            ["/Users/me/ab", "/Users/me/ab/Workspace/o", "/Users/me/ab/Workspace/o/x.rs"]
                .contains(&&text[range.clone()])
                .then_some(range)
        };
        for (col, row) in [(4, 0), (4, 1), (3, 2)] {
            assert_eq!(vt.link_at(col, row, exists).unwrap().target, "/Users/me/ab/Workspace/o/x.rs");
        }
    }

    #[test]
    fn only_rows_reaching_the_edge_join() {
        let exists = |text: &str, at: usize, _| {
            let range = crate::links::find(text, at)?;
            ["src/", "src/vt.rs", "/tmp/ab", "/tmp/ab/cd/x.png"].contains(&&text[range.clone()]).then_some(range)
        };
        // A folder an agent lists, its files below: not one path.
        let mut vt = new(30, 4);
        vt.write(b"src/\r\n  vt.rs");
        assert_eq!(vt.link_at(1, 0, exists), None);
        assert_eq!(vt.link_at(3, 1, exists), None);
        // A blank line ends what a program broke.
        let mut vt = new(11, 4);
        vt.write(b"see /tmp/ab\r\n\r\n/cd/x.png");
        assert_eq!(vt.link_at(6, 0, exists).unwrap().target, "/tmp/ab");
    }

    #[test]
    fn joined_lines_tell_find() {
        let mut vt = new(26, 4);
        vt.write(b"Visit https://example.com\r\n  and then run it");
        // Glued, the URL would take in the word below it.
        assert_eq!(vt.link_at(3, 1, found).unwrap().target, "https://example.comand");
        let unjoined = |text: &str, at: usize, scan| crate::links::find(text, at).filter(|_| scan == LinkScan::Plain);
        assert_eq!(vt.link_at(3, 1, unjoined), None);
        assert_eq!(vt.link_at(8, 0, unjoined).unwrap().target, "https://example.com");
    }

    #[test]
    fn find_last_sees_the_link_returned() {
        let mut vt = new(6, 4);
        vt.write(b"  xx/a\r\n  b");
        let seen = std::cell::RefCell::new(String::new());
        // Joined, a shorter link than the row's own: the row's wins.
        let find = |text: &str, at: usize, scan| {
            let range = if scan == LinkScan::Joined { at..at + 1 } else { crate::links::word(text, at)? };
            *seen.borrow_mut() = text[range.clone()].to_owned();
            Some(range)
        };
        assert_eq!(vt.link_at(3, 0, find).unwrap().target, "xx/a");
        assert_eq!(*seen.borrow(), "xx/a");
    }

    #[test]
    fn joins_that_leave_the_word_alone_skip_find() {
        let mut vt = new(13, 4);
        vt.write(b"one two three\r\nfour five six\r\nseven");
        let mut calls = Vec::new();
        assert_eq!(
            vt.link_at(6, 1, |_: &str, _, scan| {
                calls.push(scan);
                None
            }),
            None
        );
        assert_eq!(calls, [LinkScan::Plain, LinkScan::Unresolved]);
    }

    #[test]
    fn marked_links_open_their_uri() {
        let mut vt = new(30, 2);
        vt.write(b"see \x1b]8;;https://herdr.dev\x1b\\the docs\x1b]8;;\x1b\\ now");
        let hit = vt.link_at(6, 0, found).unwrap();
        assert_eq!(hit.target, "https://herdr.dev");
        assert_eq!(hit.spans, vec![(0, 4, 11)]);
        assert_eq!(vt.link_at(13, 0, found), None);
    }
}

//! Fuzzes the search for a link under the mouse.

#![no_main]

use libfuzzer_sys::fuzz_target;
use terminal::{Rgb, Theme, Vt};

fuzz_target!(|input: (&str, u8, u8)| {
    let (output, column, row) = input;
    let theme = Theme { fg: Rgb(255, 255, 255), bg: Rgb(0, 0, 0), cursor: Rgb(255, 255, 255), selection_bg: Rgb(0, 0, 255), palette16: [Rgb(0, 0, 0); 16], minimum_contrast: 1.0 };
    let mut vt = Vt::new(20, 6, &theme);
    vt.write(output.as_bytes());
    let (column, row) = (u16::from(column) % vt.cols, u16::from(row) % vt.rows);

    let link = vt.link_at(column, row, |text, at, _| {
        if text[at..].starts_with(' ') {
            return None;
        }
        let start = text[..at].rfind(' ').map_or(0, |space| space + 1);
        let end = text[at..].find(' ').map_or(text.len(), |space| at + space);
        Some(start..end)
    });

    if let Some(link) = link {
        let is_under_mouse = |&(y, first, last): &(u16, u16, u16)| y == row && (first..=last).contains(&column);
        assert!(link.spans.iter().any(is_under_mouse));
        assert!(link.spans.iter().all(|(row, first, last)| *row < vt.rows && first <= last && *last < vt.cols));
    }
});

//! Fuzzes the terminal on what a program writes.

#![no_main]

use libfuzzer_sys::fuzz_target;
use terminal::{CellPosition, Rgb, Theme, Vt};

fuzz_target!(|input: (&[u8], u8, u8, u8)| {
    let (output, columns, rows, split) = input;
    let theme = Theme { fg: Rgb(255, 255, 255), bg: Rgb(0, 0, 0), cursor: Rgb(255, 255, 255), selection_bg: Rgb(0, 0, 255), palette16: [Rgb(0, 0, 0); 16], minimum_contrast: 1.0 };
    let mut vt = Vt::new(20, 6, &theme);
    vt.start_search("a");
    let (first, second) = output.split_at(usize::from(split).min(output.len()));

    vt.write(first);
    vt.select_all();
    vt.resize(u16::from(columns), u16::from(rows), 8, 16);
    vt.write(second);

    let frame = vt.frame();
    assert_eq!(frame.rows.len(), usize::from(vt.rows));
    assert!(frame.rows.iter().all(|row| row.len() == usize::from(vt.cols.max(2))));
    for span in frame.search_spans {
        assert!(span.row < vt.rows && span.start <= span.end && span.end < vt.cols.max(2));
    }
    let total = vt.scrollbar().total;
    assert_eq!(vt.text_rows(0, total).total, total);
    if let Some(selection) = vt.selection_positions() {
        assert!([selection.start, selection.end].iter().all(|CellPosition { row, .. }| u64::from(*row) < total));
    }
    vt.selection_text();
});

//! Alacritty's recorded sessions, and the screens that Alacritty itself makes of them.

use std::fs;
use std::path::Path;

use vte::ansi::Processor;

use super::Term;
use super::cell::Cell;
use crate::color::{Rgb, Theme};
use crate::grid::{Dimensions, Grid};
use crate::index::{Column, Line};

#[test]
fn a_recorded_session_leaves_the_screen_that_alacritty_leaves() {
    let recordings = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recordings");
    let mut names: Vec<_> = fs::read_dir(recordings)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|kind| kind == "recording"))
        .collect();
    names.sort();
    assert_eq!(names.len(), 45);

    let wrong: Vec<String> = names
        .iter()
        .filter_map(|recording| {
            let expected = fs::read_to_string(recording.with_extension("screen")).unwrap();
            let (size, expected) = expected.split_once('\n').unwrap();
            let [columns, lines, history] = size.split(' ').map(|n| n.parse().unwrap()).collect::<Vec<usize>>()[..]
            else {
                panic!("{size}")
            };

            let screen = replay(&fs::read(recording).unwrap(), (lines, columns), history);

            let difference = screen.lines().zip(expected.lines()).find(|(ours, theirs)| ours != theirs);
            (screen != expected).then(|| format!("{}: {difference:#?}", recording.display()))
        })
        .collect();

    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn replay(recording: &[u8], size: (usize, usize), history: usize) -> String {
    let theme = Theme {
        fg: Rgb(255, 255, 255),
        bg: Rgb(0, 0, 0),
        cursor: Rgb(255, 255, 255),
        selection_bg: Rgb(0, 0, 255),
        palette16: [Rgb(0, 0, 0); 16],
        minimum_contrast: 1.0,
    };
    let mut term = Term::new(history, &size, &theme);
    Processor::<vte::ansi::StdSyncHandler>::new().advance(&mut term, recording);
    dump(term.grid())
}

/// The grid as text: a line for each row, then its styled runs.
fn dump(grid: &Grid<Cell>) -> String {
    let mut out = String::new();
    for line in (grid.topmost_line().0..=grid.bottommost_line().0).map(Line) {
        let row = &grid[line];
        let mut text = String::new();
        let mut runs: Vec<(usize, usize, String)> = Vec::new();
        for column in 0..grid.columns() {
            let cell = &row[Column(column)];
            cell.push_text(&mut text);
            let style = format!(
                "{:?} {:?} {:?} {:04x} {}",
                cell.fg,
                cell.bg,
                cell.underline_color(),
                cell.flags.bits(),
                cell.hyperlink().as_deref().unwrap_or("-")
            );
            match runs.last_mut() {
                Some((_, last, same)) if *same == style => *last = column,
                _ => runs.push((column, column, style)),
            }
        }
        out.push_str(&format!("|{}\n", text.trim_end()));
        for (first, last, style) in runs {
            if style != "Named(Foreground) Named(Background) None 0000 -" {
                out.push_str(&format!("  {first}-{last} {style}\n"));
            }
        }
    }
    out
}

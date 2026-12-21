//! A reply being written: its text and where the cursor sits in it.

/// Which way a key moves the cursor through a draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Caret {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
}

/// The text of a reply being written and the cursor, as a count of the characters before it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Draft {
    chars: Vec<char>,
    cursor: usize,
}

impl From<&str> for Draft {
    fn from(text: &str) -> Self {
        let chars: Vec<char> = text.chars().collect();
        Self { cursor: chars.len(), chars }
    }
}

impl Draft {
    pub(crate) fn text(&self) -> String {
        self.chars.iter().collect()
    }

    /// Puts `character` at the cursor and moves past it.
    pub(crate) fn insert(&mut self, character: char) {
        self.chars.insert(self.cursor, character);
        self.cursor += 1;
    }

    /// Removes the character before the cursor, as backspace does.
    pub(crate) fn erase(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.chars.remove(self.cursor);
        }
    }

    /// Removes the character under the cursor, as delete does.
    pub(crate) fn delete(&mut self) {
        if self.cursor < self.chars.len() {
            self.chars.remove(self.cursor);
        }
    }

    /// Moves the cursor `way`. Up and down keep its column on the rows the draft wraps to at `width`.
    pub(crate) fn move_caret(&mut self, way: Caret, width: usize) {
        self.cursor = match way {
            Caret::Left => self.cursor.saturating_sub(1),
            Caret::Right => (self.cursor + 1).min(self.chars.len()),
            Caret::Home => 0,
            Caret::End => self.chars.len(),
            Caret::Up | Caret::Down => self.vertical(way, width),
        };
    }

    /// Returns where the cursor lands a row up or down, or at the draft's start or end past its first or last row.
    fn vertical(&self, way: Caret, width: usize) -> usize {
        let rows = self.rows(width);
        let (row, column) = place(&rows, self.cursor);
        let target = match way {
            Caret::Up => match row.checked_sub(1) {
                Some(above) => above,
                None => return 0,
            },
            // Past the last row, the clamp below lands on the end of the draft.
            Caret::Left | Caret::Right | Caret::Home | Caret::End | Caret::Down => row + 1,
        };
        let start: usize = rows.iter().take(target).map(|text| text.chars().count()).sum();
        let last = rows.get(target).map_or(0, |text| text.chars().count().saturating_sub(1));
        (start + column.min(last)).min(self.chars.len())
    }

    /// Returns the draft wrapped to `width`, with a space after it for the cursor to sit on, and the cursor's row and
    /// column.
    pub(crate) fn rows_and_cursor(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let rows = self.rows(width);
        let at = place(&rows, self.cursor);
        (rows, at)
    }

    fn rows(&self, width: usize) -> Vec<String> {
        lines(&format!("{} ", self.text()), width)
    }
}

/// Returns the row and column of character `index` in `rows`.
fn place(rows: &[String], index: usize) -> (usize, usize) {
    let mut before = 0;
    for (row, text) in rows.iter().enumerate() {
        let count = text.chars().count();
        if index < before + count {
            return (row, index - before);
        }
        before += count;
    }
    (rows.len().saturating_sub(1), 0)
}

/// Splits `text` into rows of at most `width` characters, breaking after the last space that fits. Every character
/// stays, so the rows join back into `text`.
fn lines(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut line: Vec<char> = Vec::new();
    for character in text.chars() {
        line.push(character);
        if line.len() <= width {
            continue;
        }
        let cut = line.iter().take(width).rposition(|c| *c == ' ').map_or(width, |space| space + 1);
        let rest = line.split_off(cut);
        lines.push(line.into_iter().collect());
        line = rest;
    }
    lines.push(line.into_iter().collect());
    lines
}

#[cfg(test)]
mod tests {
    use super::{Caret, Draft, lines};

    #[test]
    fn rows_break_between_words_and_keep_every_space() {
        // Execute
        let rows = lines("hello world, again ", 7);

        // Assert
        assert_eq!(rows, ["hello ", "world, ", "again "]);
    }

    #[test]
    fn typing_and_erasing_happen_at_the_cursor() {
        // Setup
        let mut draft = Draft::from("helo");

        // Execute
        draft.move_caret(Caret::Left, 80);
        draft.insert('l');
        draft.move_caret(Caret::Home, 80);
        draft.delete();
        draft.move_caret(Caret::End, 80);
        draft.erase();

        // Assert
        assert_eq!(draft.text(), "ell");
    }

    #[test]
    fn up_and_down_keep_the_column_across_wrapped_rows() {
        // Setup
        let mut draft = Draft::from("abcdef ghijkl mn");

        // Execute
        draft.move_caret(Caret::Up, 7);
        let one_up = draft.rows_and_cursor(7).1;
        draft.move_caret(Caret::Up, 7);
        let two_up = draft.rows_and_cursor(7).1;
        draft.move_caret(Caret::Up, 7);
        let past_top = draft.rows_and_cursor(7).1;
        draft.move_caret(Caret::Down, 7);
        draft.insert('X');

        // Assert
        assert_eq!((one_up, two_up, past_top), ((1, 2), (0, 2), (0, 0)));
        assert_eq!(draft.text(), "abcdef Xghijkl mn");
    }

    #[test]
    fn the_cursor_sits_at_the_start_of_the_row_it_wrapped_onto() {
        // Setup
        let mut draft = Draft::from("abcdef ghijkl mn");

        // Execute
        draft.move_caret(Caret::Home, 7);
        let start = draft.rows_and_cursor(7).1;
        draft.move_caret(Caret::Down, 7);
        let row_two = draft.rows_and_cursor(7).1;
        draft.move_caret(Caret::Down, 7);
        draft.move_caret(Caret::Down, 7);
        let past_bottom = draft.rows_and_cursor(7).1;

        // Assert
        assert_eq!((start, row_two, past_bottom), ((0, 0), (1, 0), (2, 2)));
    }

    #[test]
    fn keys_at_the_edges_of_the_draft_change_nothing() {
        // Setup
        let mut draft = Draft::from("ab");

        // Execute
        draft.delete();
        draft.move_caret(Caret::Right, 80);
        let at_end = draft.rows_and_cursor(80).1;
        draft.move_caret(Caret::Home, 80);
        draft.erase();
        draft.move_caret(Caret::Left, 80);
        draft.move_caret(Caret::Right, 80);
        let one_in = draft.rows_and_cursor(80).1;

        // Assert
        assert_eq!(draft.text(), "ab");
        assert_eq!((at_end, one_in), ((0, 2), (0, 1)));
    }
}

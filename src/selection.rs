//! A range of laid-out rows a reader selected.

use std::ops::Range;

use crate::document::Document;

/// The text a reader selected between two points of a laid-out document.
///
/// A point is a row and a column in that row's plain text, both counted from
/// zero, so a selection survives scrolling: it names rows, not the window that
/// showed them. [`Selection::text`] reads the rows back through
/// [`Document::row_text`], which means it copies exactly what was painted, and
/// a selection drawn backwards copies the same text as the same range drawn
/// forwards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    anchor: (usize, usize),
    cursor: (usize, usize),
}

impl Selection {
    /// A selection starting at `row`, `column`.
    pub fn new(row: usize, column: usize) -> Self {
        Self {
            anchor: (row, column),
            cursor: (row, column),
        }
    }

    /// Move the far end of the selection, keeping the anchor where it started.
    pub fn extend(&mut self, row: usize, column: usize) {
        self.cursor = (row, column);
    }

    /// The anchor, where the selection started.
    pub fn anchor(&self) -> (usize, usize) {
        self.anchor
    }

    /// The moving end of the selection.
    pub fn cursor(&self) -> (usize, usize) {
        self.cursor
    }

    /// Whether both ends sit on the same point, which selects nothing.
    pub fn is_empty(&self) -> bool {
        self.anchor == self.cursor
    }

    /// Every row the selection touches, from the first to the last. The range
    /// is empty when the selection is.
    pub fn rows(&self) -> Range<usize> {
        if self.is_empty() {
            let row = self.anchor.0;
            return row..row;
        }
        let (start, end) = self.ordered();
        start.0..end.0 + 1
    }

    /// The selected text laid out at `width`.
    ///
    /// The first row contributes from the anchor column on, the rows between
    /// contribute whole, and the last row stops at the cursor column. A column
    /// past the end of its row clamps, so a click beyond a short line still
    /// copies that line rather than nothing.
    pub fn text(&self, document: &mut Document, width: u16) -> String {
        if self.is_empty() {
            return String::new();
        }
        let (start, end) = self.ordered();
        let mut lines = Vec::new();
        for row in start.0..=end.0 {
            let Some(text) = document.row_text(row, width) else {
                break;
            };
            let characters: Vec<char> = text.chars().collect();
            let from = if row == start.0 { start.1 } else { 0 };
            let to = if row == end.0 {
                end.1
            } else {
                characters.len()
            };
            let to = to.min(characters.len());
            let from = from.min(to);
            lines.push(characters[from..to].iter().collect::<String>());
        }
        lines.join("\n")
    }

    /// The two ends sorted, earliest first.
    fn ordered(&self) -> ((usize, usize), (usize, usize)) {
        if self.anchor <= self.cursor {
            (self.anchor, self.cursor)
        } else {
            (self.cursor, self.anchor)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Document;

    fn document() -> Document {
        let mut document = Document::new();
        document.push_text("hello world");
        document.push_text("second line");
        document.push_text("third");
        document
    }

    // Each case names the two ends, which may be drawn in either direction, and
    // the text the reader meant to copy.
    #[test]
    fn a_selection_copies_the_rows_between_its_ends() {
        let cases = [
            ((0, 0), (0, 5), "hello"),
            ((0, 5), (0, 0), "hello"),
            ((0, 1), (2, 2), "ello world\nsecond line\nth"),
            ((2, 2), (0, 1), "ello world\nsecond line\nth"),
            ((1, 0), (1, 19), "second line"),
            ((0, 0), (0, 0), ""),
        ];
        let mut document = document();
        for (anchor, cursor, expected) in cases {
            let mut selection = Selection::new(anchor.0, anchor.1);
            selection.extend(cursor.0, cursor.1);
            assert_eq!(
                selection.text(&mut document, 40),
                expected,
                "{anchor:?} to {cursor:?}"
            );
        }
    }

    #[test]
    fn a_selection_touches_the_rows_its_ends_span() {
        let mut selection = Selection::new(1, 0);
        assert_eq!(selection.rows(), 1..1);
        assert!(selection.is_empty());

        selection.extend(3, 2);
        assert_eq!(selection.rows(), 1..4);
        assert!(!selection.is_empty());

        selection.extend(0, 0);
        assert_eq!(selection.rows(), 0..2);
    }
}

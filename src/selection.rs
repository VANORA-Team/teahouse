//! A range of laid-out rows a reader selected.

use std::ops::Range;

use ratatui::{buffer::Buffer, layout::Rect, style::Style};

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

    /// The source behind the rows the selection touches.
    ///
    /// This is the "copy as Markdown" counterpart to [`Selection::text`]: the
    /// rows are handed to [`Document::source_of`], so a Markdown row answers
    /// with the source it was rendered from, markers and all, and a text row
    /// with the line it wraps. The rows are named whole by the range, which
    /// means a selection over part of a wrapped paragraph copies that
    /// paragraph once.
    pub fn source(&self, document: &mut Document, width: u16) -> String {
        document.source_of(self.rows(), width)
    }

    /// The columns the selection highlights, one entry per row it touches.
    ///
    /// The columns count characters of the row's plain text, the same unit
    /// [`Selection::text`] copies in, so a highlight and a copy agree.
    pub fn spans(&self, document: &mut Document, width: u16) -> Vec<(usize, Range<usize>)> {
        if self.is_empty() {
            return Vec::new();
        }
        let (start, end) = self.ordered();
        let mut spans = Vec::new();
        for row in start.0..=end.0 {
            let Some(text) = document.row_text(row, width) else {
                break;
            };
            let len = text.chars().count();
            let from = if row == start.0 { start.1.min(len) } else { 0 };
            let to = if row == end.0 { end.1.min(len) } else { len };
            spans.push((row, from.min(to)..to));
        }
        spans
    }

    /// Paint the selection over the rows a window shows.
    ///
    /// `window` is where the viewport sits and `offset` is the document row it
    /// starts at, which is what a scrolled caller already tracks; rows outside
    /// the window are left alone. Columns are clipped to the window, so a
    /// wrapped row never writes past its rectangle.
    pub fn paint(
        &self,
        document: &mut Document,
        width: u16,
        window: Rect,
        offset: usize,
        buffer: &mut Buffer,
        style: Style,
    ) {
        for (row, columns) in self.spans(document, width) {
            if row < offset || row >= offset + usize::from(window.height) {
                continue;
            }
            let y = window.y + u16::try_from(row - offset).unwrap_or_default();
            for column in columns {
                let x = window
                    .x
                    .saturating_add(u16::try_from(column).unwrap_or(u16::MAX));
                if x < window.right() {
                    buffer[(x, y)].set_style(style);
                }
            }
        }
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

    // The columns a highlight covers are the columns a copy takes, so the two
    // cannot drift apart when a row is short or the ends are drawn backwards.
    #[test]
    fn a_selection_highlights_the_same_columns_it_copies() {
        let mut document = document();
        let mut selection = Selection::new(0, 1);
        selection.extend(2, 19);
        assert_eq!(
            selection.spans(&mut document, 40),
            vec![(0, 1..11), (1, 0..11), (2, 0..5)]
        );

        let mut backwards = Selection::new(2, 19);
        backwards.extend(0, 1);
        assert_eq!(
            backwards.spans(&mut document, 40),
            vec![(0, 1..11), (1, 0..11), (2, 0..5)]
        );

        assert!(Selection::new(1, 2).spans(&mut document, 40).is_empty());
    }

    #[test]
    fn painting_marks_the_window_cells_the_selection_covers() {
        use ratatui::{buffer::Buffer, layout::Rect, style::Color};

        let mut document = document();
        let mut selection = Selection::new(0, 2);
        selection.extend(0, 5);
        let window = Rect::new(1, 1, 12, 2);
        let mut buffer = Buffer::empty(Rect::new(0, 0, 16, 4));
        let mark = Style::default().fg(Color::Red);

        selection.paint(&mut document, 40, window, 0, &mut buffer, mark);
        for x in 3..6 {
            assert_eq!(buffer[(x, 1)].style().fg, Some(Color::Red), "column {x}");
        }
        assert_ne!(
            buffer[(2, 1)].style().fg,
            Some(Color::Red),
            "before the anchor"
        );
        assert_ne!(
            buffer[(6, 1)].style().fg,
            Some(Color::Red),
            "after the cursor"
        );

        // A window narrower than the highlight clips it.
        let mut clipped = Buffer::empty(Rect::new(0, 0, 16, 4));
        selection.paint(
            &mut document,
            40,
            Rect::new(1, 1, 3, 1),
            0,
            &mut clipped,
            mark,
        );
        assert_eq!(clipped[(3, 1)].style().fg, Some(Color::Red), "inside");
        assert_ne!(
            clipped[(4, 1)].style().fg,
            Some(Color::Red),
            "past the window's right edge"
        );

        // A one-row window shows one document row: offset 0 shows row 0,
        // whose highlight runs across the window, and offset 1 shows row 1,
        // which stops at its second column.
        let narrow = Rect::new(1, 1, 12, 1);
        let mut tall = Selection::new(0, 0);
        tall.extend(1, 2);

        let mut top = Buffer::empty(Rect::new(0, 0, 16, 4));
        tall.paint(&mut document, 40, narrow, 0, &mut top, mark);
        assert_eq!(top[(5, 1)].style().fg, Some(Color::Red), "row 0 is showing");

        let mut scrolled = Buffer::empty(Rect::new(0, 0, 16, 4));
        tall.paint(&mut document, 40, narrow, 1, &mut scrolled, mark);
        assert_eq!(
            scrolled[(1, 1)].style().fg,
            Some(Color::Red),
            "row 1 starts at the window top"
        );
        assert_ne!(
            scrolled[(5, 1)].style().fg,
            Some(Color::Red),
            "row 1 stops at its cursor column"
        );
    }

    #[test]
    fn a_selection_copies_the_source_as_well_as_the_text() {
        let mut document = Document::new();
        document.push_markdown("**bold** text and [a link](https://example.com)");
        let mut selection = Selection::new(0, 0);
        selection.extend(0, 4);
        assert_eq!(selection.text(&mut document, 40), "bold");
        assert_eq!(
            selection.source(&mut document, 40),
            "**bold** text and [a link](https://example.com)",
            "the row answers with its own source"
        );
    }
}

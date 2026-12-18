//! A range of laid-out rows a reader selected.

use std::ops::Range;

use ratatui::{buffer::Buffer, layout::Rect, style::Style};
use unicode_segmentation::UnicodeSegmentation;

use crate::{document::Document, text::grapheme_width};

/// The text a reader selected between two points of a laid-out document.
///
/// A point is a row and a zero-based character column in that row's plain text.
/// Endpoints inside a grapheme expand to its complete boundary, so copying never
/// splits a cluster. A selection survives scrolling because it names rows, not
/// the window that showed them. [`Selection::text`] reads the rows back through
/// [`Document::row_text`], and a selection drawn backwards copies the same text
/// as the same range drawn forwards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    anchor: (usize, usize),
    cursor: (usize, usize),
}

#[derive(Clone, Copy, Debug)]
struct Boundary {
    byte: usize,
    character: usize,
    column: usize,
}

#[derive(Clone, Copy)]
enum Bias {
    Start,
    End,
}

/// Resolve a character column to a complete grapheme boundary.
///
/// Start endpoints round down and end endpoints round up when they fall inside
/// a grapheme. The display column is carried alongside the text position so
/// painting can use the same selection without slicing a cluster.
fn boundary(text: &str, column: usize, bias: Bias) -> Boundary {
    let mut character: usize = 0;
    let mut display: usize = 0;
    for (index, grapheme) in text.grapheme_indices(true) {
        if column == character {
            return Boundary {
                byte: index,
                character,
                column: display,
            };
        }
        let next_character = character.saturating_add(grapheme.chars().count());
        let next_display = display.saturating_add(grapheme_width(grapheme));
        if column < next_character {
            return match bias {
                Bias::Start => Boundary {
                    byte: index,
                    character,
                    column: display,
                },
                Bias::End => Boundary {
                    byte: index + grapheme.len(),
                    character: next_character,
                    column: next_display,
                },
            };
        }
        character = next_character;
        display = next_display;
        if column == character {
            return Boundary {
                byte: index + grapheme.len(),
                character,
                column: display,
            };
        }
    }
    Boundary {
        byte: text.len(),
        character,
        column: display,
    }
}

struct RowSelection {
    row: usize,
    text: String,
    bytes: Range<usize>,
    characters: Range<usize>,
    cells: Range<usize>,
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
    /// The first row contributes from the anchor character column on, the rows
    /// between contribute whole, and the last row stops at the cursor character
    /// column. Endpoints inside a grapheme expand to its complete boundary, and
    /// a column past the end of its row clamps to the row's end.
    pub fn text(&self, document: &mut Document, width: u16) -> String {
        self.selected_rows(document, width)
            .into_iter()
            .map(|row| row.text[row.bytes].to_owned())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Map the selection to text, character and display-cell ranges for each
    /// row. All three views come from one pair of grapheme-safe endpoints.
    fn selected_rows(&self, document: &mut Document, width: u16) -> Vec<RowSelection> {
        if self.is_empty() {
            return Vec::new();
        }
        let (start, end) = self.ordered();
        let mut selected = Vec::new();
        for row in start.0..=end.0 {
            let Some(text) = document.row_text(row, width) else {
                break;
            };
            let from = boundary(&text, if row == start.0 { start.1 } else { 0 }, Bias::Start);
            let to = boundary(
                &text,
                if row == end.0 { end.1 } else { usize::MAX },
                Bias::End,
            );
            selected.push(RowSelection {
                row,
                bytes: from.byte.min(to.byte)..to.byte,
                characters: from.character.min(to.character)..to.character,
                cells: from.column.min(to.column)..to.column,
                text,
            });
        }
        selected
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

    /// The character columns the selection highlights, one entry per row it
    /// touches. These are the same text units used by [`Selection::text`];
    /// [`Selection::paint`] translates them to display cells.
    pub fn spans(&self, document: &mut Document, width: u16) -> Vec<(usize, Range<usize>)> {
        self.selected_rows(document, width)
            .into_iter()
            .map(|row| (row.row, row.characters))
            .collect()
    }

    /// Paint the selection over the rows a window shows.
    ///
    /// `window` is where the viewport sits and `offset` is the document row it
    /// starts at, which is what a scrolled caller already tracks; rows outside
    /// the window are left alone. Character ranges are translated to display
    /// cells using each grapheme's width, then clipped to the window.
    pub fn paint(
        &self,
        document: &mut Document,
        width: u16,
        window: Rect,
        offset: usize,
        buffer: &mut Buffer,
        style: Style,
    ) {
        for selected in self.selected_rows(document, width) {
            if selected.row < offset || selected.row >= offset + usize::from(window.height) {
                continue;
            }
            let y = window
                .y
                .saturating_add(u16::try_from(selected.row - offset).unwrap_or_default());
            for column in selected.cells {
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
    fn ending_at_the_start_of_a_row_adds_no_character_from_that_row() {
        let mut document = Document::new();
        document.push_text("ab\ncd");
        let mut selection = Selection::new(0, 1);
        selection.extend(1, 0);
        assert_eq!(selection.text(&mut document, 20), "b\n");
        assert_eq!(
            selection.spans(&mut document, 20),
            vec![(0, 1..2), (1, 0..0)]
        );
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
    fn wide_columns_highlight_the_cells_they_occupy() {
        use ratatui::{buffer::Buffer, layout::Rect, style::Color};

        let mut document = Document::new();
        document.push_text("界x");
        let mut selection = Selection::new(0, 1);
        selection.extend(0, 2);
        assert_eq!(selection.text(&mut document, 20), "x");
        assert_eq!(selection.spans(&mut document, 20), vec![(0, 1..2)]);

        let mut buffer = Buffer::empty(Rect::new(0, 0, 4, 1));
        buffer.set_string(0, 0, "界x", Style::default());
        selection.paint(
            &mut document,
            20,
            Rect::new(0, 0, 4, 1),
            0,
            &mut buffer,
            Style::default().fg(Color::Red),
        );
        assert_eq!(buffer[(2, 0)].style().fg, Some(Color::Red));
        assert_ne!(buffer[(1, 0)].style().fg, Some(Color::Red));

        let mut whole = Selection::new(0, 0);
        whole.extend(0, 1);
        assert_eq!(whole.text(&mut document, 20), "界");
        assert_eq!(whole.spans(&mut document, 20), vec![(0, 0..1)]);
    }

    #[test]
    fn selection_endpoints_never_split_a_joined_grapheme() {
        let mut document = Document::new();
        document.push_text("a👩‍💻b");
        let mut selection = Selection::new(0, 1);
        selection.extend(0, 3);
        assert_eq!(selection.text(&mut document, 20), "👩‍💻");
        assert_eq!(selection.spans(&mut document, 20), vec![(0, 1..4)]);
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

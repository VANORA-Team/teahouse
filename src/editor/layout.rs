//! Grapheme wrapping and caret geometry for editors and custom text inputs.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use crate::text::grapheme_width;

/// Where a caret goes at a newline or the end of text when its row is full.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FullWidthCaret {
    /// Keep the caret at the end of its row. The painter can clamp the column
    /// to the last visible cell, as [`super::Editor`] does.
    EndOfRow,
    /// Put the caret at column zero of the next row. Add an empty row if this
    /// happens at the end of the text.
    NextRow,
}

/// Wrapped source rows and caret positions for a host-owned string. The host
/// can paint the rows and keep its own caret, edit history and input policy.
///
/// ```
/// use teahouse::editor::{EditorLayout, FullWidthCaret};
/// use teahouse::text::grapheme_width;
///
/// let draft = String::from("\t日a");
/// let layout = EditorLayout::with_grapheme_width(&draft, 4, FullWidthCaret::NextRow, |g| {
///     if g == "\t" { 1 } else { grapheme_width(g) }
/// });
/// assert_eq!(layout.lines().collect::<Vec<_>>(), ["\t日a", ""]);
/// assert_eq!(layout.caret_position(3), (1, 0));
/// ```
pub struct EditorLayout<'a> {
    text: &'a str,
    ranges: Vec<Range<usize>>,
    positions: Vec<(usize, usize)>,
}

impl<'a> EditorLayout<'a> {
    /// Use the default editor's widths and [`FullWidthCaret::EndOfRow`].
    pub fn new(text: &'a str, width: usize) -> Self {
        let width = width.max(1);
        Self::with_grapheme_width(text, width, FullWidthCaret::EndOfRow, |g| {
            display(g, width).1
        })
    }

    /// Wrap at `width` columns (at least one) using the cell width supplied by
    /// the host for each extended grapheme. LF is a hard break and is omitted
    /// from the lines. A wide grapheme takes a row even if it exceeds `width`.
    /// The returned lines borrow the original text so the host can apply its
    /// own display transformations, such as expanding tabs.
    pub fn with_grapheme_width(
        text: &'a str,
        width: usize,
        full_width_caret: FullWidthCaret,
        measure: impl FnMut(&str) -> usize,
    ) -> Self {
        let mut ranges = Vec::new();
        let mut positions = Vec::new();
        wrap(
            text,
            width.max(1),
            full_width_caret,
            measure,
            &mut ranges,
            |row, column| positions.push((row, column)),
        );
        Self {
            text,
            ranges,
            positions,
        }
    }

    /// The raw source slices of the visual rows, in display order.
    pub fn lines(&self) -> impl ExactSizeIterator<Item = &'a str> + '_ {
        self.ranges.iter().map(|range| &self.text[range.clone()])
    }

    /// The UTF-8 byte ranges of the visual rows in the source text.
    pub fn row_ranges(&self) -> &[Range<usize>] {
        &self.ranges
    }

    /// Zero-based `(row, column)` positions indexed by grapheme, with one
    /// extra position for the end of the text. A soft break before a grapheme
    /// places its caret on the following row.
    pub fn cursor_positions(&self) -> &[(usize, usize)] {
        &self.positions
    }

    /// The `(row, column)` of a grapheme index, clamped to the end of the text.
    pub fn caret_position(&self, grapheme: usize) -> (usize, usize) {
        self.positions[grapheme.min(self.positions.len() - 1)]
    }

    /// Take ownership of the [`Self::cursor_positions`] without copying them.
    pub fn into_cursor_positions(self) -> Vec<(usize, usize)> {
        self.positions
    }
}

// A narrow viewport still needs a visible, addressable cell for each cluster.
pub(super) fn display(grapheme: &str, width: usize) -> (&str, usize) {
    let cells = grapheme_width(grapheme);
    if grapheme == "\t" {
        let spaces = cells.min(width);
        (&"   "[..spaces], spaces)
    } else if cells == 0 || cells > width {
        ("�", 1)
    } else {
        (grapheme, cells)
    }
}

fn wrap(
    text: &str,
    width: usize,
    full_width_caret: FullWidthCaret,
    mut measure: impl FnMut(&str) -> usize,
    ranges: &mut Vec<Range<usize>>,
    mut position: impl FnMut(usize, usize),
) {
    let mut start = 0;
    let mut column = 0usize;
    for (index, grapheme) in text.grapheme_indices(true) {
        if grapheme == "\n" {
            if full_width_caret == FullWidthCaret::NextRow && column >= width {
                position(ranges.len() + 1, 0);
            } else {
                position(ranges.len(), column);
            }
            ranges.push(start..index);
            start = index + grapheme.len();
            column = 0;
            continue;
        }
        let cells = measure(grapheme);
        if column > 0 && column.saturating_add(cells) > width {
            ranges.push(start..index);
            start = index;
            column = 0;
        }
        position(ranges.len(), column);
        column = column.saturating_add(cells);
    }
    ranges.push(start..text.len());
    if full_width_caret == FullWidthCaret::NextRow && column >= width {
        position(ranges.len(), 0);
        ranges.push(text.len()..text.len());
    } else {
        position(ranges.len() - 1, column);
    }
}

// The editor caches only row ranges and scans a single row for cell positions.
// A host with grapheme-indexed carets can opt into collecting every position.
#[derive(Default)]
pub(super) struct Rows {
    pub(super) width: usize,
    pub(super) ranges: Vec<Range<usize>>,
}

impl Rows {
    pub(super) fn invalidate(&mut self) {
        self.ranges.clear();
    }

    pub(super) fn reflow(&mut self, text: &str, width: usize) {
        let width = width.max(1);
        if self.width == width && !self.ranges.is_empty() {
            return;
        }
        self.width = width;
        self.ranges.clear();
        wrap(
            text,
            width,
            FullWidthCaret::EndOfRow,
            |g| display(g, width).1,
            &mut self.ranges,
            |_, _| {},
        );
    }

    pub(super) fn row_at(&self, position: usize) -> usize {
        self.ranges.partition_point(|range| range.start <= position) - 1
    }

    pub(super) fn column_at(&self, text: &str, row: usize, position: usize) -> usize {
        text[self.ranges[row].start..position]
            .graphemes(true)
            .map(|g| display(g, self.width).1)
            .sum()
    }

    pub(super) fn hit(&self, text: &str, row: usize, column: usize) -> usize {
        let Some(range) = self.ranges.get(row) else {
            return text.len();
        };
        let mut x = 0;
        let mut last = range.start;
        for (index, g) in text[range.clone()].grapheme_indices(true) {
            last = range.start + index;
            x += display(g, self.width).1;
            if column < x {
                return last;
            }
        }
        // A soft break is the next row's first position. Stay on this row
        // when a click or vertical move overshoots its last cell.
        if self
            .ranges
            .get(row + 1)
            .is_some_and(|next| next.start == range.end)
        {
            last
        } else {
            range.end
        }
    }
}

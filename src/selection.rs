//! Grapheme-safe visual and source-bound document selection.

use std::ops::Range;

use ratatui::{buffer::Buffer, layout::Rect, style::Style};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    document::{BlockKey, Document, MappedRow},
    markdown::{RowMapping, SourceSpan},
};

/// The text a reader selected between two points in a document.
///
/// [`Selection::from_document`] binds display columns to the document's
/// source. The selection follows that source across wrapping, scrolling and
/// append. Incompatible replacements of selected blocks invalidate the range.
/// [`Selection::new`] is for callers that want to keep visual row and
/// character coordinates across operations on the layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    anchor: (usize, usize),
    cursor: (usize, usize),
    source: Option<SourceSelection>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SourcePoint {
    block: BlockKey,
    revision: u64,
    // A caret inside a wide grapheme expands outwards when it becomes an
    // endpoint. A caret between graphemes is a single byte boundary.
    boundary: Range<usize>,
}

impl SourcePoint {
    fn at(document: &mut Document, row: usize, column: usize, width: u16) -> Option<(usize, Self)> {
        let anchor = document.anchor_at(row, width)?;
        let index = document.index_of_block(anchor.block())?;
        let mapping = document.row_mapping(row, width)?;
        let mut spans = mapping
            .columns
            .iter()
            .filter(|span| span.copy && !span.source.is_empty());
        let mut byte = anchor.source().source.start;
        let boundary = loop {
            let Some(span) = spans.next() else {
                break byte..byte;
            };
            if column <= span.columns.start {
                break span.source.start..span.source.start;
            }
            if column < span.columns.end {
                let glyph = span
                    .glyph_at(column)
                    .expect("the span contains this column");
                break if column == glyph.columns.start {
                    glyph.source.start..glyph.source.start
                } else {
                    glyph.source
                };
            }
            byte = span.source.end;
        };
        Some((
            index,
            Self {
                block: anchor.block().clone(),
                revision: anchor.source_revision(),
                boundary,
            },
        ))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SourceSlice {
    revision: u64,
    bytes: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SourceSelection {
    anchor: SourcePoint,
    first: usize,
    // Save the revisions and selected extents of the intervening blocks as
    // well. Replacing an offscreen block cannot silently change what is copied.
    slices: Vec<SourceSlice>,
}

impl SourceSelection {
    fn is_valid(&self, document: &Document) -> bool {
        document
            .index_of_block(&self.anchor.block)
            .is_some_and(|index| {
                document.block_source_revision(index) == Some(self.anchor.revision)
            })
            && self.slices.iter().enumerate().all(|(offset, slice)| {
                document.block_source_revision(self.first + offset) == Some(slice.revision)
            })
    }

    fn visit_rows(
        &self,
        document: &mut Document,
        width: u16,
        window: Option<Range<usize>>,
        mut visit: impl FnMut(MappedRow<'_>, &Range<usize>),
    ) {
        if self.slices.is_empty() || !self.is_valid(document) {
            return;
        }
        let blocks = self.first..self.first + self.slices.len();
        document.visit_mapped_rows(blocks, window, width, |row| {
            let bytes = &self.slices[row.block - self.first].bytes;
            visit(row, bytes);
        });
    }
}

#[derive(Clone, Copy)]
struct Boundary {
    byte: usize,
    character: usize,
}

/// Resolve a character column to a complete grapheme boundary. Start points
/// round down and end points round up inside a grapheme.
fn boundary(text: &str, column: usize, end: bool) -> Boundary {
    let mut character = 0;
    for (byte, grapheme) in text.grapheme_indices(true) {
        let next = character + grapheme.chars().count();
        if column < next {
            return if end && column > character {
                Boundary {
                    byte: byte + grapheme.len(),
                    character: next,
                }
            } else {
                Boundary { byte, character }
            };
        }
        character = next;
    }
    Boundary {
        byte: text.len(),
        character,
    }
}

fn overlap(a: &Range<usize>, b: &Range<usize>) -> Range<usize> {
    a.start.max(b.start)..a.end.min(b.end)
}

fn selected_spans<'a>(
    mapping: &'a RowMapping,
    range: &'a Range<usize>,
    clip: fn(&SourceSpan, &Range<usize>) -> Option<SourceSpan>,
) -> impl Iterator<Item = SourceSpan> + 'a {
    mapping
        .columns
        .iter()
        .filter(|span| span.copy)
        .filter_map(move |span| clip(span, range))
}

fn character_spans(
    result: &mut Vec<(usize, Range<usize>)>,
    row: usize,
    text: &str,
    spans: impl Iterator<Item = SourceSpan>,
) {
    let mut byte = 0;
    let mut character = 0;
    for span in spans {
        let start = character + text[byte..span.bytes.start].chars().count();
        character = start + text[span.bytes.clone()].chars().count();
        byte = span.bytes.end;
        if let Some((_, previous)) = result
            .last_mut()
            .filter(|(r, range)| *r == row && range.end == start)
        {
            previous.end = character;
        } else {
            result.push((row, start..character));
        }
    }
}

fn row_source_bounds(mapping: &RowMapping) -> Option<Range<usize>> {
    let mut copyable = mapping.columns.iter().filter(|span| span.copy);
    if let Some(first) = copyable.next() {
        Some(first.source.start..copyable.next_back().unwrap_or(first).source.end)
    } else {
        Some(mapping.columns.first()?.source.start..mapping.columns.last()?.source.end)
    }
}

fn push_selected_join(
    out: &mut String,
    join: Option<&str>,
    source: &str,
    gap: Range<usize>,
    bytes: &Range<usize>,
    both_rows_selected: bool,
) {
    let separator = join.unwrap_or("\n");
    if separator.is_empty() {
        return;
    }
    // A display boundary may have moved into a soft wrap since selection.
    // Copy only the selected part of the whitespace dropped at that wrap.
    if let Some(offset) = source.get(gap.clone()).and_then(|gap| gap.find(separator)) {
        let start = gap.start + offset;
        let selected = overlap(&(start..start + separator.len()), bytes);
        if !selected.is_empty() {
            out.push_str(&source[selected]);
        }
    } else if both_rows_selected {
        // Transformed content can map several display rows to one source
        // construct. Use the renderer's separator for those rows.
        out.push_str(separator);
    }
}

impl Selection {
    /// A visual selection starting at `row` and zero-based character `column`.
    /// Visual endpoints are interpreted at the width given to each operation.
    pub fn new(row: usize, column: usize) -> Self {
        Self {
            anchor: (row, column),
            cursor: (row, column),
            source: None,
        }
    }

    /// Start a source-bound selection at a zero-based document row and display
    /// column. Endpoints inside a wide grapheme include the whole grapheme.
    /// Returns `None` when the row is absent. Use the same document when
    /// extending, copying or painting the selection.
    pub fn from_document(
        document: &mut Document,
        row: usize,
        column: usize,
        width: u16,
    ) -> Option<Self> {
        let (first, anchor) = SourcePoint::at(document, row, column, width)?;
        Some(Self {
            source: Some(SourceSelection {
                anchor,
                first,
                slices: Vec::new(),
            }),
            ..Self::new(row, column)
        })
    }

    /// Move the far end of a source-bound selection to a document row and
    /// display column in the current layout. Returns `false` for an absent
    /// row, an invalidated selection or a selection created with [`Self::new`].
    pub fn extend_in_document(
        &mut self,
        document: &mut Document,
        row: usize,
        column: usize,
        width: u16,
    ) -> bool {
        let Some(source) = self
            .source
            .as_mut()
            .filter(|source| source.is_valid(document))
        else {
            return false;
        };
        let Some((cursor_index, cursor)) = SourcePoint::at(document, row, column, width) else {
            return false;
        };
        let anchor_index = document
            .index_of_block(&source.anchor.block)
            .expect("validated anchor");
        let point = |index, bytes: &Range<usize>| (index, bytes.start, bytes.end);
        let anchor = point(anchor_index, &source.anchor.boundary);
        let cursor = point(cursor_index, &cursor.boundary);
        let (start, end) = if anchor <= cursor {
            (anchor, cursor)
        } else {
            (cursor, anchor)
        };
        let mut slices = Vec::new();
        if start != end {
            for index in start.0..=end.0 {
                let from = if index == start.0 { start.1 } else { 0 };
                let len = document
                    .block_source(index)
                    .expect("selected block exists")
                    .len();
                let to = if index == end.0 { end.2 } else { len };
                let revision = document
                    .block_source_revision(index)
                    .expect("selected block exists");
                slices.push(SourceSlice {
                    revision,
                    bytes: from..to,
                });
            }
        }
        source.first = start.0;
        source.slices = slices;
        self.cursor = (row, column);
        true
    }

    /// Move the far end of a visual selection. For a source-bound selection,
    /// use [`Self::extend_in_document`].
    pub fn extend(&mut self, row: usize, column: usize) {
        if self.source.is_none() {
            self.cursor = (row, column);
        }
    }

    /// The coordinates where the selection started, in the capturing layout.
    pub fn anchor(&self) -> (usize, usize) {
        self.anchor
    }

    /// The last coordinates passed when moving the end of the selection.
    pub fn cursor(&self) -> (usize, usize) {
        self.cursor
    }

    /// Whether both ends selected the same point when captured. For a
    /// source-bound selection, copying and painting also check its revisions.
    pub fn is_empty(&self) -> bool {
        self.source
            .as_ref()
            .map_or(self.anchor == self.cursor, |source| {
                source.slices.is_empty()
            })
    }

    /// The rows spanned by the captured coordinates. Use [`Self::spans`] to
    /// query where a source-bound selection highlights in the current layout.
    pub fn rows(&self) -> Range<usize> {
        if self.is_empty() {
            let row = self.anchor.0;
            return row..row;
        }
        self.anchor.0.min(self.cursor.0)..self.anchor.0.max(self.cursor.0).saturating_add(1)
    }

    /// Copy the selected readable text. This omits decoration, restores
    /// whitespace omitted by wrapping, and keeps hard line breaks. An
    /// invalidated source-bound selection copies an empty string.
    pub fn text(&self, document: &mut Document, width: u16) -> String {
        let mut out = String::new();
        if let Some(source) = &self.source {
            let mut previous: Option<(usize, usize, bool)> = None;
            source.visit_rows(document, width, None, |row, bytes| {
                let mut spans =
                    selected_spans(row.mapping, bytes, SourceSpan::clip_source).peekable();
                let has_text = spans.peek().is_some();
                let bounds =
                    row_source_bounds(row.mapping).unwrap_or_else(|| row.source.source.clone());
                if let Some((previous_index, previous_end, previous_has_text)) = previous {
                    if previous_index == row.block && !row.join_sources.is_empty() {
                        let separator = row.mapping.join.as_deref().expect("mapped soft wrap");
                        out.extend(
                            row.join_sources
                                .iter()
                                .filter_map(|span| span.clip_source(bytes))
                                .map(|span| &separator[span.bytes]),
                        );
                    } else if previous_index == row.block {
                        push_selected_join(
                            &mut out,
                            row.mapping.join.as_deref(),
                            row.block_source,
                            previous_end..bounds.start,
                            bytes,
                            previous_has_text && has_text,
                        );
                    } else {
                        out.push('\n');
                    }
                }
                if has_text {
                    let text = row.line.to_string();
                    out.extend(spans.map(|span| &text[span.bytes]));
                }
                previous = Some((row.block, bounds.end, has_text));
            });
        } else {
            let mut first = true;
            self.visit_visual_rows(
                document,
                width,
                self.rows(),
                |_, text, mapping, bytes, _| {
                    if !first {
                        out.push_str(mapping.join.as_deref().unwrap_or("\n"));
                    }
                    first = false;
                    out.extend(
                        selected_spans(&mapping, &bytes, SourceSpan::clip_bytes)
                            .map(|span| &text[span.bytes.clone()]),
                    );
                },
            );
        }
        out
    }

    /// Copy the original UTF-8 source. A source-bound selection copies its
    /// saved byte ranges. For a visual selection the complete source lines of
    /// the touched display rows are returned, as in [`Document::source_of`].
    pub fn source(&self, document: &mut Document, width: u16) -> String {
        let Some(source) = &self.source else {
            return document.source_of(self.rows(), width);
        };
        if !source.is_valid(document) {
            return String::new();
        }
        let mut out = String::new();
        for (offset, slice) in source.slices.iter().enumerate() {
            let Some(text) = document
                .block_source(source.first + offset)
                .and_then(|block| block.get(slice.bytes.clone()))
            else {
                return String::new();
            };
            if offset != 0 {
                out.push('\n');
            }
            out.push_str(text);
        }
        out
    }

    /// The character ranges highlighted in the current layout. A row can
    /// contribute multiple ranges when decorations separate selected text.
    pub fn spans(&self, document: &mut Document, width: u16) -> Vec<(usize, Range<usize>)> {
        let mut result = Vec::new();
        if let Some(source) = &self.source {
            source.visit_rows(document, width, None, |row, bytes| {
                let spans = selected_spans(row.mapping, bytes, SourceSpan::clip_source);
                character_spans(&mut result, row.row, &row.line.to_string(), spans);
            });
        } else {
            self.visit_visual_rows(
                document,
                width,
                self.rows(),
                |row, text, mapping, bytes, column| {
                    if bytes.is_empty() {
                        result.push((row, column..column));
                    } else {
                        character_spans(
                            &mut result,
                            row,
                            &text,
                            selected_spans(&mapping, &bytes, SourceSpan::clip_bytes),
                        );
                    }
                },
            );
        }
        result
    }

    /// Paint only the selected display cells inside `window`. The document
    /// row at the top of the window is `offset`.
    pub fn paint(
        &self,
        document: &mut Document,
        width: u16,
        window: Rect,
        offset: usize,
        buffer: &mut Buffer,
        style: Style,
    ) {
        let clip = window.intersection(buffer.area);
        if self.is_empty() || clip.is_empty() {
            return;
        }
        let rows = offset.saturating_add(usize::from(clip.y - window.y))
            ..offset.saturating_add(usize::from(clip.bottom() - window.y));
        let columns = usize::from(clip.x - window.x)..usize::from(clip.right() - window.x);
        let mut paint = |row: usize, span: &SourceSpan| {
            let y = window.y + u16::try_from(row - offset).expect("row is clipped to the window");
            for column in overlap(&columns, &span.columns) {
                let x = window.x + u16::try_from(column).expect("column is clipped to the window");
                buffer[(x, y)].set_style(style);
            }
        };
        if let Some(source) = &self.source {
            source.visit_rows(document, width, Some(rows), |row, bytes| {
                for span in selected_spans(row.mapping, bytes, SourceSpan::clip_source) {
                    paint(row.row, &span);
                }
            });
        } else {
            self.visit_visual_rows(
                document,
                width,
                overlap(&self.rows(), &rows),
                |row, _, mapping, bytes, _| {
                    for span in selected_spans(&mapping, &bytes, SourceSpan::clip_bytes) {
                        paint(row, &span);
                    }
                },
            );
        }
    }

    fn visit_visual_rows(
        &self,
        document: &mut Document,
        width: u16,
        rows: Range<usize>,
        mut visit: impl FnMut(usize, String, RowMapping, Range<usize>, usize),
    ) {
        let start = self.anchor.min(self.cursor);
        let end = self.anchor.max(self.cursor);
        for row in rows {
            let Some(text) = document.row_text(row, width) else {
                break;
            };
            let Some(mapping) = document.row_mapping(row, width) else {
                break;
            };
            let from = boundary(&text, if row == start.0 { start.1 } else { 0 }, false);
            let to = boundary(&text, if row == end.0 { end.1 } else { usize::MAX }, true);
            visit(row, text, mapping, from.byte..to.byte, from.character);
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

        document.clear();
        document.push_text("a\u{200b}b");
        let mut selection = Selection::new(0, 0);
        selection.extend(0, 3);
        assert_eq!(selection.text(&mut document, 20), "a\u{200b}b");
    }

    #[test]
    fn a_document_selection_copies_and_highlights_the_same_source_after_resize() {
        use ratatui::style::Color;

        let mut document = Document::new().with_cache_limit(0);
        document.push_text("before before");
        document.push_markdown("> a👩‍💻  words go\n> next line");
        document.push_text("keep");
        document.push_text("tail");
        let mut selection = Selection::from_document(&mut document, 1, 4, 40).unwrap();
        assert!(selection.extend_in_document(&mut document, 4, 2, 40));

        // The narrow layout wraps the preceding block and the quote. The
        // selected spaces now fall at a soft wrap and only one row is visible.
        let width = 10;
        let expected = "👩‍💻  words go\nnext line\nkeep\nta";
        assert_eq!(selection.text(&mut document, width), expected);
        assert_eq!(
            selection.source(&mut document, width),
            "👩‍💻  words go\n> next line\nkeep\nta"
        );
        let area = Rect::new(1, 1, width, 1);
        let mut buffer = Buffer::empty(Rect::new(0, 0, 12, 3));
        let highlight = Style::new().fg(Color::Red);
        selection.paint(&mut document, width, area, 3, &mut buffer, highlight);
        let highlighted: Vec<_> = (0..12)
            .filter(|&x| buffer[(x, 1)].style().fg == Some(Color::Red))
            .collect();
        assert_eq!(highlighted, (3..11).collect::<Vec<_>>());

        document.append(1, " later");
        document.push_text("after");
        assert_eq!(selection.text(&mut document, width), expected);

        document.replace(2, "lose");
        assert!(selection.text(&mut document, width).is_empty());
        assert!(selection.spans(&mut document, width).is_empty());

        // A list's synthesized marker belongs to its layout. Selecting a word
        // inside the item must not pull the marker into the source range.
        document.clear();
        document.push_markdown("- before keep after");
        let mut selection = Selection::from_document(&mut document, 0, 9, 40).unwrap();
        assert!(selection.extend_in_document(&mut document, 0, 13, 40));
        assert_eq!(selection.text(&mut document, 10), "keep");
    }

    #[test]
    fn source_selection_paint_reuses_an_oversized_viewport_block() {
        use ratatui::style::Color;

        // A direct read at the narrower width leaves the prefix at that
        // width unmeasured, even though the block itself is already painted.
        for (width, cache_limit) in [(20, 1), (6, 1), (6, 4)] {
            let mut document = Document::new().with_cache_limit(cache_limit);
            document
                .push_text("prefix")
                .push_text("first\nchosen\nlast")
                .push_text("suffix");
            let mut selection = Selection::from_document(&mut document, 2, 1, 20).unwrap();
            assert!(selection.extend_in_document(&mut document, 2, 4, 20));
            let suffix = (cache_limit > 1).then(|| document.block_rows(2, width).unwrap().clone());
            let painted = document.block_rows(1, width).unwrap().clone();
            if width == 20 {
                // A preceding taller viewport may have left the neighboring blocks cached.
                document.rows_from(0, 5, width);
            }

            let area = Rect::new(1, 1, 6, 1);
            let mut buffer = Buffer::empty(area);
            selection.paint(
                &mut document,
                width,
                area,
                2,
                &mut buffer,
                Style::new().fg(Color::Red),
            );
            let highlighted: Vec<_> = (area.x..area.right())
                .filter(|&x| buffer[(x, area.y)].style().fg == Some(Color::Red))
                .collect();
            assert_eq!(highlighted, [2, 3, 4]);
            assert_eq!(document.cached_rows(), painted.len().max(cache_limit));
            assert!(
                std::sync::Arc::ptr_eq(&painted, document.block_rows(1, width).unwrap()),
                "width {width}"
            );
            if let Some(suffix) = suffix {
                // The newly measured prefix is more recent than the suffix.
                assert!(!std::sync::Arc::ptr_eq(
                    &suffix,
                    document.block_rows(2, width).unwrap()
                ));
            }
        }
    }

    #[test]
    fn source_selection_copies_expanded_tabs_at_a_soft_wrap() {
        let cases = [
            ("a\tb", 1..4, "\t", "   "),
            ("a \t b", 2..6, "\t ", "    "),
            // The combining mark keeps the last space of the tab on the
            // second row. The neighboring source space isn't selected.
            ("a \t\u{301}b", 2..5, "\t\u{301}", "   \u{301}"),
            ("`a\t` b", 1..5, "\t` ", "    "),
        ];
        for (input, columns, source, text) in cases {
            let mut document = Document::new();
            document.push_markdown(format!("a b\n\nc\n\n{input}"));
            let mut selection =
                Selection::from_document(&mut document, 4, columns.start, 20).unwrap();
            assert!(selection.extend_in_document(&mut document, 4, columns.end, 20));
            assert_eq!(selection.text(&mut document, 20), text, "{input:?}");
            assert_eq!(selection.source(&mut document, 2), source, "{input:?}");
            assert_eq!(selection.text(&mut document, 2), text, "{input:?}");

            // Appending reparses the selected line from a checkpoint after
            // the first blank. The join still uses block-relative bytes.
            assert!(document.append(0, "\n\nmore"));
            assert_eq!(selection.text(&mut document, 2), text, "{input:?}");
        }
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

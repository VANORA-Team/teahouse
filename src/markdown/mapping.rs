//! Compact source ranges with exact grapheme boundaries for hit testing and copying.

use super::{Range, UnicodeSegmentation, grapheme_width};

/// A contiguous group of complete displayed graphemes with the same column
/// and byte strides. Each grapheme maps to either consecutive source bytes or
/// the same transformed source fragment. `bytes` names the plain rendered row.
///
/// Use the clipping methods to select parts of a span without splitting a
/// grapheme. Decorative spans have `copy == false`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceSpan {
    pub columns: Range<usize>,
    pub source: Range<usize>,
    pub bytes: Range<usize>,
    pub copy: bool,
    graphemes: usize,
    shared_source: bool,
}

impl SourceSpan {
    /// Maps a single complete displayed grapheme.
    pub fn grapheme(
        columns: Range<usize>,
        source: Range<usize>,
        bytes: Range<usize>,
        copy: bool,
    ) -> Self {
        Self {
            columns,
            source,
            bytes,
            copy,
            graphemes: 1,
            shared_source: false,
        }
    }

    pub(super) fn ascii(
        columns: Range<usize>,
        source: Range<usize>,
        bytes: Range<usize>,
        exact: bool,
        copy: bool,
    ) -> Self {
        debug_assert_eq!(columns.len(), bytes.len());
        debug_assert!(!exact || columns.len() == source.len());
        let graphemes = columns.len();
        Self::uniform(columns, source, bytes, graphemes, exact, copy)
    }

    pub(super) fn uniform(
        columns: Range<usize>,
        source: Range<usize>,
        bytes: Range<usize>,
        graphemes: usize,
        exact: bool,
        copy: bool,
    ) -> Self {
        Self {
            columns,
            source,
            bytes,
            copy,
            graphemes,
            shared_source: !exact && graphemes > 1,
        }
    }

    fn column_width(&self) -> usize {
        self.columns.len() / self.graphemes
    }
    fn byte_width(&self) -> usize {
        self.bytes.len() / self.graphemes
    }
    fn source_width(&self) -> usize {
        self.source.len() / self.graphemes
    }

    fn slice(&self, glyphs: Range<usize>) -> Self {
        let at = |range: &Range<usize>, stride: usize| {
            range.start + glyphs.start * stride..range.start + glyphs.end * stride
        };
        let graphemes = glyphs.len();
        Self {
            columns: at(&self.columns, self.column_width()),
            bytes: at(&self.bytes, self.byte_width()),
            source: if self.shared_source {
                self.source.clone()
            } else {
                at(&self.source, self.source_width())
            },
            copy: self.copy,
            graphemes,
            shared_source: self.shared_source && graphemes > 1,
        }
    }

    fn clip(&self, extent: &Range<usize>, range: &Range<usize>) -> Option<Self> {
        let start = extent.start.max(range.start);
        let end = extent.end.min(range.end);
        if start >= end {
            return None;
        }
        let stride = extent.len() / self.graphemes;
        Some(self.slice((start - extent.start) / stride..(end - extent.start).div_ceil(stride)))
    }

    /// The complete graphemes overlapping a range of display cells.
    pub fn clip_columns(&self, columns: &Range<usize>) -> Option<Self> {
        self.clip(&self.columns, columns)
    }

    /// The complete graphemes whose original source intersects `source`.
    pub fn clip_source(&self, source: &Range<usize>) -> Option<Self> {
        if self.shared_source {
            return (self.source.start.max(source.start) < self.source.end.min(source.end))
                .then(|| self.clone());
        }
        self.clip(&self.source, source)
    }

    /// The complete graphemes overlapping bytes of the plain rendered row.
    pub fn clip_bytes(&self, bytes: &Range<usize>) -> Option<Self> {
        self.clip(&self.bytes, bytes)
    }

    /// The exact grapheme occupying a display cell, including wide glyphs.
    pub fn glyph_at(&self, column: usize) -> Option<Self> {
        if !self.columns.contains(&column) {
            return None;
        }
        let index = (column - self.columns.start) / self.column_width();
        Some(self.slice(index..index + 1))
    }

    fn can_share_source(&self, other: &Self) -> bool {
        self.source == other.source
            && (self.graphemes == 1 || self.shared_source)
            && (other.graphemes == 1 || other.shared_source)
    }

    fn merge(&mut self, other: &Self) -> bool {
        if self.copy != other.copy
            || self.columns.end != other.columns.start
            || self.bytes.end != other.bytes.start
            || self.column_width() != other.column_width()
            || self.byte_width() != other.byte_width()
        {
            return false;
        }
        let shared_source = self.can_share_source(other);
        if !shared_source
            && (self.shared_source
                || other.shared_source
                || self.source.end != other.source.start
                || self.source_width() != other.source_width())
        {
            return false;
        }
        self.columns.end = other.columns.end;
        self.bytes.end = other.bytes.end;
        self.source.end = other.source.end;
        self.graphemes += other.graphemes;
        self.shared_source = shared_source;
        true
    }
}

/// One row's compact source ranges. `join` names whitespace omitted by a soft
/// wrap. A hard line break has `None`.
#[derive(Clone, Debug, Default)]
pub struct RowMapping {
    /// Adjacent glyphs with identical strides share one span. Use `glyph_at`
    /// or `glyphs` when an operation needs individual grapheme boundaries.
    pub columns: Vec<SourceSpan>,
    pub join: Option<String>,
}

impl PartialEq for RowMapping {
    fn eq(&self, other: &Self) -> bool {
        self.join == other.join
            && (self.columns == other.columns || self.glyphs().eq(other.glyphs()))
    }
}

impl Eq for RowMapping {}

impl RowMapping {
    /// Map an untransformed plain row to its original UTF-8 bytes.
    pub fn plain(text: &str, source_start: usize) -> Self {
        let mut mapping = Self {
            columns: Vec::with_capacity(1),
            join: None,
        };
        if is_printable_ascii(text) {
            if !text.is_empty() {
                mapping.push(SourceSpan::ascii(
                    0..text.len(),
                    source_start..source_start + text.len(),
                    0..text.len(),
                    true,
                    true,
                ));
            }
        } else {
            let mut column = 0;
            for (byte, glyph) in text.grapheme_indices(true) {
                let width = grapheme_width(glyph);
                let end = byte + glyph.len();
                mapping.push(SourceSpan::grapheme(
                    column..column + width,
                    source_start + byte..source_start + end,
                    byte..end,
                    true,
                ));
                column += width;
            }
        }
        mapping
    }

    /// Append a span in display order, coalescing adjacent compatible ranges.
    pub fn push(&mut self, span: SourceSpan) {
        if span.columns.is_empty() && span.bytes.is_empty() {
            return;
        }
        if self
            .columns
            .last_mut()
            .is_none_or(|last| !last.merge(&span))
        {
            self.columns.push(span);
        }
    }

    /// Resolve a source mapping for the complete grapheme occupying `column`.
    pub fn glyph_at(&self, column: usize) -> Option<SourceSpan> {
        let index = self
            .columns
            .partition_point(|span| span.columns.end <= column);
        self.columns.get(index)?.glyph_at(column)
    }

    /// Iterate individual graphemes on demand, without expanding stored ranges.
    pub fn glyphs(&self) -> impl DoubleEndedIterator<Item = SourceSpan> + '_ {
        self.columns
            .iter()
            .flat_map(|span| (0..span.graphemes).map(move |i| span.slice(i..i + 1)))
    }

    /// Compact spans covering a display range, retaining full grapheme boundaries.
    pub fn spans_in_columns(
        &self,
        columns: &Range<usize>,
    ) -> impl DoubleEndedIterator<Item = SourceSpan> + '_ {
        let first = self
            .columns
            .partition_point(|span| span.columns.end <= columns.start);
        let last = self
            .columns
            .partition_point(|span| span.columns.start < columns.end);
        let columns = columns.clone();
        self.columns[first..last.max(first)]
            .iter()
            .filter_map(move |span| span.clip_columns(&columns))
    }
}

pub(super) fn is_printable_ascii(text: &str) -> bool {
    text.bytes().all(|byte| (b' '..=b'~').contains(&byte))
}

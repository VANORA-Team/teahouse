//! An ordered document of text and Markdown blocks laid out to rows.
//!
//! A [`Document`] caches the rows every block renders to at the width it was
//! last laid out at. Appending a block or replacing one renders only that
//! block, and a block whose source and width did not change keeps the same
//! [`Arc`] of rows, so a caller can paint a frame without building rows it
//! already has. A width change lays every block out again, because a block's
//! wrapping depends on the width.
//!
//! A viewport can ask for only the rows it shows with [`Document::rows_from`],
//! which leaves the blocks that begin after the window on their cached rows.

use std::sync::Arc;

use ratatui::{layout::Rect, text::Line};

use crate::markdown::{self, MarkdownStyle};
use crate::text::wrap_line;

/// How a [`Document`] block turns its source into rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockKind {
    /// Plain text. Each line wraps with [`crate::text::wrap_line`] and markup
    /// stays as written.
    Text,
    /// Markdown, rendered with [`crate::markdown::render`] in the default
    /// [`MarkdownStyle`].
    Markdown,
}

/// One source block and the rows it last rendered to.
#[derive(Clone, Debug)]
struct Block {
    kind: BlockKind,
    source: String,
    /// Bumped whenever `source` changes, so `laid_out` tells whether `rows`
    /// still describe the current source.
    revision: u64,
    rows: Arc<[Line<'static>]>,
    /// The revision and width `rows` was rendered from, or `None` before the
    /// first layout.
    laid_out: Option<(u64, u16)>,
    /// The layout call that last filled `rows`, so the cache budget can keep
    /// what the current call needs and evict the rest by age.
    used: u64,
    /// For a markdown block, the source range every row came from, so a
    /// selection can be handed back as the Markdown the author wrote.
    map: Option<Arc<[markdown::SourceRow]>>,
    /// For a markdown block, where each link label landed in its rows.
    links: Arc<[markdown::Link]>,
}

impl Block {
    fn new(kind: BlockKind, source: impl Into<String>) -> Self {
        Self {
            kind,
            source: source.into(),
            revision: 0,
            rows: Arc::from(Vec::new()),
            laid_out: None,
            used: 0,
            map: None,
            links: Arc::from(Vec::new()),
        }
    }

    /// The source behind rows `first..last` of this block.
    ///
    /// A text row maps to the source line it wraps, so any row of a wrapped
    /// paragraph answers with that whole line. A markdown row answers with the
    /// source its own render recorded, which keeps the markers the author
    /// wrote and skips the blank rows a block introduces.
    fn source_slice(&self, first: usize, last: usize, width: u16) -> String {
        match self.kind {
            BlockKind::Text => {
                let mut row = 0;
                let mut lines = Vec::new();
                for line in self.source.split('\n') {
                    let end = row + wrap_line(&Line::raw(line), usize::from(width)).len();
                    if first < end && last > row {
                        lines.push(line);
                    }
                    row = end;
                }
                lines.join("\n")
            }
            BlockKind::Markdown => {
                let Some(map) = self.map.as_deref() else {
                    return String::new();
                };
                let mut out = String::new();
                let mut written = 0;
                for source in map.iter().skip(first).take(last - first) {
                    // Rows a block wrapped into repeat the same range.
                    if source.source.is_empty() || source.source.start < written {
                        continue;
                    }
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    if let Some(text) = self.source.get(source.source.clone()) {
                        out.push_str(text);
                    }
                    written = source.source.end;
                }
                out
            }
        }
    }

    /// Renders `rows` for `width` unless the cache already matches both this
    /// block's revision and the width, which is what keeps an untouched block's
    /// `Arc` shared between calls.
    fn layout(&mut self, width: u16) {
        if self.laid_out == Some((self.revision, width)) {
            return;
        }
        let rows: Vec<Line<'static>> = match self.kind {
            BlockKind::Text => self
                .source
                .split('\n')
                .flat_map(|line| wrap_line(&Line::raw(line), usize::from(width)))
                .collect(),
            BlockKind::Markdown => {
                let rendered = markdown::render(&self.source, width, &MarkdownStyle::default());
                self.map = Some(Arc::from(rendered.rows));
                self.links = Arc::from(rendered.links);
                rendered.lines
            }
        };
        self.rows = Arc::from(rows);
        self.laid_out = Some((self.revision, width));
    }
}

/// An ordered list of blocks that lays out incrementally.
///
/// ```
/// # use teahouse::Document;
/// let mut document = Document::new();
/// document.push_text("alpha beta").push_markdown("# Title");
/// let rows: Vec<String> = document.rows(6).iter().map(ToString::to_string).collect();
/// assert_eq!(rows, ["alpha", "beta", "Title"]);
/// ```
///
/// Only one width is cached per block: calling [`Self::rows`] at a different
/// width renders every block again, including at a width the document used
/// earlier.
#[derive(Clone, Debug)]
pub struct Document {
    blocks: Vec<Block>,
    /// The most rows the cache may hold between calls; `usize::MAX` by
    /// default. A call keeps the blocks it laid out even when they alone
    /// exceed it, so the window a caller asked for is always returned.
    cache_limit: usize,
    /// Counts layout calls; a block's `used` is the call that filled it.
    call: u64,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            blocks: Vec::new(),
            cache_limit: usize::MAX,
            call: 0,
        }
    }
}

impl Document {
    /// An empty document.
    pub fn new() -> Self {
        Self::default()
    }

    /// Bound the rows the cache keeps between calls.
    ///
    /// A limit smaller than the document evicts the least recently laid out
    /// blocks once a call returns, while the blocks that call laid out stay, so
    /// a window is always available even when it alone exceeds the limit. A
    /// limit of zero keeps only the latest call's rows.
    pub fn with_cache_limit(mut self, rows: usize) -> Self {
        self.set_cache_limit(rows);
        self
    }

    /// Change the cache budget, evicting what no longer fits.
    pub fn set_cache_limit(&mut self, rows: usize) {
        self.cache_limit = rows;
        // This is a new cache-management call, not a continuation of the last
        // layout call whose blocks were protected while its result was built.
        self.begin_call();
        self.enforce_cache();
    }

    /// The rows currently held for blocks whose cache is filled.
    pub fn cached_rows(&self) -> usize {
        self.blocks.iter().map(|block| block.rows.len()).sum()
    }

    /// Lay out a block without marking its rows as part of the call's result.
    /// Geometry-only prefixes use this so they do not pin the cache.
    fn layout_only(&mut self, index: usize, width: u16) {
        self.blocks[index].layout(width);
    }

    /// Mark a block whose rows are needed by the current call's result.
    fn retain(&mut self, index: usize) {
        self.blocks[index].used = self.call;
    }

    /// Lay one block out as part of the current call.
    fn lay(&mut self, index: usize, width: u16) {
        self.layout_only(index, width);
        self.retain(index);
    }

    /// Evict the least recently laid out blocks until the cache fits, keeping
    /// everything the current call touched.
    fn enforce_cache(&mut self) {
        let mut cached = self.cached_rows();
        while cached > self.cache_limit {
            let victim = self
                .blocks
                .iter()
                .enumerate()
                .filter(|(_, block)| block.used != self.call && !block.rows.is_empty())
                .min_by_key(|(_, block)| block.used)
                .map(|(index, _)| index);
            let Some(index) = victim else {
                break;
            };
            cached -= self.blocks[index].rows.len();
            self.blocks[index].rows = Arc::from(Vec::new());
            self.blocks[index].laid_out = None;
            self.blocks[index].map = None;
            self.blocks[index].links = Arc::from(Vec::new());
        }
    }

    /// Start a layout call, which protects the blocks it fills from eviction.
    fn begin_call(&mut self) {
        self.call = self.call.wrapping_add(1);
    }

    /// Appends a block of `kind` whose source is `source`.
    pub fn push(&mut self, kind: BlockKind, source: impl Into<String>) -> &mut Self {
        self.blocks.push(Block::new(kind, source));
        self
    }

    /// Appends a block of plain text, which wraps at spaces and keeps markup as
    /// written.
    pub fn push_text(&mut self, source: impl Into<String>) -> &mut Self {
        self.push(BlockKind::Text, source)
    }

    /// Appends a block of Markdown, rendered with the default style.
    pub fn push_markdown(&mut self, source: impl Into<String>) -> &mut Self {
        self.push(BlockKind::Markdown, source)
    }

    /// Replaces the source of the block at `index`, which renders again on the
    /// next layout. Other blocks keep their rows.
    ///
    /// Returns `false` when `index` is past the last block, leaving the document
    /// unchanged.
    pub fn replace(&mut self, index: usize, source: impl Into<String>) -> bool {
        let Some(block) = self.blocks.get_mut(index) else {
            return false;
        };
        block.source = source.into();
        block.revision += 1;
        true
    }

    /// The number of blocks, not the number of rows they render to.
    pub fn len(&self) -> usize {
        self.blocks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// Removes every block.
    pub fn clear(&mut self) -> &mut Self {
        self.blocks.clear();
        self
    }

    /// Every block's rows in document order, laid out at `width` columns.
    ///
    /// Only the blocks whose source or width changed since the last call render
    /// again; the rest contribute their cached rows.
    pub fn rows(&mut self, width: u16) -> Vec<Line<'static>> {
        self.begin_call();
        for index in 0..self.blocks.len() {
            self.lay(index, width);
        }
        self.enforce_cache();
        let mut rows = Vec::with_capacity(self.cached_rows());
        for block in &self.blocks {
            rows.extend_from_slice(&block.rows);
        }
        rows
    }

    /// The cached rows of the block at `index`, laid out at `width`, or `None`
    /// when `index` is past the last block.
    ///
    /// An unchanged block hands back the same [`Arc`] on every call, so a caller
    /// can compare pointers to tell whether rows still describe the source.
    pub fn block_rows(&mut self, index: usize, width: u16) -> Option<&Arc<[Line<'static>]>> {
        if index >= self.blocks.len() {
            return None;
        }
        self.begin_call();
        self.lay(index, width);
        self.enforce_cache();
        self.blocks.get(index).map(|block| &block.rows)
    }

    /// The number of rows every block renders to at `width`.
    ///
    /// A block whose cached rows already match `width` is counted without
    /// rendering again; the rest render here, the same work [`Self::rows`]
    /// would do.
    pub fn line_count(&mut self, width: u16) -> usize {
        self.begin_call();
        for index in 0..self.blocks.len() {
            self.lay(index, width);
        }
        let count = self.cached_rows();
        self.enforce_cache();
        count
    }

    /// The rows in `start..start + count` of the document laid out at `width`,
    /// in document order. The result is shorter than `count` when the window
    /// runs past the last row, and empty when `start` is at or past it.
    ///
    /// The window renders only the blocks it reaches: a block that begins at
    /// or after its last row keeps the rows it already had. A block before the
    /// window still renders when its rows are not cached at `width`, because
    /// its height is what puts the window at `start`.
    pub fn rows_from(&mut self, start: usize, count: usize, width: u16) -> Vec<Line<'static>> {
        let mut rows = Vec::new();
        self.begin_call();
        if count == 0 {
            self.enforce_cache();
            return rows;
        }
        let end = start.saturating_add(count);
        let mut row = 0;
        for index in 0..self.blocks.len() {
            self.layout_only(index, width);
            let block_end = row + self.blocks[index].rows.len();
            if block_end > start && row < end {
                self.retain(index);
                let block = &self.blocks[index];
                let first = start.saturating_sub(row);
                let last = block.rows.len().min(end - row);
                rows.extend_from_slice(&block.rows[first..last]);
            }
            row = block_end;
            if row >= end {
                break;
            }
        }
        self.enforce_cache();
        rows
    }

    /// The plain text of the row at `row` when it is laid out at `width`.
    ///
    /// A caller copying a selection or reporting what it found reads rows
    /// through this, so the text always matches what was painted.
    pub fn row_text(&mut self, row: usize, width: u16) -> Option<String> {
        self.begin_call();
        let mut start = 0;
        let mut text = None;
        for index in 0..self.blocks.len() {
            self.layout_only(index, width);
            let end = start + self.blocks[index].rows.len();
            if row < end {
                self.retain(index);
                text = self.blocks[index]
                    .rows
                    .get(row - start)
                    .map(ToString::to_string);
                break;
            }
            start = end;
        }
        self.enforce_cache();
        text
    }

    /// The rows that contain `needle`, compared without case, laid out at
    /// `width`.
    ///
    /// Every block is laid out to answer this, because a block's rows are what
    /// search reads; a viewport that only paints a window still pays for the
    /// whole document here.
    pub fn find(&mut self, needle: &str, width: u16) -> Vec<usize> {
        let needle = needle.to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        self.begin_call();
        let mut found = Vec::new();
        let mut row = 0;
        for index in 0..self.blocks.len() {
            self.lay(index, width);
            for line in self.blocks[index].rows.iter() {
                if line.to_string().to_lowercase().contains(&needle) {
                    found.push(row);
                }
                row += 1;
            }
        }
        self.enforce_cache();
        found
    }

    /// The first row at or after `row` that contains `needle`, wrapping to the
    /// top when the search reaches the end.
    ///
    /// This is what a search prompt advances through; each step lays the
    /// document out, so a caller that steps repeatedly pays for the search
    /// each time.
    pub fn find_from(&mut self, needle: &str, row: usize, width: u16) -> Option<usize> {
        let found = self.find(needle, width);
        found
            .iter()
            .copied()
            .find(|match_row| *match_row >= row)
            .or_else(|| found.first().copied())
    }

    /// The last row before `row` that contains `needle`, wrapping to the
    /// bottom when the search reaches the top.
    pub fn find_before(&mut self, needle: &str, row: usize, width: u16) -> Option<usize> {
        let found = self.find(needle, width);
        found
            .iter()
            .copied()
            .rev()
            .find(|match_row| *match_row < row)
            .or_else(|| found.last().copied())
    }

    /// The source behind rows `rows` laid out at `width`.
    ///
    /// A markdown block answers with the Markdown the author wrote, which is
    /// what copying a selection as source needs; a text block answers with the
    /// lines those rows wrap. Blank rows contribute nothing, and a range that
    /// crosses blocks joins their sources in document order.
    pub fn source_of(&mut self, rows: std::ops::Range<usize>, width: u16) -> String {
        self.begin_call();
        let mut start = 0;
        let mut parts = Vec::new();
        for index in 0..self.blocks.len() {
            self.layout_only(index, width);
            let end = start + self.blocks[index].rows.len();
            let first = rows.start.max(start);
            let last = rows.end.min(end);
            if first < last {
                self.retain(index);
                let block = &self.blocks[index];
                let slice = block.source_slice(first - start, last - start, width);
                if !slice.is_empty() {
                    parts.push(slice);
                }
            }
            start = end;
            if start >= rows.end {
                break;
            }
        }
        self.enforce_cache();
        parts.join("\n")
    }

    /// The destination of the link painted at `row` and display `column`, when
    /// one is there.
    ///
    /// The link comes from the block that owns the row, so a click lands on the
    /// destination that block's own render recorded, wherever the document
    /// scrolled to.
    pub fn link_at(&mut self, row: usize, column: usize, width: u16) -> Option<String> {
        self.begin_call();
        let mut start = 0;
        let mut found = None;
        for index in 0..self.blocks.len() {
            self.layout_only(index, width);
            let end = start + self.blocks[index].rows.len();
            if row < end {
                self.retain(index);
                let local = row - start;
                found = self.blocks[index]
                    .links
                    .iter()
                    .find(|link| link.row == local && link.columns.contains(&column))
                    .map(|link| link.url.clone());
                break;
            }
            start = end;
        }
        self.enforce_cache();
        found
    }

    /// The destination of the link under a terminal point in a scrolled
    /// window, when one is painted there.
    ///
    /// `window` is where the viewport sits and `offset` is the document row it
    /// starts at, the same pair [`crate::Selection::paint`] takes, so a click
    /// and the highlight it belongs to agree on the mapping.
    pub fn link_at_screen(
        &mut self,
        column: u16,
        row: u16,
        window: Rect,
        offset: usize,
        width: u16,
    ) -> Option<String> {
        if column < window.x || column >= window.right() || row < window.y || row >= window.bottom()
        {
            return None;
        }
        let document_row = offset + usize::from(row - window.y);
        let document_column = usize::from(column - window.x);
        self.link_at(document_row, document_column, width)
    }

    /// The index of the first row the block at `index` starts on at `width`, or
    /// `None` when `index` is past the last block.
    ///
    /// Only the blocks before `index` are laid out to find the offset, so this
    /// block and the ones after it keep their cached rows.
    pub fn row_of_block(&mut self, index: usize, width: u16) -> Option<usize> {
        if index >= self.blocks.len() {
            return None;
        }
        self.begin_call();
        for before in 0..index {
            self.layout_only(before, width);
        }
        let row = self.blocks[..index]
            .iter()
            .map(|block| block.rows.len())
            .sum();
        self.enforce_cache();
        Some(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_rows(document: &mut Document, width: u16) -> Vec<String> {
        document
            .rows(width)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    fn window_rows(document: &mut Document, start: usize, count: usize, width: u16) -> Vec<String> {
        document
            .rows_from(start, count, width)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn text_wraps_and_markdown_renders_its_markers() {
        let mut document = Document::new();
        document
            .push_text("alpha beta\nsecond")
            .push_markdown("# Title\n\nbody");
        assert_eq!(
            text_rows(&mut document, 8),
            ["alpha", "beta", "second", "Title", "", "body"]
        );
    }

    #[test]
    fn empty_text_lines_keep_their_rows() {
        let mut document = Document::new();
        document.push_text("a\n\nb");
        assert_eq!(text_rows(&mut document, 10), ["a", "", "b"]);
    }

    #[test]
    fn rows_concatenate_the_blocks_in_order() {
        let mut document = Document::new();
        // The first block is plain text, so its marker stays as written.
        document
            .push_text("one\n- two")
            .push_markdown("- three\n- four");
        assert_eq!(
            text_rows(&mut document, 20),
            ["one", "- two", "• three", "• four"]
        );
    }

    #[test]
    fn pushing_a_block_keeps_the_earlier_rows() {
        let mut document = Document::new();
        document.push_text("first");
        let first = document.block_rows(0, 20).unwrap().clone();
        document.push_text("second");
        let after = document.block_rows(0, 20).unwrap();
        assert!(Arc::ptr_eq(&first, after));
        assert_eq!(text_rows(&mut document, 20), ["first", "second"]);
    }

    #[test]
    fn replacing_a_block_rebuilds_only_that_block() {
        let mut document = Document::new();
        document.push_text("first").push_text("second");
        let mut cached = Vec::new();
        for index in 0..2 {
            cached.push(document.block_rows(index, 20).unwrap().clone());
        }
        assert!(document.replace(0, "changed"));
        assert!(!Arc::ptr_eq(
            &cached[0],
            document.block_rows(0, 20).unwrap()
        ));
        assert!(Arc::ptr_eq(&cached[1], document.block_rows(1, 20).unwrap()));
        assert_eq!(text_rows(&mut document, 20), ["changed", "second"]);
    }

    #[test]
    fn a_width_change_relays_out_every_block() {
        let mut document = Document::new();
        document.push_text("alpha beta").push_markdown("# Title");
        let mut wide = Vec::new();
        for index in 0..2 {
            wide.push(document.block_rows(index, 20).unwrap().clone());
        }
        let mut narrow = Vec::new();
        for index in 0..2 {
            narrow.push(document.block_rows(index, 6).unwrap().clone());
        }
        for (wide, narrow) in wide.iter().zip(&narrow) {
            assert!(!Arc::ptr_eq(wide, narrow));
        }
        // Only one width stays cached, so going back renders again.
        for (index, wide) in wide.iter().enumerate() {
            assert!(!Arc::ptr_eq(wide, document.block_rows(index, 20).unwrap()));
        }
    }

    #[test]
    fn an_out_of_range_replace_changes_nothing() {
        let mut document = Document::new();
        document.push_text("only");
        let only = document.block_rows(0, 20).unwrap().clone();
        assert!(!document.replace(1, "other"));
        assert!(!document.replace(usize::MAX, "other"));
        assert_eq!(document.len(), 1);
        assert!(document.block_rows(1, 20).is_none());
        assert!(Arc::ptr_eq(&only, document.block_rows(0, 20).unwrap()));
        assert_eq!(text_rows(&mut document, 20), ["only"]);
    }

    #[test]
    fn clear_drops_every_block() {
        let mut document = Document::new();
        assert!(document.is_empty());
        document.push_text("one").push_markdown("# two");
        assert_eq!(document.len(), 2);
        document.clear();
        assert!(document.is_empty());
        assert_eq!(document.len(), 0);
        assert!(document.rows(10).is_empty());
        document.push_text("three");
        assert_eq!(text_rows(&mut document, 10), ["three"]);
    }

    #[test]
    fn line_count_counts_the_rows_every_block_renders_to() {
        let mut document = Document::new();
        document
            .push_text("alpha beta")
            .push_markdown("# Title\n\nbody")
            .push_text("delta");
        assert_eq!(document.line_count(6), 6);
        assert_eq!(text_rows(&mut document, 6).len(), 6);
        // Only one width stays cached, so the count follows the new wrapping.
        assert_eq!(document.line_count(20), 5);
    }

    #[test]
    fn rows_from_at_the_start_returns_the_first_rows() {
        let mut document = Document::new();
        document
            .push_text("alpha beta\nsecond")
            .push_markdown("# Title\n\nbody")
            .push_text("delta");
        let all = text_rows(&mut document.clone(), 20);
        assert_eq!(all, ["alpha beta", "second", "Title", "", "body", "delta"]);
        for count in 0..=all.len() {
            assert_eq!(
                window_rows(&mut document, 0, count, 20).as_slice(),
                &all[..count]
            );
        }
    }

    #[test]
    fn rows_from_a_window_inside_a_block_returns_that_slice() {
        let mut document = Document::new();
        document.push_text("alpha beta gamma").push_text("delta");
        let all = text_rows(&mut document.clone(), 7);
        assert_eq!(all, ["alpha", "beta", "gamma", "delta"]);
        assert_eq!(window_rows(&mut document, 1, 5, 7).as_slice(), &all[1..]);
        assert_eq!(window_rows(&mut document, 1, 2, 7).as_slice(), &all[1..3]);
        assert_eq!(window_rows(&mut document, 2, 1, 7).as_slice(), &all[2..3]);
    }

    #[test]
    fn a_window_past_the_end_is_empty_and_keeps_the_cached_rows() {
        let mut document = Document::new();
        document
            .push_text("one")
            .push_markdown("# two")
            .push_text("three");
        let all = text_rows(&mut document, 20);
        let cached: Vec<_> = (0..document.len())
            .map(|index| document.block_rows(index, 20).unwrap().clone())
            .collect();
        assert!(window_rows(&mut document, all.len() + 2, 4, 20).is_empty());
        assert!(window_rows(&mut document, all.len(), 1, 20).is_empty());
        for (index, cached) in cached.iter().enumerate() {
            assert!(Arc::ptr_eq(cached, document.block_rows(index, 20).unwrap()));
        }
    }

    #[test]
    fn a_window_leaves_the_blocks_that_begin_after_it_alone() {
        let mut document = Document::new();
        document
            .push_text("alpha beta")
            .push_text("second")
            .push_markdown("# third");
        let wide: Vec<_> = (0..document.len())
            .map(|index| document.block_rows(index, 20).unwrap().clone())
            .collect();
        // The window covers only the second row of the first block.
        assert_eq!(window_rows(&mut document, 1, 1, 6), ["beta"]);
        // The block the window covers renders at the new width...
        assert!(!Arc::ptr_eq(&wide[0], document.block_rows(0, 6).unwrap()));
        // ...while the blocks that begin at or after its end keep their rows.
        assert!(Arc::ptr_eq(&wide[1], document.block_rows(1, 20).unwrap()));
        assert!(Arc::ptr_eq(&wide[2], document.block_rows(2, 20).unwrap()));
    }

    #[test]
    fn row_of_block_matches_where_each_block_begins_in_the_rows() {
        let mut document = Document::new();
        document
            .push_text("alpha beta")
            .push_markdown("# Title\n\nbody")
            .push_text("delta");
        let all = text_rows(&mut document.clone(), 6);
        assert_eq!(all, ["alpha", "beta", "Title", "", "body", "delta"]);
        for (index, expected) in [(0, 0), (1, 2), (2, 5)] {
            let row = document.row_of_block(index, 6).unwrap();
            assert_eq!(row, expected);
            assert_eq!(
                all[row],
                document.block_rows(index, 6).unwrap()[0].to_string()
            );
        }
        assert_eq!(document.row_of_block(3, 6), None);

        // Finding an offset renders only the blocks before it.
        let second = document.block_rows(1, 20).unwrap().clone();
        assert_eq!(document.row_of_block(1, 6), Some(2));
        assert!(Arc::ptr_eq(&second, document.block_rows(1, 20).unwrap()));
    }

    fn three_blocks() -> Document {
        let mut document = Document::new();
        document.push_text("a\nb");
        document.push_text("c\nd");
        document.push_text("e\nf");
        document
    }

    // A budget smaller than the document drops the blocks the current call did
    // not touch, oldest first.
    #[test]
    fn a_cache_limit_evicts_the_least_recently_laid_out_blocks() {
        let mut document = three_blocks().with_cache_limit(4);
        document.rows(20);
        // The call that lays everything out keeps what it laid out.
        assert_eq!(document.cached_rows(), 6);

        document.rows_from(0, 2, 20);
        assert_eq!(document.cached_rows(), 4, "the oldest block made room");
    }

    #[test]
    fn an_empty_window_still_enforces_the_cache_budget() {
        let mut document = Document::new().with_cache_limit(1);
        document.push_text("a").push_text("b").push_text("c");
        document.rows(20);
        assert_eq!(document.cached_rows(), 3);
        assert!(document.rows_from(0, 0, 20).is_empty());
        assert_eq!(document.cached_rows(), 1);
    }

    #[test]
    fn lowering_the_budget_evicts_rows_from_the_previous_call() {
        let mut document = Document::new();
        document.push_text("a").push_text("b").push_text("c");
        document.rows(20);
        assert_eq!(document.cached_rows(), 3);
        document.set_cache_limit(1);
        assert_eq!(document.cached_rows(), 1);
    }

    #[test]
    fn a_deep_window_does_not_pin_its_geometry_prefix() {
        let mut document = Document::new().with_cache_limit(1);
        document.push_text("a").push_text("b").push_text("c");
        assert_eq!(window_rows(&mut document, 2, 1, 20), ["c"]);
        assert_eq!(document.cached_rows(), 1);
    }

    #[test]
    fn reading_one_deep_row_does_not_pin_its_geometry_prefix() {
        let mut document = Document::new().with_cache_limit(0);
        document.push_text("a").push_text("b").push_text("c");
        assert_eq!(document.row_text(2, 20).as_deref(), Some("c"));
        assert_eq!(document.cached_rows(), 1);
    }

    // Rows evicted under the budget render identically when they come back.
    #[test]
    fn an_evicted_block_lays_out_to_the_same_rows() {
        let mut document = three_blocks().with_cache_limit(2);
        let before = document.block_rows(1, 20).unwrap().clone();
        document.rows_from(0, 2, 20);

        let after = document.block_rows(1, 20).unwrap().clone();
        assert!(!Arc::ptr_eq(&before, &after), "the rows were evicted");
        assert_eq!(
            before.iter().map(ToString::to_string).collect::<Vec<_>>(),
            after.iter().map(ToString::to_string).collect::<Vec<_>>()
        );
    }

    // A budget of zero keeps only the block the latest call asked for.
    #[test]
    fn a_zero_budget_keeps_only_the_latest_block() {
        let mut document = three_blocks().with_cache_limit(0);
        assert_eq!(document.block_rows(0, 20).map(|rows| rows.len()), Some(2));
        assert_eq!(document.cached_rows(), 2, "only that block's rows");

        assert_eq!(document.block_rows(1, 20).map(|rows| rows.len()), Some(2));
        assert_eq!(document.cached_rows(), 2, "the first block made room");
    }

    #[test]
    fn a_row_reads_back_as_the_text_it_painted() {
        let mut document = Document::new();
        document.push_text("first line");
        document.push_markdown("# Heading\n\nbody");
        let rows = document.rows(7);
        for (index, line) in rows.iter().enumerate() {
            assert_eq!(
                document.row_text(index, 7).as_deref(),
                Some(line.to_string().as_str())
            );
        }
        assert_eq!(document.row_text(rows.len(), 7), None);
    }

    #[test]
    fn search_reports_every_matching_row_without_case() {
        let mut document = Document::new();
        document.push_text("Alpha");
        document.push_markdown("middle\n\nalpha again");
        // "Alpha" is row 0; the markdown is "middle", a blank row, then the
        // line that matches again.
        assert_eq!(document.find("ALPHA", 20), vec![0, 3]);
        assert_eq!(document.find("middle", 20), vec![1]);
        assert!(document.find("", 20).is_empty());
        assert!(document.find("missing", 20).is_empty());
    }

    #[test]
    fn a_row_range_answers_with_the_source_behind_it() {
        let mut document = Document::new();
        document.push_text("alpha\nbeta");
        document.push_markdown("# Title\n\nbody");
        // Rows: alpha, beta, Title, blank, body.
        assert_eq!(document.source_of(0..1, 40), "alpha");
        assert_eq!(document.source_of(1..2, 40), "beta");
        assert_eq!(document.source_of(2..3, 40), "# Title");
        assert_eq!(document.source_of(3..5, 40), "body");
        assert_eq!(document.source_of(0..3, 40), "alpha\nbeta\n# Title");
        assert_eq!(document.source_of(4..4, 40), "");
        assert_eq!(document.source_of(99..100, 40), "");
    }

    #[test]
    fn a_wrapped_line_answers_with_the_whole_source_line() {
        let mut document = Document::new();
        document.push_text("one two three");
        let rows = document.rows(6);
        assert!(rows.len() > 1, "the line wrapped");
        for row in 0..rows.len() {
            assert_eq!(document.source_of(row..row + 1, 6), "one two three");
        }
    }

    #[test]
    fn a_link_keeps_its_columns_after_the_blocks_above_it() {
        let mut document = Document::new();
        document.push_text("above");
        document.push_markdown("see [docs](https://example.com) now");
        // Row 0 is the text block, so the link label starts at row 1, column 4.
        assert_eq!(
            document.link_at(1, 4, 40).as_deref(),
            Some("https://example.com")
        );
        assert_eq!(document.link_at(1, 3, 40), None, "before the label");
        assert_eq!(document.link_at(0, 4, 40), None, "the text block has none");

        // The columns follow a width change, because the block re-renders.
        assert_eq!(
            document.link_at(1, 4, 9).as_deref(),
            Some("https://example.com")
        );
        assert_eq!(document.link_at(2, 0, 9), None, "the wrapped row is text");
    }

    #[test]
    fn a_click_on_a_scrolled_window_finds_the_link_under_it() {
        let mut document = Document::new();
        document.push_text("one");
        document.push_markdown("see [docs](https://example.com) now");
        let window = Rect::new(2, 1, 20, 3);
        // The link label starts at document row 1, column 4. The window shows
        // document row 0 at screen row 1, so the label sits at (6, 2).
        assert_eq!(
            document.link_at_screen(6, 2, window, 0, 40).as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            document.link_at_screen(5, 2, window, 0, 40),
            None,
            "before it"
        );
        assert_eq!(
            document.link_at_screen(6, 1, window, 0, 40),
            None,
            "the row above"
        );
        assert_eq!(
            document.link_at_screen(1, 2, window, 0, 40),
            None,
            "left of the window"
        );
        assert_eq!(
            document.link_at_screen(6, 4, window, 0, 40),
            None,
            "below the window"
        );

        // Scrolling one row down puts the link row at the top of the window.
        assert_eq!(
            document.link_at_screen(6, 1, window, 1, 40).as_deref(),
            Some("https://example.com")
        );
    }

    #[test]
    fn wide_link_columns_survive_screen_mapping() {
        let mut document = Document::new();
        document.push_markdown("见[文档](https://example.com)");
        let window = ratatui::layout::Rect::new(0, 0, 20, 1);
        assert_eq!(
            document.link_at_screen(2, 0, window, 0, 80).as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            document.link_at_screen(5, 0, window, 0, 80).as_deref(),
            Some("https://example.com")
        );
        assert_eq!(document.link_at_screen(1, 0, window, 0, 80), None);
        assert_eq!(document.link_at_screen(6, 0, window, 0, 80), None);
    }

    #[test]
    fn search_steps_forward_and_backward_through_the_matches() {
        let mut document = Document::new();
        document.push_text("alpha\nbeta\nalpha again\ngamma\nalpha last");
        // Matches sit on rows 0, 2 and 4.
        assert_eq!(document.find_from("alpha", 0, 40), Some(0));
        assert_eq!(document.find_from("alpha", 1, 40), Some(2));
        assert_eq!(document.find_from("alpha", 3, 40), Some(4));
        assert_eq!(document.find_from("alpha", 4, 40), Some(4));
        assert_eq!(
            document.find_from("alpha", 5, 40),
            Some(0),
            "wraps to the top"
        );

        assert_eq!(document.find_before("alpha", 4, 40), Some(2));
        assert_eq!(document.find_before("alpha", 2, 40), Some(0));
        assert_eq!(
            document.find_before("alpha", 0, 40),
            Some(4),
            "wraps to the bottom"
        );

        assert_eq!(document.find_from("missing", 0, 40), None);
        assert_eq!(document.find_before("missing", 0, 40), None);
    }

    // Streaming and replay have to agree: the same source arriving in pieces
    // must end up painted and copied the same way as the whole text arriving
    // at once, including the constructs a stream leaves unfinished for a while.
    #[test]
    fn a_streamed_block_ends_up_the_same_as_the_whole_one() {
        let source = concat!(
            "# 流式文档\n\n",
            "A paragraph with a [link](https://example.com) and 中文 text.\n\n",
            "| column | value |\n| --- | --- |\n| a | 1 |\n\n",
            "```rust\nfn open() {\n"
        );
        let mut whole = Document::new();
        whole.push_markdown(source);
        let whole_rows: Vec<String> = whole.rows(24).iter().map(ToString::to_string).collect();

        let mut streamed = Document::new();
        streamed.push_markdown("");
        for end in source
            .char_indices()
            .map(|(index, _)| index)
            .chain(std::iter::once(source.len()))
            .skip(1)
        {
            streamed.replace(0, &source[..end]);
            // A real stream paints between chunks, so the layout runs against
            // every partial state and its cache has to notice each revision.
            streamed.line_count(24);
        }
        let streamed_rows: Vec<String> =
            streamed.rows(24).iter().map(ToString::to_string).collect();

        assert_eq!(streamed_rows, whole_rows);
        assert_eq!(
            streamed.source_of(0..whole_rows.len(), 24),
            whole.source_of(0..whole_rows.len(), 24)
        );
        assert_eq!(streamed.find("中文", 24), whole.find("中文", 24));
        assert!(
            whole
                .rows(24)
                .iter()
                .any(|row| row.to_string().contains("中文"))
        );
    }
}

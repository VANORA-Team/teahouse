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

use ratatui::text::Line;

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
}

impl Block {
    fn new(kind: BlockKind, source: impl Into<String>) -> Self {
        Self {
            kind,
            source: source.into(),
            revision: 0,
            rows: Arc::from(Vec::new()),
            laid_out: None,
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
                markdown::render(&self.source, width, &MarkdownStyle::default()).lines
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
#[derive(Clone, Debug, Default)]
pub struct Document {
    blocks: Vec<Block>,
}

impl Document {
    /// An empty document.
    pub fn new() -> Self {
        Self::default()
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
        for block in &mut self.blocks {
            block.layout(width);
        }
        let mut rows = Vec::with_capacity(
            self.blocks
                .iter()
                .map(|block| block.rows.len())
                .sum::<usize>(),
        );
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
        let block = self.blocks.get_mut(index)?;
        block.layout(width);
        Some(&block.rows)
    }

    /// The number of rows every block renders to at `width`.
    ///
    /// A block whose cached rows already match `width` is counted without
    /// rendering again; the rest render here, the same work [`Self::rows`]
    /// would do.
    pub fn line_count(&mut self, width: u16) -> usize {
        self.blocks
            .iter_mut()
            .map(|block| {
                block.layout(width);
                block.rows.len()
            })
            .sum()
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
        if count == 0 {
            return rows;
        }
        let end = start.saturating_add(count);
        let mut row = 0;
        for block in &mut self.blocks {
            block.layout(width);
            let block_end = row + block.rows.len();
            if block_end > start {
                let first = start.saturating_sub(row);
                let last = block.rows.len().min(end - row);
                rows.extend_from_slice(&block.rows[first..last]);
            }
            row = block_end;
            if row >= end {
                break;
            }
        }
        rows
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
        let mut row = 0;
        for block in &mut self.blocks[..index] {
            block.layout(width);
            row += block.rows.len();
        }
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
}

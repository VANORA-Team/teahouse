//! An ordered document of text and Markdown blocks laid out to rows.
//!
//! A [`Document`] caches the rows every block renders to at the width it was
//! last laid out at. Appending a block or replacing one renders only that
//! block, and a block whose source and width did not change keeps the same
//! [`Arc`] of rows, so a caller can paint a frame without building rows it
//! already has. A width change lays every block out again, because a block's
//! wrapping depends on the width.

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
}

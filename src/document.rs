//! An ordered document of text and Markdown blocks laid out to rows.
//!
//! The document measures block heights separately from its rendered rows. Once
//! measured, a block's height still locates later rows after its paint data is
//! evicted. The row budget applies to rendered blocks, including the source and
//! link maps that accompany their rows.

use std::{
    collections::{BTreeSet, HashMap},
    ops::Range,
    sync::Arc,
};

use ratatui::{layout::Rect, text::Line};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    markdown::{
        FenceRenderer, JoinSources, Link, MarkdownOptions, MarkdownRenderer, MarkdownSource,
        MarkdownState, MarkdownStyle, MarkdownText, Rendered, RowMapping, SourceRow, SourceSpan,
    },
    text::{grapheme_width, wrap_tagged},
};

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

/// A stable identifier within a [`Document`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum BlockKey {
    /// Assigned by [`Document::push`]. Generated keys are never reused after a clear.
    Auto(u64),
    /// Assigned by the host using [`Document::push_with_key`].
    Host(String),
}

/// A document row expressed relative to its block, independent of scrolling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentAnchor {
    block: BlockKey,
    revision: u64,
    line: usize,
    source: SourceRow,
    index_hint: usize,
    source_revision: u64,
    source_byte: Option<usize>,
    continuation: usize,
}

impl DocumentAnchor {
    /// The block that owned the row when this anchor was captured.
    pub fn block(&self) -> &BlockKey {
        &self.block
    }

    /// The content revision the source map describes.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The revision of the source range. It survives appends and changes
    /// when a replacement invalidates previously captured source positions.
    pub fn source_revision(&self) -> u64 {
        self.source_revision
    }

    /// The zero-based display row within the block at capture time.
    pub fn line(&self) -> usize {
        self.line
    }

    /// The original UTF-8 bytes behind the row. Markdown rows may share a
    /// range when wrapped or laid out together as a table. An empty range
    /// marks a blank row.
    pub fn source(&self) -> &SourceRow {
        &self.source
    }
}

/// The latest complete boundary that can survive an append at the same width.
#[derive(Clone, Debug, Default)]
struct StablePrefix {
    bytes: usize,
    rows: usize,
    markdown: Option<Box<MarkdownState>>,
}

#[derive(Clone, Debug)]
struct Measurement {
    width: u16,
    revision: u64,
    height: usize,
    stable: StablePrefix,
}

// Keep a growable buffer for streaming. Only block_rows needs an immutable
// snapshot of every row in the block.
#[derive(Clone, Debug)]
enum Lines {
    Owned(Vec<Line<'static>>),
    Shared(Arc<[Line<'static>]>),
}

impl Lines {
    fn as_slice(&self) -> &[Line<'static>] {
        match self {
            Self::Owned(lines) => lines,
            Self::Shared(lines) => lines,
        }
    }

    fn shared(&mut self) -> &Arc<[Line<'static>]> {
        if let Self::Owned(lines) = self {
            *self = Self::Shared(Arc::from(std::mem::take(lines)));
        }
        let Self::Shared(lines) = self else {
            unreachable!("rows were shared above")
        };
        lines
    }

    fn replace_tail(&mut self, first: usize, tail: Vec<Line<'static>>) {
        if let Self::Shared(lines) = self {
            *self = Self::Owned(lines[..first].to_vec());
        }
        if let Self::Owned(lines) = self {
            lines.truncate(first);
            lines.extend(tail);
        }
    }
}

#[derive(Clone, Debug)]
struct CachedBlock {
    width: u16,
    revision: u64,
    used: u64,
    lines: Lines,
    map: Vec<SourceRow>,
    mappings: Vec<RowMapping>,
    links: Vec<Link>,
    joins: JoinSources,
}

impl CachedBlock {
    fn len(&self) -> usize {
        self.lines.as_slice().len()
    }

    fn replace_tail(&mut self, first: usize, tail: MappedRender) {
        let MappedRender {
            rendered: tail,
            joins,
        } = tail;
        self.lines.replace_tail(first, tail.lines);
        self.map.truncate(first);
        self.map.extend(tail.rows);
        self.mappings.truncate(first);
        self.mappings.extend(tail.mappings);
        self.links
            .truncate(self.links.partition_point(|link| link.row < first));
        self.links.extend(tail.links);
        self.joins
            .truncate(self.joins.partition_point(|(row, _)| *row < first));
        self.joins.extend(joins);
    }

    fn first_row_of_source(&self, byte: usize) -> usize {
        self.map.partition_point(|row| row.source.start < byte)
    }

    fn row_for_source(
        &self,
        source: &Range<usize>,
        source_byte: Option<usize>,
        continuation: usize,
    ) -> Option<usize> {
        let byte = source.start;
        let last = self
            .map
            .partition_point(|row| row.source.start <= byte)
            .checked_sub(1)?;
        let range = &self.map[last].source;
        // A blank row names a source boundary even though it spans no bytes.
        let matches = if source.is_empty() {
            range == source
        } else {
            range.contains(&byte)
        };
        if !matches {
            return None;
        }
        let first = self.first_row_of_source(range.start);
        let fallback = first + continuation.min(last - first);
        let Some(source_byte) = source_byte else {
            return Some(fallback);
        };
        let contains = |row: usize| {
            self.mappings[row]
                .columns
                .iter()
                .any(|span| span.copy && span.source.contains(&source_byte))
        };
        if contains(fallback) {
            Some(fallback)
        } else {
            (first..=last).find(|&row| contains(row)).or(Some(fallback))
        }
    }

    fn join_sources(&self, row: usize) -> &[SourceSpan] {
        self.joins
            .binary_search_by_key(&row, |(row, _)| *row)
            .ok()
            .map_or(&[], |index| &self.joins[index].1)
    }

    fn link_at(&self, row: usize, column: usize) -> Option<String> {
        let first = self.links.partition_point(|link| link.row < row);
        self.links[first..]
            .iter()
            .take_while(|link| link.row == row)
            .find(|link| link.columns.contains(&column))
            .map(|link| link.url.clone())
    }
}

#[derive(Clone, Debug)]
struct Block {
    key: BlockKey,
    kind: BlockKind,
    source: String,
    revision: u64,
    // A replacement invalidates source positions. An append preserves the bytes
    // those positions refer to, even though it changes the layout revision.
    source_revision: u64,
    measurement: Option<Measurement>,
    cached: Option<CachedBlock>,
}

impl Block {
    fn layout(&mut self, width: u16, paint: bool, geometry_width: Option<u16>) -> usize {
        // A direct block read at another width must preserve heights the
        // current document index may need again after a preceding edit.
        let remember = geometry_width == Some(width)
            || self
                .measurement
                .as_ref()
                .is_none_or(|layout| Some(layout.width) != geometry_width);
        let measured = self
            .measurement
            .as_ref()
            .filter(|layout| layout.width == width);
        if let Some(cached) = self
            .cached
            .as_ref()
            .filter(|rows| rows.revision == self.revision && rows.width == width)
        {
            let height = cached.len();
            if remember && !measured.is_some_and(|layout| layout.revision == self.revision) {
                self.measurement = Some(Measurement {
                    width,
                    revision: self.revision,
                    height,
                    stable: StablePrefix::default(),
                });
            }
            return height;
        }

        // A geometry query can reuse a stable prefix with no painted rows in
        // memory. To return its rows, we need the old render or a full layout.
        let cached_prefix = measured.is_some_and(|layout| {
            self.cached
                .as_ref()
                .is_some_and(|rows| rows.width == width && rows.revision == layout.revision)
        });
        let empty = StablePrefix::default();
        let prefix = measured
            .filter(|_| !paint || cached_prefix)
            .map_or(&empty, |layout| &layout.stable);
        let (first, tail, stable) = match self.kind {
            BlockKind::Text => layout_text(&self.source, width, prefix),
            BlockKind::Markdown => layout_markdown(&self.source, width, prefix),
        };
        let height = first + tail.rendered.lines.len();
        if cached_prefix {
            let cached = self.cached.as_mut().expect("cached prefix");
            cached.replace_tail(first, tail);
            cached.revision = self.revision;
        } else if first == 0 {
            let MappedRender {
                rendered: tail,
                joins,
            } = tail;
            self.cached = Some(CachedBlock {
                width,
                revision: self.revision,
                used: 0,
                lines: Lines::Owned(tail.lines),
                map: tail.rows,
                mappings: tail.mappings,
                links: tail.links,
                joins,
            });
        }
        if remember {
            self.measurement = Some(Measurement {
                width,
                revision: self.revision,
                height,
                stable,
            });
        }
        height
    }

    fn source_slice(&self, rows: Range<usize>) -> String {
        let map = &self.cached.as_ref().expect("laid out block").map[rows];
        if self.kind == BlockKind::Text {
            let first = &map[0];
            let start = if first.wrapped {
                self.source[..first.source.start]
                    .rfind('\n')
                    .map_or(0, |i| i + 1)
            } else {
                first.source.start
            };
            let end = map.last().expect("nonempty row range").source.end;
            let end = self.source[end..]
                .find('\n')
                .map_or(self.source.len(), |i| end + i);
            return self.source[start..end].to_owned();
        }

        let mut out = String::new();
        let mut written = 0;
        for row in map {
            if row.source.is_empty() || row.source.start < written {
                continue;
            }
            if !out.is_empty() {
                out.push('\n');
            }
            if let Some(text) = self.source.get(row.source.clone()) {
                out.push_str(text);
            }
            written = row.source.end;
        }
        out
    }
}

struct MappedRender {
    rendered: Rendered,
    joins: JoinSources,
}

fn layout_text(
    source: &str,
    width: u16,
    prefix: &StablePrefix,
) -> (usize, MappedRender, StablePrefix) {
    let mut rendered = Rendered::default();
    let mut stable = prefix.clone();
    let mut start = prefix.bytes;
    for line in source[start..].split('\n') {
        let end = start + line.len();
        let mut previous_end = start;
        let tags: Vec<_> = line
            .grapheme_indices(true)
            .map(|(byte, grapheme)| start + byte..start + byte + grapheme.len())
            .collect();
        for (index, (row, tags)) in wrap_tagged(&Line::raw(line), usize::from(width), &tags)
            .into_iter()
            .enumerate()
        {
            let range = tags
                .first()
                .zip(tags.last())
                .map_or(start..start, |(first, last)| first.start..last.end);
            let join = (index != 0).then(|| source[previous_end..range.start].to_owned());
            previous_end = range.end;
            let mut column = 0;
            let mut byte = 0;
            let mut mapping = RowMapping {
                join,
                ..RowMapping::default()
            };
            for source_range in tags {
                let width = grapheme_width(&source[source_range.clone()]);
                let end = byte + source_range.len();
                mapping.push(SourceSpan::grapheme(
                    column..column + width,
                    source_range,
                    byte..end,
                    true,
                ));
                column += width;
                byte = end;
            }
            rendered.lines.push(row);
            rendered.rows.push(SourceRow {
                source: range,
                wrapped: index != 0,
                literal: false,
            });
            rendered.mappings.push(mapping);
        }
        if end < source.len() {
            start = end + 1;
            stable.bytes = start;
            stable.rows = prefix.rows + rendered.lines.len();
        }
    }
    (
        prefix.rows,
        MappedRender {
            rendered,
            joins: Vec::new(),
        },
        stable,
    )
}

/// Document's default fences always keep their code rows verbatim.
struct PlainFences;

impl FenceRenderer for PlainFences {
    fn render(&self, _: &str, _: &[&str], _: usize) -> Option<Vec<Line<'static>>> {
        None
    }

    fn can_replace(&self, _: &str) -> bool {
        false
    }
}

fn layout_markdown(
    source: &str,
    width: u16,
    prefix: &StablePrefix,
) -> (usize, MappedRender, StablePrefix) {
    let style = MarkdownStyle::default();
    let renderer = MarkdownRenderer::new(&style, MarkdownOptions::default(), &PlainFences);
    let rest = &source[prefix.bytes..];
    let text = MarkdownText::for_document(rest);
    let mut state = prefix.markdown.as_deref().cloned().unwrap_or_default();
    let prepared = MarkdownSource::new(&text, &mut state, renderer);
    if prefix.bytes != 0 && prepared.definitions_changed() {
        // A new definition can rewrap rows or create links before the cut.
        return layout_markdown(source, width, &StablePrefix::default());
    }
    let mut rendered = Rendered::default();
    let mut stable = prefix.clone();
    let mut line = 0;
    let mut byte = 0;
    // A terminal escape can swallow physical newlines during normalization,
    // so in that case parser line counts cannot identify source byte cuts.
    let mut can_checkpoint = !rest.contains('\x1b');
    let mut joins = Vec::new();
    let mut segment_joins = Vec::new();
    loop {
        let in_fence = state.fence_open();
        let segment = prepared.render_with_join_sources(
            line,
            &mut state,
            usize::from(width),
            can_checkpoint,
            Some(&mut segment_joins),
        );
        let first_row = prefix.rows + rendered.lines.len();
        joins.extend(segment_joins.drain(..).map(|(row, mut spans)| {
            for span in &mut spans {
                span.source.start += prefix.bytes;
                span.source.end += prefix.bytes;
            }
            (first_row + row, spans)
        }));
        rendered.lines.extend(segment.rendered.lines);
        rendered
            .rows
            .extend(segment.rendered.rows.into_iter().map(|mut row| {
                row.source.start += prefix.bytes;
                row.source.end += prefix.bytes;
                row
            }));
        rendered
            .mappings
            .extend(segment.rendered.mappings.into_iter().map(|mut mapping| {
                for span in &mut mapping.columns {
                    span.source.start += prefix.bytes;
                    span.source.end += prefix.bytes;
                }
                mapping
            }));
        rendered
            .links
            .extend(segment.rendered.links.into_iter().map(|mut link| {
                link.row += first_row;
                link
            }));
        let Some(used) = segment.used_lines else {
            break;
        };
        // HTML and display math can consume later source lines, including
        // fence-looking lines that the reference prepass sees as fences. Leave
        // those constructs in the reparsed tail. A single cut within an open
        // plain fence corresponds to a completed code line.
        let code_line = used == 1 && in_fence && state.fence_open();
        for source_line in rest[byte..].split_inclusive('\n').take(used) {
            byte += source_line.len();
            let trimmed =
                source_line.trim_start_matches(|c: char| c.is_whitespace() || c.is_control());
            if !code_line && trimmed.starts_with(['<', '$', '\\']) {
                can_checkpoint = false;
            }
        }
        line += used;
        // A blank line can still become a table header when its successor
        // gains a delimiter. A complete successor fixes that lookahead.
        if can_checkpoint && (state.fence_open() || rest[byte..].contains('\n')) {
            stable = StablePrefix {
                bytes: prefix.bytes + byte,
                rows: prefix.rows + rendered.lines.len(),
                markdown: Some(Box::new(state.clone())),
            };
        }
    }
    (prefix.rows, MappedRender { rendered, joins }, stable)
}

/// A borrowed view of one painted row and its source mapping.
pub(crate) struct MappedRow<'a> {
    pub block: usize,
    pub row: usize,
    pub block_source: &'a str,
    pub line: &'a Line<'static>,
    pub source: &'a SourceRow,
    pub mapping: &'a RowMapping,
    pub join_sources: &'a [SourceSpan],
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
/// A block retains rows for a single width. The document measures offsets on
/// demand at the width of the current window or geometry query.
#[derive(Clone, Debug)]
pub struct Document {
    blocks: Vec<Block>,
    keys: HashMap<BlockKey, usize>,
    next_revision: u64,
    width: Option<u16>,
    /// Starts of measured blocks followed by the end of the measured prefix.
    offsets: Vec<usize>,
    cache_limit: usize,
    cached_rows: usize,
    access: u64,
    evictable: BTreeSet<(u64, usize)>,
    /// Result blocks stay out of the eviction order until the call returns.
    retained: Vec<(u64, usize)>,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            blocks: Vec::new(),
            keys: HashMap::new(),
            next_revision: 0,
            width: None,
            offsets: vec![0],
            cache_limit: usize::MAX,
            cached_rows: 0,
            access: 0,
            evictable: BTreeSet::new(),
            retained: Vec::new(),
        }
    }
}

impl Document {
    /// An empty document.
    pub fn new() -> Self {
        Self::default()
    }

    /// Bound the rows kept between calls, evicting whole blocks by least
    /// recent use. By default the budget is unlimited.
    ///
    /// The blocks whose rows or row mappings a call returns stay cached, even
    /// if those blocks alone exceed the budget. A limit of zero retains only
    /// those blocks. Geometry, search, source and link queries return within
    /// the budget. The budget counts rows and their maps separately from source
    /// text and layout measurements.
    pub fn with_cache_limit(mut self, rows: usize) -> Self {
        self.set_cache_limit(rows);
        self
    }

    /// Change the cache budget, evicting what no longer fits.
    pub fn set_cache_limit(&mut self, rows: usize) {
        self.cache_limit = rows;
        self.trim_cache();
    }

    /// The number of rendered rows currently held by the document.
    pub fn cached_rows(&self) -> usize {
        self.cached_rows
    }

    fn discard(&mut self, index: usize) {
        if let Some(rows) = self.blocks[index].cached.take() {
            self.cached_rows -= rows.len();
            self.evictable.remove(&(rows.used, index));
        }
    }

    fn trim_cache(&mut self) {
        while self.cached_rows > self.cache_limit {
            let Some((_, index)) = self.evictable.pop_first() else {
                break;
            };
            self.discard(index);
        }
    }

    fn retain(&mut self, index: usize) {
        let cached = self.blocks[index].cached.as_ref().expect("laid out block");
        let entry = (cached.used, index);
        if self.evictable.remove(&entry) {
            self.retained.push(entry);
        }
    }

    fn finish_window(&mut self) {
        self.trim_cache();
        self.evictable.extend(self.retained.drain(..));
    }

    fn paint_block(&mut self, index: usize, width: u16) -> &mut CachedBlock {
        self.layout_block(index, width, true);
        self.blocks[index].cached.as_mut().expect("laid out block")
    }

    fn layout_block(&mut self, index: usize, width: u16, paint: bool) -> usize {
        let block = &mut self.blocks[index];
        if !paint
            && let Some(layout) = block
                .measurement
                .as_ref()
                .filter(|entry| entry.width == width && entry.revision == block.revision)
        {
            return layout.height;
        }
        let old = block
            .cached
            .as_ref()
            .map(|cached| (cached.used, cached.len()));
        let height = block.layout(width, paint, self.width);
        if let Some(cached) = block
            .cached
            .as_mut()
            .filter(|rows| rows.width == width && rows.revision == block.revision)
        {
            if let Some((used, len)) = old {
                self.cached_rows -= len;
                self.evictable.remove(&(used, index));
            }
            cached.used = self.access;
            self.access += 1;
            self.cached_rows += cached.len();
            if cached.len() != 0 {
                self.evictable.insert((cached.used, index));
            }
        }
        height
    }

    fn set_width(&mut self, width: u16) {
        if self.width != Some(width) {
            self.width = Some(width);
            self.offsets.truncate(1);
        }
    }

    fn measure_next(&mut self, width: u16) -> usize {
        let index = self.offsets.len() - 1;
        let end = self.offsets[index] + self.layout_block(index, width, false);
        self.offsets.push(end);
        end
    }

    // The block's start is measured, so its end is at most one layout away.
    fn measure_block_end(&mut self, index: usize, width: u16) -> usize {
        self.offsets
            .get(index + 1)
            .copied()
            .unwrap_or_else(|| self.measure_next(width))
    }

    fn measure_to(&mut self, index: usize, width: u16) -> usize {
        self.set_width(width);
        while self.offsets.len() <= index {
            self.measure_next(width);
            self.trim_cache();
        }
        self.offsets[index]
    }

    fn locate(&mut self, row: usize, width: u16) -> Option<usize> {
        self.locate_with(row, width, |document, _| document.trim_cache())
    }

    fn locate_for_window(&mut self, row: usize, width: u16) -> Option<usize> {
        let first_access = self.access;
        let mut measured_rows = 0;
        self.locate_with(row, width, |document, index| {
            // Cached blocks beyond the measured prefix may be visible. Give
            // the prefix layouts their own temporary budget until we can
            // retain the visible blocks before trimming the entire cache.
            if let Some(cached) = document.blocks[index]
                .cached
                .as_ref()
                .filter(|cached| cached.used >= first_access)
            {
                measured_rows += cached.len();
            }
            while measured_rows > document.cache_limit {
                let &(_, oldest) = document
                    .evictable
                    .range((first_access, 0)..)
                    .next()
                    .expect("a measured block has cached rows");
                measured_rows -= document.blocks[oldest]
                    .cached
                    .as_ref()
                    .expect("cached block")
                    .len();
                document.discard(oldest);
            }
        })
    }

    fn locate_with(
        &mut self,
        row: usize,
        width: u16,
        mut evict_prefix: impl FnMut(&mut Self, usize),
    ) -> Option<usize> {
        self.set_width(width);
        while self.offsets.last().copied()? <= row {
            let index = self.offsets.len() - 1;
            if index == self.len() {
                return None;
            }
            if self.measure_next(width) > row {
                // Leave the destination ready for a caller that needs its rows.
                break;
            }
            evict_prefix(self, index);
        }
        // Equal offsets denote empty blocks. The last equal offset skips them.
        Some(self.offsets.partition_point(|offset| *offset <= row) - 1)
    }

    fn revision(&mut self) -> u64 {
        let revision = self.next_revision;
        self.next_revision += 1;
        revision
    }

    fn push_block(&mut self, key: BlockKey, kind: BlockKind, source: String) {
        let revision = self.revision();
        self.keys.insert(key.clone(), self.len());
        self.blocks.push(Block {
            key,
            kind,
            source,
            revision,
            source_revision: revision,
            measurement: None,
            cached: None,
        });
    }

    /// Appends a block of `kind` whose source is `source`.
    pub fn push(&mut self, kind: BlockKind, source: impl Into<String>) -> &mut Self {
        self.push_block(BlockKey::Auto(self.next_revision), kind, source.into());
        self
    }

    /// Appends a block of plain text, which wraps at spaces and keeps markup as written.
    pub fn push_text(&mut self, source: impl Into<String>) -> &mut Self {
        self.push(BlockKind::Text, source)
    }

    /// Appends a block of Markdown, rendered with the default style.
    pub fn push_markdown(&mut self, source: impl Into<String>) -> &mut Self {
        self.push(BlockKind::Markdown, source)
    }

    /// Appends a block with a host-assigned key. Returns `false` if that key
    /// is already present.
    pub fn push_with_key(
        &mut self,
        key: impl Into<String>,
        kind: BlockKind,
        source: impl Into<String>,
    ) -> bool {
        let key = BlockKey::Host(key.into());
        if self.keys.contains_key(&key) {
            return false;
        }
        self.push_block(key, kind, source.into());
        true
    }

    /// The width-independent key of the block at `index`.
    pub fn block_key(&self, index: usize) -> Option<&BlockKey> {
        self.blocks.get(index).map(|block| &block.key)
    }

    /// The current index of a block, without laying it out.
    pub fn index_of_block(&self, key: &BlockKey) -> Option<usize> {
        self.keys.get(key).copied()
    }

    /// The current content revision of the block at `index`.
    pub fn block_revision(&self, index: usize) -> Option<u64> {
        self.blocks.get(index).map(|block| block.revision)
    }

    /// The revision for source positions in the block. Extending the source
    /// preserves this revision. Other replacements advance it.
    pub fn block_source_revision(&self, index: usize) -> Option<u64> {
        self.blocks.get(index).map(|block| block.source_revision)
    }

    /// The current UTF-8 source of the block at `index`.
    pub fn block_source(&self, index: usize) -> Option<&str> {
        self.blocks.get(index).map(|block| block.source.as_str())
    }

    /// Replaces the source at `index`, preserving its block key. A replacement
    /// that extends the old source may reuse a stable prefix at the same width.
    ///
    /// Returns `false` if the block is absent.
    pub fn replace(&mut self, index: usize, source: impl Into<String>) -> bool {
        let Some(block) = self.blocks.get_mut(index) else {
            return false;
        };
        let source = source.into();
        let extended = source.len() > block.source.len() && source.starts_with(&block.source);
        block.source = source;
        self.invalidate(index, extended);
        true
    }

    /// Appends to the source of the block at `index`. Completed source prefixes
    /// can keep their layout at the same width. An empty append leaves the
    /// revision unchanged.
    ///
    /// Returns `false` if the block is absent.
    pub fn append(&mut self, index: usize, suffix: &str) -> bool {
        let Some(block) = self.blocks.get_mut(index) else {
            return false;
        };
        if !suffix.is_empty() {
            block.source.push_str(suffix);
            self.invalidate(index, true);
        }
        true
    }

    fn invalidate(&mut self, index: usize, extended: bool) {
        let revision = self.revision();
        let block = &mut self.blocks[index];
        block.revision = revision;
        self.offsets.truncate(index + 1);
        if !extended {
            block.source_revision = revision;
            block.measurement = None;
            self.discard(index);
        }
    }

    /// The number of blocks, regardless of their heights.
    pub fn len(&self) -> usize {
        self.blocks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// Removes every block.
    pub fn clear(&mut self) -> &mut Self {
        self.blocks.clear();
        self.keys.clear();
        self.offsets.truncate(1);
        self.evictable.clear();
        self.cached_rows = 0;
        self
    }

    /// Every block's rows in document order, laid out at `width` columns.
    pub fn rows(&mut self, width: u16) -> Vec<Line<'static>> {
        self.set_width(width);
        let mut rows = Vec::new();
        for index in 0..self.len() {
            rows.extend_from_slice(self.paint_block(index, width).lines.as_slice());
            if self.offsets.len() == index + 1 {
                self.offsets.push(rows.len());
            }
            self.retain(index);
        }
        self.finish_window();
        rows
    }

    /// The cached rows of the block at `index`, laid out at `width`, or `None`
    /// if the block is absent.
    ///
    /// A block with a matching render cache hands back the same [`Arc`]. This
    /// can build a new contiguous snapshot after appending to the block.
    pub fn block_rows(&mut self, index: usize, width: u16) -> Option<&Arc<[Line<'static>]>> {
        if index >= self.len() {
            self.trim_cache();
            return None;
        }
        self.paint_block(index, width);
        self.retain(index);
        self.finish_window();
        Some(self.blocks[index].cached.as_mut()?.lines.shared())
    }

    /// The total number of rows at `width`. Previously measured heights are
    /// available even when their rendered rows have been evicted.
    pub fn line_count(&mut self, width: u16) -> usize {
        let count = self.measure_to(self.len(), width);
        self.trim_cache();
        count
    }

    /// The rows in `start..start + count` at `width`, in document order.
    /// The result ends at the last row when the window extends past it.
    ///
    /// Earlier blocks only need measuring if their heights are unknown, and
    /// blocks after the window are left untouched.
    pub fn rows_from(&mut self, start: usize, count: usize, width: u16) -> Vec<Line<'static>> {
        let mut rows = Vec::new();
        let end = start.saturating_add(count);
        let mut row = start;
        while row < end {
            let Some(index) = self.locate(row, width) else {
                break;
            };
            let start = self.offsets[index];
            let stop = end.min(self.offsets[index + 1]);
            let lines = self.paint_block(index, width).lines.as_slice();
            rows.extend_from_slice(&lines[row - start..stop - start]);
            self.retain(index);
            row = stop;
        }
        self.finish_window();
        rows
    }

    /// The plain text painted at `row` when laid out at `width`.
    pub fn row_text(&mut self, row: usize, width: u16) -> Option<String> {
        let text = self.locate(row, width).map(|index| {
            let local = row - self.offsets[index];
            let text = self.paint_block(index, width).lines.as_slice()[local].to_string();
            self.retain(index);
            text
        });
        self.finish_window();
        text
    }

    /// The rows that contain `needle`, compared without case, laid out at
    /// `width`. Search reads the rendered text of every block and keeps the
    /// render cache within the row budget.
    pub fn find(&mut self, needle: &str, width: u16) -> Vec<usize> {
        let needle = needle.to_lowercase();
        let mut found = Vec::new();
        if !needle.is_empty() {
            self.set_width(width);
            let mut start = 0;
            for index in 0..self.len() {
                let lines = self.paint_block(index, width).lines.as_slice();
                found.extend(lines.iter().enumerate().filter_map(|(i, line)| {
                    line.to_string()
                        .to_lowercase()
                        .contains(&needle)
                        .then_some(start + i)
                }));
                start += lines.len();
                if self.offsets.len() == index + 1 {
                    self.offsets.push(start);
                }
                self.trim_cache();
            }
        }
        self.trim_cache();
        found
    }

    /// The first matching row at or after `row`, wrapping to the top.
    pub fn find_from(&mut self, needle: &str, row: usize, width: u16) -> Option<usize> {
        let needle = needle.to_lowercase();
        let found = (!needle.is_empty()).then(|| {
            self.find_in(&needle, row..usize::MAX, width, false)
                .or_else(|| self.find_in(&needle, 0..row, width, false))
        });
        self.trim_cache();
        found.flatten()
    }

    /// The last matching row before `row`, wrapping to the bottom.
    pub fn find_before(&mut self, needle: &str, row: usize, width: u16) -> Option<usize> {
        let needle = needle.to_lowercase();
        let found = (!needle.is_empty()).then(|| {
            self.find_in(&needle, 0..row, width, true)
                .or_else(|| self.find_in(&needle, row..usize::MAX, width, true))
        });
        self.trim_cache();
        found.flatten()
    }

    fn find_in(
        &mut self,
        needle: &str,
        range: Range<usize>,
        width: u16,
        backwards: bool,
    ) -> Option<usize> {
        let mut row = if backwards {
            range.end.checked_sub(1)?
        } else {
            range.start
        };
        while range.contains(&row) {
            let index = match self.locate(row, width) {
                Some(index) => index,
                // A backwards seek past the document starts from its last row.
                None if backwards => {
                    row = self.offsets.last()?.checked_sub(1)?;
                    continue;
                }
                None => return None,
            };
            let block_start = self.offsets[index];
            let block_end = self.offsets[index + 1];
            let (start, end) = if backwards {
                (range.start.max(block_start), row + 1)
            } else {
                (row, range.end.min(block_end))
            };
            let lines = &self.paint_block(index, width).lines.as_slice()
                [start - block_start..end - block_start];
            let matches = |line: &Line<'_>| line.to_string().to_lowercase().contains(needle);
            let found = if backwards {
                lines.iter().rposition(matches)
            } else {
                lines.iter().position(matches)
            };
            self.trim_cache();
            if let Some(found) = found {
                return Some(start + found);
            }
            row = if backwards {
                start.checked_sub(1)?
            } else {
                end
            };
        }
        None
    }

    /// The original source behind `rows` at `width`. A wrapped row contributes
    /// its whole source line or Markdown range. A range that crosses blocks
    /// joins their source in document order.
    pub fn source_of(&mut self, rows: Range<usize>, width: u16) -> String {
        let mut parts = Vec::new();
        let mut row = rows.start;
        while row < rows.end {
            let Some(index) = self.locate(row, width) else {
                break;
            };
            let start = self.offsets[index];
            let stop = rows.end.min(self.offsets[index + 1]);
            self.paint_block(index, width);
            let slice = self.blocks[index].source_slice(row - start..stop - start);
            if !slice.is_empty() {
                parts.push(slice);
            }
            self.trim_cache();
            row = stop;
        }
        self.trim_cache();
        parts.join("\n")
    }

    /// The destination of the link painted at `row` and display `column`, when
    /// one is there.
    pub fn link_at(&mut self, row: usize, column: usize, width: u16) -> Option<String> {
        let found = self.locate(row, width).and_then(|index| {
            let local = row - self.offsets[index];
            self.paint_block(index, width).link_at(local, column)
        });
        self.trim_cache();
        found
    }

    /// The destination of the link under a terminal point in a scrolled window.
    ///
    /// `window` and `offset` are the same pair [`crate::Selection::paint`] takes.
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
            self.trim_cache();
            return None;
        }
        let document_row = offset.saturating_add(usize::from(row - window.y));
        let document_column = usize::from(column - window.x);
        self.link_at(document_row, document_column, width)
    }

    /// The first row of the block at `index` laid out at `width`. Only earlier
    /// blocks need to be measured.
    pub fn row_of_block(&mut self, index: usize, width: u16) -> Option<usize> {
        let row = (index < self.len()).then(|| self.measure_to(index, width));
        self.trim_cache();
        row
    }

    /// The cell and UTF-8 source mapping for a row at `width`. The source
    /// offsets are relative to the owning block. Use [`Self::anchor_at`] to
    /// identify that block and its source revision.
    pub fn row_mapping(&mut self, row: usize, width: u16) -> Option<RowMapping> {
        let mapping = self.locate(row, width).map(|index| {
            let local = row - self.offsets[index];
            let mapping = self.paint_block(index, width).mappings[local].clone();
            self.retain(index);
            mapping
        });
        self.finish_window();
        mapping
    }

    /// Visits mapped rows in the given blocks, clipped to `window` when present.
    /// A viewport keeps the rows already painted there. Full traversals can
    /// evict each block as soon as they are done reading it.
    pub(crate) fn visit_mapped_rows(
        &mut self,
        blocks: Range<usize>,
        window: Option<Range<usize>>,
        width: u16,
        mut visit: impl FnMut(MappedRow<'_>),
    ) {
        let keep_window = window.is_some();
        let (indices, rows) = if let Some(rows) = window {
            if rows.is_empty() {
                return;
            }
            let Some(first) = self.locate_for_window(rows.start, width) else {
                self.trim_cache();
                return;
            };
            // The caller may have already painted rows beyond the selection.
            // Keep those measured blocks without seeking farther offscreen.
            let last = blocks.end.max(self.offsets.len() - 1);
            (first..last, rows)
        } else {
            let start = self.measure_to(blocks.start, width);
            (blocks.clone(), start..usize::MAX)
        };
        let mut row = rows.start;
        for index in indices {
            if row >= rows.end {
                break;
            }
            let start = self.offsets[index];
            let selected = blocks.contains(&index);
            let block = &self.blocks[index];
            let already_painted = keep_window
                && block.cached.as_ref().is_some_and(|cached| {
                    cached.width == width && cached.revision == block.revision
                });
            // Geometry queries trim even a matching render. Defer eviction
            // until the viewport blocks have been retained.
            let stop = rows.end.min(self.measure_block_end(index, width));
            if row < stop {
                if selected {
                    self.paint_block(index, width);
                    let block = &self.blocks[index];
                    let cached = block.cached.as_ref().expect("laid out block");
                    for row in row..stop {
                        let line = row - start;
                        visit(MappedRow {
                            block: index,
                            row,
                            block_source: &block.source,
                            line: &cached.lines.as_slice()[line],
                            source: &cached.map[line],
                            mapping: &cached.mappings[line],
                            join_sources: cached.join_sources(line),
                        });
                    }
                }
                if keep_window && (selected || already_painted) {
                    self.retain(index);
                }
            }
            if !keep_window {
                self.trim_cache();
            }
            row = stop;
        }
        self.finish_window();
    }

    /// Captures a row for later reading-position restoration or source selection.
    /// A selection can compare the returned [`DocumentAnchor::source_revision`]
    /// with [`Self::block_source_revision`] before reading its range.
    pub fn anchor_at(&mut self, row: usize, width: u16) -> Option<DocumentAnchor> {
        let result = self.locate(row, width).map(|index| {
            let line = row - self.offsets[index];
            let cached = self.paint_block(index, width);
            let source = cached.map[line].clone();
            let continuation = line - cached.first_row_of_source(source.source.start);
            let source_byte = cached.mappings[line]
                .columns
                .iter()
                .find(|span| span.copy && !span.source.is_empty())
                .map(|span| span.source.start);
            let block = &self.blocks[index];
            let anchor = DocumentAnchor {
                block: block.key.clone(),
                revision: block.revision,
                line,
                source,
                index_hint: index,
                source_revision: block.source_revision,
                source_byte,
                continuation,
            };
            self.retain(index);
            anchor
        });
        self.finish_window();
        result
    }

    /// Resolves a reading anchor at `width`. A surviving block uses the source
    /// position when it can, or clamps the old block-relative row to its height.
    /// If that block is absent or empty, picks the nearest following row at
    /// its original slot, then the start of the preceding nonempty block.
    ///
    /// For source selection, validate the revision independently of this
    /// reading-position fallback.
    pub fn resolve_anchor(&mut self, anchor: &DocumentAnchor, width: u16) -> Option<usize> {
        let row = if let Some(index) = self.index_of_block(&anchor.block) {
            let start = self.measure_to(index, width);
            let end = self.measure_block_end(index, width);
            if start == end {
                self.neighbor_row(start, width)
            } else {
                let local = if self.blocks[index].source_revision == anchor.source_revision {
                    self.paint_block(index, width).row_for_source(
                        &anchor.source.source,
                        anchor.source_byte,
                        anchor.continuation,
                    )
                } else {
                    None
                };
                Some(start + local.unwrap_or_else(|| anchor.line.min(end - start - 1)))
            }
        } else {
            let start = self.measure_to(anchor.index_hint.min(self.len()), width);
            self.neighbor_row(start, width)
        };
        self.trim_cache();
        row
    }

    fn neighbor_row(&mut self, row: usize, width: u16) -> Option<usize> {
        if self.locate(row, width).is_some() {
            Some(row)
        } else {
            let last = row.checked_sub(1)?;
            self.locate(last, width).map(|index| self.offsets[index])
        }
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
        let mut document = Document::new().with_cache_limit(1);
        document
            .push_text("alpha beta")
            .push_markdown("# Title\n\nbody")
            .push_text("delta");
        assert_eq!(document.line_count(6), 6);
        assert!(
            document.cached_rows() <= 1,
            "geometry returns no rendered rows"
        );
        assert_eq!(text_rows(&mut document, 6).len(), 6);
        assert_eq!(document.line_count(20), 5);
        assert!(
            document.cached_rows() <= 1,
            "a resize respects the budget too"
        );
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

    // A block queried at another width keeps its rows when a deep window can
    // locate its start using heights already measured at the window's width.
    #[test]
    fn a_deep_window_reuses_measured_heights_independently_of_rendered_rows() {
        let mut document = Document::new().with_cache_limit(2);
        document
            .push_text("alpha beta")
            .push_text("middle")
            .push_text("last");
        assert_eq!(document.line_count(6), 4);
        let wide = document.block_rows(0, 20).unwrap().clone();
        assert_eq!(window_rows(&mut document, 3, 1, 6), ["last"]);
        assert_eq!(document.cached_rows(), 2);
        assert!(Arc::ptr_eq(&wide, document.block_rows(0, 20).unwrap()));

        document.set_cache_limit(5);
        let middle = document.block_rows(1, 20).unwrap().clone();
        assert!(document.replace(0, "a\nb\nc"));
        assert_eq!(window_rows(&mut document, 4, 1, 6), ["last"]);
        assert!(Arc::ptr_eq(&middle, document.block_rows(1, 20).unwrap()));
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
        let mut document = Document::new().with_cache_limit(1);
        document.push_text("Alpha");
        document.push_markdown("middle\n\nalpha again");
        // "Alpha" is row 0, and the second match follows a blank row.
        assert_eq!(document.find("ALPHA", 20), vec![0, 3]);
        assert!(
            document.cached_rows() <= 1,
            "matches contain row numbers only"
        );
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
        let mut document = Document::new().with_cache_limit(2);
        document
            .push_text("alpha\nbeta")
            .push_markdown("alpha again")
            .push_text("gamma\nalpha last");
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
        assert_eq!(document.find_from("alpha", usize::MAX, 40), Some(0));
        assert_eq!(document.find_before("alpha", usize::MAX, 40), Some(4));
        assert!(document.cached_rows() <= 2);
    }

    // A row anchor stores its block identity and source position, while its
    // revision lets source selection detect an intervening replacement.
    #[test]
    fn a_reading_anchor_follows_its_source_across_reflow_and_edits() {
        let mut document = Document::new().with_cache_limit(0);
        document.push_text("above");
        assert!(document.push_with_key("reply", BlockKind::Markdown, "alpha beta gamma delta"));
        assert!(!document.push_with_key("reply", BlockKind::Text, "duplicate"));
        let anchor = document.anchor_at(3, 7).unwrap();
        assert_eq!(document.index_of_block(anchor.block()), Some(1));
        assert_eq!(document.block_key(1), Some(anchor.block()));
        assert_eq!(document.block_revision(1), Some(anchor.revision()));
        assert!(document.replace(0, "a\nb\nc"));
        assert!(document.append(1, " end"));
        assert_ne!(document.block_revision(1), Some(anchor.revision()));
        assert_eq!(
            document.block_source_revision(1),
            Some(anchor.source_revision())
        );
        // The source word "gamma" was in the third visual row of the reply.
        // At the new width it starts the second visual row, after three rows
        // of the changed prefix.
        assert_eq!(document.resolve_anchor(&anchor, 12), Some(4));
        assert_eq!(document.row_text(4, 12).as_deref(), Some("gamma delta"));
        assert!(document.replace(1, "changed"));
        assert_ne!(
            document.block_source_revision(1),
            Some(anchor.source_revision())
        );
        assert_eq!(document.resolve_anchor(&anchor, 12), Some(3));
        document.clear();
        assert_eq!(document.resolve_anchor(&anchor, 12), None);
        document.push_text("before").push_text("successor");
        assert_eq!(document.resolve_anchor(&anchor, 12), Some(1));
    }

    #[test]
    fn a_blank_reading_anchor_follows_its_source_across_reflow() {
        let mut document = Document::new();
        document.push_text("ab cd\n\nsecond");
        let anchor = document.anchor_at(1, 20).unwrap();
        assert_eq!(document.resolve_anchor(&anchor, 2), Some(2));

        // An incompatible edit uses the original row even when the new
        // source happens to have a blank line at the same byte offset.
        assert!(document.replace(0, "ef gh\n\nthird"));
        assert_eq!(document.resolve_anchor(&anchor, 2), Some(1));
    }

    // Streaming and replay have to agree: the same source arriving in pieces
    // must end up painted and copied the same way as the whole text arriving
    // at once, including the constructs a stream leaves unfinished for a while.
    #[test]
    fn a_streamed_block_ends_up_the_same_as_the_whole_one() {
        let source = concat!(
            "# 流式文档\n\n",
            "A paragraph with a [link][docs] and 中文 text.\n\n",
            "| column | value |\n| --- | --- |\n| a | 1 |\n\n",
            "[docs]: https://example.com\n\n",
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
        let expected = crate::markdown::render(source, 24, &MarkdownStyle::default());
        assert_eq!(streamed.rows(24), expected.lines);
        for (row, mapping) in expected.mappings.into_iter().enumerate() {
            assert_eq!(streamed.row_mapping(row, 24), Some(mapping));
        }
        for link in expected.links {
            assert_eq!(
                streamed.link_at(link.row, link.columns.start, 24),
                Some(link.url)
            );
        }
        assert!(
            whole
                .rows(24)
                .iter()
                .any(|row| row.to_string().contains("中文"))
        );
    }

    // A delimiter supplied later can make the parser reinterpret a blank line
    // as a table header. The table changes the layout and the source mapping.
    #[test]
    fn appending_a_markdown_table_delimiter_reflows_the_provisional_blank() {
        let mut document = Document::new();
        document.push_markdown("# Notes\n\n");
        assert_eq!(window_rows(&mut document, 0, 3, 20), ["Notes", ""]);
        let suffix = "| --- | --- |\n| a | b |";
        assert!(document.append(0, suffix));
        let source = format!("# Notes\n\n{suffix}");
        let whole = crate::markdown::render(&source, 20, &MarkdownStyle::default());
        assert_eq!(document.rows(20), whole.lines);
        for (row, mapping) in whole.mappings.into_iter().enumerate() {
            assert_eq!(document.row_mapping(row, 20), Some(mapping));
        }
    }
}

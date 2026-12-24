//! Markdown layout for Ratatui. Full rendering and incremental rendering use
//! the same parser and carry the same state across stable source boundaries.

use std::{borrow::Cow, collections::BTreeMap, ops::Range};

use crate::text::{
    grapheme_width, is_cjk_break_grapheme, terminal_escape_sequence_len, terminal_hyperlink_target,
    visible_width as display_width,
};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;

pub mod code;
mod engine;
mod links;
pub use links::{find_markdown_closing_delimiter, is_escaped_markdown_position};
mod mapping;
pub use mapping::{RowMapping, SourceSpan};
mod math;
mod render;
mod table;
use engine::*;

type Row = Vec<Run>;

/// The source of omitted whitespace indexed by the following row.
pub(crate) type JoinSources = Vec<(usize, Vec<SourceSpan>)>;

/// The styles a rendered document uses. Every field defaults to a modifier, so
/// a document reads without color on a monochrome terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarkdownStyle {
    /// Paragraph and list text.
    pub text: Style,
    /// Heading text, which a caller usually makes bold or colored.
    pub heading: Style,
    pub emphasis: Style,
    pub strong: Style,
    /// Struck-through text.
    pub strike: Style,
    /// Inline code and fenced code.
    pub code: Style,
    /// Blockquote text.
    pub quote: Style,
    /// Bullets, numbers, quote bars and fence markers.
    pub marker: Style,
    /// A quote's bar, which a host usually colors apart from list markers.
    pub quote_marker: Style,
    /// A table's edges and rules.
    pub table_border: Style,
    /// A table's header row, which a host usually makes bold text rather than
    /// a heading.
    pub table_header: Style,
    /// A link label and, when requested, its visible destination.
    pub link: Style,
    pub link_url: Style,
    /// Horizontal rules.
    pub rule: Style,
}

impl Default for MarkdownStyle {
    fn default() -> Self {
        Self {
            text: Style::default(),
            heading: Style::default().add_modifier(Modifier::BOLD),
            emphasis: Style::default().add_modifier(Modifier::ITALIC),
            strong: Style::default().add_modifier(Modifier::BOLD),
            strike: Style::default().add_modifier(Modifier::CROSSED_OUT),
            code: Style::default().add_modifier(Modifier::DIM),
            quote: Style::default().add_modifier(Modifier::DIM),
            marker: Style::default().add_modifier(Modifier::DIM),
            quote_marker: Style::default().add_modifier(Modifier::DIM),
            table_border: Style::default().add_modifier(Modifier::DIM),
            table_header: Style::default().add_modifier(Modifier::BOLD),
            link: Style::default(),
            link_url: Style::default(),
            rule: Style::default(),
        }
    }
}

/// The rendering choices a host can make without changing the styles.
///
/// The defaults are the ones this crate documents: a round bullet and link
/// labels without a hyperlink wrapper. A host that keeps the source's own
/// markers passes its own bullet, and one whose terminal speaks OSC 8 asks for
/// hyperlinks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarkdownOptions {
    /// The character a bullet starts with.
    pub bullet: char,
    /// Whether a supported link may be painted as an OSC 8 hyperlink. Ordinary rows stay plain.
    pub hyperlinks: bool,
    /// How a table draws its edges and rules.
    pub table: TableStyle,
    /// Whether a paragraph wraps at the width it is given. A host that wraps
    /// the rows again, such as a transcript with its own wrapper, turns this
    /// off and receives one row per source line.
    pub wrap: bool,
    /// Whether a heading keeps the `#` markers the author wrote.
    pub heading_markers: bool,
    /// Whether a quote repeats its bar on the rows an item wraps into.
    pub quote_rail: bool,
    /// Whether a quote wraps at the width even when `wrap` is off. A transcript
    /// leaves paragraphs as logical rows for its own wrapper but expects a
    /// quote to break under its bar.
    pub quote_wrap: bool,
    /// Whether a list item wraps at the width even when `wrap` is off, with the
    /// rows it continues on indented under its marker.
    pub list_wrap: bool,
    /// Separate adjacent blocks with a blank row when the source has none.
    pub block_spacing: bool,
    /// Keep the author's list marker instead of substituting `bullet`.
    pub source_bullets: bool,
    /// Columns per nested list level. Without a fixed indent, preserve the source indent.
    pub list_indent: Option<usize>,
    /// Retain heading markers at and above this level (unless all are enabled).
    pub heading_marker_min: usize,
    /// Show a link's destination in parentheses when it cannot be made clickable.
    pub show_link_destination: bool,
    /// Preserve the source of an image instead of displaying only its alt text.
    pub image_source: bool,
    /// Whether the page only shows the document, as most terminals do: nothing jumps to a
    /// section, opens a file or folds a `<details>` block. Such links then read as text that
    /// names their target, and a `<details>` block shows its summary above its content.
    pub static_page: bool,
}

/// How a rendered table separates its cells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TableStyle {
    /// A ` │ ` run between cells and no outer border, which keeps a narrow
    /// table readable.
    #[default]
    Separators,
    /// Box-drawing edges and rules around the header and the body.
    Box,
}

impl Default for MarkdownOptions {
    fn default() -> Self {
        Self {
            bullet: '•',
            hyperlinks: false,
            table: TableStyle::Separators,
            wrap: true,
            heading_markers: false,
            quote_rail: false,
            quote_wrap: false,
            list_wrap: true,
            block_spacing: false,
            source_bullets: false,
            list_indent: None,
            heading_marker_min: usize::MAX,
            show_link_destination: false,
            image_source: false,
            static_page: false,
        }
    }
}

/// Render a fenced block with the application's own rows.
///
/// `language` is the fence's info string, `source` its lines without the
/// fences, and `width` the columns the document is laid out at. Return `None`
/// for a language the renderer does not handle, which keeps the lines as
/// written.
pub trait FenceRenderer {
    fn render(&self, language: &str, source: &[&str], width: usize) -> Option<Vec<Line<'static>>>;

    /// Whether a complete fence can replace its already streamed rows. Return false for
    /// languages whose code rows become final at each newline.
    fn can_replace(&self, _language: &str) -> bool {
        true
    }

    /// Highlight a streaming row using state owned by the parse checkpoint.
    fn code_with_state(
        &self,
        language: &str,
        line: &str,
        _in_block_comment: &mut bool,
    ) -> Option<Line<'static>> {
        self.code(language, line)
    }

    /// A row drawn where a fence opens, before its code rows.
    ///
    /// The default draws nothing, which is the plain code block. A host that
    /// frames its blocks returns the top border here and the bottom one from
    /// [`FenceRenderer::close`].
    fn open(&self, _language: &str) -> Option<Line<'static>> {
        None
    }

    /// A row drawn where a fence closes.
    fn close(&self) -> Option<Line<'static>> {
        None
    }

    /// Replace one row of a fence that is still streaming.
    ///
    /// The default keeps the code as written. A host that highlights code, or
    /// draws a rail beside it, returns its own row here.
    fn code(&self, _language: &str, _line: &str) -> Option<Line<'static>> {
        None
    }
}

/// Keeps every fence as written.
struct Plain;

impl FenceRenderer for Plain {
    fn can_replace(&self, _: &str) -> bool {
        false
    }
    fn render(&self, _: &str, _: &[&str], _: usize) -> Option<Vec<Line<'static>>> {
        None
    }
}

/// Optional rendering extensions. The application supplies the formula engine
/// and can split a logical paragraph into independently formatted segments.
pub struct ParagraphSegment<'a> {
    pub text: &'a str,
    pub modifiers: Modifier,
}

pub trait MarkdownExtensions {
    /// Keep decoration separate from neighboring text of the same style in row-only output.
    /// This preserves grapheme boundaries for hosts that mark decorations on mapped rows.
    fn separate_decoration_spans(&self) -> bool {
        false
    }

    fn math(&self, _source: &str, _display: bool) -> Option<String> {
        None
    }

    /// Return the original source slices that should be treated as separate
    /// paragraphs, for a host-specific document format. The default uses the line.
    fn paragraph_segments<'a>(
        &self,
        _line: &'a str,
        _complete: bool,
    ) -> Option<Vec<ParagraphSegment<'a>>> {
        None
    }

    /// Resolve a link destination to a supported target URL, such as turning a host-resolved
    /// relative path into a local `file://` URL. Returning `None` falls back to
    /// [`terminal_hyperlink_target`].
    fn resolve_link(&self, _href: &str) -> Option<String> {
        None
    }
}

struct NoExtensions;
impl MarkdownExtensions for NoExtensions {}

/// The complete set of explicit inputs to the parser and renderer.
#[derive(Clone, Copy)]
pub struct MarkdownRenderer<'a> {
    pub style: &'a MarkdownStyle,
    pub options: MarkdownOptions,
    pub fences: &'a dyn FenceRenderer,
    pub extensions: &'a dyn MarkdownExtensions,
}

impl<'a> MarkdownRenderer<'a> {
    pub fn new(
        style: &'a MarkdownStyle,
        options: MarkdownOptions,
        fences: &'a dyn FenceRenderer,
    ) -> Self {
        Self {
            style,
            options,
            fences,
            extensions: &NoExtensions,
        }
    }

    pub fn render(self, text: &str, width: usize) -> Rendered {
        let mut state = MarkdownState::default();
        let text = MarkdownText::new(text);
        let source = MarkdownSource::new(&text, &mut state, self);
        source.render(0, &mut state, width, false).rendered
    }

    /// Render styled rows and link regions without tracking the original source bytes.
    pub fn render_rows(
        self,
        text: &str,
        width: usize,
        state: &mut MarkdownState,
        stop_at_cut: bool,
    ) -> StatefulRows {
        let text = MarkdownText::normalize(text, false);
        let source = MarkdownSource::new(&text, state, self);
        let (rows, used_lines) = source.append_rows(0, state, width, stop_at_cut);
        let used_lines = used_lines.map(|used| {
            let cut = source.starts[used];
            // Escape sequences at the cut belong to the unconsumed suffix.
            used + text
                .removed_newlines
                .iter()
                .take_while(|(offset, _)| *offset < cut)
                .map(|&(_, count)| count)
                .sum::<usize>()
        });
        let ends_with_newline = rows.terminated;
        let rendered = rows.finish(
            &text,
            self.options,
            width.max(1),
            self.extensions.separate_decoration_spans(),
            None,
        );
        StatefulRows {
            lines: rendered.lines,
            links: rendered.links,
            used_lines,
            ends_with_newline,
            definitions_changed: source.definitions_changed(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MarkdownReference {
    destination: String,
}

/// A parse checkpoint. Equal checkpoints under equal rendering inputs produce
/// equal output for the subsequent source, including fence highlighting.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MarkdownState {
    fence: Option<MarkdownFenceLayout>,
    width: usize,
    // A prepared segment resolves forward references before its first row.
    // Keep definitions consumed by the parser separately from that lookahead;
    // otherwise re-preparing a truncated suffix can resurrect a removed URL.
    references: std::sync::Arc<BTreeMap<String, MarkdownReference>>,
    consumed_references: std::sync::Arc<BTreeMap<String, MarkdownReference>>,
    lists: Vec<MarkdownListLevel>,
    in_html_comment: bool,
}

type MarkdownLayout = MarkdownState;

#[derive(Clone, Debug, PartialEq, Eq)]
struct MarkdownFenceLayout {
    character: char,
    minimum_length: usize,
    language: String,
    in_block_comment: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MarkdownListLevel {
    indent: usize,
    depth: usize,
    ordered: bool,
    next_number: u64,
    marker_width: usize,
}

struct MarkdownListMarker<'a> {
    indent: usize,
    ordered: bool,
    number: u64,
    marker: &'a str,
    task: Option<bool>,
    content: &'a str,
}

struct MarkdownInlineContext<'a> {
    references: &'a BTreeMap<String, MarkdownReference>,
    renderer: MarkdownRenderer<'a>,
    source: &'a MarkdownText<'a>,
    table_cell: bool,
}

impl<'a> MarkdownInlineContext<'a> {
    fn layout(layout: &'a MarkdownLayout, source: &'a MarkdownSource<'a>) -> Self {
        Self {
            references: &layout.references,
            renderer: source.renderer,
            source: source.text,
            table_cell: false,
        }
    }
}

/// Original text and its normalized layout input. Source offsets always name
/// the original UTF-8 bytes, including expanded tabs and CRLF line breaks.
pub struct MarkdownText<'a> {
    normalized: Cow<'a, str>,
    edits: Option<Vec<NormalizationEdit>>,
    track_join_sources: bool,
    // Row-only rendering needs the original line count, without a byte map.
    removed_newlines: Vec<(usize, usize)>,
}

struct NormalizationEdit {
    normalized: Range<usize>,
    original: Range<usize>,
}

impl<'a> MarkdownText<'a> {
    pub fn new(text: &'a str) -> Self {
        Self::normalize(text, true)
    }

    pub(crate) fn for_document(text: &'a str) -> Self {
        let mut text = Self::new(text);
        text.track_join_sources = true;
        text
    }

    fn normalize(text: &'a str, track_source: bool) -> Self {
        let mut edits = track_source.then(Vec::new);
        let mut removed_newlines = Vec::new();
        let normalized = if text.chars().any(|c| c != '\n' && c.is_control()) {
            let mut plain = String::with_capacity(text.len());
            let mut offset = 0;
            while offset < text.len() {
                let rest = &text[offset..];
                let ch = rest.chars().next().expect("a nonempty suffix");
                let (consumed, replacement) = match ch {
                    '\t' => (1, "   "),
                    '\r' if rest.starts_with("\r\n") => (2, "\n"),
                    '\r' => (1, ""),
                    '\x1b' => (terminal_escape_sequence_len(rest).unwrap_or(rest.len()), ""),
                    c if c != '\n' && c.is_control() => (c.len_utf8(), ""),
                    _ => {
                        plain.push(ch);
                        offset += ch.len_utf8();
                        continue;
                    }
                };
                let start = plain.len();
                plain.push_str(replacement);
                if let Some(edits) = &mut edits {
                    edits.push(NormalizationEdit {
                        normalized: start..plain.len(),
                        original: offset..offset + consumed,
                    });
                } else if ch == '\x1b' {
                    let count = rest.as_bytes()[..consumed]
                        .iter()
                        .filter(|&&byte| byte == b'\n')
                        .count();
                    if count > 0 {
                        removed_newlines.push((start, count));
                    }
                }
                offset += consumed;
            }
            Cow::Owned(plain)
        } else {
            Cow::Borrowed(text)
        };
        Self {
            normalized,
            edits,
            track_join_sources: false,
            removed_newlines,
        }
    }

    fn offset_of(&self, slice: &str) -> Option<Range<usize>> {
        self.edits.as_ref()?;
        let start = (slice.as_ptr() as usize).checked_sub(self.normalized.as_ptr() as usize)?;
        let range = start..start.checked_add(slice.len())?;
        self.normalized
            .get(range.clone())
            .filter(|source| std::ptr::eq(*source, slice))?;
        Some(range)
    }

    fn original_range(&self, range: Range<usize>) -> Range<usize> {
        let edits = self.edits.as_ref().expect("source tracking is enabled");
        if edits.is_empty() {
            return range;
        }
        let boundary = |offset: usize, end: bool| {
            let index = edits.partition_point(|edit| edit.normalized.end <= offset);
            if let Some(edit) = edits
                .get(index)
                .filter(|edit| edit.normalized.start <= offset)
            {
                if end && offset > edit.normalized.start {
                    return edit.original.end;
                }
                return edit.original.start;
            }
            if index == 0 {
                offset
            } else {
                let edit = &edits[index - 1];
                edit.original.end + offset.saturating_sub(edit.normalized.end)
            }
        };
        let start = boundary(range.start, false);
        start..boundary(range.end, true).max(start)
    }
}

/// The prepared source is scanned once for reference definitions and line
/// boundaries. Every stable cut reuses this source without rescanning its suffix.
pub struct MarkdownSource<'a> {
    text: &'a MarkdownText<'a>,
    lines: Vec<&'a str>,
    starts: Vec<usize>,
    definitions: Vec<bool>,
    renderer: MarkdownRenderer<'a>,
    definitions_changed: bool,
}

impl<'a> MarkdownSource<'a> {
    pub fn new(
        text: &'a MarkdownText<'a>,
        state: &mut MarkdownState,
        renderer: MarkdownRenderer<'a>,
    ) -> Self {
        let starts = line_starts(&text.normalized);
        let lines: Vec<&str> = text.normalized.split('\n').collect();
        let before = std::mem::replace(&mut state.references, state.consumed_references.clone());
        let definitions = links::collect_markdown_references(&lines, state);
        let definitions_changed = before != state.references;
        Self {
            text,
            starts,
            lines,
            renderer,
            definitions,
            definitions_changed,
        }
    }

    fn tail(&self, index: usize) -> &str {
        &self.text.normalized[self.starts[index]..]
    }

    fn source_range(&self, start: usize, end_inclusive: usize) -> Range<usize> {
        if self.text.edits.is_none() {
            return 0..0;
        }
        let start = self.starts[start.min(self.starts.len() - 1)];
        let end = self
            .starts
            .get(end_inclusive + 1)
            .map_or(self.text.normalized.len(), |end| end - 1);
        self.text.original_range(start..end.max(start))
    }

    /// The original UTF-8 byte offset of a prepared (normalized) line or the end of the input.
    pub fn byte_at_line(&self, line: usize) -> usize {
        let offset = self
            .starts
            .get(line)
            .copied()
            .unwrap_or(self.text.normalized.len());
        self.text.original_range(offset..offset).start
    }

    /// Whether this segment changes the reference environment of earlier rows.
    pub fn definitions_changed(&self) -> bool {
        self.definitions_changed
    }

    /// Render from a prepared (normalized) line, optionally stopping at the first stable cut.
    pub fn render(
        &self,
        first_line: usize,
        state: &mut MarkdownState,
        width: usize,
        stop_at_cut: bool,
    ) -> MarkdownChunk {
        self.render_with_join_sources(first_line, state, width, stop_at_cut, None)
    }

    pub(crate) fn render_with_join_sources(
        &self,
        first_line: usize,
        state: &mut MarkdownState,
        width: usize,
        stop_at_cut: bool,
        joins: Option<&mut JoinSources>,
    ) -> MarkdownChunk {
        let (rows, used_lines) = self.append_rows(first_line, state, width, stop_at_cut);
        let ends_with_newline = rows.terminated;
        let rendered = rows.finish(self.text, self.renderer.options, width.max(1), false, joins);
        MarkdownChunk {
            rendered,
            used_lines,
            ends_with_newline,
        }
    }

    fn append_rows(
        &self,
        first_line: usize,
        state: &mut MarkdownState,
        width: usize,
        stop_at_cut: bool,
    ) -> (Rows, Option<usize>) {
        let mut rows = Rows::new(
            self.renderer.options.block_spacing,
            self.text.edits.is_some(),
        );
        let used_lines = render::append_layout(
            &mut rows,
            self,
            first_line,
            state,
            width.max(1),
            stop_at_cut,
        );
        let end = used_lines.map_or(self.lines.len(), |used| first_line + used);
        for (index, _) in self
            .definitions
            .iter()
            .enumerate()
            .take(end)
            .skip(first_line)
            .filter(|(_, defined)| **defined)
        {
            if let Some((label, destination)) = links::parse_definition(self.lines[index]) {
                std::sync::Arc::make_mut(&mut state.consumed_references)
                    .entry(label)
                    .or_insert(MarkdownReference { destination });
            }
        }
        (rows, used_lines)
    }
}

fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i + 1))
        .collect()
}

/// One row and its corresponding range in the original UTF-8 source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRow {
    pub source: Range<usize>,
    pub wrapped: bool,
    pub literal: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rendered {
    pub lines: Vec<Line<'static>>,
    pub rows: Vec<SourceRow>,
    pub links: Vec<Link>,
    /// Cell-level source and copy information, in the same order as `lines`.
    pub mappings: Vec<RowMapping>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub row: usize,
    pub columns: Range<usize>,
    pub url: String,
}

impl Rendered {
    pub fn link_at(&self, row: usize, column: usize) -> Option<&str> {
        self.links
            .iter()
            .find(|link| link.row == row && link.columns.contains(&column))
            .map(|link| link.url.as_str())
    }

    /// Source behind a row range, coalescing rows of the same original block.
    pub fn source_of(&self, rows: Range<usize>, text: &str) -> String {
        let mut copied = String::new();
        let mut written = None;
        for row in self.rows.get(rows).unwrap_or_default() {
            if row.source.is_empty() || written.is_some_and(|end| row.source.end <= end) {
                continue;
            }
            let start = written.map_or(row.source.start, |end: usize| end.max(row.source.start));
            if !copied.is_empty() && !copied.ends_with('\n') {
                copied.push('\n');
            }
            if let Some(part) = text.get(start..row.source.end) {
                copied.push_str(part);
            }
            written = Some(row.source.end);
        }
        if !copied.is_empty() {
            copied.push('\n');
        }
        copied
    }

    /// The copyable text within the selected display columns of one row.
    pub fn copy_row(&self, row: usize, columns: Range<usize>) -> Option<String> {
        let line = self.lines.get(row)?.to_string();
        let map = self.mappings.get(row)?;
        Some(
            map.spans_in_columns(&columns)
                .filter(|span| span.copy)
                .filter_map(|span| line.get(span.bytes))
                .collect(),
        )
    }

    /// Rows for the protocol-aware painter. Ordinary Ratatui rows remain available in `lines`.
    pub fn protocol_lines(&self) -> Vec<Line<'static>> {
        let mut lines = self.lines.clone();
        engine::attach_hyperlinks(&mut lines, &self.links);
        lines
    }

    /// Consume the layout and attach links to the rows without copying the row strings.
    pub fn into_protocol_lines(mut self) -> Vec<Line<'static>> {
        engine::attach_hyperlinks(&mut self.lines, &self.links);
        self.lines
    }
}

/// A prepared source's layout through the next cut or the end of the input.
#[derive(Debug)]
pub struct MarkdownChunk {
    pub rendered: Rendered,
    /// Number of prepared (normalized) lines through a cut, or `None` at the end of the input.
    pub used_lines: Option<usize>,
    pub ends_with_newline: bool,
}

#[derive(Debug)]
pub struct StatefulRows {
    /// Ordinary Ratatui rows before conversion with [`Self::into_protocol_rows`].
    pub lines: Vec<Line<'static>>,
    /// Link regions measured in display cells of these rows.
    pub links: Vec<Link>,
    /// Number of original source lines through a cut, or `None` at the end of the input.
    pub used_lines: Option<usize>,
    pub ends_with_newline: bool,
    pub definitions_changed: bool,
}

impl StatefulRows {
    /// Attach OSC 8 links to the ordinary rows once, for a protocol-aware painter.
    pub fn into_protocol_rows(mut self) -> Self {
        engine::attach_hyperlinks(&mut self.lines, &self.links);
        self
    }
}

pub fn render_stateful(
    text: &str,
    width: u16,
    style: &MarkdownStyle,
    fences: &dyn FenceRenderer,
    options: MarkdownOptions,
    state: &mut MarkdownState,
    stop_at_cut: bool,
) -> StatefulRows {
    MarkdownRenderer::new(style, options, fences).render_rows(
        text,
        usize::from(width),
        state,
        stop_at_cut,
    )
}

impl MarkdownState {
    /// Whether a cut was rendered against definitions in the unconsumed suffix.
    /// Re-preparing that suffix compares the effective definition environment.
    pub fn references_are_provisional(&self) -> bool {
        self.references != self.consumed_references
    }

    pub fn close_open_fence(&self, fences: &dyn FenceRenderer) -> Option<Line<'static>> {
        self.fence.as_ref()?;
        fences.close()
    }
    pub fn fence_open(&self) -> bool {
        self.fence.is_some()
    }
}

pub fn render_with_options(
    text: &str,
    width: u16,
    style: &MarkdownStyle,
    fences: &dyn FenceRenderer,
    options: MarkdownOptions,
) -> Rendered {
    MarkdownRenderer::new(style, options, fences).render(text, usize::from(width))
}
pub fn render_with(
    text: &str,
    width: u16,
    style: &MarkdownStyle,
    fences: &dyn FenceRenderer,
) -> Rendered {
    render_with_options(text, width, style, fences, MarkdownOptions::default())
}
pub fn render(text: &str, width: u16, style: &MarkdownStyle) -> Rendered {
    render_with(text, width, style, &Plain)
}
pub fn lines_with(
    text: &str,
    width: u16,
    style: &MarkdownStyle,
    fences: &dyn FenceRenderer,
) -> Vec<Line<'static>> {
    MarkdownRenderer::new(style, MarkdownOptions::default(), fences)
        .render_rows(
            text,
            usize::from(width),
            &mut MarkdownState::default(),
            false,
        )
        .lines
}
pub fn lines(text: &str, width: u16, style: &MarkdownStyle) -> Vec<Line<'static>> {
    lines_with(text, width, style, &Plain)
}

#[cfg(test)]
mod tests;

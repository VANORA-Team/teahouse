//! A small Markdown renderer for terminal rows.
//!
//! The subset is deliberate: headings, paragraphs with inline emphasis,
//! strikethrough and code, fenced code blocks, bullet and numbered lists that
//! keep a nested item's depth, and blockquotes. A backslash shows the marker
//! characters the inline styles use as text, and a code span keeps its content
//! literal. A construct the renderer does not know stays as the text the author
//! wrote, so nothing disappears while the rest of the document keeps its shape.
//!
//! A line renders to [`Line`]s that any Ratatui surface can paint, and a
//! paragraph wraps at the width it is given. Colors come from [`MarkdownStyle`]
//! so the application keeps its own palette.

use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

use std::{collections::HashMap, ops::Range};

use unicode_segmentation::UnicodeSegmentation;

use crate::text::{grapheme_width, visible_width, wrap_tagged};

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
        }
    }
}

/// Whether `url` is a plain http(s) destination safe to hand to a terminal.
fn safe_url(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://"))
        && !url
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
}

/// Wrap columns `range` of `row` in an OSC 8 open and close sequence.
///
/// Columns count display cells, so a run is split where the range starts and
/// ends; the sequences themselves sit outside any grapheme.
fn wrap_columns(row: &mut Line<'static>, range: Range<usize>, url: &str) {
    let mut spans = Vec::with_capacity(row.spans.len() + 2);
    let mut column = 0;
    let open = format!("\x1b]8;;{url}\x1b\\");
    let close = "\x1b]8;;\x1b\\";
    let mut opened = false;
    for span in row.spans.drain(..) {
        let mut text = String::new();
        for grapheme in span.content.graphemes(true) {
            let start = column;
            let end = column + grapheme_width(grapheme);
            if !opened && start >= range.start && end <= range.end {
                if !text.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut text), span.style));
                }
                spans.push(Span::raw(open.clone()));
                opened = true;
            }
            if opened && column == range.end {
                if !text.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut text), span.style));
                }
                spans.push(Span::raw(close));
                opened = false;
            }
            text.push_str(grapheme);
            column = end;
        }
        if !text.is_empty() {
            spans.push(Span::styled(text, span.style));
        }
    }
    if opened {
        spans.push(Span::raw(close));
    }
    row.spans = spans;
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
    /// Whether a link label carries an OSC 8 hyperlink for its destination.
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
    fn render(&self, _: &str, _: &[&str], _: usize) -> Option<Vec<Line<'static>>> {
        None
    }
}

/// Render `text` into rows at most `width` columns wide.
///
/// A code fence keeps its lines as written, because wrapping source would move
/// what the reader copies. Every other block wraps at spaces, and a list or
/// quote indents the rows its item continues on.
pub fn lines(text: &str, width: u16, style: &MarkdownStyle) -> Vec<Line<'static>> {
    lines_with(text, width, style, &Plain)
}

/// Render `text`, handing each fenced block to `fences`.
pub fn lines_with(
    text: &str,
    width: u16,
    style: &MarkdownStyle,
    fences: &dyn FenceRenderer,
) -> Vec<Line<'static>> {
    render_with(text, width, style, fences).lines
}

/// One rendered row and the bytes of the source text it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRow {
    /// The source bytes this row shows. Rows a block wrapped into share the
    /// block's range; a code row keeps the range of its own line.
    pub source: Range<usize>,
    /// Whether the row continues the row above instead of starting a block.
    pub wrapped: bool,
    /// Whether the row shows source as written, which copies without markup.
    pub literal: bool,
}

/// A rendered document: the rows to paint and where each one came from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rendered {
    pub lines: Vec<Line<'static>>,
    pub rows: Vec<SourceRow>,
    /// Where each link label landed, so a click can open the destination.
    pub links: Vec<Link>,
}

/// One link label as it was painted.
///
/// The columns are zero-based terminal display cells from the first column of
/// `row` and follow the label even when the paragraph around it wrapped. A
/// label split across rows reports one entry per row, so a hit anywhere on it
/// finds the destination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub row: usize,
    pub columns: Range<usize>,
    pub url: String,
}

impl Rendered {
    /// The destination of the link at `row` and display `column`, when one is
    /// painted there.
    pub fn link_at(&self, row: usize, column: usize) -> Option<&str> {
        self.links
            .iter()
            .find(|link| link.row == row && link.columns.contains(&column))
            .map(|link| link.url.as_str())
    }

    /// Wrap each link label in an OSC 8 sequence for its destination.
    ///
    /// The wrapper paints no cells, so the rows keep the columns their links
    /// recorded; a destination that is not a plain http(s) URL is left alone
    /// rather than emitted into the terminal.
    fn apply_hyperlinks(&mut self) {
        if self.links.is_empty() {
            return;
        }
        let links = self.links.clone();
        for link in links {
            let Some(row) = self.lines.get_mut(link.row) else {
                continue;
            };
            if !safe_url(&link.url) || link.columns.is_empty() {
                continue;
            }
            wrap_columns(row, link.columns.clone(), &link.url);
        }
    }

    /// The source text of `rows`, which is what copying a rendered selection
    /// as Markdown needs.
    ///
    /// Rows a block wrapped into share its range, so each block is copied once.
    /// Blank rows contribute nothing.
    pub fn source_of(&self, rows: Range<usize>, text: &str) -> String {
        let mut copied = String::new();
        for row in self.rows.get(rows).unwrap_or_default() {
            if row.wrapped {
                continue;
            }
            let part = text.get(row.source.clone()).unwrap_or_default();
            if part.is_empty() {
                continue;
            }
            if !copied.is_empty() {
                copied.push('\n');
            }
            copied.push_str(part);
        }
        if !copied.is_empty() {
            copied.push('\n');
        }
        copied
    }
}

/// Render `text` into rows together with their source ranges.
pub fn render(text: &str, width: u16, style: &MarkdownStyle) -> Rendered {
    render_with(text, width, style, &Plain)
}

/// The destination a line defines for a reference link, as `[id]: url`.
fn definition(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix('[')?;
    let close = rest.find("]:")?;
    let id = rest[..close].trim();
    let url = rest[close + 2..].trim();
    (!id.is_empty() && !url.is_empty()).then_some((id, url))
}

/// Collect definitions only from block-level lines, never from fenced code.
/// Forward references still work because this scan precedes rendering.
fn collect_definitions(source: &[(usize, &str)]) -> HashMap<String, String> {
    let mut definitions = HashMap::new();
    let mut index = 0;
    while index < source.len() {
        let line = source[index].1;
        index += 1;
        if let Some(fence) = opening_fence(line) {
            while index < source.len() {
                let code = source[index].1;
                index += 1;
                if is_closing_fence(code, fence) {
                    break;
                }
            }
            continue;
        }
        if let Some((id, url)) = definition(line) {
            definitions.insert(id.to_lowercase(), url.to_owned());
        }
    }
    definitions
}

/// What carries between the segments of one streamed document.
///
/// A transcript renders its text in pieces: the rows before the first cut do
/// not depend on the text after it, so a long document parses once instead of
/// again on every frame. The state holds what a later piece needs from the
/// earlier ones: the reference definitions, and a fence a piece ended inside
/// of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MarkdownState {
    definitions: HashMap<String, String>,
    fence: Option<StreamFence>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StreamFence {
    character: char,
    length: usize,
    language: String,
}

/// One segment's rows and how much of it they cover.
#[derive(Debug)]
pub struct StatefulRows {
    pub lines: Vec<Line<'static>>,
    /// How many input lines the rows cover when a cut ended the segment, or
    /// `None` when it rendered the rest of the input.
    pub used_lines: Option<usize>,
    pub ends_with_newline: bool,
    /// Whether this segment added reference definitions. A caller that already
    /// painted earlier rows re-renders from the start when this is true,
    /// because a link before the definition may now resolve.
    pub definitions_changed: bool,
}

/// Render one segment of a streamed document, stopping at the first cut.
///
/// A cut is the end of a blank line outside a fence, or the end of a line
/// inside a fence: the rows before it do not depend on the text that follows,
/// so the next call continues from `state` after the lines this one used. The
/// reference definitions a segment holds join `state`, which is what lets a
/// link in a later segment resolve against one written earlier.
pub fn render_stateful(
    text: &str,
    width: u16,
    style: &MarkdownStyle,
    fences: &dyn FenceRenderer,
    options: MarkdownOptions,
    state: &mut MarkdownState,
    stop_at_cut: bool,
) -> StatefulRows {
    let mut lines: Vec<&str> = Vec::new();
    let mut starts = Vec::new();
    let mut offset = 0;
    for chunk in text.split_inclusive('\n') {
        let line = chunk.strip_suffix('\n').unwrap_or(chunk);
        let line = line.strip_suffix('\r').unwrap_or(line);
        lines.push(line);
        starts.push(offset);
        offset += chunk.len();
    }
    let mut scanned = Vec::with_capacity(lines.len());
    let mut offset = 0;
    for line in &lines {
        scanned.push((offset, *line));
        offset += line.len() + 1;
    }
    let mut definitions_changed = false;
    for (id, url) in collect_definitions(&scanned) {
        if state.definitions.get(&id) != Some(&url) {
            definitions_changed = true;
        }
        state.definitions.insert(id, url);
    }
    let ends_with_newline = text.ends_with('\n');

    // Find the first cut and the fence the segment ends inside of. The fence
    // this call continues is the one the state carried in, not the one it
    // leaves behind. The scan runs even without a cut, because the fence a
    // finished segment ends inside of is what the host closes at the end.
    let carried = state.fence.clone();
    let mut fence = carried.clone();
    let mut cut = lines.len();
    for (index, line) in lines.iter().enumerate() {
        match &fence {
            Some(open) => {
                if is_stream_closing(line, open) {
                    fence = None;
                } else if stop_at_cut {
                    cut = index + 1;
                    break;
                }
            }
            None => {
                if line.trim().is_empty() {
                    if stop_at_cut {
                        cut = index + 1;
                        break;
                    }
                } else if let Some(open) = opening_fence(line) {
                    fence = Some(StreamFence {
                        character: open.character,
                        length: open.length,
                        language: line
                            .trim_start()
                            .trim_start_matches(open.character)
                            .trim()
                            .to_owned(),
                    });
                }
            }
        }
    }

    // The fence the rendered prefix ends inside of is what the next segment
    // continues: the scan leaves it open when the cut lands on a code row.
    state.fence = fence;

    // Rebuild the text the renderer sees: the destinations this state carries,
    // then the fence a previous piece left open, then the segment's lines.
    let mut prepared = String::new();
    for (id, url) in &state.definitions {
        prepared.push_str(&format!("[{id}]: {url}\n"));
    }
    if let Some(open) = &carried {
        prepared.push_str(&format!(
            "{}{}\n",
            open.character.to_string().repeat(open.length),
            open.language
        ));
    }
    for line in lines.iter().take(cut) {
        prepared.push_str(line);
        prepared.push('\n');
    }
    // A carried fence already drew its opening row in the segment that began
    // it, so the continuation delegates everything except that row.
    let continued = Continued {
        fences,
        skip: carried.is_some(),
    };
    let rendered = render_with_options(&prepared, width, style, &continued, options);
    StatefulRows {
        lines: rendered.lines,
        used_lines: (cut < lines.len()).then_some(cut),
        ends_with_newline,
        definitions_changed,
    }
}

impl MarkdownState {
    /// The row that closes the fence a stream still has open.
    ///
    /// A viewport paints the bottom of a block while its fence is still
    /// streaming, so it asks the renderer for the closing row the complete
    /// document would end with. `None` when no fence is open or the renderer
    /// draws no frame.
    pub fn close_open_fence(&self, fences: &dyn FenceRenderer) -> Option<Line<'static>> {
        self.fence.as_ref()?;
        fences.close()
    }

    /// Whether a fence is open at the end of the rendered text.
    pub fn fence_open(&self) -> bool {
        self.fence.is_some()
    }
}

/// A fence renderer that leaves out the opening row of a fence a previous
/// segment already opened.
struct Continued<'a> {
    fences: &'a dyn FenceRenderer,
    skip: bool,
}

impl FenceRenderer for Continued<'_> {
    fn render(&self, language: &str, source: &[&str], width: usize) -> Option<Vec<Line<'static>>> {
        self.fences.render(language, source, width)
    }

    fn open(&self, language: &str) -> Option<Line<'static>> {
        if self.skip {
            None
        } else {
            self.fences.open(language)
        }
    }

    fn close(&self) -> Option<Line<'static>> {
        self.fences.close()
    }

    fn code(&self, language: &str, line: &str) -> Option<Line<'static>> {
        self.fences.code(language, line)
    }
}

fn is_stream_closing(line: &str, fence: &StreamFence) -> bool {
    let trimmed = line.trim();
    let length = trimmed
        .chars()
        .take_while(|c| *c == fence.character)
        .count();
    length >= fence.length && trimmed.chars().all(|c| c == fence.character)
}

/// Render `text` with `fences`, keeping each row's source range.
///
/// A reference link resolves against the definitions in this same text, which
/// is what a block on its own can see; a definition line takes no row and
/// shows nothing. An image shows its alt text and nothing is fetched.
pub fn render_with(
    text: &str,
    width: u16,
    style: &MarkdownStyle,
    fences: &dyn FenceRenderer,
) -> Rendered {
    render_with_options(text, width, style, fences, MarkdownOptions::default())
}

/// Render `text` with `fences` and the host's own choices.
pub fn render_with_options(
    text: &str,
    width: u16,
    style: &MarkdownStyle,
    fences: &dyn FenceRenderer,
    options: MarkdownOptions,
) -> Rendered {
    let width = usize::from(width.max(1));
    let mut rendered = Rendered::default();
    let mut source = Vec::new();
    let mut offset = 0;
    for chunk in text.split_inclusive('\n') {
        let line = chunk.strip_suffix('\n').unwrap_or(chunk);
        let line = line.strip_suffix('\r').unwrap_or(line);
        source.push((offset, line));
        offset += chunk.len();
    }
    let definitions = collect_definitions(&source);
    let context = Context {
        style,
        definitions: &definitions,
        options,
    };
    let mut index = 0;
    while index < source.len() {
        let (start, line) = source[index];
        index += 1;
        let range = start..start + line.len();
        // A definition line names a destination for the links elsewhere, so it
        // takes no row of its own.
        if definition(line).is_some() {
            continue;
        }
        if line.trim().is_empty() {
            rendered.push(Line::default(), range, false, false);
            continue;
        }
        if let Some(fence) = opening_fence(line) {
            let language = line
                .trim_start()
                .trim_start_matches(fence.character)
                .trim()
                .to_owned();
            let mut block = Vec::new();
            let mut block_end = range.end;
            let mut closed = false;
            while index < source.len() {
                let (code_start, code) = source[index];
                index += 1;
                if is_closing_fence(code, fence) {
                    closed = true;
                    break;
                }
                block.push((code_start, code));
                block_end = code_start + code.len();
            }
            let lines: Vec<&str> = block.iter().map(|(_, code)| *code).collect();
            // Only a fence that closed can be replaced whole; one still
            // streaming draws its rows through `open` and `code`, and the host
            // closes it from the state when the stream ends.
            let whole = closed
                .then(|| fences.render(&language, &lines, width))
                .flatten();
            match whole {
                Some(custom) => {
                    for line in custom {
                        rendered.push(line, range.start..block_end, false, true);
                    }
                }
                None => {
                    if let Some(row) = fences.open(&language) {
                        rendered.push(row, range.clone(), false, true);
                    }
                    for (code_start, code) in block {
                        let range = code_start..code_start + code.len();
                        let row = fences
                            .code(&language, code)
                            .unwrap_or_else(|| Line::styled(code.to_owned(), style.code));
                        rendered.push(row, range, false, true);
                    }
                    if closed && let Some(row) = fences.close() {
                        rendered.push(row, range.start..block_end, false, true);
                    }
                }
            }
            continue;
        }
        if line.contains('|')
            && source
                .get(index)
                .is_some_and(|(_, next)| is_table_delimiter(next))
        {
            let header = table_cells(line);
            let (delimiter_start, delimiter) = source[index];
            index += 1;
            let mut body = Vec::new();
            while index < source.len() && source[index].1.contains('|') {
                let (row_start, row) = source[index];
                body.push((row_start..row_start + row.len(), table_cells(row)));
                index += 1;
            }
            let end = body
                .last()
                .map_or(delimiter_start + delimiter.len(), |(range, _)| range.end);
            rendered.table(header, body, width, &context, range.start..end);
            continue;
        }
        if let Some(content) = heading(line) {
            let content = if context.options.heading_markers {
                line
            } else {
                content
            };
            rendered.block("", content, width, style.heading, &context, range);
            continue;
        }
        if let Some(item) = list_item(line) {
            let marker = if item.separator.is_empty() {
                format!("{}{} ", " ".repeat(item.indent), context.options.bullet)
            } else {
                format!(
                    "{}{}{} ",
                    " ".repeat(item.indent),
                    item.marker,
                    item.separator
                )
            };
            rendered.block(&marker, item.content, width, style.text, &context, range);
            continue;
        }
        if let Some(content) = line.trim_start().strip_prefix("> ") {
            rendered.quote(content, width, &context, range);
            continue;
        }
        rendered.block("", line, width, style.text, &context, range);
    }
    if options.hyperlinks {
        rendered.apply_hyperlinks();
    }
    rendered
}

/// One tag per grapheme of a line: which link, if any, produced it.
fn link_tags(links: &[InlineLink], graphemes: usize) -> Vec<Option<usize>> {
    let mut tags = vec![None; graphemes];
    for (index, link) in links.iter().enumerate() {
        for tag in tags
            .iter_mut()
            .take(link.graphemes.end.min(graphemes))
            .skip(link.graphemes.start)
        {
            *tag = Some(index);
        }
    }
    tags
}

/// Build tags only when a line actually contains a link. Empty tags are
/// accepted by the wrapping and clipping paths and avoid allocating metadata
/// for the common no-link case.
fn span_link_tags(spans: &[Span<'_>], links: &[InlineLink]) -> Vec<Option<usize>> {
    if links.is_empty() {
        return Vec::new();
    }
    let graphemes = spans
        .iter()
        .map(|span| span.content.graphemes(true).count())
        .sum();
    link_tags(links, graphemes)
}

/// What the block writers share: the styles to paint and the destinations a
/// reference link can name.
struct Context<'a> {
    style: &'a MarkdownStyle,
    definitions: &'a HashMap<String, String>,
    options: MarkdownOptions,
}

/// A label the inline parser recognized, its destination and how much source
/// it took.
struct InlineLinkOut {
    label: String,
    /// The destination, or `None` for an image, whose alt text is all a
    /// terminal can show.
    url: Option<String>,
    consumed: usize,
}

/// The label, destination and length of the link or image `text` starts with.
fn link_at(text: &str, definitions: &HashMap<String, String>) -> Option<InlineLinkOut> {
    let (image, rest) = match text.strip_prefix("![") {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('[')?),
    };
    let close = rest.find(']')?;
    let label = unescape(&rest[..close]);
    let after = &rest[close + 1..];
    let (url, rest) = if let Some(after) = after.strip_prefix('(') {
        let end = after.find(')')?;
        (after[..end].to_owned(), &after[end + 1..])
    } else {
        let after = after.strip_prefix('[')?;
        // A reference names its destination in a definition line. Without one
        // the brackets are the text the author wrote.
        let end = after.find(']')?;
        let id = &after[..end];
        let id = if id.is_empty() { &rest[..close] } else { id };
        let url = definitions.get(&id.to_lowercase())?.clone();
        (url, &after[end + 1..])
    };
    Some(InlineLinkOut {
        label,
        // An image keeps its alt text without a destination to open.
        url: (!image).then_some(url),
        consumed: text.len() - rest.len(),
    })
}

/// A link the inline parser found, in graphemes of the line it produced.
struct InlineLink {
    graphemes: Range<usize>,
    url: String,
}

/// A fenced block's marker: its character and how many of them opened it.
#[derive(Clone, Copy)]
struct Fence {
    character: char,
    length: usize,
}

fn opening_fence(line: &str) -> Option<Fence> {
    let trimmed = line.trim_start();
    let character = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let length = trimmed.chars().take_while(|c| *c == character).count();
    (length >= 3).then_some(Fence { character, length })
}

fn is_closing_fence(line: &str, fence: Fence) -> bool {
    let trimmed = line.trim();
    let length = trimmed
        .chars()
        .take_while(|c| *c == fence.character)
        .count();
    length >= fence.length && trimmed.chars().all(|c| c == fence.character)
}

/// The content of an ATX heading, with its markers removed.
fn heading(line: &str) -> Option<&str> {
    let level = line.chars().take_while(|c| *c == '#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &line[level..];
    rest.strip_prefix(' ').or(rest.is_empty().then_some(""))
}

struct ListItem<'a> {
    /// Columns the item is indented by, which is how a nested list keeps its
    /// depth when the rows are painted.
    indent: usize,
    marker: &'a str,
    separator: &'a str,
    content: &'a str,
}

fn list_item(line: &str) -> Option<ListItem<'_>> {
    let trimmed = line.trim_start();
    let indent = visible_width(&line[..line.len() - trimmed.len()]);
    if ['-', '*', '+']
        .into_iter()
        .any(|marker| trimmed.starts_with(&format!("{marker} ")))
    {
        return Some(ListItem {
            indent,
            marker: "",
            separator: "",
            content: &trimmed[2..],
        });
    }
    let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
    if digits > 0 && trimmed[digits..].starts_with(". ") {
        return Some(ListItem {
            indent,
            marker: &trimmed[..digits],
            separator: ".",
            content: &trimmed[digits + 2..],
        });
    }
    None
}

/// Whether `line` is a table's `| --- | --- |` delimiter row.
fn is_table_delimiter(line: &str) -> bool {
    let cells = table_cells(line);
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let cell = cell.trim_matches(':');
            cell.len() >= 3 && cell.chars().all(|character| character == '-')
        })
}

/// The cells of a table row, without the pipes at its edges.
fn table_cells(line: &str) -> Vec<&str> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let line = line.strip_suffix('|').unwrap_or(line);
    line.split('|').map(str::trim).collect()
}

/// One table cell and the link tags of its rendered graphemes.
struct TableCell {
    line: Line<'static>,
    tags: Vec<Option<usize>>,
    links: Vec<InlineLink>,
}

impl TableCell {
    fn new(text: &str, base: Style, context: &Context<'_>) -> Self {
        let (spans, links) = inline(text, base, context);
        let tags = span_link_tags(&spans, &links);
        Self {
            line: Line::from(spans),
            tags,
            links,
        }
    }
}

/// Clip a cell to `width` display columns, retaining the tags of exactly the
/// graphemes that remain visible.
fn take_tagged_width(cell: &TableCell, width: usize) -> (Line<'static>, Vec<Option<usize>>, usize) {
    let mut spans = Vec::new();
    let mut tags = Vec::new();
    let mut used = 0;
    let mut index = 0;
    'spans: for span in &cell.line.spans {
        if used >= width {
            break;
        }
        let mut text = String::new();
        let mut full = false;
        for grapheme in span.content.graphemes(true) {
            let cells = grapheme_width(grapheme);
            if used + cells > width {
                full = true;
                break;
            }
            text.push_str(grapheme);
            tags.push(cell.tags.get(index).copied().flatten());
            used += cells;
            index += 1;
        }
        if !text.is_empty() {
            spans.push(Span::styled(text, span.style));
        }
        if full {
            break 'spans;
        }
    }
    (Line::from(spans), tags, used)
}

fn inline_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|span| visible_width(&span.content)).sum()
}

/// Render one block under `prefix`, wrapping its text to the columns the
/// prefix leaves and indenting the rows the item continues on.
impl Rendered {
    fn push(&mut self, line: Line<'static>, source: Range<usize>, wrapped: bool, literal: bool) {
        self.lines.push(line);
        self.rows.push(SourceRow {
            source,
            wrapped,
            literal,
        });
    }

    /// Render a table with box-drawing edges and rules.
    fn table_boxed(
        &mut self,
        rows: Vec<Vec<TableCell>>,
        ranges: Vec<Range<usize>>,
        widths: &[usize],
        context: &Context<'_>,
        source: Range<usize>,
    ) {
        let rule = |left: &str, joint: &str, right: &str| {
            let mut spans = vec![Span::styled(left.to_owned(), context.style.table_border)];
            for (index, width) in widths.iter().enumerate() {
                if index > 0 {
                    spans.push(Span::styled(joint.to_owned(), context.style.table_border));
                }
                spans.push(Span::styled(
                    "─".repeat(*width + 2),
                    context.style.table_border,
                ));
            }
            spans.push(Span::styled(right.to_owned(), context.style.table_border));
            Line::from(spans)
        };
        self.push(rule("┌", "┬", "┐"), source.clone(), false, false);
        for (index, (row, range)) in rows.iter().zip(&ranges).enumerate() {
            // Only the rules carry the border colour; the bars beside a data
            // row stay the text's own style.
            let mut line = vec![Span::raw("│")];
            let mut offset = 2;
            for (column, cell) in row.iter().enumerate() {
                if column > 0 {
                    line.push(Span::raw("│"));
                    offset += 1;
                }
                line.push(Span::raw(" "));
                let (clipped, tags, used) = take_tagged_width(cell, widths[column]);
                self.record_links(self.lines.len(), offset, &clipped, &tags, &cell.links);
                line.extend(clipped.spans);
                if used < widths[column] {
                    line.push(Span::raw(" ".repeat(widths[column] - used)));
                }
                line.push(Span::raw(" "));
                offset += widths[column] + 2;
            }
            line.push(Span::raw("│"));
            self.push(Line::from(line), range.clone(), false, false);
            if index == 0 {
                self.push(rule("├", "┼", "┤"), source.clone(), false, false);
            }
        }
        self.push(rule("└", "┴", "┘"), source, false, false);
    }

    /// Render a table under `width` columns, narrowing the widest columns
    /// until every row fits.
    fn table(
        &mut self,
        header: Vec<&str>,
        body: Vec<(Range<usize>, Vec<&str>)>,
        width: usize,
        context: &Context<'_>,
        source: Range<usize>,
    ) {
        let columns = header.len();
        let mut rows = Vec::with_capacity(body.len() + 1);
        rows.push(
            header
                .iter()
                .map(|cell| TableCell::new(cell, context.style.table_header, context))
                .collect::<Vec<_>>(),
        );
        for (_, cells) in &body {
            rows.push(
                (0..columns)
                    .map(|index| {
                        TableCell::new(
                            cells.get(index).copied().unwrap_or(""),
                            context.style.text,
                            context,
                        )
                    })
                    .collect::<Vec<_>>(),
            );
        }
        let mut widths: Vec<usize> = (0..columns)
            .map(|column| {
                rows.iter()
                    .map(|row| inline_width(&row[column].line.spans))
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        let separators = 3 * columns.saturating_sub(1);
        let mut total = widths.iter().sum::<usize>() + separators;
        while total > width {
            let Some(widest) = widths
                .iter()
                .enumerate()
                .max_by_key(|(_, width)| **width)
                .map(|(column, _)| column)
            else {
                break;
            };
            if widths[widest] <= 1 {
                break;
            }
            widths[widest] -= 1;
            total -= 1;
        }
        let mut ranges = Vec::with_capacity(body.len() + 1);
        ranges.push(source.clone());
        ranges.extend(body.iter().map(|(range, _)| range.clone()));
        if context.options.table == TableStyle::Box {
            self.table_boxed(rows, ranges, &widths, context, source);
            return;
        }
        for (row, range) in rows.iter().zip(ranges) {
            let mut line = Vec::new();
            let mut offset = 0;
            for (column, cell) in row.iter().enumerate() {
                if column > 0 {
                    line.push(Span::styled(" │ ".to_owned(), context.style.marker));
                    offset += 3;
                }
                let (clipped, tags, used) = take_tagged_width(cell, widths[column]);
                self.record_links(self.lines.len(), offset, &clipped, &tags, &cell.links);
                line.extend(clipped.spans);
                // Every column but the last keeps its width, so the rules line up.
                if column + 1 < columns && used < widths[column] {
                    line.push(Span::raw(" ".repeat(widths[column] - used)));
                }
                offset += widths[column];
            }
            self.push(Line::from(line), range, false, false);
        }
    }

    /// Render a quote under its bar, which keeps its own style.
    fn quote(&mut self, content: &str, width: usize, context: &Context<'_>, source: Range<usize>) {
        let before = self.lines.len();
        self.block(
            "│ ",
            content,
            width,
            context.style.quote,
            context,
            source.clone(),
        );
        // The bar carries its own colour; the space after it stays the text's,
        // which is what the transcript's old renderer painted.
        for (index, row) in self.lines[before..].iter_mut().enumerate() {
            let mut split = Vec::with_capacity(row.spans.len() + 1);
            for span in row.spans.drain(..) {
                if span.content == "│ " {
                    // The rows a quote continues on carry the quote's own
                    // modifier into the bar; the first bar stays plain.
                    let style = if index == 0 {
                        context.style.quote_marker
                    } else {
                        context.style.quote_marker.patch(context.style.quote)
                    };
                    split.push(Span::styled("│".to_owned(), style));
                    split.push(Span::raw(" "));
                } else {
                    split.push(span);
                }
            }
            row.spans = split;
        }
    }

    /// Render one block under `prefix`, wrapping its text to the columns the
    /// prefix leaves and indenting the rows the item continues on.
    fn block(
        &mut self,
        prefix: &str,
        content: &str,
        width: usize,
        base: Style,
        context: &Context<'_>,
        source: Range<usize>,
    ) {
        let indent = visible_width(prefix);
        let (spans, links) = inline(content, base, context);
        let tags = span_link_tags(&spans, &links);
        let marker = prefix.trim_start();
        let is_list = marker.starts_with("- ")
            || marker.starts_with("• ")
            || marker
                .split_once(". ")
                .is_some_and(|(number, _)| number.parse::<u64>().is_ok());
        let wraps = context.options.wrap
            || (context.options.quote_wrap && prefix.starts_with('│'))
            || (context.options.list_wrap && is_list);
        let wrapped = if wraps {
            wrap_tagged(
                &Line::from(spans),
                width.saturating_sub(indent).max(1),
                &tags,
            )
        } else {
            vec![(Line::from(spans), tags)]
        };
        // A quote keeps its bar on the rows a wrapped item continues on.
        let repeat = context.options.quote_rail && prefix.starts_with('│');
        let continuation = if repeat {
            prefix.to_owned()
        } else {
            " ".repeat(indent)
        };
        for (index, (mut row, row_tags)) in wrapped.into_iter().enumerate() {
            let painted = self.lines.len();
            // Record against the content row before adding its prefix. The
            // prefix's display width is added as the indent below.
            self.record_links(painted, indent, &row, &row_tags, &links);
            if index == 0 {
                if !prefix.is_empty() {
                    row.spans
                        .insert(0, Span::styled(prefix.to_owned(), context.style.marker));
                }
            } else if !continuation.is_empty() {
                // The rows a block continues on keep the block's own colour,
                // which is what the transcript's old renderer painted.
                row.spans
                    .insert(0, Span::styled(continuation.clone(), base));
            }
            self.push(row, source.clone(), index > 0, false);
        }
    }

    /// Note which display columns of `row` hold a link label.
    fn record_links(
        &mut self,
        row: usize,
        indent: usize,
        line: &Line<'_>,
        tags: &[Option<usize>],
        links: &[InlineLink],
    ) {
        if !tags.iter().any(|tag| tag.is_some()) {
            return;
        }
        let graphemes: Vec<&str> = line
            .spans
            .iter()
            .flat_map(|span| span.content.graphemes(true))
            .collect();
        let mut found = Vec::new();
        let mut active: Option<(usize, usize)> = None;
        let mut column = indent;
        for (index, grapheme) in graphemes.iter().enumerate() {
            let tag = tags.get(index).copied().flatten();
            if active.as_ref().map(|(active, _)| *active) != tag {
                if let Some((link, start)) = active.take()
                    && let Some(link) = links.get(link)
                {
                    found.push(Link {
                        row,
                        columns: start..column,
                        url: link.url.clone(),
                    });
                }
                if let Some(link) = tag {
                    active = Some((link, column));
                }
            }
            column = column.saturating_add(grapheme_width(grapheme));
        }
        if let Some((link, start)) = active
            && let Some(link) = links.get(link)
        {
            found.push(Link {
                row,
                columns: start..column,
                url: link.url.clone(),
            });
        }
        self.links.extend(found);
    }
}

/// The character a leading backslash in `rest` escapes, when the inline
/// markers would otherwise read it.
///
/// A backslash before any other character keeps both characters as written, so
/// a path such as `C:\temp` needs no escaping beyond `\\`.
fn escaped(rest: &str) -> Option<char> {
    let character = rest.strip_prefix('\\')?.chars().next()?;
    matches!(character, '\\' | '*' | '_' | '`' | '~').then_some(character)
}

/// The byte index of the first `marker` in `text` that no backslash escapes.
fn find_marker(text: &str, marker: &str) -> Option<usize> {
    let mut index = 0;
    while let Some(rest) = text.get(index..) {
        if rest.starts_with(marker) {
            return Some(index);
        }
        index += match escaped(rest) {
            Some(character) => 1 + character.len_utf8(),
            None => rest.chars().next()?.len_utf8(),
        };
    }
    None
}

/// `text` with its backslash escapes resolved and other backslashes kept.
fn unescape(text: &str) -> String {
    let mut plain = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        match escaped(rest) {
            Some(character) => {
                plain.push(character);
                rest = &rest[1 + character.len_utf8()..];
            }
            None => {
                let character = rest.chars().next().expect("a non-empty suffix");
                plain.push(character);
                rest = &rest[character.len_utf8()..];
            }
        }
    }
    plain
}

/// Split inline Markdown into styled spans.
///
/// A marker without a closing partner stays as the text the author wrote, so
/// a lone asterisk or backtick never eats the rest of the line. Emphasis does
/// not nest: the markers inside a styled run are painted as written, except
/// that escapes resolve to the character they show. A code span keeps its
/// content literal, escapes included, and ends at the next backtick.
fn inline(text: &str, base: Style, context: &Context<'_>) -> (Vec<Span<'static>>, Vec<InlineLink>) {
    let mut rendered = Vec::new();
    let mut links = Vec::new();
    let mut plain = String::new();
    let mut emitted = 0usize;
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(character) = escaped(rest) {
            plain.push(character);
            rest = &rest[1 + character.len_utf8()..];
            continue;
        }
        // A link keeps its label; the destination is the application's to use.
        // A reference link takes its destination from a definition line, and
        // an image shows its alt text the same way, never fetching anything.
        if let Some(destination) = link_at(rest, context.definitions) {
            if !plain.is_empty() {
                let text = std::mem::take(&mut plain);
                emitted += text.graphemes(true).count();
                rendered.push(Span::styled(text, base));
            }
            let width = destination.label.graphemes(true).count();
            if let Some(url) = destination.url {
                links.push(InlineLink {
                    graphemes: emitted..emitted + width,
                    url,
                });
            }
            emitted += width;
            rendered.push(Span::styled(destination.label, base));
            rest = &rest[destination.consumed..];
            continue;
        }
        let marker = ["**", "~~", "*", "_", "`"]
            .into_iter()
            .find(|marker| rest.starts_with(marker));
        let Some(marker) = marker else {
            let character = rest.chars().next().expect("a non-empty suffix");
            plain.push(character);
            rest = &rest[character.len_utf8()..];
            continue;
        };
        rest = &rest[marker.len()..];
        // A code span has no escapes, so its content ends at the next backtick.
        let close = if marker == "`" {
            rest.find(marker)
        } else {
            find_marker(rest, marker)
        };
        let Some(end) = close else {
            plain.push_str(marker);
            continue;
        };
        if !plain.is_empty() {
            let text = std::mem::take(&mut plain);
            emitted += text.graphemes(true).count();
            rendered.push(Span::styled(text, base));
        }
        let styled = match marker {
            "**" => context.style.strong,
            "~~" => context.style.strike,
            "`" => context.style.code,
            _ => context.style.emphasis,
        };
        let content = &rest[..end];
        let content = if marker == "`" {
            content.to_owned()
        } else {
            unescape(content)
        };
        emitted += content.graphemes(true).count();
        rendered.push(Span::styled(content, base.patch(styled)));
        rest = &rest[end + marker.len()..];
    }
    if !plain.is_empty() {
        rendered.push(Span::styled(plain, base));
    }
    (rendered, links)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Custom;

    impl FenceRenderer for Custom {
        fn render(
            &self,
            language: &str,
            source: &[&str],
            width: usize,
        ) -> Option<Vec<Line<'static>>> {
            match language {
                "upper" => Some(
                    source
                        .iter()
                        .map(|line| Line::raw(line.to_uppercase()))
                        .collect(),
                ),
                "size" => Some(vec![Line::raw(format!("{width}"))]),
                _ => None,
            }
        }
    }

    fn rows(text: &str, width: u16) -> Vec<String> {
        lines(text, width, &MarkdownStyle::default())
            .iter()
            .map(|line| line.to_string())
            .collect()
    }

    #[test]
    fn blocks_render_headings_lists_quotes_and_fences() {
        let source = "# Title\n\n- one\n- two\n\n1. first\n\n> quoted\n\n```rs\nlet x = 1;\n```\n";
        assert_eq!(
            rows(source, 20),
            [
                "Title",
                "",
                "• one",
                "• two",
                "",
                "1. first",
                "",
                "│ quoted",
                "",
                "let x = 1;"
            ]
        );
    }

    #[test]
    fn inline_markers_pair_and_unmatched_ones_stay() {
        let rendered = lines("a **b** c *d* `e` 2*3", 40, &MarkdownStyle::default());
        assert_eq!(rendered.len(), 1);
        let text: String = rendered[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(text, "a b c d e 2*3");
        let styled = |content: &str, modifier| {
            rendered[0]
                .spans
                .iter()
                .any(|span| span.content == content && span.style.add_modifier.contains(modifier))
        };
        assert!(styled("b", Modifier::BOLD));
        assert!(styled("d", Modifier::ITALIC));
        assert!(styled("e", Modifier::DIM));
    }

    // A reference link takes its destination from a definition line, which
    // takes no row of its own, and an image shows its alt text.
    #[test]
    fn a_reference_link_resolves_and_its_definition_takes_no_row() {
        let style = MarkdownStyle::default();
        let source = "See [the docs][docs] and [plain](https://plain.example)\n\n[docs]: https://example.com/docs\n";
        let rendered = render(source, 80, &style);
        assert_eq!(rendered.lines[0].to_string(), "See the docs and plain");
        assert_eq!(rendered.lines.len(), 2, "the definition row stays out");
        assert_eq!(rendered.link_at(0, 4), Some("https://example.com/docs"));
        assert_eq!(rendered.link_at(0, 20), Some("https://plain.example"));

        let missing = render("See [the docs][nope] here", 80, &style);
        assert_eq!(missing.lines[0].to_string(), "See [the docs][nope] here");
        assert!(missing.links.is_empty());

        let image = render(
            "An ![diagram](https://example.com/a.png) inline",
            80,
            &style,
        );
        assert_eq!(image.lines[0].to_string(), "An diagram inline");
        assert!(image.links.is_empty(), "an image fetches nothing to open");
    }

    #[test]
    fn definitions_inside_fences_do_not_resolve_external_links() {
        let style = MarkdownStyle::default();
        let rendered = render(
            "```md\n[docs]: https://bad.example\n```\n\n[docs][docs]\n",
            80,
            &style,
        );
        assert_eq!(
            rendered
                .lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["[docs]: https://bad.example", "", "[docs][docs]"]
        );
        assert!(rendered.links.is_empty());
    }

    #[test]
    fn wide_link_labels_use_display_columns() {
        let style = MarkdownStyle::default();
        let rendered = render("见[文档](https://example.com)", 80, &style);
        assert_eq!(rendered.lines[0].to_string(), "见文档");
        assert_eq!(rendered.link_at(0, 1), None, "the preceding wide glyph");
        assert_eq!(rendered.link_at(0, 2), Some("https://example.com"));
        assert_eq!(rendered.link_at(0, 5), Some("https://example.com"));
        assert_eq!(rendered.link_at(0, 6), None, "after the label");

        let wrapped = render("见[文档](https://example.com) 好", 4, &style);
        assert_eq!(wrapped.link_at(0, 3), Some("https://example.com"));
        assert_eq!(wrapped.link_at(1, 1), Some("https://example.com"));
        assert_eq!(wrapped.link_at(0, 1), None);
        assert_eq!(wrapped.link_at(1, 2), None);

        let emoji = render("a[👩‍💻](https://example.com)b", 80, &style);
        assert_eq!(emoji.link_at(0, 1), Some("https://example.com"));
        assert_eq!(emoji.link_at(0, 2), Some("https://example.com"));
        assert_eq!(emoji.link_at(0, 3), None);
    }

    #[test]
    fn table_links_keep_their_hit_regions() {
        let style = MarkdownStyle::default();
        let rendered = render(
            "| [docs](https://example.com) |\n| --- |\n| x |\n",
            80,
            &style,
        );
        assert_eq!(rendered.lines[0].to_string(), "docs");
        assert_eq!(rendered.link_at(0, 0), Some("https://example.com"));
        assert_eq!(rendered.link_at(0, 3), Some("https://example.com"));
        assert_eq!(rendered.link_at(0, 4), None);

        let multiple = render(
            "| [docs](https://example.com) | [other](https://other.example) |\n| --- | --- |\n| x | y |\n",
            80,
            &style,
        );
        assert_eq!(multiple.lines[0].to_string(), "docs │ other");
        assert_eq!(multiple.link_at(0, 3), Some("https://example.com"));
        assert_eq!(multiple.link_at(0, 4), None, "the column separator");
        assert_eq!(multiple.link_at(0, 7), Some("https://other.example"));
        assert_eq!(multiple.link_at(0, 11), Some("https://other.example"));
        assert_eq!(multiple.link_at(0, 12), None);

        let clipped = render(
            "| [abcdef](https://example.com) | z |\n| --- | --- |\n| x | y |\n",
            8,
            &style,
        );
        assert_eq!(clipped.lines[0].to_string(), "abcd │ z");
        assert_eq!(clipped.link_at(0, 3), Some("https://example.com"));
        assert_eq!(clipped.link_at(0, 4), None, "the clipped label ends here");

        let wide = render(
            "| 见[文档](https://example.com) | x |\n| --- | --- |\n| a | b |\n",
            80,
            &style,
        );
        assert_eq!(wide.lines[0].to_string(), "见文档 │ x");
        assert_eq!(wide.link_at(0, 1), None);
        assert_eq!(wide.link_at(0, 2), Some("https://example.com"));
        assert_eq!(wide.link_at(0, 5), Some("https://example.com"));
        assert_eq!(wide.link_at(0, 6), None, "the column separator");
    }

    // A link keeps its label in the rows and reports the columns the label
    // covers, so a click can open the destination the label stands for.
    #[test]
    fn a_link_reports_the_columns_its_label_was_painted_at() {
        let style = MarkdownStyle::default();
        let rendered = render("see [docs](https://example.com) now", 80, &style);
        assert_eq!(rendered.lines[0].to_string(), "see docs now");
        assert_eq!(rendered.link_at(0, 4), Some("https://example.com"));
        assert_eq!(rendered.link_at(0, 7), Some("https://example.com"));
        assert_eq!(rendered.link_at(0, 3), None, "before the label");
        assert_eq!(rendered.link_at(0, 8), None, "after the label");

        // The label keeps its columns when the paragraph wraps around it, and
        // a label that wraps reports each row it covers.
        let wrapped = render("see [docs](https://example.com) now", 8, &style);
        assert_eq!(
            wrapped
                .lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["see docs", "now"]
        );
        assert_eq!(wrapped.link_at(0, 4), Some("https://example.com"));
        assert_eq!(wrapped.link_at(1, 0), None);

        // A prefix the block adds moves the label's columns with it.
        let quoted = render("> [docs](https://example.com)", 40, &style);
        assert_eq!(quoted.lines[0].to_string(), "│ docs");
        assert_eq!(quoted.link_at(0, 2), Some("https://example.com"));
        assert_eq!(quoted.link_at(0, 1), None, "the quote bar");

        let split = render("[aaaa bbbb](https://example.com)", 6, &style);
        assert_eq!(
            split.links,
            [
                Link {
                    row: 0,
                    columns: 0..4,
                    url: "https://example.com".to_owned()
                },
                Link {
                    row: 1,
                    columns: 0..4,
                    url: "https://example.com".to_owned()
                }
            ]
        );
    }

    // The choices the transcript needs: logical rows it wraps itself, headings
    // that keep their markers, and a quote that repeats its bar.
    #[test]
    fn a_host_can_keep_logical_rows_markers_and_the_quote_rail() {
        let style = MarkdownStyle::default();
        let source = "### Step 0\n\nA paragraph that is longer than the width it is given.\n\n> quoted text that wraps a little further than the line\n";
        let options = MarkdownOptions {
            wrap: false,
            heading_markers: true,
            quote_rail: true,
            ..MarkdownOptions::default()
        };
        let rendered = render_with_options(source, 24, &style, &Plain, options);
        let rows: Vec<String> = rendered.lines.iter().map(ToString::to_string).collect();
        // The paragraph stays one logical row; the quote still breaks under
        // its own marker because its text is longer than the width.
        assert_eq!(rows[0], "### Step 0");
        assert_eq!(rows[1], "");
        assert_eq!(
            rows[2],
            "A paragraph that is longer than the width it is given."
        );
        assert_eq!(rows[3], "");
        assert!(rows[4].starts_with("│ quoted text that wraps"));
        assert!(
            rows[5..].iter().all(|row| row.starts_with("│ ")),
            "{rows:?}"
        );

        // Wrapping and stripped markers stay the default.
        let default: Vec<String> = render(source, 24, &style)
            .lines
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(default[0], "Step 0");
        assert!(!default[2].contains('\n') && default[2] != rows[2]);
    }

    #[test]
    fn a_host_can_keep_the_source_bullet() {
        let style = MarkdownStyle::default();
        let source = "- one\n- two\n";
        let options = MarkdownOptions {
            bullet: '-',
            ..MarkdownOptions::default()
        };
        let rendered = render_with_options(source, 20, &style, &Plain, options);
        assert_eq!(
            rendered
                .lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["- one", "- two"]
        );
        assert_eq!(rows(source, 20), ["• one", "• two"]);
    }

    #[test]
    fn a_nested_item_keeps_its_depth_and_indents_its_continuation() {
        assert_eq!(
            rows("- parent\n  - child wraps here and continues", 20),
            ["• parent", "  • child wraps here", "    and continues"]
        );
        assert_eq!(
            rows("1. parent\n   1. child", 20),
            ["1. parent", "   1. child"]
        );
    }

    #[test]
    fn list_items_wrap_under_their_marker_and_code_stays_whole() {
        assert_eq!(
            rows("- alpha beta gamma", 10),
            ["• alpha", "  beta", "  gamma"]
        );
        assert_eq!(
            rows("```\nlet x = 1; let y = 2;\n```", 8),
            ["let x = 1; let y = 2;"]
        );
    }

    #[test]
    fn an_open_fence_reports_the_row_that_would_close_it() {
        struct Framed;

        impl FenceRenderer for Framed {
            fn render(&self, _: &str, _: &[&str], _: usize) -> Option<Vec<Line<'static>>> {
                None
            }

            fn close(&self) -> Option<Line<'static>> {
                Some(Line::raw("╰─"))
            }
        }

        let style = MarkdownStyle::default();
        let mut state = MarkdownState::default();
        assert!(state.close_open_fence(&Framed).is_none());
        render_stateful(
            "```rust\nlet x = 1;\n",
            40,
            &style,
            &Framed,
            MarkdownOptions::default(),
            &mut state,
            true,
        );
        assert!(state.fence_open());
        assert_eq!(
            state.close_open_fence(&Framed).map(|row| row.to_string()),
            Some("╰─".to_owned())
        );
    }

    #[test]
    fn a_fence_renderer_can_frame_the_code_it_keeps() {
        struct Framed;

        impl FenceRenderer for Framed {
            fn render(&self, _: &str, _: &[&str], _: usize) -> Option<Vec<Line<'static>>> {
                None
            }

            fn open(&self, language: &str) -> Option<Line<'static>> {
                Some(Line::raw(format!("╭─ {language}")))
            }

            fn close(&self) -> Option<Line<'static>> {
                Some(Line::raw("╰─"))
            }

            fn code(&self, _: &str, line: &str) -> Option<Line<'static>> {
                Some(Line::raw(format!("│ {line}")))
            }
        }

        let style = MarkdownStyle::default();
        let rendered = render_with_options(
            "```rust\nlet x = 1;\n```\n",
            40,
            &style,
            &Framed,
            MarkdownOptions::default(),
        );
        assert_eq!(
            rendered
                .lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["╭─ rust", "│ let x = 1;", "╰─"]
        );

        // A fence that keeps streaming gets its top row but no bottom one yet.
        let mut state = MarkdownState::default();
        let streamed = render_stateful(
            "```rust\nlet x = 1;\n",
            40,
            &style,
            &Framed,
            MarkdownOptions::default(),
            &mut state,
            true,
        );
        assert_eq!(
            streamed
                .lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["╭─ rust", "│ let x = 1;"]
        );
    }

    #[test]
    fn a_fence_renderer_replaces_the_languages_it_handles() {
        let source = "```upper\nabc\n```\n\n```size\nignored\n```\n\n```rs\nlet x = 1;\n```";
        let rendered = lines_with(source, 20, &MarkdownStyle::default(), &Custom);
        let rows: Vec<String> = rendered.iter().map(|line| line.to_string()).collect();
        assert_eq!(rows, ["ABC", "", "20", "", "let x = 1;"]);
    }

    #[test]
    fn each_row_records_the_source_it_came_from() {
        let source = "# Title\n\n- alpha beta gamma\n\n```rs\nlet x = 1;\n```\n";
        let rendered = render(source, 10, &MarkdownStyle::default());
        let rows: Vec<(&str, bool, bool)> = rendered
            .rows
            .iter()
            .map(|row| (&source[row.source.clone()], row.wrapped, row.literal))
            .collect();
        let item = "- alpha beta gamma";
        assert_eq!(
            rows,
            [
                ("# Title", false, false),
                ("", false, false),
                (item, false, false),
                (item, true, false),
                (item, true, false),
                ("", false, false),
                ("let x = 1;", false, true),
            ]
        );
        // A block wrapped into three rows copies once, in its own source bytes.
        assert_eq!(rendered.source_of(2..5, source), "- alpha beta gamma\n");
    }

    #[test]
    fn a_streamed_document_renders_like_the_whole_text() {
        let style = MarkdownStyle::default();
        let source = "# Title\n\nA paragraph with a [link](https://example.com).\n\n- one\n- two\n\n```rust\nlet x = 1;\n```\n\nafter\n";
        let whole: Vec<String> =
            render_with_options(source, 40, &style, &Plain, MarkdownOptions::default())
                .lines
                .iter()
                .map(ToString::to_string)
                .collect();

        let mut state = MarkdownState::default();
        let mut rows = Vec::new();
        let mut first = 0;
        let mut consumed = 0;
        loop {
            let rest: String = source
                .split_inclusive('\n')
                .skip(first)
                .collect::<Vec<_>>()
                .join("");
            let rendered = render_stateful(
                &rest,
                40,
                &style,
                &Plain,
                MarkdownOptions::default(),
                &mut state,
                true,
            );
            rows.extend(rendered.lines.iter().map(ToString::to_string));
            match rendered.used_lines {
                Some(used) => {
                    first += used;
                    consumed += used;
                }
                None => break,
            }
            assert!(consumed <= source.lines().count());
        }
        assert_eq!(rows, whole);
    }

    // A definition that arrives after a link changes what the earlier rows
    // mean, so the state reports it and the caller re-renders from the start.
    // The segment that continues a fence must not draw its opening row twice.
    #[test]
    fn a_continued_fence_draws_its_opening_row_once() {
        struct Framed;

        impl FenceRenderer for Framed {
            fn render(&self, _: &str, _: &[&str], _: usize) -> Option<Vec<Line<'static>>> {
                None
            }

            fn open(&self, language: &str) -> Option<Line<'static>> {
                Some(Line::raw(format!("open {language}")))
            }

            fn close(&self) -> Option<Line<'static>> {
                Some(Line::raw("close"))
            }

            fn code(&self, _: &str, line: &str) -> Option<Line<'static>> {
                Some(Line::raw(format!("code {line}")))
            }
        }

        let style = MarkdownStyle::default();
        let mut state = MarkdownState::default();
        let first = render_stateful(
            "```rust\nlet x = 1;\n",
            40,
            &style,
            &Framed,
            MarkdownOptions::default(),
            &mut state,
            true,
        );
        assert_eq!(
            first
                .lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["open rust", "code let x = 1;"]
        );

        let second = render_stateful(
            "let y = 2;\n```\n",
            40,
            &style,
            &Framed,
            MarkdownOptions::default(),
            &mut state,
            false,
        );
        assert_eq!(
            second
                .lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["code let y = 2;", "close"],
            "the continuation adds no second opening row"
        );
    }

    #[test]
    fn a_later_definition_asks_for_the_earlier_rows_again() {
        let style = MarkdownStyle::default();
        let mut state = MarkdownState::default();
        let first = render_stateful(
            "See [the docs][docs] now\n\n",
            40,
            &style,
            &Plain,
            MarkdownOptions::default(),
            &mut state,
            true,
        );
        assert!(!first.definitions_changed);
        assert_eq!(first.lines[0].to_string(), "See [the docs][docs] now");

        let second = render_stateful(
            "[docs]: https://example.com\n",
            40,
            &style,
            &Plain,
            MarkdownOptions::default(),
            &mut state,
            false,
        );
        assert!(second.definitions_changed, "the earlier rows are stale now");
        assert!(second.lines.is_empty(), "a definition takes no row");

        let again = render_stateful(
            "See [the docs][docs] now\n\n",
            40,
            &style,
            &Plain,
            MarkdownOptions::default(),
            &mut state,
            true,
        );
        assert_eq!(again.lines[0].to_string(), "See the docs now");
    }

    #[test]
    fn a_fence_open_across_segments_keeps_its_code_rows() {
        let style = MarkdownStyle::default();
        let mut state = MarkdownState::default();
        let rest = "```rust\nlet x = 1;\nlet y = 2;\n```\n\nafter\n";
        let mut rows: Vec<String> = Vec::new();
        let mut lines: Vec<&str> = rest.split_inclusive('\n').collect();
        loop {
            let segment: String = lines.concat();
            let rendered = render_stateful(
                &segment,
                40,
                &style,
                &Plain,
                MarkdownOptions::default(),
                &mut state,
                true,
            );
            rows.extend(rendered.lines.iter().map(ToString::to_string));
            match rendered.used_lines {
                Some(used) => {
                    lines.drain(..used);
                }
                None => break,
            }
        }
        assert_eq!(
            rows,
            ["let x = 1;", "let y = 2;", "", "after"],
            "the opening fence takes no row and the close settles before the paragraph"
        );
    }

    #[test]
    fn a_definition_carries_to_the_segment_that_links_it() {
        let style = MarkdownStyle::default();
        let mut state = MarkdownState::default();
        let first = render_stateful(
            "[docs]: https://example.com\n",
            40,
            &style,
            &Plain,
            MarkdownOptions::default(),
            &mut state,
            false,
        );
        assert!(first.lines.is_empty(), "a definition takes no row");
        let second = render_stateful(
            "See [the docs][docs] now\n",
            40,
            &style,
            &Plain,
            MarkdownOptions::default(),
            &mut state,
            false,
        );
        assert_eq!(
            second.lines[0].to_string(),
            "See the docs now",
            "the later segment resolves the earlier definition"
        );
    }

    #[test]
    fn hyperlinks_wrap_only_the_label_and_keep_its_columns() {
        let style = MarkdownStyle::default();
        let source = "see [docs](https://example.com) now";
        let plain = render(source, 80, &style);
        let linked = render_with_options(
            source,
            80,
            &style,
            &Plain,
            MarkdownOptions {
                hyperlinks: true,
                ..MarkdownOptions::default()
            },
        );
        let open = "\x1b]8;;https://example.com\x1b\\";
        let close = "\x1b]8;;\x1b\\";
        assert_eq!(
            linked.lines[0].to_string(),
            format!("see {open}docs{close} now")
        );
        assert_eq!(
            linked.link_at(0, 4),
            Some("https://example.com"),
            "the wrapper paints no cells"
        );
        assert_eq!(plain.lines[0].to_string(), "see docs now");

        let unsafe_url = render_with_options(
            "see [docs](javascript:alert) now",
            80,
            &style,
            &Plain,
            MarkdownOptions {
                hyperlinks: true,
                ..MarkdownOptions::default()
            },
        );
        assert_eq!(
            unsafe_url.lines[0].to_string(),
            "see docs now",
            "an unsafe destination stays plain"
        );
    }

    #[test]
    fn a_boxed_table_draws_edges_and_rules() {
        let style = MarkdownStyle::default();
        let options = MarkdownOptions {
            table: TableStyle::Box,
            ..MarkdownOptions::default()
        };
        let source = "| a | b |\n| --- | --- |\n| 1 | 2 |\n";
        let rendered = render_with_options(source, 40, &style, &Plain, options);
        assert_eq!(
            rendered
                .lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            [
                "┌───┬───┐",
                "│ a │ b │",
                "├───┼───┤",
                "│ 1 │ 2 │",
                "└───┴───┘"
            ]
        );
        // The default keeps the lighter separator row.
        assert_eq!(rows(source, 40), ["a │ b", "1 │ 2"]);
    }

    #[test]
    fn tables_line_up_and_narrow_to_the_width() {
        let source = "| a | b |\n| --- | --- |\n| 1 | 22 |\n";
        assert_eq!(rows(source, 40), ["a │ b", "1 │ 22"]);
        // One column loses a cell so the row fits six columns.
        assert_eq!(rows(source, 5), ["a │ b", "1 │ 2"]);
    }

    #[test]
    fn backslash_escapes_show_markers_as_text() {
        let cases = [
            (r"\\", "\\"),
            (r"\*", "*"),
            (r"\_", "_"),
            (r"\`", "`"),
            (r"\~", "~"),
        ];
        for (source, expected) in cases {
            let rendered = lines(source, 40, &MarkdownStyle::default());
            assert_eq!(rendered.len(), 1, "{source}");
            let text: String = rendered[0]
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect();
            assert_eq!(text, expected, "{source}");
            assert!(
                rendered[0]
                    .spans
                    .iter()
                    .all(|span| span.style.add_modifier.is_empty()),
                "{source}"
            );
        }
    }

    #[test]
    fn a_backslash_before_an_ordinary_character_stays() {
        assert_eq!(rows(r"a\qb", 40), [r"a\qb"]);
    }

    #[test]
    fn an_escape_inside_a_code_span_stays_literal() {
        let rendered = lines(r"`\*`", 40, &MarkdownStyle::default());
        assert_eq!(rendered.len(), 1);
        let text: String = rendered[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(text, r"\*");
        assert!(
            rendered[0]
                .spans
                .iter()
                .all(|span| span.style.add_modifier.contains(Modifier::DIM))
        );
    }

    #[test]
    fn strikethrough_styles_its_text() {
        let rendered = lines("a ~~b~~ c", 40, &MarkdownStyle::default());
        assert_eq!(rendered.len(), 1);
        let text: String = rendered[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(text, "a b c");
        assert!(rendered[0].spans.iter().any(|span| {
            span.content == "b" && span.style.add_modifier.contains(Modifier::CROSSED_OUT)
        }));
    }

    #[test]
    fn an_unmatched_strikethrough_stays() {
        assert_eq!(rows("a ~~b c", 40), ["a ~~b c"]);
    }

    #[test]
    fn links_keep_their_label_and_malformed_ones_stay() {
        assert_eq!(
            rows("see [docs](https://example.com) now", 80),
            ["see docs now"]
        );
        assert_eq!(
            rows("[unclosed](https://example.com and more", 80),
            ["[unclosed](https://example.com and more"]
        );
    }
}

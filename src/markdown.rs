//! A small Markdown renderer for terminal rows.
//!
//! The subset is deliberate: headings, paragraphs with inline emphasis and
//! code, fenced code blocks, bullet and numbered lists, and blockquotes. A
//! construct the renderer does not know stays as the text the author wrote, so
//! nothing disappears while the rest of the document keeps its shape.
//!
//! A line renders to [`Line`]s that any Ratatui surface can paint, and a
//! paragraph wraps at the width it is given. Colors come from [`MarkdownStyle`]
//! so the application keeps its own palette.

use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use crate::text::{grapheme_width, visible_width, wrap_line};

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
    /// Inline code and fenced code.
    pub code: Style,
    /// Blockquote text.
    pub quote: Style,
    /// Bullets, numbers, quote bars and fence markers.
    pub marker: Style,
}

impl Default for MarkdownStyle {
    fn default() -> Self {
        Self {
            text: Style::default(),
            heading: Style::default().add_modifier(Modifier::BOLD),
            emphasis: Style::default().add_modifier(Modifier::ITALIC),
            strong: Style::default().add_modifier(Modifier::BOLD),
            code: Style::default().add_modifier(Modifier::DIM),
            quote: Style::default().add_modifier(Modifier::DIM),
            marker: Style::default().add_modifier(Modifier::DIM),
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
}

impl Rendered {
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

/// Render `text` with `fences`, keeping each row's source range.
pub fn render_with(
    text: &str,
    width: u16,
    style: &MarkdownStyle,
    fences: &dyn FenceRenderer,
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
    let mut index = 0;
    while index < source.len() {
        let (start, line) = source[index];
        index += 1;
        let range = start..start + line.len();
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
            while index < source.len() {
                let (code_start, code) = source[index];
                index += 1;
                if is_closing_fence(code, fence) {
                    break;
                }
                block.push((code_start, code));
                block_end = code_start + code.len();
            }
            let lines: Vec<&str> = block.iter().map(|(_, code)| *code).collect();
            match fences.render(&language, &lines, width) {
                Some(custom) => {
                    for line in custom {
                        rendered.push(line, range.start..block_end, false, true);
                    }
                }
                None => {
                    for (code_start, code) in block {
                        let range = code_start..code_start + code.len();
                        rendered.push(
                            Line::styled(code.to_owned(), style.code),
                            range,
                            false,
                            true,
                        );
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
            rendered.table(header, body, width, style, range.start..end);
            continue;
        }
        if let Some(content) = heading(line) {
            rendered.block("", content, width, style.heading, style, range);
            continue;
        }
        if let Some(item) = list_item(line) {
            let marker = if item.separator.is_empty() {
                "• ".to_owned()
            } else {
                format!("{}{} ", item.marker, item.separator)
            };
            rendered.block(&marker, item.content, width, style.text, style, range);
            continue;
        }
        if let Some(content) = line.trim_start().strip_prefix("> ") {
            rendered.block("│ ", content, width, style.quote, style, range);
            continue;
        }
        rendered.block("", line, width, style.text, style, range);
    }
    rendered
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
    marker: &'a str,
    separator: &'a str,
    content: &'a str,
}

fn list_item(line: &str) -> Option<ListItem<'_>> {
    let trimmed = line.trim_start();
    if ['-', '*', '+']
        .into_iter()
        .any(|marker| trimmed.starts_with(&format!("{marker} ")))
    {
        return Some(ListItem {
            marker: "",
            separator: "",
            content: &trimmed[2..],
        });
    }
    let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
    if digits > 0 && trimmed[digits..].starts_with(". ") {
        return Some(ListItem {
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

/// The spans of `spans` that fit `width` columns, and how many they use.
fn take_width(spans: &[Span<'_>], width: usize) -> (Vec<Span<'static>>, usize) {
    let mut kept = Vec::new();
    let mut used = 0;
    for span in spans {
        if used >= width {
            break;
        }
        let mut text = String::new();
        for grapheme in span.content.graphemes(true) {
            let cells = grapheme_width(grapheme);
            if used + cells > width {
                break;
            }
            text.push_str(grapheme);
            used += cells;
        }
        if !text.is_empty() {
            kept.push(Span::styled(text, span.style));
        }
    }
    (kept, used)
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

    /// Render a table under `width` columns, narrowing the widest columns
    /// until every row fits.
    fn table(
        &mut self,
        header: Vec<&str>,
        body: Vec<(Range<usize>, Vec<&str>)>,
        width: usize,
        style: &MarkdownStyle,
        source: Range<usize>,
    ) {
        let columns = header.len();
        let mut rows = Vec::with_capacity(body.len() + 1);
        rows.push(
            header
                .iter()
                .map(|cell| inline(cell, style.heading, style))
                .collect::<Vec<_>>(),
        );
        for (_, cells) in &body {
            rows.push(
                (0..columns)
                    .map(|index| inline(cells.get(index).copied().unwrap_or(""), style.text, style))
                    .collect::<Vec<_>>(),
            );
        }
        let mut widths: Vec<usize> = (0..columns)
            .map(|column| {
                rows.iter()
                    .map(|row| inline_width(&row[column]))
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
        ranges.push(source);
        ranges.extend(body.iter().map(|(range, _)| range.clone()));
        for (row, range) in rows.iter().zip(ranges) {
            let mut line = Vec::new();
            for (column, cells) in row.iter().enumerate() {
                if column > 0 {
                    line.push(Span::styled(" │ ".to_owned(), style.marker));
                }
                let (mut clipped, used) = take_width(cells, widths[column]);
                line.append(&mut clipped);
                // Every column but the last keeps its width, so the rules line up.
                if column + 1 < columns && used < widths[column] {
                    line.push(Span::raw(" ".repeat(widths[column] - used)));
                }
            }
            self.push(Line::from(line), range, false, false);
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
        style: &MarkdownStyle,
        source: Range<usize>,
    ) {
        let indent = visible_width(prefix);
        let spans = inline(content, base, style);
        let wrapped = wrap_line(&Line::from(spans), width.saturating_sub(indent).max(1));
        for (index, mut row) in wrapped.into_iter().enumerate() {
            if index == 0 {
                if !prefix.is_empty() {
                    row.spans
                        .insert(0, Span::styled(prefix.to_owned(), style.marker));
                }
            } else if indent > 0 {
                row.spans.insert(0, Span::raw(" ".repeat(indent)));
            }
            self.push(row, source.clone(), index > 0, false);
        }
    }
}

/// Split inline Markdown into styled spans.
///
/// A marker without a closing partner stays as the text the author wrote, so
/// a lone asterisk or backtick never eats the rest of the line. Emphasis does
/// not nest: the markers inside a styled run are painted as written.
fn inline(text: &str, base: Style, style: &MarkdownStyle) -> Vec<Span<'static>> {
    let mut rendered = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        // A link keeps its label; the destination is the application's to use.
        if let Some(captured) = rest.strip_prefix('[')
            && let Some(close) = captured.find("](")
            && let Some(end) = captured[close + 2..].find(')')
        {
            if !plain.is_empty() {
                rendered.push(Span::styled(std::mem::take(&mut plain), base));
            }
            rendered.push(Span::styled(captured[..close].to_owned(), base));
            rest = &captured[close + 2 + end + 1..];
            continue;
        }
        let marker = ["**", "*", "_", "`"]
            .into_iter()
            .find(|marker| rest.starts_with(marker));
        let Some(marker) = marker else {
            let character = rest.chars().next().expect("a non-empty suffix");
            plain.push(character);
            rest = &rest[character.len_utf8()..];
            continue;
        };
        rest = &rest[marker.len()..];
        let Some(end) = rest.find(marker) else {
            plain.push_str(marker);
            continue;
        };
        if !plain.is_empty() {
            rendered.push(Span::styled(std::mem::take(&mut plain), base));
        }
        let styled = match marker {
            "**" => style.strong,
            "`" => style.code,
            _ => style.emphasis,
        };
        rendered.push(Span::styled(rest[..end].to_owned(), base.patch(styled)));
        rest = &rest[end + marker.len()..];
    }
    if !plain.is_empty() {
        rendered.push(Span::styled(plain, base));
    }
    rendered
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
    fn tables_line_up_and_narrow_to_the_width() {
        let source = "| a | b |\n| --- | --- |\n| 1 | 22 |\n";
        assert_eq!(rows(source, 40), ["a │ b", "1 │ 22"]);
        // One column loses a cell so the row fits six columns.
        assert_eq!(rows(source, 5), ["a │ b", "1 │ 2"]);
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

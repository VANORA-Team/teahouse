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

use crate::text::{visible_width, wrap_line};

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
    let width = usize::from(width.max(1));
    let mut rows = Vec::new();
    let mut source = text.lines();
    while let Some(line) = source.next() {
        if line.trim().is_empty() {
            rows.push(Line::default());
            continue;
        }
        if let Some(fence) = opening_fence(line) {
            let language = line
                .trim_start()
                .trim_start_matches(fence.character)
                .trim()
                .to_owned();
            let mut block = Vec::new();
            for code in source.by_ref() {
                if is_closing_fence(code, fence) {
                    break;
                }
                block.push(code);
            }
            match fences.render(&language, &block, width) {
                Some(rendered) => rows.extend(rendered),
                None => rows.extend(
                    block
                        .into_iter()
                        .map(|code| Line::styled(code.to_owned(), style.code)),
                ),
            }
            continue;
        }
        if let Some(content) = heading(line) {
            push_block(&mut rows, "", content, width, style.heading, style);
            continue;
        }
        if let Some(item) = list_item(line) {
            let marker = if item.separator.is_empty() {
                "• ".to_owned()
            } else {
                format!("{}{} ", item.marker, item.separator)
            };
            push_block(&mut rows, &marker, item.content, width, style.text, style);
            continue;
        }
        if let Some(content) = line.trim_start().strip_prefix("> ") {
            push_block(&mut rows, "│ ", content, width, style.quote, style);
            continue;
        }
        push_block(&mut rows, "", line, width, style.text, style);
    }
    rows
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

/// Render one block under `prefix`, wrapping its text to the columns the
/// prefix leaves and indenting the rows the item continues on.
fn push_block(
    rows: &mut Vec<Line<'static>>,
    prefix: &str,
    content: &str,
    width: usize,
    base: Style,
    style: &MarkdownStyle,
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
        rows.push(row);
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
}

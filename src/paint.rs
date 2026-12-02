//! Paint styled rows and terminal hyperlinks into Ratatui buffers.

use std::num::NonZeroU16;

use ratatui::{
    buffer::{Buffer, Cell, CellDiffOption, CellWidth},
    style::Style,
    text::Line,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::text::{
    Osc8Link, grapheme_width, link_parts, parse_osc8_sequence, terminal_escape_sequence_len,
    visible_width,
};

/// Paints `line` into `row` the same way `paint_row` paints an ANSI row.
pub fn paint_text_line(buffer: &mut Buffer, row: u16, line: &Line<'_>) {
    let area = buffer.area;
    if row >= area.height {
        return;
    }
    blank_row(buffer, row);

    let mut column = 0u16;
    for span in &line.spans {
        if column >= area.width {
            return;
        }
        let style = line.style.patch(span.style);
        column = write_run(buffer, row, column, &span.content, style);
    }
}

/// Writes one grapheme into one cell, leaving the rest of the row alone.
///
/// The caller owns the row layout: this only clears the cells the symbol
/// replaces, so a row already painted by [`paint_text_line`]
/// keeps its text.
pub fn paint_cell(buffer: &mut Buffer, row: u16, column: u16, symbol: &str, style: Style) {
    if let Some(cell) = cell_mut(buffer, row, column) {
        cell.reset();
        cell.set_symbol(symbol);
        cell.set_style(style);
    }
}

/// Prepends a zero-width terminal prefix to the symbol of the cell at `row`/`column`.
///
/// The prefix writes no column: the cell keeps the width of the text it already carries, forced so
/// the buffer diff advances by the same columns as it did without the prefix. Two frames whose
/// cells carry the same prefix therefore hold equal cells and emit nothing, while a prefix that
/// appears, disappears, or changes is exactly one updated cell.
pub fn prepend_cell_prefix(buffer: &mut Buffer, row: u16, column: u16, prefix: &str) {
    let Some(cell) = cell_mut(buffer, row, column) else {
        return;
    };
    // A cell with no visible width has no column for the diff to advance over, so a prefix on it
    // would leave the row short by the cell the diff still counts; the transcript never paints one.
    let Some(width) = NonZeroU16::new(cell_visible_width(cell)) else {
        return;
    };
    let symbol = format!("{prefix}{}", cell.symbol());
    cell.set_symbol(&symbol);
    cell.set_diff_option(CellDiffOption::ForcedWidth(width));
}

/// The columns the symbol of `cell` occupies on the terminal, dropping the terminal sequences it
/// carries and reading a link's label instead of its sequence bytes.
fn cell_visible_width(cell: &Cell) -> u16 {
    let mut width = 0usize;
    let mut rest = cell.symbol();
    while !rest.is_empty() {
        if let Some(len) = terminal_escape_sequence_len(rest) {
            rest = &rest[len..];
            continue;
        }
        let grapheme = rest
            .graphemes(true)
            .next()
            .expect("a non-empty string has a grapheme");
        rest = &rest[grapheme.len()..];
        width += grapheme_width(grapheme);
    }
    u16::try_from(width).unwrap_or(u16::MAX)
}

pub fn blank_row(buffer: &mut Buffer, row: u16) {
    for column in 0..buffer.area.width {
        if let Some(cell) = cell_mut(buffer, row, column) {
            cell.reset();
        }
    }
}

/// Paints one style-homogeneous run of `text` from `column` on and returns the next free column.
///
/// The run may still carry zero-width escape sequences: an OSC 8 hyperlink is squeezed into one
/// cell so the terminal applies the escape sequence with the link text and ratatui knows its
/// width, and any other sequence is skipped. Paint stops at the buffer edge, so a wide grapheme is
/// dropped rather than split.
pub fn write_run(buffer: &mut Buffer, row: u16, column: u16, text: &str, style: Style) -> u16 {
    let area = buffer.area;
    let mut column = column;
    let mut rest = text;
    while !rest.is_empty() && column < area.width {
        if let Some(len) = terminal_escape_sequence_len(rest) {
            let (sequence, tail) = rest.split_at(len);
            rest = tail;
            // A closing sequence without an open link carries no text, and so does an open link
            // that never closes: without a label boundary the sequence is only zero-width.
            if let Some(Some(link)) = parse_osc8_sequence(sequence)
                && let Some((label, close, tail)) = link_parts(rest)
                && is_safe_osc8_link(&link, label, close)
            {
                let Ok(width) = u16::try_from(visible_width(label)) else {
                    break;
                };
                if width == 0 {
                    // An empty label carries nothing to render.
                    rest = tail;
                    continue;
                }
                if column.saturating_add(width) > area.width {
                    // The link does not fit: paint the label as plain text and let
                    // the grapheme path clip it, so the row keeps its prefix.
                    rest = label;
                    continue;
                }
                rest = tail;
                if let Some(cell) = cell_mut(buffer, row, column)
                    && let Some(forced) = NonZeroU16::new(width)
                {
                    cell.reset();
                    cell.set_symbol(&format!("{sequence}{label}{close}"));
                    cell.set_diff_option(CellDiffOption::ForcedWidth(forced));
                    cell.set_style(style);
                }
                // The label's other columns belong to the link cell. Marking them skipped keeps the
                // diff from writing over the label now, and makes them differ from a plain blank
                // later: once the link scrolls away, the cells under the rest of its label are
                // repainted instead of keeping the label's old glyphs on screen.
                for covered in 1..width {
                    if let Some(cell) = cell_mut(buffer, row, column.saturating_add(covered)) {
                        cell.reset();
                        cell.set_diff_option(CellDiffOption::Skip);
                    }
                }
                column = column.saturating_add(width);
            }
            continue;
        }

        let grapheme = rest
            .graphemes(true)
            .next()
            .expect("a non-empty string has a grapheme");
        let Some(tail) = rest.strip_prefix(grapheme) else {
            break;
        };
        rest = tail;
        let width = grapheme_width(grapheme);
        if width == 0 {
            continue;
        }
        let Ok(width) = u16::try_from(width) else {
            break;
        };
        if column.saturating_add(width) > area.width {
            break;
        }
        // A tab is measured as three columns by the layout math, so paint the
        // columns it occupies as blanks instead of relying on tab stops.
        if grapheme == "\t" {
            column = column.saturating_add(width);
            continue;
        }
        let mut forced_width = false;
        if let Some(cell) = cell_mut(buffer, row, column) {
            cell.reset();
            cell.set_symbol(grapheme);
            cell.set_style(style);
            if cell.cell_width() != width
                && let Some(forced) = NonZeroU16::new(width)
            {
                cell.set_diff_option(CellDiffOption::ForcedWidth(forced));
                forced_width = true;
            }
        }
        let mut covered = 1u16;
        while covered < width {
            if let Some(cell) = cell_mut(buffer, row, column.saturating_add(covered)) {
                cell.reset();
                if forced_width {
                    cell.set_diff_option(CellDiffOption::Skip);
                }
            }
            covered += 1;
        }
        column = column.saturating_add(width);
    }
    column
}

fn is_safe_osc8_link(link: &Osc8Link, label: &str, close: &str) -> bool {
    !link.params.chars().any(char::is_control)
        && is_safe_osc8_url(&link.url)
        && !label.chars().any(char::is_control)
        && matches!(close, "\x1b]8;;\x07" | "\x1b]8;;\x1b\\")
}

/// Only emit terminal hyperlinks for schemes that cannot launch arbitrary
/// desktop handlers or reach remote file/UNC shares when clicked.
fn is_safe_osc8_url(url: &str) -> bool {
    if url.is_empty() || url.chars().any(char::is_control) {
        return false;
    }
    if let Some(rest) =
        strip_ascii_prefix(url, "https://").or_else(|| strip_ascii_prefix(url, "http://"))
    {
        return !rest.is_empty();
    }
    if let Some(rest) = strip_ascii_prefix(url, "mailto:") {
        return !rest.is_empty();
    }
    if let Some(rest) = strip_ascii_prefix(url, "file://") {
        let path = if rest.starts_with('/') {
            rest
        } else if strip_ascii_prefix(rest, "localhost/").is_some() {
            &rest["localhost".len()..]
        } else {
            return false;
        };
        // Reject UNC/remote share smuggling such as `file:////evil/share` or `file:///\\evil\share`.
        return !path.starts_with("//") && !path.starts_with("/\\");
    }
    false
}

fn strip_ascii_prefix<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

fn cell_mut(buffer: &mut Buffer, row: u16, column: u16) -> Option<&mut Cell> {
    let area = buffer.area;
    if row >= area.height || column >= area.width {
        return None;
    }
    buffer.cell_mut((area.x.saturating_add(column), area.y.saturating_add(row)))
}

#[cfg(test)]
mod tests {
    use ratatui::layout::Rect;

    use super::*;

    fn painted_cells(text: &str, width: u16) -> Buffer {
        let mut buffer = Buffer::empty(Rect::new(0, 0, width, 1));
        write_run(&mut buffer, 0, 0, text, Style::default());
        buffer
    }

    fn row_symbols(buffer: &Buffer) -> String {
        (0..buffer.area.width)
            .filter_map(|col| buffer.cell((col, 0)))
            .map(Cell::symbol)
            .collect()
    }

    #[test]
    fn write_run_emits_safe_osc8_hyperlink_targets() {
        for url in [
            "https://example.com/docs",
            "HTTP://localhost:8080/status",
            "mailto:user@example.com",
            "file:///work/README.md",
            "file:///C:/work/README.md",
            "file://localhost/work/README.md",
            "FILE://LOCALHOST/tmp/out.txt",
        ] {
            let input = format!("\x1b]8;;{url}\x1b\\open\x1b]8;;\x1b\\");
            let buffer = painted_cells(&input, 20);
            assert_eq!(
                buffer.cell((0, 0)).unwrap().symbol(),
                input,
                "expected safe URL {url:?} to keep its OSC 8 wrapper"
            );
        }
    }

    #[test]
    fn write_run_strips_unsafe_osc8_hyperlink_targets_and_paints_plain_label() {
        for url in [
            "vscode://file/etc/passwd",
            "ssh://attacker@example.com",
            "javascript:alert(1)",
            "file://evil.com/share/payload.exe",
            "file://192.168.1.5/share/file",
            "file://localhost.evil.com/path",
            "file://localhost@evil.com/path",
            "file:////evil.com/share",
            "file:///\\\\evil.com\\share",
            "file://localhost//evil.com/share",
            "https://example.com/\x1b[31mred",
            "https://example.com/\nnewline",
            "https://example.com/\u{009b}31m",
            "https://",
            "mailto:",
        ] {
            let input = format!("\x1b]8;;{url}\x1b\\click\x1b]8;;\x1b\\!");
            let buffer = painted_cells(&input, 20);
            let symbols = row_symbols(&buffer);
            assert!(
                !symbols.contains("\x1b]8;"),
                "unsafe URL {url:?} must not emit OSC 8 sequence, got {symbols:?}"
            );
            assert_eq!(
                symbols.trim_end(),
                "click!",
                "unsafe URL {url:?} should still paint its plain label"
            );
        }
    }

    #[test]
    fn write_run_rejects_control_chars_in_osc8_params_or_label() {
        let bad_params = "\x1b]8;id=1\n;https://example.com\x1b\\ok\x1b]8;;\x1b\\";
        let symbols = row_symbols(&painted_cells(bad_params, 10));
        assert!(!symbols.contains("\x1b]8;"));
        assert_eq!(symbols.trim_end(), "ok");

        let bad_label = "\x1b]8;;https://example.com\x1b\\ok\x1b[31m!\x1b]8;;\x1b\\";
        let symbols = row_symbols(&painted_cells(bad_label, 10));
        assert!(!symbols.contains("\x1b]8;"));
        assert!(!symbols.contains("\x1b[31m"));
        assert_eq!(symbols.trim_end(), "ok!");
    }

    #[test]
    fn write_run_forces_width_and_skips_trailing_cell_when_cell_width_differs() {
        let buffer = painted_cells("\u{1F1FA}x", 6);
        let lead = buffer.cell((0, 0)).unwrap();
        assert_eq!(lead.symbol(), "\u{1F1FA}");
        assert_eq!(lead.cell_width(), 2);
        let empty = Buffer::empty(buffer.area);
        let updates: Vec<(u16, u16, &str)> = empty
            .diff(&buffer)
            .into_iter()
            .map(|(x, y, cell)| (x, y, cell.symbol()))
            .collect();
        assert_eq!(updates, vec![(0, 0, "\u{1F1FA}"), (2, 0, "x")]);
    }
}

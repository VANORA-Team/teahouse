//! Paint styled rows and terminal hyperlinks into Ratatui buffers.

use std::num::NonZeroU16;

use ratatui::{
    buffer::{Buffer, Cell, CellDiffOption},
    style::Style,
    text::Line,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::text::{
    grapheme_width, link_parts, parse_osc8_sequence, terminal_escape_sequence_len, visible_width,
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
            if let Some(Some(_)) = parse_osc8_sequence(sequence)
                && let Some((label, close, tail)) = link_parts(rest)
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
        if let Some(cell) = cell_mut(buffer, row, column) {
            cell.reset();
            cell.set_symbol(grapheme);
            cell.set_style(style);
        }
        let mut covered = 1u16;
        while covered < width {
            if let Some(cell) = cell_mut(buffer, row, column.saturating_add(covered)) {
                cell.reset();
            }
            covered += 1;
        }
        column = column.saturating_add(width);
    }
    column
}

fn cell_mut(buffer: &mut Buffer, row: u16, column: u16) -> Option<&mut Cell> {
    let area = buffer.area;
    if row >= area.height || column >= area.width {
        return None;
    }
    buffer.cell_mut((area.x.saturating_add(column), area.y.saturating_add(row)))
}

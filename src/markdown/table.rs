//! Markdown table parsing and rendering.

use super::code::parse_markdown_fence;
use super::render::{
    is_markdown_rule, markdown_heading, parse_markdown_list_marker, parse_markdown_quote_line,
    render_inline,
};
use super::*;

fn is_table_delimiter(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let trimmed = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix('|').unwrap_or(trimmed);
    let cells = trimmed.split('|').collect::<Vec<_>>();
    if cells.is_empty() {
        return false;
    }
    cells.iter().all(|cell| {
        let cell = cell.trim();
        let cell = cell.strip_prefix(':').unwrap_or(cell);
        let cell = cell.strip_suffix(':').unwrap_or(cell);
        !cell.is_empty() && cell.chars().all(|character| character == '-')
    })
}

pub(super) struct MarkdownTable<'a> {
    header: Vec<&'a str>,
    rows: Vec<Vec<&'a str>>,
    raw: Vec<&'a str>,
}

fn split_table_row(line: &str) -> Vec<&str> {
    let trimmed = line.trim();
    let trimmed = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let mut cells = Vec::new();
    let mut start = 0;
    let mut in_code = false;
    let mut escaped = false;
    for (index, character) in trimmed.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if character == '\\' {
            escaped = true;
            continue;
        }
        if character == '`' {
            in_code = !in_code;
        }
        if character == '|' && !in_code {
            cells.push(trimmed[start..index].trim());
            start = index + 1;
        }
    }
    if start < trimmed.len() || !trimmed.ends_with('|') {
        cells.push(trimmed[start..].trim());
    }
    cells
}

pub(super) fn parse_markdown_table<'a>(
    lines: &[&'a str],
    start: usize,
) -> Option<(MarkdownTable<'a>, usize)> {
    if start + 1 >= lines.len() || !is_table_delimiter(lines[start + 1]) {
        return None;
    }
    if !lines[start + 1].contains('|') && !lines[start].contains('|') {
        return None;
    }
    let header = split_table_row(lines[start]);
    if header.is_empty() {
        return None;
    }
    let mut rows = Vec::new();
    let mut raw = vec![lines[start], lines[start + 1]];
    let mut index = start + 2;
    while index < lines.len() {
        let line = lines[index];
        if line.trim().is_empty()
            || parse_markdown_fence(line).is_some()
            || markdown_heading(line).is_some()
            || is_markdown_rule(line)
            || parse_markdown_quote_line(line).is_some()
            || parse_markdown_list_marker(line).is_some()
            || !line.contains('|')
        {
            break;
        }
        let mut row = split_table_row(line);
        row.resize(header.len(), "");
        rows.push(row);
        raw.push(line);
        index += 1;
    }
    Some((MarkdownTable { header, rows, raw }, index - start))
}

fn render_cell(cell: &str, context: &MarkdownInlineContext<'_>) -> Row {
    assemble_graphemes(render_inline(cell, INLINE_TEXT, context).spans)
}

/// The painted width of a row's assembled runs.
fn runs_width(spans: &[Run]) -> usize {
    spans.iter().map(|span| display_width(&span.content)).sum()
}

/// Measure a cell's preferred and minimum widths in one walk of its text.
fn cell_widths(spans: &[Run]) -> (usize, usize, usize) {
    let mut natural = 0;
    let mut widest_grapheme = 1;
    let mut widest = 0;
    let mut word = 0;
    for span in spans {
        let content = &span.content;
        if super::mapping::is_printable_ascii(content) {
            natural += content.len();
            for byte in content.bytes() {
                if byte == b' ' {
                    widest = widest.max(word);
                    word = 0;
                } else {
                    word += 1;
                }
            }
        } else {
            natural += display_width(content);
            for glyph in content.graphemes(true) {
                let width = grapheme_width(glyph);
                widest_grapheme = widest_grapheme.max(width);
                if glyph.chars().all(char::is_whitespace) {
                    widest = widest.max(word);
                    word = 0;
                } else {
                    word += width;
                }
            }
        }
    }
    (
        natural,
        widest_grapheme,
        widest.max(word).min(30).max(widest_grapheme),
    )
}

fn render_raw_table_fallback(raw: &[&str], width: usize, source: &MarkdownText<'_>) -> Vec<Row> {
    raw.iter()
        .flat_map(|line| {
            let mut row = Styled::default();
            row.plain_source(line, source);
            wrap_styled(row.spans, width)
                .into_iter()
                .map(|wrapped| wrapped.spans)
        })
        .collect()
}

pub(super) fn render_markdown_table(
    table: &MarkdownTable<'_>,
    width: usize,
    context: &MarkdownInlineContext<'_>,
) -> Vec<Row> {
    let columns = table.header.len();
    if columns == 0 {
        return Vec::new();
    }
    if context.renderer.options.table == TableStyle::Separators {
        return render_separators(table, width, context);
    }
    let border_overhead = 3 * columns + 1;
    let available_for_cells = width.saturating_sub(border_overhead);
    if available_for_cells < columns {
        return render_raw_table_fallback(&table.raw, width, context.source);
    }
    let rendered_header = table
        .header
        .iter()
        .map(|cell| render_cell(cell, context))
        .collect::<Vec<_>>();
    let rendered_rows = table
        .rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| render_cell(cell, context))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();

    let mut natural_widths = vec![0usize; columns];
    let mut minimum_grapheme_widths = vec![1usize; columns];
    let mut minimum_word_widths = vec![1usize; columns];
    for row in std::iter::once(&rendered_header).chain(&rendered_rows) {
        for (index, cell) in row.iter().enumerate() {
            let (natural, grapheme, word) = cell_widths(cell);
            natural_widths[index] = natural_widths[index].max(natural);
            minimum_grapheme_widths[index] = minimum_grapheme_widths[index].max(grapheme);
            minimum_word_widths[index] = minimum_word_widths[index].max(word);
        }
    }

    for index in 0..columns {
        natural_widths[index] = natural_widths[index].max(minimum_grapheme_widths[index]);
    }

    let minimum_grapheme_total = minimum_grapheme_widths.iter().sum::<usize>();
    if minimum_grapheme_total > available_for_cells {
        return render_raw_table_fallback(&table.raw, width, context.source);
    }

    let mut minimum_widths = minimum_word_widths.clone();
    let mut minimum_cells_width = minimum_widths.iter().sum::<usize>();
    if minimum_cells_width > available_for_cells {
        minimum_widths = minimum_grapheme_widths.clone();
        let remaining = available_for_cells.saturating_sub(minimum_grapheme_total);
        if remaining > 0 {
            let total_weight = minimum_word_widths
                .iter()
                .enumerate()
                .map(|(index, width)| width.saturating_sub(minimum_grapheme_widths[index]))
                .sum::<usize>();
            let growth = minimum_word_widths
                .iter()
                .enumerate()
                .map(|(index, width)| {
                    let weight = width.saturating_sub(minimum_grapheme_widths[index]);
                    (weight * remaining).checked_div(total_weight).unwrap_or(0)
                })
                .collect::<Vec<_>>();
            for (index, width) in minimum_widths.iter_mut().enumerate() {
                *width += growth[index];
            }
            let allocated = growth.iter().sum::<usize>();
            let mut leftover = remaining.saturating_sub(allocated);
            for width in &mut minimum_widths {
                if leftover == 0 {
                    break;
                }
                *width += 1;
                leftover -= 1;
            }
        }
        minimum_cells_width = minimum_widths.iter().sum::<usize>();
    }

    let total_natural_width = natural_widths
        .iter()
        .enumerate()
        .map(|(index, width)| (*width).max(minimum_widths[index]))
        .sum::<usize>()
        + border_overhead;
    let column_widths = if total_natural_width <= width {
        natural_widths
            .iter()
            .enumerate()
            .map(|(index, width)| (*width).max(minimum_widths[index]))
            .collect::<Vec<_>>()
    } else {
        let total_grow_potential = natural_widths
            .iter()
            .enumerate()
            .map(|(index, width)| width.saturating_sub(minimum_widths[index]))
            .sum::<usize>();
        let extra_width = available_for_cells.saturating_sub(minimum_cells_width);
        let mut widths = minimum_widths
            .iter()
            .enumerate()
            .map(|(index, minimum)| {
                let natural = natural_widths[index];
                let delta = natural.saturating_sub(*minimum);
                let grow = (delta * extra_width)
                    .checked_div(total_grow_potential)
                    .unwrap_or(0);
                minimum + grow
            })
            .collect::<Vec<_>>();
        let allocated = widths.iter().sum::<usize>();
        let mut remaining = available_for_cells.saturating_sub(allocated);
        while remaining > 0 {
            let mut grew = false;
            for (index, width) in widths.iter_mut().enumerate() {
                if remaining == 0 {
                    break;
                }
                if *width < natural_widths[index] {
                    *width += 1;
                    remaining -= 1;
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        widths
    };

    let mut lines = Vec::new();
    let top = column_widths
        .iter()
        .map(|width| "─".repeat(*width))
        .collect::<Vec<_>>()
        .join("─┬─");
    let mut border = Styled::default();
    border.decoration(context.renderer.style.table_border, &format!("┌─{top}─┐"));
    lines.push(border.spans);
    let mut header_cells = rendered_header
        .into_iter()
        .enumerate()
        .map(|(index, cell)| wrap_assembled(cell, column_widths[index]))
        .collect::<Vec<_>>();
    let header_lines = header_cells.iter().map(Vec::len).max().unwrap_or(1);
    let mut carried = Style::default();
    for line_index in 0..header_lines {
        let mut row =
            Styled::follow(carried.remove_modifier(Modifier::UNDERLINED | Modifier::CROSSED_OUT));
        row.decoration(Style::default(), "│ ");
        let mut end = Style::default();
        for (index, cell_lines) in header_cells.iter_mut().enumerate() {
            if index > 0 {
                row.remove_modifier(Modifier::UNDERLINED | Modifier::CROSSED_OUT);
                row.decoration(Style::default(), " │ ");
            }
            row.add_modifier(Modifier::BOLD);
            let text_width = cell_lines
                .get(line_index)
                .map_or(0, |cell| runs_width(&cell.spans));
            if let Some(cell) = cell_lines.get_mut(line_index) {
                row.extend_spans(std::mem::take(&mut cell.spans));
            }
            // A cell row the wrap cut mid-run keeps its attributes in the padding; a cell that
            // ended its run leaves the style the row carries.
            end = match cell_lines.get(line_index + 1) {
                Some(next) => next.carried.add_modifier(Modifier::BOLD),
                None => row.carried,
            };
            row.resume(end);
            row.decoration(
                Style::default(),
                &" ".repeat(column_widths[index].saturating_sub(text_width)),
            );
            row.remove_modifier(
                Modifier::BOLD | Modifier::DIM | Modifier::UNDERLINED | Modifier::CROSSED_OUT,
            );
        }
        row.decoration(Style::default(), " │");
        carried = end.remove_modifier(
            Modifier::BOLD | Modifier::DIM | Modifier::UNDERLINED | Modifier::CROSSED_OUT,
        );
        lines.push(row.spans);
    }
    let separator = column_widths
        .iter()
        .map(|width| "─".repeat(*width))
        .collect::<Vec<_>>()
        .join("─┼─");
    let mut border = Styled::default();
    border.decoration(
        context.renderer.style.table_border,
        &format!("├─{separator}─┤"),
    );
    lines.push(border.spans);
    let row_count = rendered_rows.len();
    for (row_index, row) in rendered_rows.into_iter().enumerate() {
        let mut cells = row
            .into_iter()
            .enumerate()
            .map(|(index, cell)| wrap_assembled(cell, column_widths[index]))
            .collect::<Vec<_>>();
        let row_lines = cells.iter().map(Vec::len).max().unwrap_or(1);
        let mut carried = Style::default();
        for line_index in 0..row_lines {
            let mut line = Styled::follow(
                carried.remove_modifier(Modifier::UNDERLINED | Modifier::CROSSED_OUT),
            );
            line.decoration(Style::default(), "│ ");
            let mut end = Style::default();
            for (index, cell_lines) in cells.iter_mut().enumerate() {
                if index > 0 {
                    line.remove_modifier(Modifier::UNDERLINED | Modifier::CROSSED_OUT);
                    line.decoration(Style::default(), " │ ");
                }
                let text_width = cell_lines
                    .get(line_index)
                    .map_or(0, |cell| runs_width(&cell.spans));
                if let Some(cell) = cell_lines.get_mut(line_index) {
                    line.extend_spans(std::mem::take(&mut cell.spans));
                }
                end = match cell_lines.get(line_index + 1) {
                    Some(next) => next.carried,
                    None => line.carried,
                };
                line.resume(end);
                line.decoration(
                    Style::default(),
                    &" ".repeat(column_widths[index].saturating_sub(text_width)),
                );
                line.remove_modifier(Modifier::UNDERLINED | Modifier::CROSSED_OUT);
            }
            line.decoration(Style::default(), " │");
            carried = end.remove_modifier(Modifier::UNDERLINED | Modifier::CROSSED_OUT);
            lines.push(line.spans);
        }
        if row_index + 1 < row_count {
            let mut border = Styled::default();
            border.decoration(
                context.renderer.style.table_border,
                &format!("├─{separator}─┤"),
            );
            lines.push(border.spans);
        }
    }
    let bottom = column_widths
        .iter()
        .map(|width| "─".repeat(*width))
        .collect::<Vec<_>>()
        .join("─┴─");
    let mut border = Styled::default();
    border.decoration(
        context.renderer.style.table_border,
        &format!("└─{bottom}─┘"),
    );
    lines.push(border.spans);
    lines
}

fn render_separators(
    table: &MarkdownTable<'_>,
    width: usize,
    context: &MarkdownInlineContext<'_>,
) -> Vec<Row> {
    let columns = table.header.len();
    let rows: Vec<Vec<Row>> = std::iter::once(&table.header)
        .chain(table.rows.iter())
        .map(|row| row.iter().map(|cell| render_cell(cell, context)).collect())
        .collect();
    let mut widths: Vec<usize> = (0..columns)
        .map(|col| {
            rows.iter()
                .map(|row| runs_width(&row[col]))
                .max()
                .unwrap_or(1)
                .max(1)
        })
        .collect();
    let mut total = widths.iter().sum::<usize>() + 3 * columns.saturating_sub(1);
    while total > width {
        let Some((_, w)) = widths.iter_mut().enumerate().max_by_key(|(_, w)| **w) else {
            break;
        };
        if *w <= 1 {
            return render_raw_table_fallback(&table.raw, width, context.source);
        }
        *w -= 1;
        total -= 1;
    }
    rows.into_iter()
        .map(|row| {
            let mut output = Styled::default();
            for (i, cell) in row.into_iter().enumerate() {
                if i > 0 {
                    output.decoration(context.renderer.style.marker, " │ ");
                }
                let glyphs = glyphs(&cell);
                let mut used = 0;
                let kept: Vec<_> = glyphs
                    .into_iter()
                    .take_while(|glyph| {
                        used += glyph.width();
                        used <= widths[i]
                    })
                    .collect();
                let used = row_width(&kept);
                output.extend_spans(row_spans(kept));
                if i + 1 < columns {
                    output.decoration(
                        Style::default(),
                        &" ".repeat(widths[i].saturating_sub(used)),
                    );
                }
            }
            output.spans
        })
        .collect()
}

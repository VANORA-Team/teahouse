//! Block and line rendering for markdown segments.

use super::code::{is_closing_fence, is_partial_closing_fence_prefix, parse_markdown_fence};
use super::links::{
    find_codespan, find_markdown_closing_delimiter, is_markdown_escapable, is_markdown_image_start,
    normalize_reference_label, parse_footnote_definition, parse_html_link, parse_markdown_autolink,
    parse_markdown_bare_autolink, parse_markdown_link, parse_markdown_reference_link,
    push_inline_link, render_link,
};
use super::math::{LatexSpan, parse_latex_block, parse_latex_span};
use super::table::{parse_markdown_table, render_markdown_table};
use super::*;

/// Appends the rows of `source` from line `first_line` on, and reports how many lines from
/// `first_line` were rendered when `stop_at_cut` ended the render at a cut: the end of a blank
/// line with a complete successor, or the end of a line inside a fence no diagram can replace.
pub(super) fn append_layout(
    rows: &mut Rows,
    source: &MarkdownSource<'_>,
    first_line: usize,
    layout: &mut MarkdownLayout,
    width: usize,
    stop_at_cut: bool,
) -> Option<usize> {
    layout.width = width.max(1);
    let lines: &[&str] = &source.lines;
    let definitions: &[bool] = &source.definitions;
    let ends_with_newline = source.text.normalized.ends_with('\n');
    let mut index = first_line;
    let mut last_was_paragraph = false;
    let renderer = source.renderer;
    let options = renderer.options;
    while index < lines.len() {
        let line = lines[index];
        rows.current = source.source_range(index, index);
        rows.literal = layout.fence.is_some();
        rows.wrap_current = false;
        if index + 1 == lines.len() && line.is_empty() {
            // Splitting on newlines leaves an empty entry after the last terminator or
            // for an empty input. A real blank code line has its own terminator.
            break;
        }
        let has_newline = index + 1 < lines.len();

        if layout.in_html_comment {
            if let Some(end) = line.find("-->") {
                layout.in_html_comment = false;
                let rest = line[end + 3..].trim();
                if !rest.is_empty() {
                    let rendered = render_inline(
                        rest,
                        INLINE_TEXT,
                        &MarkdownInlineContext::layout(layout, source),
                    );
                    push_inline_rows(rows, rendered.spans, has_newline);
                }
            }
            index += 1;
            continue;
        }

        if layout.fence.is_some() {
            let (character, minimum_length, language) = {
                let fence = layout.fence.as_ref().expect("fence exists");
                (
                    fence.character,
                    fence.minimum_length,
                    fence.language.clone(),
                )
            };
            if is_closing_fence(line, character, minimum_length) {
                layout.fence = None;
                if let Some(row) = renderer.fences.close() {
                    rows.push(fence_row(row, None, true), has_newline);
                }
                if options.block_spacing && index + 1 < lines.len() && !lines[index + 1].is_empty()
                {
                    rows.push(Vec::new(), true);
                }
                index += 1;
                continue;
            }
            if index + 1 == lines.len()
                && !ends_with_newline
                && is_partial_closing_fence_prefix(line, character, minimum_length)
            {
                index += 1;
                continue;
            }
            let fence = layout.fence.as_mut().expect("fence exists");
            let row = renderer
                .fences
                .code_with_state(&language, line, &mut fence.in_block_comment)
                .unwrap_or_else(|| Line::styled(line.to_owned(), renderer.style.code));
            rows.push(
                fence_row(row, Some((line, source.text)), false),
                has_newline,
            );
            index += 1;
            if stop_at_cut && has_newline && fence_rows_are_final(source, &language) {
                // A code row depends only on the rows above it, and the layout carries the
                // fence and its block-comment state into the next line, so a long code block
                // that streams in re-highlights its last line instead of the whole block.
                return Some(index - first_line);
            }
            continue;
        }

        if let Some((fence_char, fence_len, language)) = parse_markdown_fence(line) {
            let language_name = language
                .split(|character: char| character.is_whitespace() || character == ',')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            // Only a fence completed in this segment can be replaced; an incomplete or
            // unsupported one keeps the streaming code-block path below.
            if renderer.fences.can_replace(&language_name)
                && let Some(close) = (index + 1..lines.len())
                    .find(|&i| is_closing_fence(lines[i], fence_char, fence_len))
                && let Some(rendered) =
                    renderer
                        .fences
                        .render(language, &lines[index + 1..close], layout.width)
            {
                block_spacing(rows, &mut last_was_paragraph);
                layout.lists.clear();
                rows.current = source.source_range(index, close);
                rows.literal = true;
                let close_has_newline = close + 1 < lines.len();
                rows.push_rows(
                    rendered
                        .into_iter()
                        .map(|line| fence_row(line, None, false))
                        .collect(),
                    close_has_newline,
                );
                if options.block_spacing && close_has_newline && !lines[close + 1].is_empty() {
                    rows.push(Vec::new(), true);
                }
                index = close + 1;
                continue;
            }
            block_spacing(rows, &mut last_was_paragraph);
            let has_opening = if let Some(row) = renderer.fences.open(language) {
                rows.literal = true;
                rows.push(fence_row(row, None, true), has_newline);
                true
            } else {
                false
            };
            layout.lists.clear();
            let cut = stop_at_cut
                && has_opening
                && has_newline
                && fence_rows_are_final(source, &language_name);
            layout.fence = Some(MarkdownFenceLayout {
                character: fence_char,
                minimum_length: fence_len,
                language: language_name,
                in_block_comment: false,
            });
            index += 1;
            if cut {
                return Some(index - first_line);
            }
            continue;
        }

        // Only a line opening a display block can start one, so the rest of the segment is not
        // handed to the block parser for every other line.
        if starts_latex_block(line)
            && let Some(block) = parse_latex_block(source.tail(index))
        {
            block_spacing(rows, &mut last_was_paragraph);
            layout.lists.clear();
            let rendered = if block.pending {
                None
            } else {
                renderer.extensions.math(&block.source, true)
            };
            let end_index = index + block.lines - 1;
            rows.current = source.source_range(index, end_index);
            rows.wrap_current = true;
            let block_has_newline = end_index + 1 < lines.len();
            // A 2D layout cannot be wrapped row by row; pi keeps the source when it does not fit.
            let text = match rendered {
                Some(rendered)
                    if rendered
                        .split('\n')
                        .all(|line| display_width(line) <= layout.width) =>
                {
                    rendered
                }
                _ => block.raw.trim().to_owned(),
            };
            let rendered_lines = text.split('\n').collect::<Vec<_>>();
            for (index, line) in rendered_lines.iter().enumerate() {
                let mut row = Styled::default();
                row.plain(line);
                rows.push(
                    row.spans,
                    index + 1 < rendered_lines.len() || block_has_newline,
                );
            }
            if options.block_spacing && block_has_newline && !lines[end_index + 1].is_empty() {
                rows.push(Vec::new(), true);
            }
            index = end_index + 1;
            continue;
        }

        if is_markdown_html_block_start(line) {
            block_spacing(rows, &mut last_was_paragraph);
            layout.lists.clear();
            let mut end_index = index;
            while end_index + 1 < lines.len() && !lines[end_index + 1].trim().is_empty() {
                end_index += 1;
            }
            let mut summary = options.static_page.then(DetailsSummary::default);
            let mut shown = false;
            for line_index in index..=end_index {
                rows.current = source.source_range(line_index, line_index);
                let line = lines[line_index];
                let row = summary
                    .as_mut()
                    .and_then(|summary| {
                        summary.render(line, &MarkdownInlineContext::layout(layout, source))
                    })
                    .unwrap_or_else(|| render_literal_html(line, source.text));
                if !row.is_empty() {
                    shown = true;
                    rows.push(row, line_index + 1 < lines.len());
                }
            }
            index = end_index + 1;
            // A block that shows nothing, such as `</details>`, leaves no gap either.
            if options.static_page && !shown && lines.get(index).is_some_and(|line| line.is_empty())
            {
                index += 1;
            }
            continue;
        }

        if let Some((label, text)) = parse_footnote_definition(line) {
            block_spacing(rows, &mut last_was_paragraph);
            layout.lists.clear();
            let context = MarkdownInlineContext::layout(layout, source);
            let mut rendered = Styled::default();
            let marker = line.trim_start();
            rendered.push_source(
                INLINE_LINK_URL,
                &format!("[{label}]"),
                &marker[..label.len() + "[^]:".len()],
                &context,
            );
            rendered.push(INLINE_TEXT, " ", &context);
            rendered.extend(render_inline(text, INLINE_TEXT, &context));
            rows.wrap_current = true;
            push_inline_rows(rows, rendered.spans, has_newline);
            index += 1;
            continue;
        }

        if definitions[index] {
            if options.block_spacing && index + 1 < lines.len() && lines[index + 1].is_empty() {
                index += 1;
            }
            index += 1;
            continue;
        }

        if let Some((table, consumed)) = parse_markdown_table(lines, index) {
            block_spacing(rows, &mut last_was_paragraph);
            layout.lists.clear();
            let mut context = MarkdownInlineContext::layout(layout, source);
            context.table_cell = true;
            let rendered = render_markdown_table(&table, layout.width, &context);
            let last_source_line = index + consumed - 1;
            rows.current = source.source_range(index, last_source_line);
            let last_has_newline = last_source_line + 1 < lines.len();
            let add_blank = options.block_spacing
                && lines
                    .get(last_source_line + 1)
                    .is_some_and(|line| !line.is_empty());
            rows.push_rows(rendered, last_has_newline);
            if add_blank {
                rows.push(Vec::new(), true);
            }
            index += consumed;
            continue;
        }

        if let Some((level, heading)) = markdown_heading(line) {
            block_spacing(rows, &mut last_was_paragraph);
            layout.lists.clear();
            let mut style = INLINE_HEADING | INLINE_TEXT | INLINE_BOLD;
            if level == 1 && options.block_spacing {
                style |= INLINE_UNDERLINE;
            }
            let context = MarkdownInlineContext::layout(layout, source);
            let mut rendered = Styled::default();
            if options.heading_markers || level >= options.heading_marker_min {
                let marks = &line.trim_start()[..level];
                rendered.push(style, marks, &context);
                rendered.push(style, " ", &context);
            }
            rendered.extend(render_inline(heading, style, &context));
            rows.wrap_current = true;
            push_inline_rows(rows, rendered.spans, has_newline);
            if options.block_spacing && index + 1 < lines.len() && !lines[index + 1].is_empty() {
                rows.push(Vec::new(), true);
            }
            index += 1;
            continue;
        }

        if let Some((depth, inner)) = parse_markdown_quote_line(line) {
            block_spacing(rows, &mut last_was_paragraph);
            layout.lists.clear();
            let context = MarkdownInlineContext::layout(layout, source);
            let content_width = layout.width.saturating_sub(2 * depth).max(1);
            let content_rows = render_quoted_markdown(inner, content_width, &context);
            let rendered = content_rows
                .into_iter()
                .enumerate()
                .map(|(i, wrapped)| {
                    let mut row = Styled::follow(wrapped.carried);
                    for _ in 0..depth {
                        if i == 0 || options.quote_rail {
                            row.decoration(renderer.style.quote_marker, "│");
                            row.decoration(Style::default(), " ");
                        } else {
                            row.decoration(Style::default(), "  ");
                        }
                    }
                    row.extend_spans(wrapped.spans);
                    WrappedRow {
                        carried: wrapped.carried,
                        spans: row.spans,
                        join: wrapped.join,
                    }
                })
                .collect::<Vec<_>>();
            rows.push_wrapped_rows(rendered, has_newline);
            index += 1;
            continue;
        }

        if let Some(marker) = parse_markdown_list_marker(line) {
            block_spacing(rows, &mut last_was_paragraph);
            let rendered = render_markdown_list_item(marker, layout, source);
            rows.push_wrapped_rows(rendered, has_newline);
            index += 1;
            continue;
        }

        if !layout.lists.is_empty() && !line.trim().is_empty() && line.starts_with(' ') {
            let level = layout.lists.last().expect("list level exists");
            let prefix = format!(
                "{}{}",
                " ".repeat(
                    options
                        .list_indent
                        .map_or(level.indent, |n| n * level.depth)
                ),
                " ".repeat(level.marker_width)
            );
            let content_width = layout.width.saturating_sub(display_width(&prefix)).max(1);
            let rendered = render_inline(
                line.trim_start(),
                INLINE_TEXT,
                &MarkdownInlineContext::layout(layout, source),
            );
            let rendered = wrap_optional(
                rendered.spans,
                content_width,
                options.wrap || options.list_wrap,
            )
            .into_iter()
            .map(|wrapped| {
                let mut row = Styled::follow(wrapped.carried);
                row.decoration(Style::default(), &prefix);
                row.extend_spans(wrapped.spans);
                WrappedRow {
                    carried: wrapped.carried,
                    spans: row.spans,
                    join: wrapped.join,
                }
            })
            .collect::<Vec<_>>();
            rows.push_wrapped_rows(rendered, has_newline);
            index += 1;
            continue;
        }

        layout.lists.clear();

        let trimmed = line.trim_start();
        if let Some(comment_start) = trimmed.find("<!--")
            && trimmed[..comment_start].trim().is_empty()
        {
            if let Some(end) = trimmed[comment_start + 4..].find("-->") {
                let rest = trimmed[comment_start + 4 + end + 3..].trim();
                if rest.is_empty() {
                    if index + 1 < lines.len() && lines[index + 1].is_empty() {
                        index += 1;
                    }
                    index += 1;
                    continue;
                }
            } else {
                layout.in_html_comment = true;
                index += 1;
                continue;
            }
        }

        if is_markdown_rule(line) {
            block_spacing(rows, &mut last_was_paragraph);
            let mut row = Styled::default();
            row.decoration(renderer.style.rule, &"─".repeat(layout.width.min(80)));
            rows.push(row.spans, has_newline);
            if options.block_spacing && index + 1 < lines.len() && !lines[index + 1].is_empty() {
                rows.push(Vec::new(), true);
            }
            index += 1;
            continue;
        }

        if line.is_empty() {
            last_was_paragraph = false;
            if has_newline {
                rows.newline();
                if stop_at_cut && index + 2 < lines.len() {
                    // A table with an empty header can start here if the next line
                    // becomes a delimiter. Wait until that line has a terminator.
                    return Some(index + 1 - first_line);
                }
            }
            index += 1;
            continue;
        }

        let context = MarkdownInlineContext::layout(layout, source);
        rows.wrap_current = true;
        if let Some(titles) = renderer
            .extensions
            .paragraph_segments(line.trim_end(), has_newline)
        {
            let count = titles.len();
            for (index, title) in titles.into_iter().enumerate() {
                if index > 0 {
                    rows.newline();
                }
                let mut style = INLINE_TEXT;
                if title.modifiers.contains(Modifier::BOLD) {
                    style |= INLINE_BOLD;
                }
                if title.modifiers.contains(Modifier::ITALIC) {
                    style |= INLINE_ITALIC;
                }
                let rendered = render_inline(title.text, style, &context);
                push_inline_rows(rows, rendered.spans, index + 1 < count || has_newline);
            }
        } else {
            let rendered = render_inline(trimmed, INLINE_TEXT, &context);
            push_inline_rows(rows, rendered.spans, has_newline);
        }
        last_was_paragraph = true;
        index += 1;
    }
    None
}

/// Whether `line` opens a display math block: `$$` or `\[` after at most three spaces, the
/// prefix [`parse_latex_block`] requires before it reads any further.
fn starts_latex_block(line: &str) -> bool {
    let indentation = line.bytes().take_while(|byte| *byte == b' ').count();
    let rest = &line[indentation..];
    indentation <= 3 && (rest.starts_with("$$") || rest.starts_with("\\["))
}

/// Whether the rows of a fence in `language` already rendered can stand as they are.
///
/// A mermaid fence is replaced by its diagram once its closer arrives, so its code rows are only
/// a placeholder and a render cannot stop inside it.
fn fence_rows_are_final(source: &MarkdownSource<'_>, language: &str) -> bool {
    !source.renderer.fences.can_replace(language)
}

fn is_markdown_html_block_start(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.starts_with("<!--")
        || trimmed.starts_with("<!DOCTYPE")
        || trimmed.starts_with("<?")
        || trimmed.starts_with("<![CDATA[")
    {
        return true;
    }
    let Some(rest) = trimmed.strip_prefix('<') else {
        return false;
    };
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    let tag = rest
        .chars()
        .take_while(|character| character.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    matches!(
        tag.as_str(),
        "address"
            | "article"
            | "aside"
            | "base"
            | "basefont"
            | "blockquote"
            | "body"
            | "caption"
            | "center"
            | "col"
            | "colgroup"
            | "dd"
            | "details"
            | "dialog"
            | "dir"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "frame"
            | "frameset"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "head"
            | "header"
            | "hr"
            | "html"
            | "iframe"
            | "legend"
            | "li"
            | "link"
            | "main"
            | "menu"
            | "menuitem"
            | "nav"
            | "noframes"
            | "ol"
            | "optgroup"
            | "option"
            | "p"
            | "param"
            | "search"
            | "section"
            | "summary"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "title"
            | "tr"
            | "track"
            | "ul"
    )
}

/// The tags of a `<details>` block on a page that cannot fold it: the summary becomes a title
/// above the content, which is always shown.
#[derive(Default)]
struct DetailsSummary {
    /// Whether the lines are inside `<summary>`, and whether its marker was drawn.
    open: Option<bool>,
}

impl DetailsSummary {
    /// The row for `line`, or `None` if it has none of these tags and is outside the summary.
    fn render(&mut self, line: &str, context: &MarkdownInlineContext<'_>) -> Option<Row> {
        let mut row = Styled::default();
        let mut rest = line.trim();
        let mut handled = self.open.is_some();
        while !rest.is_empty() {
            let Some(start) = rest.find('<') else {
                self.push_text(&mut row, rest, context);
                break;
            };
            let Some(length) = rest[start..].find('>') else {
                self.push_text(&mut row, rest, context);
                break;
            };
            self.push_text(&mut row, &rest[..start], context);
            let tag = &rest[start + 1..start + length];
            let name = tag
                .trim_start_matches('/')
                .split(|character: char| !character.is_ascii_alphanumeric())
                .next()
                .unwrap_or_default();
            let closes = tag.starts_with('/');
            if name.eq_ignore_ascii_case("summary") {
                handled = true;
                self.open = (!closes).then_some(false);
            } else if name.eq_ignore_ascii_case("details") {
                handled = true;
            } else if self.open.is_none() {
                // The formatting inside a summary is dropped; other HTML stays as written.
                row.push(INLINE_TEXT, &rest[start..=start + length], context);
            }
            rest = &rest[start + length + 1..];
        }
        row.trim_end();
        handled.then_some(row.spans)
    }

    fn push_text(&mut self, row: &mut Styled, text: &str, context: &MarkdownInlineContext<'_>) {
        if text.is_empty() {
            return;
        }
        let Some(marked) = &mut self.open else {
            row.push(INLINE_TEXT, text, context);
            return;
        };
        if !std::mem::replace(marked, true) {
            row.decoration(context.renderer.style.marker, "▾ ");
        }
        row.push(INLINE_TEXT | INLINE_BOLD, text, context);
    }
}

fn render_literal_html(mut rest: &str, source: &MarkdownText<'_>) -> Row {
    let mut row = Styled::default();
    // Keep each side of a comment as an original slice so selection can map
    // the visible HTML back to its source bytes.
    while let Some((before, comment)) = rest.split_once("<!--") {
        row.plain_source(before, source);
        let Some((_, tail)) = comment.split_once("-->") else {
            rest = "";
            break;
        };
        rest = tail;
    }
    row.plain_source(rest.trim_end(), source);
    row.trim_end();
    row.spans
}

pub(super) fn parse_markdown_quote_line(line: &str) -> Option<(usize, &str)> {
    let mut cursor = 0;
    let mut depth = 0;
    loop {
        let spaces = line[cursor..]
            .bytes()
            .take_while(|byte| *byte == b' ')
            .count()
            .min(3);
        let marker = cursor + spaces;
        if line.as_bytes().get(marker) != Some(&b'>') {
            break;
        }
        depth += 1;
        cursor = marker + 1;
        if line.as_bytes().get(cursor) == Some(&b' ') {
            cursor += 1;
        }
    }
    (depth > 0).then(|| (depth, &line[cursor..]))
}

pub(super) fn parse_markdown_list_marker(line: &str) -> Option<MarkdownListMarker<'_>> {
    let indent = line.bytes().take_while(|byte| *byte == b' ').count();
    let rest = &line[indent..];
    let bytes = rest.as_bytes();
    let unordered = (bytes.len() >= 2
        && matches!(bytes[0], b'-' | b'+' | b'*')
        && (bytes[1] == b' ' || bytes[1] == b'\t'))
        || (bytes.len() == 1 && matches!(bytes[0], b'-' | b'+' | b'*'));
    let (ordered, number, marker_end) = if unordered {
        (false, 1, 1)
    } else {
        let digits = bytes
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        let delimiter = bytes.get(digits).copied();
        if digits == 0
            || digits > 9
            || !matches!(delimiter, Some(b'.') | Some(b')'))
            || !bytes
                .get(digits + 1)
                .is_some_and(|byte| *byte == b' ' || *byte == b'\t')
        {
            return None;
        }
        let number = rest[..digits].parse::<u64>().ok()?;
        (true, number, digits + 1)
    };
    let mut content = rest[marker_end..].trim_start_matches([' ', '\t']);
    let mut task = None;
    if let Some(rest) = content
        .strip_prefix("[x]")
        .or_else(|| content.strip_prefix("[X]"))
        && (rest.is_empty() || rest.starts_with([' ', '\t']))
    {
        task = Some(true);
        content = rest.trim_start_matches([' ', '\t']);
    } else if let Some(rest) = content.strip_prefix("[ ]")
        && (rest.is_empty() || rest.starts_with([' ', '\t']))
    {
        task = Some(false);
        content = rest.trim_start_matches([' ', '\t']);
    }
    Some(MarkdownListMarker {
        indent,
        ordered,
        number,
        marker: &rest[..marker_end],
        task,
        content,
    })
}

fn update_markdown_list_stack(
    layout: &mut MarkdownLayout,
    indent: usize,
    ordered: bool,
    start_number: u64,
) -> (usize, u64) {
    while layout
        .lists
        .last()
        .is_some_and(|level| indent < level.indent)
    {
        layout.lists.pop();
    }
    let marker_width = if ordered {
        start_number.to_string().len() + 2
    } else {
        2
    };
    match layout.lists.last() {
        None => layout.lists.push(MarkdownListLevel {
            indent,
            depth: 0,
            ordered,
            next_number: start_number,
            marker_width,
        }),
        Some(level) if indent > level.indent => {
            let depth = level.depth + 1;
            layout.lists.push(MarkdownListLevel {
                indent,
                depth,
                ordered,
                next_number: start_number,
                marker_width,
            });
        }
        Some(level) if indent == level.indent && level.ordered != ordered => {
            let depth = level.depth;
            *layout.lists.last_mut().expect("list level exists") = MarkdownListLevel {
                indent,
                depth,
                ordered,
                next_number: start_number,
                marker_width,
            };
        }
        Some(_) => {}
    }
    let level = layout.lists.last_mut().expect("list level exists");
    let number = level.next_number;
    level.next_number = number.saturating_add(1);
    (level.depth, number)
}

fn render_markdown_list_item(
    marker: MarkdownListMarker<'_>,
    layout: &mut MarkdownLayout,
    source: &MarkdownSource<'_>,
) -> Vec<WrappedRow> {
    let renderer = source.renderer;
    let (depth, _number) =
        update_markdown_list_stack(layout, marker.indent, marker.ordered, marker.number);
    let bullet = list_bullet(&marker, renderer.options);
    let task = marker.task.map(|checked| {
        if checked {
            "[x] ".to_owned()
        } else {
            "[ ] ".to_owned()
        }
    });
    let marker_text = format!("{bullet}{}", task.as_deref().unwrap_or_default());
    let marker_width = display_width(&marker_text);
    if let Some(level) = layout.lists.last_mut() {
        level.marker_width = marker_width;
    }
    let indent = " ".repeat(
        renderer
            .options
            .list_indent
            .map_or(marker.indent, |n| n * depth),
    );
    let content_width = layout
        .width
        .saturating_sub(display_width(&indent) + marker_width)
        .max(1);
    let rendered = render_inline(
        marker.content,
        INLINE_TEXT,
        &MarkdownInlineContext::layout(layout, source),
    );
    wrap_optional(
        rendered.spans,
        content_width,
        renderer.options.wrap || renderer.options.list_wrap,
    )
    .into_iter()
    .enumerate()
    .map(|(index, wrapped)| {
        let mut row = Styled::follow(wrapped.carried);
        row.decoration(Style::default(), &indent);
        if index == 0 {
            row.decoration(renderer.style.marker, &marker_text);
        } else {
            row.decoration(Style::default(), &" ".repeat(marker_width));
        }
        row.extend_spans(wrapped.spans);
        WrappedRow {
            spans: row.spans,
            carried: wrapped.carried,
            join: wrapped.join,
        }
    })
    .collect()
}

fn render_quoted_markdown(
    inner: &str,
    width: usize,
    context: &MarkdownInlineContext<'_>,
) -> Vec<WrappedRow> {
    if let Some(marker) = parse_markdown_list_marker(inner) {
        let bullet = list_bullet(&marker, context.renderer.options);
        let task = marker.task.map(|checked| {
            if checked {
                "[x] ".to_owned()
            } else {
                "[ ] ".to_owned()
            }
        });
        let marker_text = format!("{bullet}{}", task.as_deref().unwrap_or_default());
        let content_width = width.saturating_sub(display_width(&marker_text)).max(1);
        let rendered = render_inline(
            marker.content,
            INLINE_QUOTE | INLINE_ITALIC | INLINE_TEXT,
            context,
        );
        return wrap_optional(
            rendered.spans,
            content_width,
            context.renderer.options.wrap
                || context.renderer.options.quote_wrap
                || context.renderer.options.quote_rail,
        )
        .into_iter()
        .enumerate()
        .map(|(index, wrapped)| {
            let mut row = Styled::follow(wrapped.carried);
            if index == 0 {
                row.decoration(context.renderer.style.marker, &marker_text);
            } else {
                row.decoration(Style::default(), &" ".repeat(display_width(&marker_text)));
            }
            row.extend_spans(wrapped.spans);
            WrappedRow {
                carried: wrapped.carried,
                spans: row.spans,
                join: wrapped.join,
            }
        })
        .collect();
    }
    if let Some((level, heading)) = markdown_heading(inner) {
        let mut style = INLINE_HEADING | INLINE_TEXT | INLINE_BOLD;
        if level == 1 && context.renderer.options.block_spacing {
            style |= INLINE_UNDERLINE;
        }
        let mut rendered = Styled::default();
        if context.renderer.options.heading_markers
            || level >= context.renderer.options.heading_marker_min
        {
            rendered.push(style, &inner.trim_start()[..level], context);
            rendered.push(style, " ", context);
        }
        rendered.extend(render_inline(heading, style, context));
        return wrap_optional(
            rendered.spans,
            width,
            context.renderer.options.wrap
                || context.renderer.options.quote_wrap
                || context.renderer.options.quote_rail,
        );
    }
    if inner.is_empty() {
        return vec![WrappedRow {
            carried: Style::default(),
            spans: Vec::new(),
            join: None,
        }];
    }
    let rendered = render_inline(inner, INLINE_QUOTE | INLINE_ITALIC | INLINE_TEXT, context);
    wrap_optional(
        rendered.spans,
        width,
        context.renderer.options.wrap
            || context.renderer.options.quote_wrap
            || context.renderer.options.quote_rail,
    )
}

pub(super) fn render_inline(text: &str, style: u16, context: &MarkdownInlineContext<'_>) -> Styled {
    let mut rendered = Styled::default();
    let mut cursor = 0;
    let mut drop_leading_space = false;

    while cursor < text.len() {
        let rest = &text[cursor..];

        if let Some(after) = rest.strip_prefix("<!--") {
            let end = after
                .find("-->")
                .map_or(text.len(), |end| cursor + 4 + end + 3);
            drop_leading_space = cursor == 0
                || text[..cursor]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace);
            cursor = end;
            continue;
        }

        if rest.starts_with('<')
            && let Some((end, label, href)) = parse_markdown_autolink(text, cursor)
        {
            let rendered_label = render_inline(label, style | INLINE_LINK, context);
            push_inline_link(
                &mut rendered,
                rendered_label,
                label,
                &href,
                None,
                style,
                context,
            );
            cursor = end;
            drop_leading_space = false;
            continue;
        }

        // An HTML link reads like any other, and the anchor of a section shows nothing.
        if context.renderer.options.static_page
            && let Some((length, href, label)) = parse_html_link(rest)
        {
            match href {
                Some(href) => render_link(&mut rendered, label, href, style, context),
                None => rendered.extend(render_inline(label, style, context)),
            }
            cursor += length;
            drop_leading_space = false;
            continue;
        }

        if rest.starts_with('<')
            && let Some(end) = rest.find('>')
        {
            rendered.push(style, &rest[..=end], context);
            cursor += end + 1;
            drop_leading_space = false;
            continue;
        }

        if (rest.starts_with('$') || rest.starts_with("\\(") || rest.starts_with("\\["))
            && let Some(span) = parse_latex_span(text, cursor)
        {
            let (end, rendered_formula) = match span {
                LatexSpan::Formula { end, source } => {
                    (end, context.renderer.extensions.math(source, false))
                }
                LatexSpan::Literal { end } => (end, None),
            };
            match rendered_formula {
                Some(formula) => rendered.push_source(style, &formula, &text[cursor..end], context),
                None => rendered.push(style, &text[cursor..end], context),
            }
            cursor = end;
            drop_leading_space = false;
            continue;
        }

        if rest.starts_with('\\')
            && let Some(escaped) = rest[1..].chars().next()
            && is_markdown_escapable(escaped)
        {
            let escaped_text = &rest[1..1 + escaped.len_utf8()];
            rendered.push_source(
                style,
                escaped_text,
                &rest[..1 + escaped.len_utf8()],
                context,
            );
            cursor += 1 + escaped.len_utf8();
            drop_leading_space = false;
            continue;
        }

        if rest.starts_with('`') {
            let delimiter_len = rest.bytes().take_while(|byte| *byte == b'`').count();
            if let Some((content_start, content_end, end)) =
                find_codespan(text, cursor, delimiter_len)
            {
                let mut content = &text[content_start..content_end];
                if content.starts_with(' ')
                    && content.ends_with(' ')
                    && content.chars().any(|character| character != ' ')
                {
                    content = &content[1..content.len() - 1];
                }
                if context.table_cell && content.contains("\\|") {
                    rendered.push_source(
                        style | INLINE_CODE,
                        &content.replace("\\|", "|"),
                        content,
                        context,
                    );
                } else {
                    rendered.push(style | INLINE_CODE, content, context);
                }
                cursor = end;
                drop_leading_space = false;
                continue;
            }
        }

        if !context.renderer.options.image_source
            && rest.starts_with("![")
            && let Some((end, start, stop, _)) = parse_markdown_link(text, cursor + 1)
        {
            rendered.push(
                style,
                if context.renderer.options.image_source {
                    &text[cursor..end]
                } else {
                    &text[start..stop]
                },
                context,
            );
            cursor = end;
            drop_leading_space = false;
            continue;
        }

        if rest.starts_with('[')
            && !is_markdown_image_start(text, cursor)
            && let Some((end, label_start, label_end, href)) = parse_markdown_link(text, cursor)
        {
            let label = &text[label_start..label_end];
            render_link(&mut rendered, label, &href, style, context);
            cursor = end;
            drop_leading_space = false;
            continue;
        }

        // A footnote keeps the mark that its text further down starts with.
        if rest.starts_with("[^")
            && let Some(end) = rest.find(']')
            && context
                .references
                .contains_key(&normalize_reference_label(&rest[1..end]))
        {
            rendered.push_source(
                style | INLINE_LINK_URL,
                &format!("[{}]", &rest[2..end]),
                &rest[..=end],
                context,
            );
            cursor += end + 1;
            drop_leading_space = false;
            continue;
        }

        if rest.starts_with('[')
            && !is_markdown_image_start(text, cursor)
            && let Some((end, label_start, label_end, reference)) =
                parse_markdown_reference_link(text, cursor)
            && let Some(reference) = context
                .references
                .get(&normalize_reference_label(&reference))
                .filter(|reference| !reference.destination.is_empty())
        {
            let label = &text[label_start..label_end];
            render_link(&mut rendered, label, &reference.destination, style, context);
            cursor = end;
            drop_leading_space = false;
            continue;
        }

        if style & INLINE_LINK == 0
            && let Some((end, label, href)) = parse_markdown_bare_autolink(text, cursor)
        {
            let mut rendered_label = Styled::default();
            rendered_label.push(style | INLINE_LINK, label, context);
            push_inline_link(
                &mut rendered,
                rendered_label,
                label,
                &href,
                None,
                style,
                context,
            );
            cursor = end;
            drop_leading_space = false;
            continue;
        }

        let mut matched = None;
        for (delimiter, added_style) in [
            ("~~", INLINE_STRIKETHROUGH),
            ("**", INLINE_BOLD),
            ("__", INLINE_BOLD),
            ("*", INLINE_ITALIC),
            ("_", INLINE_ITALIC),
        ] {
            if rest.starts_with(delimiter)
                && let Some(end) = find_markdown_closing_delimiter(text, cursor, delimiter)
            {
                let content = &text[cursor + delimiter.len()..end];
                if delimiter == "~~"
                    && (content.is_empty()
                        || content.starts_with(char::is_whitespace)
                        || content.ends_with(char::is_whitespace)
                        || content.ends_with('~'))
                {
                    continue;
                }
                matched = Some((delimiter, added_style, end));
                break;
            }
        }
        if let Some((delimiter, added_style, closing_start)) = matched {
            let content_start = cursor + delimiter.len();
            let content = &text[content_start..closing_start];
            let content = render_inline(content, style | added_style, context);
            rendered.extend(content);
            cursor = closing_start + delimiter.len();
            drop_leading_space = false;
            continue;
        }

        let plain_len = next_inline_special_offset(rest);
        if plain_len > 0 {
            let mut plain = &rest[..plain_len];
            if drop_leading_space && plain.starts_with(char::is_whitespace) {
                plain = plain.trim_start_matches(char::is_whitespace);
            }
            rendered.push(style, plain, context);
            cursor += plain_len;
            drop_leading_space = false;
            continue;
        }

        let grapheme = rest
            .graphemes(true)
            .next()
            .expect("cursor points to a non-empty Markdown suffix");
        rendered.push(style, grapheme, context);
        cursor += grapheme.len();
        drop_leading_space = false;
    }

    if drop_leading_space {
        rendered.trim_end();
    }
    rendered
}

fn next_inline_special_offset(text: &str) -> usize {
    // All inline openers are ASCII. Checking only possible prefix bytes also
    // ensures that every returned offset is a UTF-8 character boundary.
    let bytes = text.as_bytes();
    for (index, &byte) in bytes.iter().enumerate() {
        let special = match byte {
            b'\\' | b'`' | b'[' | b'*' | b'_' | b'~' | b'<' | b'$' | b'!' => true,
            b'h' => {
                bytes[index..].starts_with(b"http://") || bytes[index..].starts_with(b"https://")
            }
            b'w' => bytes[index..].starts_with(b"www."),
            _ => false,
        };
        if special {
            return index;
        }
    }
    text.len()
}

pub(super) fn markdown_heading(line: &str) -> Option<(usize, &str)> {
    let indentation = line.bytes().take_while(|byte| *byte == b' ').count();
    if indentation > 3 {
        return None;
    }
    let rest = line.get(indentation..)?;
    let level = rest.bytes().take_while(|byte| *byte == b'#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let suffix = rest.get(level..)?;
    if suffix
        .chars()
        .next()
        .is_some_and(|character| !character.is_whitespace())
    {
        return None;
    }
    Some((level, suffix.trim()))
}

pub(super) fn is_markdown_rule(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.len() < 3 {
        return false;
    }
    let Some(marker) = trimmed.chars().next() else {
        return false;
    };
    matches!(marker, '-' | '*' | '_') && trimmed.chars().all(|character| character == marker)
}

fn list_bullet(marker: &MarkdownListMarker<'_>, options: MarkdownOptions) -> String {
    if marker.ordered || options.source_bullets {
        format!("{} ", marker.marker)
    } else {
        format!("{} ", options.bullet)
    }
}

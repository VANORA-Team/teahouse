//! Styled row assembly and measured wrapping shared by the Markdown entry points.

use super::*;

/// How a run corresponds to the normalized input. Transformed text (an escaped
/// character or a formula, for example) names the whole source construct.
#[derive(Clone, Debug, Default)]
pub(super) struct Origin {
    pub range: Option<Range<usize>>,
    pub exact: bool,
}

impl Origin {
    fn fragment(&self, range: Range<usize>) -> Self {
        let source = if self.exact {
            self.range
                .as_ref()
                .map(|source| source.start + range.start..source.start + range.end)
        } else {
            self.range.clone()
        };
        Self {
            range: source,
            exact: self.exact,
        }
    }
}

/// Styled text with its metadata attached throughout wrapping. Protocol bytes
/// are added at the paint boundary only.
#[derive(Clone, Debug)]
pub(super) struct Run {
    pub content: String,
    pub style: Style,
    pub origin: Origin,
    pub link: Option<std::sync::Arc<str>>,
    pub copy: bool,
}

impl Run {
    fn fragment(&self, range: Range<usize>) -> Self {
        Self {
            content: self.content[range.clone()].to_owned(),
            origin: self.origin.fragment(range),
            style: self.style,
            link: self.link.clone(),
            copy: self.copy,
        }
    }
}

/// Accumulated logical rows. A parser chunk may terminate its last row or leave
/// it open for the next chunk to extend.
#[derive(Default)]
pub(super) struct Rows {
    pub lines: Vec<Row>,
    maps: Vec<SourceRow>,
    joins: Vec<Option<String>>,
    wrap: Vec<bool>,
    pub current: Range<usize>,
    pub literal: bool,
    pub wrap_current: bool,
    pub spacing: bool,
    pub terminated: bool,
}

impl Rows {
    pub fn new(spacing: bool) -> Self {
        Self {
            spacing,
            ..Self::default()
        }
    }

    pub fn push(&mut self, row: Row, has_newline: bool) {
        self.push_row(row, has_newline, None);
    }

    fn push_row(&mut self, row: Row, has_newline: bool, join: Option<String>) {
        if let Some(last) = self.lines.last_mut().filter(|_| !self.terminated) {
            last.extend(row);
            let map = self.maps.last_mut().expect("an open row has a map");
            map.source.end = map.source.end.max(self.current.end);
        } else {
            self.lines.push(row);
            self.maps.push(SourceRow {
                source: self.current.clone(),
                wrapped: join.is_some(),
                literal: self.literal,
            });
            self.joins.push(join);
            self.wrap.push(self.wrap_current);
        }
        self.terminated = has_newline;
    }

    pub fn push_rows(&mut self, rows: Vec<Row>, final_newline: bool) {
        let count = rows.len();
        for (index, row) in rows.into_iter().enumerate() {
            self.push(row, index + 1 < count || final_newline);
        }
    }

    pub fn push_wrapped_rows(&mut self, rows: Vec<WrappedRow>, final_newline: bool) {
        let count = rows.len();
        for (index, row) in rows.into_iter().enumerate() {
            self.push_row(row.spans, index + 1 < count || final_newline, row.join);
        }
    }

    pub fn newline(&mut self) {
        if self.terminated || self.lines.is_empty() {
            self.lines.push(Vec::new());
            self.maps.push(SourceRow {
                source: self.current.clone(),
                wrapped: false,
                literal: false,
            });
            self.joins.push(None);
            self.wrap.push(false);
        }
        self.terminated = true;
    }

    fn ends_with_blank_line(&self) -> bool {
        self.terminated && self.lines.len() >= 2 && self.lines.last().is_some_and(Vec::is_empty)
    }

    pub fn finish(
        self,
        text: &MarkdownText<'_>,
        options: MarkdownOptions,
        width: usize,
    ) -> Rendered {
        let mut result = Rendered::default();
        for (((runs, map), join), wrap) in self
            .lines
            .into_iter()
            .zip(self.maps)
            .zip(self.joins)
            .zip(self.wrap)
        {
            let rows = if wrap && options.wrap {
                wrap_styled(runs, width)
            } else {
                vec![WrappedRow {
                    carried: Style::default(),
                    spans: runs,
                    join: None,
                }]
            };
            for (index, row) in rows.into_iter().enumerate() {
                let join = if index == 0 { join.clone() } else { row.join };
                let mut map = map.clone();
                map.wrapped |= join.is_some();
                result.push_mapped(text, row.spans, map, join);
            }
        }
        result
    }
}

pub(super) fn push_inline_rows(rows: &mut Rows, spans: Row, has_newline: bool) {
    let mut parts: Vec<Row> = vec![Vec::new()];
    for span in spans {
        let mut start = 0;
        for (newline, _) in span.content.match_indices('\n') {
            if newline > start {
                parts
                    .last_mut()
                    .expect("a row is open")
                    .push(span.fragment(start..newline));
            }
            parts.push(Vec::new());
            start = newline + 1;
        }
        if start < span.content.len() {
            parts
                .last_mut()
                .expect("a row is open")
                .push(span.fragment(start..span.content.len()));
        }
    }
    rows.push_rows(parts, has_newline);
}

/// Separate a paragraph from a following block when requested by the host.
pub(super) fn block_spacing(rows: &mut Rows, last_was_paragraph: &mut bool) {
    if rows.spacing && *last_was_paragraph && !rows.lines.is_empty() && !rows.ends_with_blank_line()
    {
        let saved = std::mem::take(&mut rows.current);
        rows.newline();
        rows.current = saved;
    }
    *last_was_paragraph = false;
}

/// Styled runs and the attributes that survive a wrapped run. The latter
/// preserve the same prefix/padding appearance when a styled word wraps.
#[derive(Clone, Default)]
pub(super) struct Styled {
    pub spans: Row,
    pub carried: Style,
}

impl Styled {
    pub fn push(&mut self, flags: u16, text: &str, context: &MarkdownInlineContext<'_>) {
        self.push_source(flags, text, text, context);
    }

    pub fn push_source(
        &mut self,
        flags: u16,
        text: &str,
        source: &str,
        context: &MarkdownInlineContext<'_>,
    ) {
        let origin = Origin {
            range: context.source.offset_of(source),
            exact: text == source,
        };
        self.append(Run {
            content: text.to_owned(),
            style: inline_style(flags, context.renderer.style),
            origin,
            link: None,
            copy: true,
        });
    }

    pub fn plain(&mut self, text: &str) {
        self.run(Style::default(), text);
    }

    pub fn decoration(&mut self, style: Style, text: &str) {
        self.append(Run {
            content: text.to_owned(),
            style,
            origin: Origin::default(),
            link: None,
            copy: false,
        });
    }

    pub fn plain_source(&mut self, text: &str, source: &MarkdownText<'_>) {
        self.append(Run {
            content: text.to_owned(),
            style: Style::default(),
            origin: Origin {
                range: source.offset_of(text),
                exact: true,
            },
            link: None,
            copy: true,
        });
    }

    pub fn resume(&mut self, style: Style) {
        self.carried = style;
    }

    pub fn follow(previous: Style) -> Self {
        Self {
            spans: Vec::new(),
            carried: previous,
        }
    }

    pub fn extend(&mut self, other: Styled) {
        self.extend_spans(other.spans);
    }

    pub fn extend_spans(&mut self, spans: Row) {
        for span in spans {
            self.append(span);
        }
    }

    pub fn run(&mut self, style: Style, text: &str) {
        self.append(Run {
            content: text.to_owned(),
            style,
            origin: Origin::default(),
            link: None,
            copy: true,
        });
    }

    fn append(&mut self, mut span: Run) {
        if span.content.is_empty() {
            return;
        }
        let style = span.style;
        let mut effective = self.carried;
        if let Some(fg) = style.fg.filter(|color| *color != Color::Reset) {
            effective.fg = Some(fg);
        }
        if let Some(bg) = style.bg.filter(|color| *color != Color::Reset) {
            effective.bg = Some(bg);
        }
        effective = effective
            .add_modifier(style.add_modifier)
            .remove_modifier(style.sub_modifier);
        span.style = effective;
        self.spans.push(span);
        if emits_sequence(style) {
            self.carried = Style::default();
        }
    }

    pub fn add_modifier(&mut self, modifier: Modifier) {
        self.carried = self.carried.add_modifier(modifier);
    }
    pub fn remove_modifier(&mut self, modifier: Modifier) {
        self.carried = self.carried.remove_modifier(modifier);
    }

    pub fn trim_end(&mut self) {
        while let Some(last) = self.spans.last_mut() {
            let length = last.content.trim_end_matches(char::is_whitespace).len();
            if length == 0 {
                self.spans.pop();
                continue;
            }
            if length < last.content.len() {
                *last = last.fragment(0..length);
            }
            break;
        }
    }
}

pub(super) fn emits_sequence(style: Style) -> bool {
    style.fg.is_some_and(|color| color != Color::Reset)
        || style.bg.is_some_and(|color| color != Color::Reset)
        || !style.add_modifier.is_empty()
}

pub(super) const INLINE_BOLD: u16 = 1 << 0;
pub(super) const INLINE_ITALIC: u16 = 1 << 1;
pub(super) const INLINE_STRIKETHROUGH: u16 = 1 << 2;
pub(super) const INLINE_CODE: u16 = 1 << 3;
pub(super) const INLINE_LINK: u16 = 1 << 4;
pub(super) const INLINE_HEADING: u16 = 1 << 5;
pub(super) const INLINE_QUOTE: u16 = 1 << 6;
pub(super) const INLINE_LINK_URL: u16 = 1 << 7;
pub(super) const INLINE_TEXT: u16 = 1 << 8;
pub(super) const INLINE_UNDERLINE: u16 = 1 << 9;

fn inline_style(flags: u16, palette: &MarkdownStyle) -> Style {
    let mut cell = if flags & INLINE_CODE != 0 {
        palette.code
    } else if flags & INLINE_LINK_URL != 0 {
        palette.link_url
    } else if flags & INLINE_LINK != 0 {
        palette.text.patch(palette.link)
    } else if flags & INLINE_HEADING != 0 {
        palette.heading
    } else if flags & INLINE_QUOTE != 0 {
        palette.quote
    } else if flags & INLINE_TEXT != 0 {
        palette.text
    } else {
        Style::default()
    };
    if flags & INLINE_BOLD != 0 {
        cell = cell.patch(palette.strong).add_modifier(Modifier::BOLD);
    }
    if flags & INLINE_ITALIC != 0 {
        cell = cell.patch(palette.emphasis).add_modifier(Modifier::ITALIC);
    }
    if flags & INLINE_UNDERLINE != 0 {
        cell = cell.add_modifier(Modifier::UNDERLINED);
    }
    if flags & INLINE_STRIKETHROUGH != 0 {
        cell = cell
            .patch(palette.strike)
            .add_modifier(Modifier::CROSSED_OUT);
    }
    cell
}

/// A glyph borrows one complete grapheme from a run. Its byte range lets a
/// wrapped row retain the run's source mapping without copying the full run.
#[derive(Clone)]
pub(super) struct Glyph<'a> {
    pub text: &'a str,
    run: &'a Run,
    range: Range<usize>,
    width: usize,
    closes: bool,
}

impl Glyph<'_> {
    pub fn width(&self) -> usize {
        self.width
    }
    fn whitespace(&self) -> bool {
        self.text.chars().all(char::is_whitespace)
    }
    fn emits(&self) -> bool {
        emits_sequence(self.run.style) || self.run.link.is_some()
    }
    fn cross(&self, carried: &mut Style) {
        if emits_sequence(self.run.style) {
            *carried = self.run.style;
        }
        if self.closes {
            *carried = Style::default();
        }
    }
}

pub(super) fn glyphs(spans: &[Run]) -> Vec<Glyph<'_>> {
    spans
        .iter()
        .flat_map(|run| {
            run.content
                .grapheme_indices(true)
                .map(move |(start, text)| {
                    let end = start + text.len();
                    Glyph {
                        text,
                        run,
                        range: start..end,
                        width: grapheme_width(text),
                        closes: emits_sequence(run.style) && end == run.content.len(),
                    }
                })
        })
        .collect()
}

pub(super) fn row_width(glyphs: &[Glyph<'_>]) -> usize {
    glyphs.iter().map(Glyph::width).sum()
}

pub(super) fn row_spans(glyphs: Vec<Glyph<'_>>) -> Row {
    let mut rows = Vec::new();
    for group in glyphs.chunk_by(|a, b| std::ptr::eq(a.run, b.run) && a.range.end == b.range.start)
    {
        let first = &group[0];
        let end = group.last().expect("a nonempty run").range.end;
        rows.push(first.run.fragment(first.range.start..end));
    }
    rows
}

fn trim_row(mut row: Vec<Glyph<'_>>) -> (Vec<Glyph<'_>>, String) {
    let end = row
        .iter()
        .rposition(|g| !g.whitespace())
        .map_or(0, |i| i + 1);
    let removed = row[end..]
        .iter()
        .filter(|g| g.run.copy)
        .map(|g| g.text)
        .collect();
    row.truncate(end);
    (row, removed)
}

fn carry_style(style: Style) -> Style {
    if style == Style::default() {
        Style::new().fg(Color::Reset).bg(Color::Reset)
    } else {
        style
    }
}

/// One visual row and the source whitespace removed immediately before it.
pub(super) struct WrappedRow {
    pub carried: Style,
    pub spans: Row,
    pub join: Option<String>,
}

fn wrap_line(glyphs: Vec<Glyph<'_>>, width: usize) -> Vec<WrappedRow> {
    if row_width(&glyphs) <= width {
        return vec![WrappedRow {
            carried: Style::default(),
            spans: row_spans(glyphs),
            join: None,
        }];
    }
    let mut rows = Vec::new();
    let mut carried = Style::default();
    let mut start = Style::default();
    let mut current = Vec::new();
    let mut current_width = 0;
    let mut join = None;
    let mut styled_empty = false;
    let flush = |rows: &mut Vec<WrappedRow>,
                 current: &mut Vec<Glyph<'_>>,
                 start,
                 join: &mut Option<String>| {
        let (row, removed) = trim_row(std::mem::take(current));
        rows.push(WrappedRow {
            carried: start,
            spans: row_spans(row),
            join: join.take(),
        });
        *join = Some(removed);
    };
    // All CJK graphemes can break independently. The rest move in word/space
    // runs, and an oversized word breaks only at a full grapheme boundary.
    for token in glyphs.chunk_by(|a, b| {
        !is_cjk_break_grapheme(a.text)
            && !is_cjk_break_grapheme(b.text)
            && a.whitespace() == b.whitespace()
    }) {
        let whitespace = token[0].whitespace() && !is_cjk_break_grapheme(token[0].text);
        let columns = row_width(token);
        if columns > width && !whitespace {
            if !current.is_empty() || styled_empty {
                flush(&mut rows, &mut current, start, &mut join);
            }
            styled_empty = false;
            start = carry_style(carried);
            current_width = 0;
            for glyph in token {
                if current_width + glyph.width() > width && !current.is_empty() {
                    flush(&mut rows, &mut current, start, &mut join);
                    start = carry_style(carried);
                    current_width = 0;
                }
                current.push(glyph.clone());
                current_width += glyph.width();
                glyph.cross(&mut carried);
            }
            continue;
        }
        if current_width > 0 && current_width + columns > width {
            flush(&mut rows, &mut current, start, &mut join);
            if whitespace {
                if let Some(join) = &mut join {
                    join.extend(token.iter().filter(|g| g.run.copy).map(|g| g.text));
                }
                styled_empty = token.iter().any(Glyph::emits);
                for glyph in token {
                    glyph.cross(&mut carried);
                }
                start = carry_style(carried);
                current_width = 0;
                continue;
            }
            start = carry_style(carried);
            current_width = 0;
        }
        current.extend_from_slice(token);
        current_width += columns;
        for glyph in token {
            glyph.cross(&mut carried);
        }
    }
    if !current.is_empty() || rows.is_empty() || styled_empty {
        flush(&mut rows, &mut current, start, &mut join);
    }
    rows
}

pub(super) fn wrap_styled(spans: Row, width: usize) -> Vec<WrappedRow> {
    let width = width.max(1);
    if spans
        .iter()
        .map(|span| display_width(&span.content))
        .sum::<usize>()
        <= width
        && spans.iter().all(|span| !span.content.contains('\n'))
    {
        return vec![WrappedRow {
            carried: Style::default(),
            spans,
            join: None,
        }];
    }
    let glyphs = glyphs(&spans);
    let mut rows = Vec::new();
    for line in glyphs.split(|g| g.text == "\n") {
        rows.extend(wrap_line(line.to_vec(), width));
    }
    rows
}

pub(super) fn wrap_optional(spans: Row, width: usize, wrap: bool) -> Vec<WrappedRow> {
    if wrap {
        wrap_styled(spans, width)
    } else {
        vec![WrappedRow {
            carried: Style::default(),
            spans,
            join: None,
        }]
    }
}

/// Convert a host's styled rows to the same run representation. When a fence
/// row contains the original code as a suffix, map its code graphemes precisely
/// and mark the host's framing prefix as decoration.
pub(super) fn fence_row(
    line: Line<'static>,
    source: Option<(&str, &MarkdownText<'_>)>,
    decoration: bool,
) -> Row {
    let total = line.spans.iter().map(|s| s.content.len()).sum::<usize>();
    let code = source.filter(|(code, _)| line.to_string().ends_with(code));
    let prefix = code.map_or(0, |(code, _)| total.saturating_sub(code.len()));
    let mut offset = 0;
    let mut row = Vec::new();
    for span in line.spans {
        let style = line.style.patch(span.style);
        let end = offset + span.content.len();
        let split = prefix.saturating_sub(offset).min(span.content.len());
        if split > 0 {
            row.push(Run {
                content: span.content[..split].to_owned(),
                style,
                origin: Origin::default(),
                link: None,
                copy: false,
            });
        }
        if split < span.content.len() {
            let origin = code
                .and_then(|(code, text)| text.offset_of(code))
                .map(|source| {
                    source.start + offset.saturating_sub(prefix)
                        ..source.start + end.saturating_sub(prefix)
                });
            row.push(Run {
                content: span.content[split..].to_owned(),
                style,
                origin: Origin {
                    exact: origin.is_some(),
                    range: origin,
                },
                link: None,
                copy: !decoration,
            });
        }
        offset = end;
    }
    row
}

impl Rendered {
    fn push_mapped(
        &mut self,
        text: &MarkdownText<'_>,
        runs: Row,
        source: SourceRow,
        join: Option<String>,
    ) {
        let row = self.lines.len();
        let mut line: Vec<Span<'static>> = Vec::new();
        let capacity = runs.iter().map(|run| run.content.len()).sum::<usize>();
        let mut mapping = RowMapping {
            columns: Vec::with_capacity(capacity),
            join,
        };
        let mut column = 0;
        let mut byte = 0;
        for run in runs {
            let start_column = column;
            // Text in ordinary terminal prose is usually printable ASCII. It
            // needs no grapheme segmentation or per-cell normalization lookup.
            if text.edits.is_empty() && run.content.bytes().all(|byte| (0x20..0x7f).contains(&byte))
            {
                let origin = run.origin.range.as_ref().unwrap_or(&source.source);
                for start in 0..run.content.len() {
                    let original = if run.origin.exact && run.origin.range.is_some() {
                        origin.start + start..origin.start + start + 1
                    } else {
                        origin.clone()
                    };
                    mapping.columns.push(SourceSpan {
                        columns: column..column + 1,
                        source: original,
                        bytes: byte + start..byte + start + 1,
                        copy: run.copy,
                    });
                    column += 1;
                }
            } else {
                for (start, grapheme) in run.content.grapheme_indices(true) {
                    let width = grapheme_width(grapheme);
                    let origin = run.origin.fragment(start..start + grapheme.len());
                    let original = origin
                        .range
                        .map(|range| text.original_range(range))
                        .unwrap_or_else(|| source.source.clone());
                    if width > 0 {
                        mapping.columns.push(SourceSpan {
                            columns: column..column + width,
                            source: original,
                            bytes: byte + start..byte + start + grapheme.len(),
                            copy: run.copy,
                        });
                    }
                    column += width;
                }
            }
            let start = start_column;
            if let Some(url) = run.link.as_deref().filter(|_| column > start) {
                if let Some(last) = self
                    .links
                    .last_mut()
                    .filter(|l| l.row == row && l.columns.end == start && l.url == url)
                {
                    last.columns.end = column;
                } else {
                    self.links.push(Link {
                        row,
                        columns: start..column,
                        url: url.to_owned(),
                    });
                }
            }
            byte += run.content.len();
            // Combining adjacent styles does not affect the source/interaction map.
            if let Some(last) = line.last_mut().filter(|span| span.style == run.style) {
                last.content.to_mut().push_str(&run.content);
            } else {
                line.push(Span::styled(run.content, run.style));
            }
        }
        self.lines.push(Line::from(line));
        self.rows.push(source);
        self.mappings.push(mapping);
    }
}

pub(super) fn attach_hyperlinks(rows: &mut [Line<'static>], links: &[Link]) {
    for links in links.chunk_by(|left, right| left.row == right.row) {
        let Some(row) = rows.get_mut(links[0].row) else {
            continue;
        };
        let links: Vec<&Link> = links
            .iter()
            .filter(|link| terminal_hyperlink_target(&link.url).is_some())
            .collect();
        if links.is_empty() {
            continue;
        }
        let mut spans = Vec::new();
        let mut column = 0;
        let mut link_index = 0;
        for span in row.spans.drain(..) {
            let mut active: Option<&str> = None;
            let mut text = String::new();
            let flush =
                |spans: &mut Vec<Span<'static>>, text: &mut String, active: Option<&str>| {
                    if text.is_empty() {
                        return;
                    }
                    let text = std::mem::take(text);
                    let text = match active {
                        Some(url) => format!("\x1b]8;;{url}\x1b\\{text}\x1b]8;;\x1b\\"),
                        None => text,
                    };
                    spans.push(Span::styled(text, span.style));
                };
            for g in span.content.graphemes(true) {
                while links
                    .get(link_index)
                    .is_some_and(|link| link.columns.end <= column)
                {
                    link_index += 1;
                }
                let end = column + grapheme_width(g);
                let next = links
                    .get(link_index)
                    .filter(|l| l.columns.start <= column && l.columns.end >= end)
                    .map(|l| l.url.as_str());
                if next != active {
                    flush(&mut spans, &mut text, active);
                    active = next;
                }
                text.push_str(g);
                column = end;
            }
            flush(&mut spans, &mut text, active);
        }
        row.spans = spans;
    }
}

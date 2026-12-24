//! Link, escape, and OSC 8 handling for markdown.

use super::code::{is_closing_fence, parse_markdown_fence};
use super::*;

pub(super) fn parse_reference_definition(line: &str) -> Option<(String, String)> {
    let indentation = line.bytes().take_while(|byte| *byte == b' ').count();
    if indentation > 3 {
        return None;
    }
    let rest = line.get(indentation..)?;
    let rest = rest.strip_prefix('[')?;
    let closing = rest.find(']')?;
    let label = &rest[..closing];
    if label.is_empty() {
        return None;
    }
    let after_label = rest[closing + 1..].strip_prefix(':')?;
    let destination = after_label.trim_start();
    if destination.is_empty() {
        return None;
    }
    let (destination, title) = if let Some(rest) = destination.strip_prefix('<') {
        rest.split_once('>')?
    } else {
        destination
            .split_once(char::is_whitespace)
            .unwrap_or((destination, ""))
    };
    // A definition takes no row of its own, so prose that only looks like one, such as
    // `[Note]: see the log`, would disappear.
    if destination.is_empty() || !is_link_title(title.trim()) {
        return None;
    }
    Some((
        normalize_reference_label(label),
        unescape_markdown(destination),
    ))
}

/// Whether `text` is the optional title after a definition's destination.
fn is_link_title(text: &str) -> bool {
    text.is_empty()
        || [('"', '"'), ('\'', '\''), ('(', ')')]
            .into_iter()
            .any(|(open, close)| text.len() >= 2 && text.starts_with(open) && text.ends_with(close))
}

/// The label and the text of a footnote, `[^label]: text`.
pub(super) fn parse_footnote_definition(line: &str) -> Option<(&str, &str)> {
    let rest = line.trim_start_matches(' ');
    if line.len() - rest.len() > 3 {
        return None;
    }
    let (label, text) = rest.strip_prefix("[^")?.split_once("]:")?;
    let is_label = !label.is_empty()
        && !label.contains(|character: char| {
            character.is_whitespace() || matches!(character, '[' | ']')
        });
    is_label.then(|| (label, text.trim_start()))
}

/// What `line` defines for the rest of the document: a link's destination, or a footnote, whose
/// label keeps its `^` and which leads nowhere.
pub(super) fn parse_definition(line: &str) -> Option<(String, String)> {
    match parse_footnote_definition(line) {
        Some((label, _)) => Some((
            normalize_reference_label(&format!("^{label}")),
            String::new(),
        )),
        None => parse_reference_definition(line),
    }
}

pub(super) fn normalize_reference_label(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub(super) fn collect_markdown_references(
    lines: &[&str],
    layout: &mut MarkdownLayout,
) -> Vec<bool> {
    let mut definitions = vec![false; lines.len()];
    // The lines may continue a fence an earlier render opened; the renderer reads them as code, so
    // the scan does too, and a re-parse that starts inside a fence finds the definitions a parse
    // of the whole segment found.
    let mut fence: Option<(char, usize)> = layout
        .fence
        .as_ref()
        .map(|fence| (fence.character, fence.minimum_length));
    for (index, line) in lines.iter().enumerate() {
        if let Some((character, minimum_length)) = fence {
            if is_closing_fence(line, character, minimum_length) {
                fence = None;
            }
            continue;
        }
        if let Some((character, minimum_length, _)) = parse_markdown_fence(line) {
            fence = Some((character, minimum_length));
            continue;
        }
        if let Some((label, destination)) = parse_definition(line) {
            std::sync::Arc::make_mut(&mut layout.references)
                .entry(label)
                .or_insert(MarkdownReference { destination });
            definitions[index] = true;
        }
    }
    definitions
}

fn resolved_link_target<'a>(
    href: &'a str,
    context: &MarkdownInlineContext<'_>,
) -> Option<Cow<'a, str>> {
    if let Some(target) = terminal_hyperlink_target(href) {
        return Some(Cow::Borrowed(target));
    }
    let resolved = context.renderer.extensions.resolve_link(href)?;
    terminal_hyperlink_target(&resolved)?;
    Some(Cow::Owned(resolved))
}

/// Render the link `label` to `href`, with its destination if the reader needs it.
pub(super) fn render_link(
    output: &mut Styled,
    label: &str,
    href: &str,
    style: u16,
    context: &MarkdownInlineContext<'_>,
) {
    let options = context.renderer.options;
    let resolved = resolved_link_target(href, context);
    if !options.static_page || resolved.is_some() {
        let rendered_label = render::render_inline(label, style | INLINE_LINK, context);
        push_inline_link(
            output,
            rendered_label,
            label,
            href,
            resolved.as_deref(),
            style,
            context,
        );
        return;
    }
    // Nothing opens this destination, so the label must not look like a link. It names the place
    // instead: a section by its title, and a file by its path.
    let destination = match href.strip_prefix('#') {
        Some(section) if section_slug(label) == section.to_lowercase() => None,
        Some(section) => Some(format!("§ {}", section.replace('-', " "))),
        None if label == href => {
            output.extend(render::render_inline(
                label,
                style | INLINE_LINK_URL,
                context,
            ));
            return;
        }
        None => options.show_link_destination.then(|| href.to_owned()),
    };
    output.extend(render::render_inline(label, style, context));
    if let Some(destination) = destination {
        output.push(style, " (", context);
        output.push(style | INLINE_LINK_URL, &destination, context);
        output.push(style, ")", context);
    }
}

/// The fragment that addresses the heading `title`, as GitHub and most other hosts write it.
fn section_slug(title: &str) -> String {
    title
        .trim()
        .chars()
        .flat_map(char::to_lowercase)
        .filter_map(|character| match character {
            ' ' => Some('-'),
            '-' | '_' => Some(character),
            character => character.is_alphanumeric().then_some(character),
        })
        .collect()
}

/// The parts of an HTML link at the start of `text`: its length, its destination, which an
/// anchor lacks, and its label.
pub(super) fn parse_html_link(text: &str) -> Option<(usize, Option<&str>, &str)> {
    let after_name = text.strip_prefix("<a")?;
    if !after_name.starts_with(char::is_whitespace) {
        return None;
    }
    let (attributes, rest) = after_name.split_once('>')?;
    let label_end = rest.find("</a>")?;
    let destination = attributes.split_once("href=").and_then(|(_, value)| {
        let quote = value.chars().next()?;
        if matches!(quote, '"' | '\'') {
            value[1..].split(quote).next()
        } else {
            value.split(char::is_whitespace).next()
        }
    });
    let length = text.len() - rest.len() + label_end + "</a>".len();
    Some((
        length,
        destination.filter(|href| !href.is_empty()),
        &rest[..label_end],
    ))
}

pub(super) fn push_inline_link(
    output: &mut Styled,
    rendered_label: Styled,
    label: &str,
    href: &str,
    target: Option<&str>,
    style: u16,
    context: &MarkdownInlineContext<'_>,
) {
    let mut rendered_label = rendered_label;
    let resolved = target.or_else(|| terminal_hyperlink_target(href));
    if let Some(target) = resolved {
        let link: std::sync::Arc<str> = target.into();
        for span in &mut rendered_label.spans {
            span.link = Some(link.clone());
        }
    }
    output.extend(rendered_label);
    let comparable_href = href.strip_prefix("mailto:").unwrap_or(href);
    if context.renderer.options.show_link_destination
        && (!context.renderer.options.hyperlinks || resolved.is_none())
        && label != href
        && label != comparable_href
    {
        output.push(style, " (", context);
        let mut destination = Styled::default();
        destination.push(style | INLINE_LINK_URL, href, context);
        if let Some(target) = resolved {
            let link: std::sync::Arc<str> = target.into();
            for span in &mut destination.spans {
                span.link = Some(link.clone());
            }
        }
        output.extend(destination);
        output.push(style, ")", context);
    }
}

pub(super) fn parse_markdown_autolink(text: &str, start: usize) -> Option<(usize, &str, String)> {
    let rest = &text[start..];
    let rest = rest.strip_prefix('<')?;
    let end = rest.find('>')?;
    let inner = &rest[..end];
    if inner.is_empty() || inner.chars().any(char::is_whitespace) {
        return None;
    }
    if terminal_hyperlink_target(inner).is_some() {
        return Some((start + 1 + end + 1, inner, inner.to_owned()));
    }
    if is_email_address(inner) {
        return Some((start + 1 + end + 1, inner, format!("mailto:{inner}")));
    }
    None
}

fn is_email_address(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !local.chars().any(char::is_whitespace)
        && domain.contains('.')
        && domain
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '-'))
}

pub(super) fn parse_markdown_bare_autolink(
    text: &str,
    start: usize,
) -> Option<(usize, &str, String)> {
    if start > 0 {
        let previous = text[..start].chars().next_back()?;
        if !previous.is_whitespace()
            && !matches!(previous, '(' | '[' | '{' | '<' | '"' | '\'' | ',')
        {
            return None;
        }
    }
    let rest = &text[start..];
    let (prefix_len, href_prefix) = if rest.starts_with("https://") {
        (8, "")
    } else if rest.starts_with("http://") {
        (7, "")
    } else if rest.starts_with("www.") {
        (4, "http://")
    } else {
        return None;
    };
    let mut end = prefix_len;
    for (offset, character) in rest[prefix_len..].char_indices() {
        if character.is_whitespace()
            || matches!(character, '<' | '>' | '"' | '`')
            || is_cjk_break_grapheme(&character.to_string())
        {
            break;
        }
        end = prefix_len + offset + character.len_utf8();
    }
    let raw = &rest[..end];
    let trimmed = trim_autolink_suffix(raw);
    if trimmed.len() <= prefix_len {
        return None;
    }
    let end = start + trimmed.len();
    let label = &text[start..end];
    let href = format!("{href_prefix}{label}");
    Some((end, label, href))
}

fn trim_autolink_suffix(raw: &str) -> &str {
    let mut open_paren = 0usize;
    let mut close_paren = 0usize;
    let mut open_bracket = 0usize;
    let mut close_bracket = 0usize;
    let mut open_brace = 0usize;
    let mut close_brace = 0usize;
    for byte in raw.bytes() {
        match byte {
            b'(' => open_paren += 1,
            b')' => close_paren += 1,
            b'[' => open_bracket += 1,
            b']' => close_bracket += 1,
            b'{' => open_brace += 1,
            b'}' => close_brace += 1,
            _ => {}
        }
    }
    let mut end = raw.len();
    while let Some(character) = raw[..end].chars().next_back() {
        let trim = match character {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' if close_paren > open_paren => {
                close_paren -= 1;
                true
            }
            ']' if close_bracket > open_bracket => {
                close_bracket -= 1;
                true
            }
            '}' if close_brace > open_brace => {
                close_brace -= 1;
                true
            }
            _ => false,
        };
        if !trim {
            break;
        }
        end -= character.len_utf8();
    }
    &raw[..end]
}

pub(super) fn parse_markdown_reference_link(
    text: &str,
    start: usize,
) -> Option<(usize, usize, usize, String)> {
    let label_start = start + 1;
    let label_end = find_markdown_closing_bracket(text, label_start)?;
    let after = &text[label_end + 1..];
    if after.starts_with('(') {
        return None;
    }
    if after.starts_with('[') {
        let reference_end = find_markdown_closing_bracket(text, label_end + 2)?;
        let reference = &text[label_end + 2..reference_end];
        let reference = if reference.is_empty() {
            text[label_start..label_end].to_owned()
        } else {
            reference.to_owned()
        };
        return Some((reference_end + 1, label_start, label_end, reference));
    }
    Some((
        label_end + 1,
        label_start,
        label_end,
        text[label_start..label_end].to_owned(),
    ))
}

fn find_markdown_closing_bracket(text: &str, start: usize) -> Option<usize> {
    let mut cursor = start;
    let mut depth = 0;
    while cursor < text.len() {
        let rest = &text[cursor..];
        if let Some(stripped) = rest.strip_prefix('\\') {
            cursor += 1 + stripped.chars().next().map_or(0, char::len_utf8);
            continue;
        }
        let character = rest
            .chars()
            .next()
            .expect("cursor points to a non-empty Markdown suffix");
        match character {
            '[' => depth += 1,
            ']' => {
                if depth == 0 {
                    return Some(cursor);
                }
                depth -= 1;
            }
            _ => {}
        }
        cursor += character.len_utf8();
    }
    None
}

pub(super) fn is_markdown_escapable(character: char) -> bool {
    character.is_ascii_punctuation()
}

pub(super) fn find_codespan(
    text: &str,
    start: usize,
    delimiter_len: usize,
) -> Option<(usize, usize, usize)> {
    let content_start = start + delimiter_len;
    let mut cursor = content_start;
    while cursor < text.len() {
        let relative = text[cursor..].find('`')?;
        let candidate = cursor + relative;
        let run_len = text[candidate..]
            .bytes()
            .take_while(|byte| *byte == b'`')
            .count();
        if run_len == delimiter_len {
            return Some((content_start, candidate, candidate + delimiter_len));
        }
        cursor = candidate + run_len;
    }
    None
}

pub fn find_markdown_closing_delimiter(text: &str, start: usize, delimiter: &str) -> Option<usize> {
    if is_escaped_markdown_position(text, start) {
        return None;
    }
    let delimiter_char = delimiter.chars().next()?;
    let opener_end = start + delimiter.len();
    let opening_next = text[opener_end..].chars().next()?;
    if opening_next.is_whitespace()
        || (delimiter_char == '_'
            && text[..start]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric))
    {
        return None;
    }

    let mut cursor = opener_end;
    while cursor < text.len() {
        let character = text[cursor..].chars().next()?;
        if character == '\\' {
            cursor += character.len_utf8();
            if let Some(escaped) = text[cursor..].chars().next() {
                cursor += escaped.len_utf8();
            }
            continue;
        }

        if character == '`' {
            let code_delimiter_len = text[cursor..]
                .bytes()
                .take_while(|byte| *byte == b'`')
                .count();
            if let Some((_, _, end)) = find_codespan(text, cursor, code_delimiter_len) {
                cursor = end;
            } else {
                cursor += code_delimiter_len;
            }
            continue;
        }

        if character == '['
            && !is_markdown_image_start(text, cursor)
            && let Some((end, _, _, _)) = parse_markdown_link(text, cursor)
        {
            cursor = end;
            continue;
        }

        if character == delimiter_char {
            let run_len = text[cursor..]
                .chars()
                .take_while(|character| *character == delimiter_char)
                .map(char::len_utf8)
                .sum::<usize>();
            if run_len >= delimiter.len() {
                if delimiter.len() == 1 && run_len > 1 {
                    cursor += run_len;
                    continue;
                }
                let close_start = if run_len > delimiter.len() {
                    cursor + run_len - delimiter.len()
                } else {
                    cursor
                };
                let preceding = text[..close_start].chars().next_back();
                let following = text[close_start + delimiter.len()..].chars().next();
                let invalid_underscore_boundary =
                    delimiter_char == '_' && following.is_some_and(char::is_alphanumeric);
                if close_start > opener_end
                    && preceding.is_some_and(|character| !character.is_whitespace())
                    && !invalid_underscore_boundary
                {
                    return Some(close_start);
                }
                cursor += run_len;
                continue;
            }
        }

        cursor += character.len_utf8();
    }
    None
}

pub fn is_escaped_markdown_position(text: &str, position: usize) -> bool {
    text[..position]
        .chars()
        .rev()
        .take_while(|character| *character == '\\')
        .count()
        % 2
        == 1
}

pub(super) fn is_markdown_image_start(text: &str, bracket_start: usize) -> bool {
    bracket_start > 0
        && text[..bracket_start].ends_with('!')
        && !is_escaped_markdown_position(text, bracket_start - 1)
}

pub(super) fn parse_markdown_link(
    text: &str,
    start: usize,
) -> Option<(usize, usize, usize, String)> {
    let mut cursor = start + 1;
    let mut bracket_depth = 1usize;
    let mut label_end = None;
    while cursor < text.len() {
        let character = text[cursor..].chars().next()?;
        if character == '\\' {
            cursor += character.len_utf8();
            if let Some(escaped) = text[cursor..].chars().next() {
                cursor += escaped.len_utf8();
            }
            continue;
        }
        match character {
            '[' => bracket_depth += 1,
            ']' => {
                bracket_depth -= 1;
                if bracket_depth == 0 {
                    label_end = Some(cursor);
                    break;
                }
            }
            '\n' => return None,
            _ => {}
        }
        cursor += character.len_utf8();
    }
    let label_end = label_end?;
    if text[label_end..].chars().next()? != ']' || !text[label_end + 1..].starts_with('(') {
        return None;
    }

    let destination_start = label_end + 2;
    cursor = destination_start;
    let mut paren_depth = 1usize;
    let mut destination_end = None;
    while cursor < text.len() {
        let character = text[cursor..].chars().next()?;
        if character == '\\' {
            cursor += character.len_utf8();
            if let Some(escaped) = text[cursor..].chars().next() {
                cursor += escaped.len_utf8();
            }
            continue;
        }
        match character {
            '(' => paren_depth += 1,
            ')' => {
                paren_depth -= 1;
                if paren_depth == 0 {
                    destination_end = Some(cursor);
                    break;
                }
            }
            '\n' => return None,
            _ => {}
        }
        cursor += character.len_utf8();
    }
    let destination_end = destination_end?;
    let raw_destination = text[destination_start..destination_end].trim();
    let destination = if let Some(angled) = raw_destination.strip_prefix('<') {
        let close = angled.find('>')?;
        &angled[..close]
    } else {
        let mut url_end = raw_destination.len();
        let mut nested_parens = 0usize;
        for (index, character) in raw_destination.char_indices() {
            match character {
                '(' => nested_parens += 1,
                ')' if nested_parens > 0 => nested_parens -= 1,
                character if character.is_whitespace() && nested_parens == 0 => {
                    url_end = index;
                    break;
                }
                _ => {}
            }
        }
        &raw_destination[..url_end]
    };
    let href = unescape_markdown(destination.trim());
    if href.is_empty() {
        return None;
    }

    Some((destination_end + 1, start + 1, label_end, href))
}

fn unescape_markdown(text: &str) -> String {
    let mut unescaped = String::with_capacity(text.len());
    let mut cursor = 0;
    while cursor < text.len() {
        let character = text[cursor..]
            .chars()
            .next()
            .expect("cursor points to a non-empty Markdown suffix");
        if character == '\\'
            && let Some(escaped) = text[cursor + 1..].chars().next()
            && is_markdown_escapable(escaped)
        {
            unescaped.push(escaped);
            cursor += 1 + escaped.len_utf8();
        } else {
            unescaped.push(character);
            cursor += character.len_utf8();
        }
    }
    unescaped
}

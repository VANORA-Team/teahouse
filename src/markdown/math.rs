//! Recognition of inline and block math, independent of formula rendering.

fn latex_contains_table_start(source: &str) -> bool {
    let lines = source.split('\n').collect::<Vec<_>>();
    for index in 0..lines.len().saturating_sub(1) {
        let delimiter_row = lines[index + 1];
        if (delimiter_row.contains('|') || lines[index].contains('|'))
            && is_latex_table_delimiter_row(delimiter_row)
        {
            return true;
        }
    }
    false
}

fn is_latex_table_delimiter_row(line: &str) -> bool {
    let indentation = line.bytes().take_while(|byte| *byte == b' ').count();
    if indentation > 3 {
        return false;
    }
    let bytes = line.as_bytes();
    let mut index = indentation;
    if bytes.get(index) == Some(&b'|') {
        index += 1;
    }
    loop {
        while matches!(bytes.get(index), Some(&b' ' | &b'\t')) {
            index += 1;
        }
        if bytes.get(index) == Some(&b':') {
            index += 1;
        }
        let dashes = index;
        while bytes.get(index) == Some(&b'-') {
            index += 1;
        }
        if index == dashes {
            return false;
        }
        if bytes.get(index) == Some(&b':') {
            index += 1;
        }
        while matches!(bytes.get(index), Some(&b' ' | &b'\t')) {
            index += 1;
        }
        match bytes.get(index) {
            None => return true,
            Some(b'|') => {
                index += 1;
                if bytes[index..]
                    .iter()
                    .all(|byte| *byte == b' ' || *byte == b'\t')
                {
                    return true;
                }
            }
            Some(_) => return false,
        }
    }
}

/// The TeX commands pi treats as math when a dollar sign is still open at the end of a segment.
fn latex_looks_like_pending_math(value: &str) -> bool {
    let mut characters = value.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\\'
            && characters
                .peek()
                .is_some_and(|next| next.is_ascii_alphabetic())
        {
            return true;
        }
        if matches!(
            character,
            '_' | '^'
                | '='
                | '+'
                | '*'
                | '/'
                | '<'
                | '>'
                | '('
                | ')'
                | '['
                | ']'
                | '|'
                | '±'
                | '≤'
                | '≥'
                | '≠'
                | '≈'
                | '∈'
                | '→'
                | '⇒'
                | '∞'
                | '∫'
                | '∑'
                | '√'
                | '-'
        ) {
            return true;
        }
    }
    false
}

/// pi keeps `$NAME$word` as text so shell variables and identifiers are not read as math.
fn latex_is_upper_identifier(value: &str) -> bool {
    let characters = value.chars().collect::<Vec<_>>();
    let Some(first) = characters.first() else {
        return false;
    };
    if !(first.is_ascii_uppercase() || *first == '_') {
        return false;
    }
    let mut index = 1;
    while index < characters.len()
        && (characters[index].is_ascii_uppercase()
            || characters[index].is_ascii_digit()
            || characters[index] == '_')
    {
        index += 1;
    }
    if index == characters.len() {
        return true;
    }
    index + 1 == characters.len()
        && !(characters[index].is_ascii_alphanumeric()
            || characters[index] == '_'
            || characters[index].is_ascii_whitespace())
}

fn latex_starts_identifier(value: &str) -> bool {
    value
        .chars()
        .next()
        .is_some_and(|character| character.is_ascii_alphabetic() || character == '_')
}

fn latex_is_escaped(text: &str, index: usize) -> bool {
    let mut backslashes = 0;
    for character in text[..index].chars().rev() {
        if character != '\\' {
            break;
        }
        backslashes += 1;
    }
    backslashes % 2 == 1
}

/// One inline LaTeX token pi's tokenizer recognizes.
pub(super) enum LatexSpan<'a> {
    /// A closed formula, rendered unless the renderer rejects it.
    Formula { end: usize, source: &'a str },
    /// A formula still open at the end of the segment, which pi passes through unchanged.
    Literal { end: usize },
}

/// The inline LaTeX token at `start`, following pi's delimiters and its dollar-sign guards.
pub(super) fn parse_latex_span(text: &str, start: usize) -> Option<LatexSpan<'_>> {
    let rest = &text[start..];
    let (opening, closing) = if rest.starts_with("$$") {
        ("$$", "$$")
    } else if rest.starts_with("\\(") {
        ("\\(", "\\)")
    } else if rest.starts_with("\\[") {
        ("\\[", "\\]")
    } else if rest.starts_with('$')
        && rest[1..]
            .chars()
            .next()
            .is_some_and(|character| !character.is_whitespace())
    {
        ("$", "$")
    } else {
        return None;
    };
    let content_start = start + opening.len();
    let mut search = content_start;
    let mut closing_start = None;
    while let Some(offset) = text[search..].find(closing) {
        let position = search + offset;
        if !latex_is_escaped(text, position) {
            closing_start = Some(position);
            break;
        }
        search = position + closing.len();
    }
    let Some(closing_start) = closing_start else {
        if opening == "$"
            && text[content_start..]
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_digit())
        {
            return None;
        }
        if opening.starts_with('\\') || latex_looks_like_pending_math(&text[content_start..]) {
            return Some(LatexSpan::Literal { end: text.len() });
        }
        return None;
    };
    let content = &text[content_start..closing_start];
    if content.is_empty() || content.contains('\n') {
        return None;
    }
    let end = closing_start + closing.len();
    if opening == "$" {
        let after = &text[end..];
        if content.ends_with(char::is_whitespace)
            || after.starts_with(|character: char| character.is_ascii_digit())
            || (latex_is_upper_identifier(content) && latex_starts_identifier(after))
            || content.contains('`')
        {
            return None;
        }
    }
    Some(LatexSpan::Formula {
        end,
        source: content,
    })
}

/// A block-level LaTeX token pi's block tokenizer recognizes at the start of a segment.
pub(super) struct LatexBlock {
    /// The source lines the token consumes.
    pub(super) lines: usize,
    /// The TeX between the delimiters.
    pub(super) source: String,
    /// The raw block pi falls back to when the renderer rejects it or it does not fit.
    pub(super) raw: String,
    /// Whether the block is still open, which pi passes through unchanged.
    pub(super) pending: bool,
}

/// The display math block starting at `tail`, following pi's block tokenizer.
pub(super) fn parse_latex_block(tail: &str) -> Option<LatexBlock> {
    if let Some(block) = latex_delimited_block(tail, "$$", "$$") {
        return Some(block);
    }
    if let Some(block) = latex_delimited_block(tail, "\\[", "\\]") {
        return Some(block);
    }
    if let Some(block) = latex_pending_block(tail, "\\[", false) {
        return Some(block);
    }
    latex_pending_block(tail, "$$", true)
}

fn latex_block_indent(tail: &str) -> Option<&str> {
    let indentation = tail.bytes().take_while(|byte| *byte == b' ').count();
    (indentation <= 3).then(|| &tail[indentation..])
}

fn latex_delimited_block(tail: &str, opening: &str, closing: &str) -> Option<LatexBlock> {
    let content_start = tail.len() - latex_block_indent(tail)?.strip_prefix(opening)?.len();
    let rest = &tail[content_start..];
    let rest = rest.trim_start_matches([' ', '\t']);
    let rest = rest.strip_prefix('\n').unwrap_or(rest);
    let mut search = 0;
    let mut closing_at = None;
    while let Some(offset) = rest[search..].find(closing) {
        let position = search + offset;
        let after = rest[position + closing.len()..].trim_start_matches([' ', '\t']);
        if after.is_empty() || after.starts_with('\n') {
            closing_at = Some(position);
            break;
        }
        search = position + closing.len();
    }
    let closing_at = closing_at?;
    let content = &rest[..closing_at];
    if content.is_empty() || latex_contains_table_start(content) {
        return None;
    }
    let mut raw_end = tail.len() - rest.len() + closing_at + closing.len();
    let after = &tail[raw_end..];
    raw_end += after.len() - after.trim_start_matches([' ', '\t']).len();
    if tail[raw_end..].starts_with('\n') {
        raw_end += 1;
    }
    let raw = &tail[..raw_end];
    Some(LatexBlock {
        lines: latex_block_lines(raw),
        source: content.to_owned(),
        raw: raw.to_owned(),
        pending: false,
    })
}

fn latex_pending_block(tail: &str, opening: &str, needs_math: bool) -> Option<LatexBlock> {
    let rest = latex_block_indent(tail)?.strip_prefix(opening)?;
    let rest = rest.trim_start_matches([' ', '\t']);
    let rest = rest.strip_prefix('\n').unwrap_or(rest);
    if rest.is_empty()
        || latex_contains_table_start(rest)
        || (needs_math && !latex_looks_like_pending_math(rest))
    {
        return None;
    }
    Some(LatexBlock {
        lines: latex_block_lines(tail),
        source: rest.to_owned(),
        raw: tail.to_owned(),
        pending: true,
    })
}

/// The number of source lines a raw block token covers.
fn latex_block_lines(raw: &str) -> usize {
    let newlines = raw.matches('\n').count();
    if raw.ends_with('\n') {
        newlines
    } else {
        newlines + 1
    }
}

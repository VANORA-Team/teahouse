//! Fenced code markers and syntax highlighting for terminal rows.

use ratatui::{style::Style, text::Span};

/// The styles of the tokens recognized by the fence highlighter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodeStyle {
    /// Plain code, whitespace, and unsupported languages.
    pub plain: Style,
    pub comment: Style,
    pub keyword: Style,
    pub function: Style,
    pub variable: Style,
    pub string: Style,
    /// Numbers and language literals such as `true`.
    pub number: Style,
    pub type_name: Style,
    pub operator: Style,
    pub punctuation: Style,
}

/// Highlights one source line, keeping block-comment state across lines.
/// Pass the lowercase language name and start each fence with the state set to
/// `false`. Unsupported languages use [`CodeStyle::plain`].
pub fn highlight_code_line(
    line: &str,
    language: &str,
    in_block_comment: &mut bool,
    style: &CodeStyle,
) -> Vec<Span<'static>> {
    let supported = matches!(
        language,
        "rust"
            | "rs"
            | "javascript"
            | "js"
            | "jsx"
            | "typescript"
            | "ts"
            | "tsx"
            | "python"
            | "py"
            | "json"
            | "jsonc"
            | "bash"
            | "sh"
            | "shell"
            | "zsh"
            | "go"
            | "toml"
            | "yaml"
            | "yml"
    );
    if !supported {
        return if line.is_empty() {
            Vec::new()
        } else {
            vec![Span::styled(line.to_owned(), style.plain)]
        };
    }

    let hash_comments = matches!(
        language,
        "python" | "py" | "bash" | "sh" | "shell" | "zsh" | "toml" | "yaml" | "yml"
    );
    let slash_comments = matches!(
        language,
        "rust" | "rs" | "javascript" | "js" | "jsx" | "typescript" | "ts" | "tsx" | "jsonc" | "go"
    );
    let mut output = Vec::new();
    let mut cursor = 0;

    while cursor < line.len() {
        let rest = &line[cursor..];
        if *in_block_comment {
            if let Some(end) = rest.find("*/") {
                let token_end = cursor + end + 2;
                output.push(Span::styled(
                    line[cursor..token_end].to_owned(),
                    style.comment,
                ));
                cursor = token_end;
                *in_block_comment = false;
            } else {
                output.push(Span::styled(rest.to_owned(), style.comment));
                break;
            }
            continue;
        }

        if (slash_comments && rest.starts_with("//")) || (hash_comments && rest.starts_with('#')) {
            output.push(Span::styled(rest.to_owned(), style.comment));
            break;
        }

        if slash_comments && rest.starts_with("/*") {
            if let Some(end) = rest[2..].find("*/") {
                let token_end = cursor + 2 + end + 2;
                output.push(Span::styled(
                    line[cursor..token_end].to_owned(),
                    style.comment,
                ));
                cursor = token_end;
            } else {
                output.push(Span::styled(rest.to_owned(), style.comment));
                *in_block_comment = true;
                break;
            }
            continue;
        }

        let character = rest
            .chars()
            .next()
            .expect("cursor points to a non-empty code suffix");
        if matches!(character, '\'' | '"' | '`') {
            let end = code_string_end(line, cursor, character);
            output.push(Span::styled(line[cursor..end].to_owned(), style.string));
            cursor = end;
            continue;
        }
        if character.is_ascii_digit() {
            let end = cursor
                + rest
                    .char_indices()
                    .take_while(|(_, character)| {
                        character.is_ascii_alphanumeric() || matches!(*character, '_' | '.')
                    })
                    .map(|(_, character)| character.len_utf8())
                    .sum::<usize>();
            output.push(Span::styled(line[cursor..end].to_owned(), style.number));
            cursor = end;
            continue;
        }
        if character == '_' || character.is_alphabetic() {
            let end = cursor
                + rest
                    .char_indices()
                    .take_while(|(_, character)| *character == '_' || character.is_alphanumeric())
                    .map(|(_, character)| character.len_utf8())
                    .sum::<usize>();
            let token = &line[cursor..end];
            let token_style = if code_literal(language, token) {
                style.number
            } else if code_keyword(language, token) {
                style.keyword
            } else if token.chars().next().is_some_and(char::is_uppercase) {
                style.type_name
            } else {
                let suffix = rest[end - cursor..].trim_start();
                if suffix.starts_with('(') {
                    style.function
                } else {
                    style.variable
                }
            };
            output.push(Span::styled(token.to_owned(), token_style));
            cursor = end;
            continue;
        }

        let token_style = if matches!(
            character,
            '=' | '+' | '-' | '*' | '/' | '%' | '!' | '<' | '>' | '&' | '|' | '^' | '~'
        ) {
            style.operator
        } else if character.is_ascii_punctuation() {
            style.punctuation
        } else {
            style.plain
        };
        let end = cursor + character.len_utf8();
        output.push(Span::styled(line[cursor..end].to_owned(), token_style));
        cursor = end;
    }

    output
}

fn code_string_end(line: &str, start: usize, delimiter: char) -> usize {
    let mut escaped = false;
    for (offset, character) in line[start + delimiter.len_utf8()..].char_indices() {
        if escaped {
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if character == delimiter {
            return start + delimiter.len_utf8() + offset + character.len_utf8();
        }
    }
    line.len()
}

fn code_keyword(language: &str, token: &str) -> bool {
    let words: &[&str] = match language {
        "rust" | "rs" => &[
            "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
            "extern", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
            "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait",
            "type", "unsafe", "use", "where", "while",
        ],
        "javascript" | "js" | "jsx" | "typescript" | "ts" | "tsx" => &[
            "async",
            "await",
            "break",
            "case",
            "catch",
            "class",
            "const",
            "continue",
            "default",
            "delete",
            "do",
            "else",
            "export",
            "extends",
            "finally",
            "for",
            "from",
            "function",
            "if",
            "import",
            "in",
            "instanceof",
            "let",
            "new",
            "of",
            "return",
            "super",
            "switch",
            "this",
            "throw",
            "try",
            "typeof",
            "var",
            "void",
            "while",
            "yield",
        ],
        "python" | "py" => &[
            "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
            "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in",
            "is", "lambda", "match", "nonlocal", "not", "or", "pass", "raise", "return", "try",
            "while", "with", "yield",
        ],
        "json" | "jsonc" => &[],
        "bash" | "sh" | "shell" | "zsh" => &[
            "case", "do", "done", "elif", "else", "esac", "fi", "for", "function", "if", "in",
            "select", "then", "until", "while",
        ],
        "go" => &[
            "break",
            "case",
            "chan",
            "const",
            "continue",
            "default",
            "defer",
            "else",
            "fallthrough",
            "for",
            "func",
            "go",
            "goto",
            "if",
            "import",
            "interface",
            "map",
            "package",
            "range",
            "return",
            "select",
            "struct",
            "switch",
            "type",
            "var",
        ],
        "toml" | "yaml" | "yml" => &[],
        _ => &[],
    };
    words.contains(&token)
}

fn code_literal(language: &str, token: &str) -> bool {
    match language {
        "rust" | "rs" => matches!(token, "true" | "false"),
        "go" => matches!(token, "true" | "false" | "nil"),
        "javascript" | "js" | "jsx" | "typescript" | "ts" | "tsx" => {
            matches!(token, "true" | "false" | "null" | "undefined")
        }
        "python" | "py" => matches!(token, "True" | "False" | "None"),
        "json" | "jsonc" => matches!(token, "true" | "false" | "null"),
        "toml" => matches!(token, "true" | "false"),
        "yaml" | "yml" => matches!(
            token,
            "true" | "false" | "True" | "False" | "TRUE" | "FALSE" | "null" | "Null" | "NULL"
        ),
        _ => false,
    }
}

/// Parses a backtick or tilde fence after at most three spaces, returning its
/// marker character, marker length, and trimmed info string.
pub fn parse_markdown_fence(line: &str) -> Option<(char, usize, &str)> {
    let indentation = line.bytes().take_while(|byte| *byte == b' ').count();
    if indentation > 3 {
        return None;
    }
    let marker = line.get(indentation..)?;
    let fence_char = marker.chars().next()?;
    if !matches!(fence_char, '`' | '~') {
        return None;
    }
    let fence_len = marker.chars().take_while(|ch| *ch == fence_char).count();
    (fence_len >= 3).then(|| (fence_char, fence_len, marker[fence_len..].trim()))
}

/// Whether a line closes a fence with the same marker and at least its length.
pub fn is_closing_fence(line: &str, fence_char: char, minimum_len: usize) -> bool {
    let Some((candidate, length, trailing)) = parse_markdown_fence(line) else {
        return false;
    };
    candidate == fence_char && length >= minimum_len && trailing.is_empty()
}

/// Whether an unfinished line could become a closing fence as more marker
/// characters arrive.
pub fn is_partial_closing_fence_prefix(line: &str, fence_char: char, minimum_len: usize) -> bool {
    let indentation = line.bytes().take_while(|byte| *byte == b' ').count();
    if indentation > 3 {
        return false;
    }
    let marker = &line[indentation..];
    let marker_len = marker.chars().count();
    marker_len > 0
        && marker_len < minimum_len
        && marker.chars().all(|character| character == fence_char)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::{Color, Modifier};

    #[test]
    fn highlighting_uses_the_callers_token_styles_across_lines() {
        let style = CodeStyle {
            plain: Style::new().fg(Color::Reset),
            comment: Style::new().fg(Color::Gray).add_modifier(Modifier::ITALIC),
            keyword: Style::new().fg(Color::Blue),
            function: Style::new().fg(Color::Yellow),
            variable: Style::new().fg(Color::Cyan),
            string: Style::new().fg(Color::Green),
            number: Style::new().fg(Color::Red),
            type_name: Style::new().fg(Color::Magenta),
            operator: Style::new().add_modifier(Modifier::BOLD),
            punctuation: Style::new().bg(Color::DarkGray),
        };
        let cases = [
            (
                "rust",
                r#"let α=make(Type,"a\"b",1,true); /* open"#,
                vec![
                    ("let", style.keyword),
                    (" ", style.plain),
                    ("α", style.variable),
                    ("=", style.operator),
                    ("make", style.function),
                    ("(", style.punctuation),
                    ("Type", style.type_name),
                    (",", style.punctuation),
                    (r#""a\"b""#, style.string),
                    (",", style.punctuation),
                    ("1", style.number),
                    (",", style.punctuation),
                    ("true", style.number),
                    (")", style.punctuation),
                    (";", style.punctuation),
                    (" ", style.plain),
                    ("/* open", style.comment),
                ],
            ),
            (
                "rust",
                "still in comment",
                vec![("still in comment", style.comment)],
            ),
            (
                "rust",
                "close */ α",
                vec![
                    ("close */", style.comment),
                    (" ", style.plain),
                    ("α", style.variable),
                ],
            ),
            ("rust", "return", vec![("return", style.keyword)]),
            ("text", "let α", vec![("let α", style.plain)]),
        ];
        let mut in_block_comment = false;
        for (language, line, expected) in cases {
            let expected: Vec<_> = expected
                .into_iter()
                .map(|(text, style)| Span::styled(text, style))
                .collect();
            assert_eq!(
                highlight_code_line(line, language, &mut in_block_comment, &style),
                expected,
                "{line:?}"
            );
        }
    }
}

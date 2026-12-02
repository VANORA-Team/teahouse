//! Terminal escape and display-width helpers.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub fn terminal_escape_sequence_len(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.first() != Some(&0x1b) {
        return None;
    }
    match bytes.get(1).copied()? {
        b'[' => bytes
            .iter()
            .enumerate()
            .skip(2)
            .find(|(_, byte)| (0x40..=0x7e).contains(*byte))
            .map(|(index, _)| index + 1),
        b']' => {
            let mut index = 2;
            while index < bytes.len() {
                if bytes[index] == 0x07 {
                    return Some(index + 1);
                }
                if bytes[index] == 0x1b && bytes.get(index + 1) == Some(&b'\\') {
                    return Some(index + 2);
                }
                index += 1;
            }
            None
        }
        _ => Some(1 + text.get(1..)?.chars().next()?.len_utf8()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Osc8Link {
    pub params: String,
    pub url: String,
    pub terminator: String,
}

pub fn parse_osc8_sequence(sequence: &str) -> Option<Option<Osc8Link>> {
    let body = sequence.strip_prefix("\x1b]8;")?;
    let terminator = if body.ends_with('\x07') {
        "\x07"
    } else {
        "\x1b\\"
    };
    let body = body
        .strip_suffix('\x07')
        .or_else(|| body.strip_suffix("\x1b\\"))?;
    let (params, url) = body.split_once(';')?;
    if url.is_empty() {
        Some(None)
    } else {
        Some(Some(Osc8Link {
            params: params.to_owned(),
            url: url.to_owned(),
            terminator: terminator.to_owned(),
        }))
    }
}

pub fn grapheme_width(grapheme: &str) -> usize {
    if grapheme == "\t" {
        return 3;
    }
    if grapheme.chars().all(char::is_control) && !grapheme.is_empty() {
        return 0;
    }
    let mut characters = grapheme.chars();
    if let (Some(character), None) = (characters.next(), characters.next())
        && (0x1f1e6..=0x1f1ff).contains(&(character as u32))
    {
        return 2;
    }
    let halfwidth_sound_marks = grapheme
        .chars()
        .filter(|ch| matches!(*ch, '\u{FF9E}' | '\u{FF9F}'))
        .count();
    grapheme.width().saturating_add(halfwidth_sound_marks)
}

pub fn visible_width(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    if text.bytes().all(|byte| (b' '..=b'~').contains(&byte)) {
        return text.len();
    }
    let mut width = 0;
    let mut cursor = 0;
    while cursor < text.len() {
        let rest = &text[cursor..];
        if let Some(sequence_len) = terminal_escape_sequence_len(rest) {
            cursor += sequence_len;
            continue;
        }
        let grapheme = rest
            .graphemes(true)
            .next()
            .expect("cursor points to a non-empty text suffix");
        width += grapheme_width(grapheme);
        cursor += grapheme.len();
    }
    width
}

/// Splits the label, the closing sequence and the remaining text of a link.
pub fn link_parts(text: &str) -> Option<(&str, &str, &str)> {
    let mut cursor = 0;
    while cursor < text.len() {
        let (label, rest) = text.split_at(cursor);
        if let Some(len) = terminal_escape_sequence_len(rest) {
            let (sequence, tail) = rest.split_at(len);
            if matches!(parse_osc8_sequence(sequence), Some(None)) {
                return Some((label, sequence, tail));
            }
            cursor += len;
            continue;
        }
        cursor += rest.graphemes(true).next()?.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_control_width_matches_the_grapheme_path() {
        assert_eq!(visible_width("a\r\nb\x7f"), 2);
        assert_eq!(visible_width("a\r\nb\x7f界"), 4);
        assert_eq!(visible_width("a\tb"), 5);
    }

    #[test]
    fn halfwidth_katakana_sound_marks_match_ratatui_cell_width() {
        use ratatui::buffer::{Cell, CellWidth};
        for sample in ["\u{FF76}\u{FF9E}", "\u{FF8A}\u{FF9F}", "\u{FF9E}"] {
            assert_eq!(
                grapheme_width(sample),
                usize::from(Cell::new(sample).cell_width()),
                "mismatch for {sample:?}"
            );
        }
    }
}

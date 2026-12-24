//! Terminal escape and display-width helpers.

use std::ops::Range;

use ratatui::{
    style::Style,
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// The length of the terminal escape sequence `text` starts with, or `None` when `text` starts
/// with no complete sequence.
///
/// The grammar is ECMA-35's, so a sequence the paint path means to skip is skipped whole: a
/// charset designer such as `ESC ( B` is three bytes, not the two a per-byte reading would take,
/// and a control string such as DCS runs to its terminator. An unterminated sequence at the end of
/// a streamed chunk is `None`: callers drop it rather than painting its payload.
pub fn terminal_escape_sequence_len(text: &str) -> Option<usize> {
    let bytes = text.as_bytes().strip_prefix(b"\x1b")?;
    let mut sequence = EscapeSequence::Start;
    for (index, &byte) in bytes.iter().enumerate() {
        match sequence.advance(byte) {
            EscapeStep::More(next) => sequence = next,
            EscapeStep::Complete => return Some(index + 2),
            EscapeStep::Invalid => return None,
        }
    }
    None
}

/// Enough of an unfinished escape to continue at the next chunk without storing its payload.
#[derive(Clone, Copy, Debug)]
pub(crate) enum EscapeSequence {
    Start,
    Intermediate,
    Csi,
    String {
        bel_terminates: bool,
        after_escape: bool,
    },
}

pub(crate) enum EscapeStep {
    More(EscapeSequence),
    Complete,
    Invalid,
}

impl EscapeSequence {
    pub(crate) fn advance(self, byte: u8) -> EscapeStep {
        use EscapeStep::{Complete, Invalid, More};
        match self {
            Self::Start => match byte {
                b'[' => More(Self::Csi),
                b']' | b'P' | b'X' | b'^' | b'_' => More(Self::String {
                    bel_terminates: byte == b']',
                    after_escape: false,
                }),
                _ => Self::Intermediate.advance(byte),
            },
            Self::Intermediate => match byte {
                0x20..=0x2f => More(Self::Intermediate),
                0x30..=0x7e => Complete,
                _ => Invalid,
            },
            Self::Csi => match byte {
                0x20..=0x3f => More(Self::Csi),
                0x40..=0x7e => Complete,
                _ => Invalid,
            },
            Self::String {
                bel_terminates,
                after_escape,
            } => {
                if (bel_terminates && byte == 0x07) || (after_escape && byte == b'\\') {
                    Complete
                } else {
                    More(Self::String {
                        bel_terminates,
                        after_escape: byte == 0x1b,
                    })
                }
            }
        }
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
    // Printable ASCII and individual box-drawing characters are one cell
    // wide under the narrow Unicode width policy used by this renderer.
    if matches!(
        grapheme.as_bytes(),
        [b' '..=b'~'] | [0xe2, 0x94..=0x95, 0x80..=0xbf]
    ) {
        return 1;
    }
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

pub fn terminal_hyperlink_target(href: &str) -> Option<&str> {
    if href.len() > 4096 || href.chars().any(char::is_control) {
        return None;
    }
    let (scheme, target) = href.split_once(':')?;
    if target.is_empty() {
        return None;
    }
    if scheme.eq_ignore_ascii_case("mailto") {
        return Some(href);
    }
    if (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && target
            .strip_prefix("//")
            .is_some_and(|rest| !rest.is_empty())
    {
        return Some(href);
    }
    if scheme.eq_ignore_ascii_case("file")
        && let Some(rest) = target.strip_prefix("//")
    {
        let path = if rest.starts_with('/') {
            rest
        } else if rest
            .get(.."localhost/".len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("localhost/"))
        {
            &rest["localhost".len()..]
        } else {
            return None;
        };
        // Reject UNC/remote share smuggling such as `file:////evil/share` or `file:///\\evil\share`.
        if !path.starts_with("//") && !path.starts_with("/\\") {
            return Some(href);
        }
    }
    None
}

pub fn is_cjk_break_grapheme(grapheme: &str) -> bool {
    let Some(character) = grapheme.chars().next() else {
        return false;
    };
    let code = character as u32;
    matches!(code,
        0x2e80..=0x2fff
            | 0x3000..=0x303f
            | 0x3040..=0x30ff
            | 0x3100..=0x312f
            | 0x3130..=0x318f
            | 0x31a0..=0x31bf
            | 0x3400..=0x4dbf
            | 0x4e00..=0x9fff
            | 0xa960..=0xa97f
            | 0xac00..=0xd7af
            | 0xf900..=0xfaff
            | 0xff00..=0xffef
            | 0x20000..=0x2fa1f
    )
}

/// Break `line` into rows of at most `width` columns. An empty logical line
/// produces one blank row.
///
/// A row breaks at its last space, which the wrap drops, so words stay whole
/// when they fit. A word longer than the row is broken between graphemes, and
/// a grapheme wider than the row still takes a row of its own.
pub fn wrap_line(line: &Line<'_>, width: usize) -> Vec<Line<'static>> {
    tagged_rows::<()>(line, width, &[])
        .into_iter()
        .map(|(row, _)| row)
        .collect()
}

/// Break `line` into rows and carry one tag per grapheme alongside.
///
/// `tags` holds one entry per grapheme of `line`. Every row reports the tags of
/// the graphemes it kept, which is how a caller maps a painted column back to
/// the thing that produced it, such as the link a label stands for.
pub fn wrap_tagged<T: Clone>(
    line: &Line<'_>,
    width: usize,
    tags: &[T],
) -> Vec<(Line<'static>, Vec<T>)> {
    tagged_rows(line, width, tags)
}

/// Break `line` into rows, keeping the tags of the graphemes each row holds.
fn tagged_rows<T: Clone>(
    line: &Line<'_>,
    width: usize,
    tags: &[T],
) -> Vec<(Line<'static>, Vec<T>)> {
    let mut graphemes: Vec<(String, Style)> = Vec::new();
    for span in &line.spans {
        let style = line.style.patch(span.style);
        for grapheme in span.content.graphemes(true) {
            graphemes.push((grapheme.to_owned(), style));
        }
    }
    // Wrapping an empty logical line still produces its one blank screen row.
    // Keeping this here also covers tagged wrapping, whose tags are empty too.
    if graphemes.is_empty() {
        return vec![(Line::default(), Vec::new())];
    }
    row_ranges(&graphemes, width)
        .into_iter()
        .map(|range| {
            let spans = graphemes[range.clone()]
                .iter()
                .map(|(text, style)| Span::styled(text.clone(), *style))
                .collect::<Vec<_>>();
            let from = range.start.min(tags.len());
            let to = range.end.min(tags.len());
            let kept = tags.get(from..to).map(<[T]>::to_vec).unwrap_or_default();
            (Line::from(spans), kept)
        })
        .collect()
}

/// The grapheme ranges `graphemes` breaks into at `width` columns.
fn row_ranges(graphemes: &[(String, Style)], width: usize) -> Vec<Range<usize>> {
    let width = width.max(1);
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < graphemes.len() {
        let mut columns = 0;
        let mut end = start;
        let mut space = None;
        while end < graphemes.len() {
            let (text, _) = &graphemes[end];
            let cells = grapheme_width(text);
            if columns + cells > width {
                break;
            }
            if text == " " {
                space = Some(end);
            }
            columns += cells;
            end += 1;
        }
        // Break at the last space, dropping it, or at the edge of the word.
        // A row that fills the width exactly and is followed by the space
        // before the next word keeps the whole row; breaking at the earlier
        // space would move a word that already fits onto the next row.
        let mut next = end;
        if end < graphemes.len() && graphemes[end].0 == " " {
            next = end + 1;
        } else if end < graphemes.len()
            && let Some(space) = space.filter(|space| *space > start)
        {
            end = space;
            next = space + 1;
        }
        if end == start {
            end = start + 1;
            next = end;
        }
        ranges.push(start..end);
        start = next;
    }
    ranges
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

    /// Every sequence the paint path skips has to be measured to its own last byte, so the
    /// charset designers and control strings the SGR grammar does not cover leave no payload.
    #[test]
    fn escape_sequences_are_measured_to_their_final_byte() {
        for sequence in [
            "\x1b[31m",
            "\x1b[?25l",
            "\x1b(B",
            "\x1b)0",
            "\x1b#8",
            "\x1b7",
            "\x1b]0;title\x07",
            "\x1b]8;;https://example.com\x1b\\",
            "\x1bPq#0;2;0;0;0\x1b\\",
            "\x1b_sos\x1b\\",
        ] {
            assert_eq!(
                terminal_escape_sequence_len(sequence),
                Some(sequence.len()),
                "{sequence:?}"
            );
            assert_eq!(visible_width(sequence), 0, "{sequence:?}");
        }
        assert_eq!(visible_width("\x1b(B-    }"), 6);
        for truncated in ["\x1b", "\x1b[31", "\x1b(", "\x1b]0;title", "\x1bPa"] {
            assert_eq!(
                terminal_escape_sequence_len(truncated),
                None,
                "{truncated:?}"
            );
        }
        assert_eq!(terminal_escape_sequence_len("text"), None);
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

    #[test]
    fn empty_input_keeps_one_row_for_plain_and_tagged_wraps() {
        let plain = wrap_line(&Line::raw(""), 10);
        assert_eq!(plain.len(), 1);
        assert_eq!(plain[0].to_string(), "");

        let tagged = wrap_tagged::<()>(&Line::raw(""), 10, &[]);
        assert_eq!(tagged.len(), 1);
        assert_eq!(tagged[0].0.to_string(), "");
        assert!(tagged[0].1.is_empty());
    }

    #[test]
    fn a_row_that_fills_the_width_keeps_its_last_word() {
        let rows: Vec<String> = wrap_line(&Line::raw("abcd efgh"), 4)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(rows, ["abcd", "efgh"]);
    }

    #[test]
    fn tags_follow_the_graphemes_their_row_keeps() {
        let line = Line::raw("abc def");
        let tags = [0, 0, 0, 1, 1, 1, 1];
        let rows: Vec<(String, Vec<i32>)> = wrap_tagged(&line, 3, &tags)
            .into_iter()
            .map(|(row, tags)| (row.to_string(), tags))
            .collect();
        assert_eq!(
            rows,
            [
                ("abc".to_owned(), vec![0, 0, 0]),
                ("def".to_owned(), vec![1, 1, 1])
            ]
        );

        // Too few tags leave a row without them rather than panicking.
        let rows = wrap_tagged(&Line::raw("ab cd"), 2, &[7]);
        assert_eq!(rows[0].1, [7]);
        assert!(rows[1].1.is_empty());
    }
}

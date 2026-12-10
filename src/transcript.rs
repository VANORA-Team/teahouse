//! Append-only plain-text transcripts for streamed output.
//!
//! A [`Transcript`] is painted next to a [`Panel`](crate::Panel), not nested in its
//! widget tree: `Widget::scroll` only accepts SDK `Widget`s, while the transcript
//! implements Ratatui's `Widget` and is drawn into its own rectangle, above the panel
//! that holds the input. Entries are appended whole, while a streamed reply extends its
//! last line chunk by chunk, so a redraw never rebuilds text the caller already handed
//! over.
//!
//! The transcript stores plain text and a scroll offset only: it owns no session state,
//! paints no frame, and schedules nothing. Its text is plain, so a line added from
//! Ratatui spans keeps only its characters. Painting wraps at the width of the painted
//! area, and a full rewrap happens only when that width changes.

use ratatui::{
    buffer::{Buffer, CellWidth},
    layout::Rect,
    text::{Line, Text},
    widgets::{Paragraph, Widget},
};
use unicode_segmentation::UnicodeSegmentation;

/// The position after the last painted text, for a caret or a status line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TranscriptCursor {
    /// Column after the last non-blank text, clamped to the last drawable cell.
    pub column: u16,
    /// Buffer row of the last text row.
    pub row: u16,
}

/// Ordered plain text that grows by appended entries and streamed chunks.
///
/// ```
/// # use teahouse::Transcript;
/// let mut transcript = Transcript::new();
/// transcript.push_entry("Hi: ");
/// transcript.push_chunk("Hello");
/// transcript.push_chunk(", world");
/// assert_eq!(transcript.text(), "Hi: Hello, world");
/// ```
#[derive(Clone, Debug, Default)]
pub struct Transcript {
    lines: Vec<String>,
    /// The wrapped rows of `lines` at `width`, reused by the next paint.
    rows: Vec<String>,
    /// The first row of each wrapped source line in `rows`, so an append rewraps only
    /// the line it touched. It has `wrapped + 1` entries for the first `wrapped` lines.
    starts: Vec<usize>,
    /// The width `rows` was wrapped at, or `None` when every line needs a rewrap.
    width: Option<u16>,
    offset: usize,
    follow: bool,
}

impl Transcript {
    /// An empty transcript that keeps the newest line in view.
    pub fn new() -> Self {
        Self {
            follow: true,
            ..Self::default()
        }
    }

    /// Appends a complete message, keeping every line it contains.
    pub fn push_entry(&mut self, text: impl AsRef<str>) -> &mut Self {
        let text = message(text.as_ref());
        for line in text.split('\n') {
            self.push_text(line.to_owned());
        }
        self
    }

    /// Extends the last line with a streamed chunk.
    ///
    /// A chunk without line feeds only lengthens the current line. Each line feed in
    /// the chunk starts a new line, and an empty transcript starts with one.
    pub fn push_chunk(&mut self, chunk: impl AsRef<str>) -> &mut Self {
        let chunk = message(chunk.as_ref());
        if chunk.is_empty() {
            return self;
        }
        let mut parts = chunk.split('\n');
        let head = parts.next().unwrap_or_default();
        if self.lines.is_empty() {
            // A leading line feed is an actual blank first line.
            self.push_text(head.to_owned());
        } else if !head.is_empty() {
            self.lines
                .last_mut()
                .expect("a source line exists")
                .push_str(head);
            self.touched_last();
        }
        for part in parts {
            self.push_text(part.to_owned());
        }
        self
    }

    /// Appends a line as plain text, keeping only the characters of its spans.
    ///
    /// The transcript paints un-styled text, so a line's per-span styles are dropped.
    /// The text is sanitized like [`Self::push_entry`], so control characters and tabs
    /// never reach the cell grid.
    pub fn push_line(&mut self, line: Line<'static>) -> &mut Self {
        self.push_entry(line.to_string());
        self
    }

    /// Appends a blank separator unless the transcript already ends with one.
    pub fn push_gap(&mut self) -> &mut Self {
        if self.lines.last().is_none_or(|line| !line.is_empty()) {
            self.push_text(String::new());
        }
        self
    }

    /// Removes every entry and scrolls back to the top.
    pub fn clear(&mut self) -> &mut Self {
        self.lines.clear();
        self.rows.clear();
        self.starts.clear();
        self.width = None;
        self.offset = 0;
        self.follow = true;
        self
    }

    /// The number of source lines, not the number of wrapped rows on screen.
    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// The transcript as plain text, with a line feed between lines.
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    /// Whether appending text scrolls the viewport to the newest line.
    pub fn is_following(&self) -> bool {
        self.follow
    }

    /// Pins the viewport to the top; arriving text stays below it.
    pub fn scroll_to_top(&mut self) -> &mut Self {
        self.offset = 0;
        self.follow = false;
        self
    }

    /// Keeps the newest line in view as entries and chunks arrive.
    pub fn follow_bottom(&mut self) -> &mut Self {
        self.follow = true;
        self
    }

    /// Scrolls by `delta` through a viewport of `width` columns and `rows` rows.
    /// The geometry is explicit so a scroll before the first paint or after a
    /// resize starts from the correct page. Reaching the last page follows again.
    pub fn scroll_rows(&mut self, delta: isize, width: u16, rows: u16) -> &mut Self {
        if delta == 0 || width == 0 || rows == 0 {
            return self;
        }
        let last = self.max_offset(width, rows);
        let start = if self.follow {
            last
        } else {
            self.offset.min(last)
        };
        self.offset = start.saturating_add_signed(delta).min(last);
        self.follow = delta > 0 && self.offset == last;
        self
    }

    /// The last scroll offset after wrapping current text at this viewport size.
    pub fn max_offset(&mut self, width: u16, rows: u16) -> usize {
        if width == 0 || rows == 0 {
            return 0;
        }
        self.reflow(width);
        self.rows.len().saturating_sub(usize::from(rows))
    }

    /// The rows between the top of the transcript and the viewport.
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// Paints the visible rows and returns where the last text row ended.
    ///
    /// A view without text paints nothing and keeps the current offset.
    pub fn paint(&mut self, area: Rect, buf: &mut Buffer) -> Option<TranscriptCursor> {
        let area = area.intersection(buf.area);
        if area.is_empty() || self.lines.is_empty() {
            return None;
        }
        let last = self.max_offset(area.width, area.height);
        self.offset = if self.follow {
            last
        } else {
            self.offset.min(last)
        };
        let end = self
            .offset
            .saturating_add(usize::from(area.height))
            .min(self.rows.len());
        let visible = &self.rows[self.offset.min(end)..end];
        let cursor = cursor_after(visible, area);
        // These cached rows are already wrapped at the clipped width.
        let text = Text::from(
            visible
                .iter()
                .map(|row| Line::raw(row.as_str()))
                .collect::<Vec<_>>(),
        );
        Paragraph::new(text).render(area, buf);
        cursor
    }

    /// Makes the wrapped rows current for `width`.
    ///
    /// A width change rewraps every line. Otherwise only the lines appended or extended
    /// since the last paint are wrapped again: their span in `starts` is dropped from
    /// the cache and their rows are appended, which keeps a streamed reply linear in the
    /// text it added rather than in the whole transcript.
    fn reflow(&mut self, width: u16) {
        if self.width != Some(width) {
            self.width = Some(width);
            let width = usize::from(width.max(1));
            let mut rows = std::mem::take(&mut self.rows);
            rows.clear();
            let mut starts = std::mem::take(&mut self.starts);
            starts.clear();
            for line in &self.lines {
                starts.push(rows.len());
                wrap_line(line, width, &mut rows);
            }
            starts.push(rows.len());
            self.rows = rows;
            self.starts = starts;
            return;
        }
        let width = usize::from(width.max(1));
        // `starts` only records the lines already wrapped; the rest are new.
        let wrapped = self.starts.len().saturating_sub(1).min(self.lines.len());
        let Some(first) = self.starts.get(wrapped).copied() else {
            return;
        };
        let Some(rows) = self.rows.get(first..) else {
            return;
        };
        if rows.is_empty() && wrapped == self.lines.len() {
            return;
        }
        // Only the first unwrapped line may have been extended in place, so the cache
        // past that line is dropped and rebuilt from it.
        self.rows.truncate(first);
        self.starts.truncate(wrapped);
        for index in wrapped..self.lines.len() {
            self.starts.push(self.rows.len());
            wrap_line(&self.lines[index], width, &mut self.rows);
        }
        self.starts.push(self.rows.len());
    }

    /// Invalidates the wrapped rows of the one source line an append modified.
    fn touched_last(&mut self) {
        // `starts` holds one boundary per cached line plus a trailing end marker, so the
        // last line is cached exactly when it has one entry more than `lines`. A second
        // chunk before the next paint finds the line already dirty and must not pop an
        // earlier line's boundary.
        if self.starts.len() > self.lines.len() {
            self.starts.pop();
        }
    }

    /// Appends one source line. Appending to an empty transcript starts in follow mode;
    /// otherwise the reader's scroll position decides, so new text never steals a view
    /// the reader scrolled away from.
    fn push_text(&mut self, text: String) {
        if self.lines.is_empty() {
            self.follow = true;
        }
        self.lines.push(text);
    }
}

/// The transcript is drawn through a mutable reference so `Panel` can own it while a
/// frame paints, and through a value so an application can hand it to any renderer.
impl Widget for &mut Transcript {
    fn render(self, area: Rect, buf: &mut Buffer) {
        self.paint(area, buf);
    }
}

impl Widget for Transcript {
    fn render(mut self, area: Rect, buf: &mut Buffer) {
        self.paint(area, buf);
    }
}

/// Split one source line at a space when it fits, or at a whole grapheme when
/// a token is longer than the viewport. Source text stays intact on resize;
/// an indivisible glyph wider than the viewport gets a single-cell placeholder.
fn wrap_line(mut line: &str, width: usize, rows: &mut Vec<String>) {
    if line.is_empty() {
        rows.push(String::new());
        return;
    }
    while !line.is_empty() {
        let mut fit = 0;
        let mut columns = 0;
        let mut last_break = None;
        let mut previous_space = false;
        let mut has_word = false;
        for (index, grapheme) in line.grapheme_indices(true) {
            let space = grapheme.chars().all(breakable_space);
            if space && !previous_space && has_word {
                last_break = Some(index);
            }
            let cells = cell_width(grapheme);
            if columns + cells > width {
                break;
            }
            fit = index + grapheme.len();
            columns += cells;
            previous_space = space;
            has_word |= !space;
        }
        if fit == line.len() {
            rows.push(line.to_owned());
            break;
        }
        if fit == 0 {
            let head = line.graphemes(true).next().expect("nonempty line");
            rows.push("�".to_owned());
            line = &line[head.len()..];
        } else {
            let end = last_break.unwrap_or(fit);
            rows.push(line[..end].to_owned());
            line = &line[end..];
        }
        // A break consumes its separator without creating an extra blank row.
        line = line.trim_start_matches(breakable_space);
    }
}

fn breakable_space(ch: char) -> bool {
    ch == '\u{200b}' || (ch.is_whitespace() && !matches!(ch, '\u{00a0}' | '\u{202f}'))
}

fn cell_width(grapheme: &str) -> usize {
    usize::from(<str as CellWidth>::cell_width(grapheme))
}

/// The last non-blank painted row, so a caller can place a caret after streamed text.
fn cursor_after(rows: &[String], area: Rect) -> Option<TranscriptCursor> {
    let index = rows.iter().rposition(|row| !row.trim().is_empty())?;
    let width: usize = rows[index]
        .trim_end_matches(breakable_space)
        .graphemes(true)
        .map(cell_width)
        .sum();
    let column = u16::try_from(width)
        .unwrap_or(u16::MAX)
        .min(area.width.saturating_sub(1));
    Some(TranscriptCursor {
        column: area.x.saturating_add(column),
        row: area
            .y
            .saturating_add(u16::try_from(index).unwrap_or(u16::MAX)),
    })
}

/// Replaces tabs and control characters that would leave the cell grid.
fn message(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch != '\n' && ch.is_control() {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn painted(transcript: &mut Transcript, width: u16, height: u16) -> Vec<String> {
        let area = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(area);
        transcript.paint(area, &mut buffer);
        (0..height)
            .map(|row| {
                (0..width)
                    .map(|column| buffer[(column, row)].symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    #[test]
    fn chunks_extend_the_last_line_and_entries_keep_their_lines() {
        let mut transcript = Transcript::new();
        transcript.push_entry("> echo hi");
        transcript.push_chunk("\nassistant");
        transcript.push_chunk(" says");
        transcript.push_chunk(" hello\nsecond");
        transcript.push_chunk(" line");
        transcript.push_entry("");
        assert_eq!(
            transcript.text(),
            "> echo hi\nassistant says hello\nsecond line\n"
        );
        assert_eq!(transcript.len(), 4);
        assert!(!transcript.is_empty());
        transcript.clear();
        assert!(transcript.is_empty());
    }

    #[test]
    fn control_characters_and_tabs_never_reach_the_cell_grid() {
        let mut transcript = Transcript::new();
        transcript.push_entry("a\tb\u{7f}c\rd\u{1b}[31me");
        assert_eq!(transcript.text(), "a b c d [31me");
        let rows = painted(&mut transcript, 40, 1);
        assert_eq!(rows[0], "a b c d [31me");
    }

    #[test]
    fn every_wide_grapheme_stays_inside_its_row() {
        let mut transcript = Transcript::new();
        transcript.push_entry("a 界界");
        let area = Rect::new(0, 0, 3, 3);
        let mut buffer = Buffer::empty(area);
        let cursor = transcript.paint(area, &mut buffer).unwrap();
        assert_eq!(buffer[(0, 0)].symbol(), "a");
        assert_eq!(buffer[(0, 1)].symbol(), "界");
        assert_eq!(buffer[(0, 2)].symbol(), "界");
        assert_eq!(cursor, TranscriptCursor { row: 2, column: 2 });
        assert_eq!(painted(&mut transcript, 1, 3), ["a", "�", "�"]);
        assert_eq!(transcript.text(), "a 界界");
    }

    #[test]
    fn whitespace_breaks_without_leaving_a_phantom_tail_row() {
        let mut transcript = Transcript::new();
        transcript.push_chunk("abc ");
        assert_eq!(painted(&mut transcript, 3, 1), ["abc"]);
        transcript.clear();
        transcript.push_entry("a\u{200b}bc");
        assert_eq!(painted(&mut transcript, 2, 2), ["a", "bc"]);
        assert!(!breakable_space('\u{00a0}'));
    }

    #[test]
    fn newlines_and_empty_chunks_keep_the_source_text_exact() {
        let mut transcript = Transcript::new();
        transcript.push_chunk("");
        assert!(transcript.is_empty());
        transcript.push_chunk("\na");
        transcript.push_chunk("\n");
        transcript.push_chunk("\n");
        transcript.push_chunk("\nb");
        assert_eq!(transcript.text(), "\na\n\n\nb");
    }

    #[test]
    fn scrolling_before_paint_and_after_append_uses_current_width() {
        let mut transcript = Transcript::new();
        for _ in 0..10 {
            transcript.push_entry("abc def");
        }
        assert_eq!(transcript.max_offset(3, 3), 17);
        transcript.scroll_rows(-3, 3, 3);
        assert_eq!(transcript.offset(), 14);
        transcript.follow_bottom();
        transcript.push_entry("abc def");
        transcript.scroll_rows(-1, 3, 3);
        assert_eq!(transcript.offset(), 18);
    }

    #[test]
    fn clipped_buffer_uses_its_own_width_for_follow_and_cursor() {
        let mut transcript = Transcript::new();
        transcript.push_entry("ab cd");
        let mut buffer = Buffer::empty(Rect::new(0, 0, 3, 1));
        let cursor = transcript.paint(Rect::new(0, 0, 6, 1), &mut buffer);
        assert_eq!(buffer[(0, 0)].symbol(), "c");
        assert_eq!(buffer[(1, 0)].symbol(), "d");
        assert_eq!(cursor, Some(TranscriptCursor { row: 0, column: 2 }));
        transcript.clear();
        transcript.push_entry("abc");
        assert_eq!(transcript.paint(Rect::new(0, 0, 3, 1), &mut buffer), cursor);
    }

    #[test]
    fn following_shows_the_newest_rows_and_scrolling_holds_the_view() {
        let mut transcript = Transcript::new();
        for index in 0..10 {
            transcript.push_entry(format!("line {index}"));
        }
        assert_eq!(
            painted(&mut transcript, 20, 3),
            ["line 7", "line 8", "line 9"]
        );
        assert!(transcript.is_following());

        // Follow mode starts from the last page, so only -2 more moves two rows up.
        let start = transcript.offset();
        transcript.scroll_rows(-2, 20, 3);
        assert!(!transcript.is_following());
        assert_eq!(transcript.offset(), start - 2);

        // New text streams in below the reader's view rather than pulling it along.
        transcript.push_entry("line 10");
        transcript.push_chunk(" continued");
        assert!(!transcript.is_following());
        let rows = painted(&mut transcript, 20, 3);
        assert_eq!(rows[0], "line 5");

        transcript.follow_bottom();
        assert_eq!(
            painted(&mut transcript, 20, 3),
            ["line 8", "line 9", "line 10 continued"]
        );

        // Scrolling down onto the last page resumes following too.
        transcript.scroll_rows(-1, 20, 3);
        assert!(!transcript.is_following());
        transcript.scroll_rows(1, 20, 3);
        assert!(transcript.is_following());
    }

    #[test]
    fn scroll_to_top_keeps_arriving_text_below_the_view() {
        let mut transcript = Transcript::new();
        transcript.push_entry("first");
        transcript.scroll_to_top();
        transcript.push_entry("second");
        transcript.push_chunk(" third");
        assert!(!transcript.is_following());
        assert_eq!(painted(&mut transcript, 20, 1), ["first"]);
        transcript.follow_bottom();
        assert_eq!(painted(&mut transcript, 20, 1), ["second third"]);
    }

    #[test]
    fn following_a_narrow_viewport_shows_the_wrapped_tail_of_the_newest_entry() {
        let mut transcript = Transcript::new();
        transcript.push_entry("first entry");
        let mut buffer = Buffer::empty(Rect::new(0, 0, 6, 3));
        transcript.paint(Rect::new(0, 0, 6, 3), &mut buffer);

        transcript.push_entry("second entry that wraps over several rows");
        assert!(transcript.is_following());
        let rows = painted(&mut transcript, 6, 3);
        let wrapped = &transcript.rows;
        assert!(wrapped.len() > 3, "the entry must wrap past one viewport");
        // Following paints the last three wrapped rows, not the head of the transcript.
        assert_eq!(transcript.offset(), wrapped.len() - 3);
        assert_eq!(rows[0], wrapped[wrapped.len() - 3].trim_end());
        assert_eq!(rows[2], wrapped[wrapped.len() - 1].trim_end());
    }

    #[test]
    fn push_line_is_plain_text_and_sanitized_like_push_entry() {
        let mut transcript = Transcript::new();
        transcript.push_line(Line::from(vec!["bold\t".into(), "tab\u{7f}".into()]));
        assert_eq!(transcript.text(), "bold tab ");
        // Styles are dropped, so the painted cells carry no per-span attributes.
        let area = Rect::new(0, 0, 12, 1);
        let mut buffer = Buffer::empty(area);
        transcript.paint(area, &mut buffer);
        assert_eq!(buffer[(0, 0)].symbol(), "b");
        assert_eq!(buffer[(4, 0)].symbol(), " ");
    }

    #[test]
    fn several_chunks_between_same_width_paints_still_render_the_append() {
        let mut transcript = Transcript::new();
        transcript.push_entry("first line");
        transcript.push_entry("reply: ");
        // One paint fixes the width and caches both lines.
        assert_eq!(painted(&mut transcript, 20, 2), ["first line", "reply:"]);

        // Several chunks arrive on the same line before the next paint. Each one must
        // invalidate only its own line, leaving the earlier boundaries intact.
        for chunk in ["one ", "two ", "three"] {
            transcript.push_chunk(chunk);
        }
        assert_eq!(transcript.text(), "first line\nreply: one two three");
        assert_eq!(
            painted(&mut transcript, 20, 2),
            ["first line", "reply: one two three"]
        );

        // Chunks that start new lines keep working the same way.
        transcript.push_chunk("\nsecond ");
        transcript.push_chunk("reply");
        assert_eq!(
            painted(&mut transcript, 20, 3),
            ["first line", "reply: one two three", "second reply"]
        );
    }

    #[test]
    fn a_zero_row_scroll_keeps_the_follow_mode() {
        let mut transcript = Transcript::new();
        for index in 0..6 {
            transcript.push_entry(format!("line {index}"));
        }
        assert!(transcript.is_following());
        let offset = {
            let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 3));
            transcript.paint(Rect::new(0, 0, 20, 3), &mut buffer);
            transcript.offset()
        };
        transcript.scroll_rows(0, 20, 3);
        assert!(
            transcript.is_following(),
            "a zero delta must not clear follow"
        );
        assert_eq!(transcript.offset(), offset);

        transcript.scroll_rows(-1, 20, 3);
        assert!(!transcript.is_following());
        transcript.scroll_rows(0, 20, 3);
        assert!(
            !transcript.is_following(),
            "a zero delta must not resume follow"
        );
        assert_eq!(transcript.offset(), offset - 1);
    }

    #[test]
    fn cursor_reports_the_end_of_the_last_text_row() {
        let mut transcript = Transcript::new();
        transcript.push_entry("done");
        let area = Rect::new(2, 5, 20, 4);
        let mut buffer = Buffer::empty(area);
        let cursor = transcript.paint(area, &mut buffer);
        assert_eq!(cursor, Some(TranscriptCursor { column: 6, row: 5 }));
        transcript.push_entry("");
        let cursor = transcript.paint(area, &mut buffer);
        assert_eq!(cursor.map(|cursor| cursor.row), Some(5));
    }

    #[test]
    fn an_empty_view_or_transcript_paints_nothing() {
        let mut transcript = Transcript::new();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 10, 2));
        assert_eq!(transcript.paint(Rect::new(0, 0, 10, 2), &mut buffer), None);
        transcript.push_entry("text");
        assert_eq!(transcript.paint(Rect::new(0, 0, 0, 2), &mut buffer), None);
        assert!(!transcript.is_empty());
    }

    #[test]
    fn rewrapping_after_resize_and_gap_does_not_duplicate_a_blank_line() {
        let mut transcript = Transcript::new();
        transcript.push_entry("alpha beta");
        assert_eq!(painted(&mut transcript, 20, 2), ["alpha beta", ""]);
        assert_eq!(painted(&mut transcript, 5, 3), ["alpha", "beta", ""]);
        transcript.push_gap();
        transcript.push_gap();
        transcript.push_entry("gamma");
        assert_eq!(transcript.text(), "alpha beta\n\ngamma");
    }
}

#[cfg(test)]
mod panel_tests {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::{Panel, PanelEvent, Widget};

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// Draws the transcript above the panel exactly as an example does, and returns
    /// the transcript rows followed by the panel rows.
    fn frame(
        transcript: &mut Transcript,
        panel: &mut Panel,
        width: u16,
        height: u16,
    ) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                let rows = height.saturating_sub(1);
                let text_area = Rect::new(0, 0, width, rows);
                transcript.paint(text_area, frame.buffer_mut());
                panel.draw(frame, Rect::new(0, rows, width, 1));
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|row| {
                (0..width)
                    .map(|column| buffer[(column, row)].symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    #[test]
    fn streamed_chunks_render_while_the_draft_and_focus_survive_replacement() {
        let mut transcript = Transcript::new();
        transcript.push_entry("> hello");
        transcript.push_chunk("\nassistant: stream");
        let mut draft = String::new();
        let view = |draft: &str| Widget::column(vec![Widget::input("prompt", draft)]);
        let mut panel = Panel::new(view(&draft));
        let address = panel.address("prompt").unwrap();
        assert_eq!(panel.focused(), Some("prompt"));

        // Typing keeps the draft in application state; the panel is rebuilt every event.
        for ch in "draft".chars() {
            if let Some(PanelEvent::Changed { value, .. }) = panel.dispatch(&key(KeyCode::Char(ch)))
            {
                draft = value;
            }
            panel.replace(view(&draft));
        }
        // A chunk arrives while the panel is replaced; the mounted input keeps its address.
        transcript.push_chunk("ing text");
        panel.replace(view(&draft));

        assert_eq!(panel.focused(), Some("prompt"));
        assert!(panel.accepts(&address));
        let rows = frame(&mut transcript, &mut panel, 40, 3);
        assert_eq!(rows[0], "> hello");
        assert_eq!(rows[1], "assistant: streaming text");
        assert_eq!(rows[2], "draft");
    }
}

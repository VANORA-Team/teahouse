//! Per-view caret, selection, and viewport for a shared draft.

use std::ops::Range;

use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

use super::{
    EditorBuffer,
    buffer::{Caret, normalize},
    layout::Rows,
};

/// Logical caret motions for use with application-defined key bindings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EditorMotion {
    Left,
    Right,
    WordLeft,
    WordRight,
    LineStart,
    LineEnd,
    DocumentStart,
    DocumentEnd,
}

/// The visible rows and caret of an [`EditorView`]. A host supplies all painting.
pub struct EditorViewport<'a> {
    /// The complete text. All byte ranges index this string.
    pub text: &'a str,
    /// The zero-based visual index of the first row in the viewport.
    pub first_row: usize,
    /// The source byte ranges of the visible rows, excluding newline bytes.
    pub rows: &'a [Range<usize>],
    /// The `(row, column)` of the caret relative to the viewport, if visible.
    /// A caret at the end of a full row can have a column equal to its width.
    pub caret: Option<(usize, usize)>,
    /// The selected byte range in the full text.
    pub selection: Option<Range<usize>>,
}

/// A caret, selection and viewport that a host can drive with its own inputs.
/// Multiple views can use the same [`EditorBuffer`]. Only the active view's
/// caret and selection change on edits and history steps. Other views keep
/// their byte offsets, clamped to valid grapheme boundaries when used.
pub struct EditorView {
    caret: Caret,
    preferred_column: Option<usize>,
    top: usize,
    follow: bool,
}

impl EditorView {
    /// Start with a collapsed selection at a byte offset. The position is
    /// clamped to a grapheme boundary in the buffer when used.
    pub fn new(position: usize) -> Self {
        Self {
            caret: Caret::at(position),
            preferred_column: None,
            top: 0,
            follow: true,
        }
    }

    /// The caret's UTF-8 byte offset in the supplied buffer.
    pub fn caret(&self, buffer: &EditorBuffer) -> usize {
        self.caret_for(buffer.text()).position
    }

    /// The selected UTF-8 byte range, in document order.
    pub fn selection(&self, buffer: &EditorBuffer) -> Option<Range<usize>> {
        self.caret_for(buffer.text()).selection()
    }

    /// Move to a byte offset, clamped to a grapheme boundary. `extend` keeps
    /// the anchor, growing or shrinking the selection.
    pub fn set_caret(&mut self, buffer: &EditorBuffer, position: usize, extend: bool) {
        let text = buffer.text();
        self.move_to(self.caret_for(text), floor_boundary(text, position), extend);
    }

    /// Select the entire buffer, with the caret at the end.
    pub fn select_all(&mut self, buffer: &EditorBuffer) {
        self.set_selection(Caret {
            anchor: 0,
            position: buffer.text().len(),
        });
    }

    /// Apply a logical motion. A left or right motion without `extend`
    /// collapses the selection to that edge before it can move past it.
    pub fn move_caret(&mut self, buffer: &EditorBuffer, motion: EditorMotion, extend: bool) {
        let text = buffer.text();
        let caret = self.caret_for(text);
        let selection = if extend { None } else { caret.selection() };
        let position = match (motion, selection) {
            (EditorMotion::Left | EditorMotion::WordLeft, Some(range)) => range.start,
            (EditorMotion::Right | EditorMotion::WordRight, Some(range)) => range.end,
            _ => motion.target(text, caret.position),
        };
        self.move_to(caret, position, extend);
    }

    /// Insert text or replace the selection, returning whether the text changed.
    /// Normalize CRLF and CR to LF and discard controls other than LF and tab.
    pub fn insert(&mut self, buffer: &mut EditorBuffer, text: &str) -> bool {
        self.insert_normalized(buffer, &normalize(text.to_owned()))
    }

    pub(super) fn insert_normalized(&mut self, buffer: &mut EditorBuffer, text: &str) -> bool {
        let caret = self.caret_for(buffer.text());
        self.replace(buffer, caret, caret.range(), text)
    }

    /// Delete the grapheme before the caret or the selection.
    pub fn delete_backward(&mut self, buffer: &mut EditorBuffer) -> bool {
        self.delete(buffer, EditorMotion::Left)
    }

    /// Delete the grapheme after the caret or the selection.
    pub fn delete_forward(&mut self, buffer: &mut EditorBuffer) -> bool {
        self.delete(buffer, EditorMotion::Right)
    }

    /// Delete to the start of the previous word or delete the selection.
    pub fn delete_word_backward(&mut self, buffer: &mut EditorBuffer) -> bool {
        self.delete(buffer, EditorMotion::WordLeft)
    }

    /// Delete to the end of the next word or delete the selection.
    pub fn delete_word_forward(&mut self, buffer: &mut EditorBuffer) -> bool {
        self.delete(buffer, EditorMotion::WordRight)
    }

    /// Undo the last edit and restore its previous selection in this view.
    /// Returns whether there was an edit to undo.
    pub fn undo(&mut self, buffer: &mut EditorBuffer) -> bool {
        self.history(buffer, false)
    }

    /// Redo the last undone edit and restore its resulting caret in this view.
    /// Returns whether there was an edit to redo.
    pub fn redo(&mut self, buffer: &mut EditorBuffer) -> bool {
        self.history(buffer, true)
    }

    /// Lay out and reveal the visible rows at `(width, height)` in cells.
    /// Each dimension has a minimum of one for navigation and wrapping.
    pub fn viewport<'a>(
        &mut self,
        buffer: &'a mut EditorBuffer,
        size: (usize, usize),
    ) -> EditorViewport<'a> {
        let caret = self.caret_for(buffer.text());
        let (width, height) = size;
        let (text, rows) = buffer.layout(width);
        let row = self.reveal(rows, height, caret.position);
        let end = self
            .top
            .saturating_add(height.max(1))
            .min(rows.ranges.len());
        EditorViewport {
            text,
            first_row: self.top,
            rows: &rows.ranges[self.top..end],
            caret: (self.top..end)
                .contains(&row)
                .then(|| (row - self.top, rows.column_at(text, row, caret.position))),
            selection: caret.selection(),
        }
    }

    /// Move by a signed number of wrapped rows at `(width, height)` in cells.
    /// Preserve the preferred column across repeated vertical moves.
    pub fn move_rows(
        &mut self,
        buffer: &mut EditorBuffer,
        distance: isize,
        size: (usize, usize),
        extend: bool,
    ) {
        let caret = self.caret_for(buffer.text());
        let (text, rows) = buffer.layout(size.0);
        let row = self.reveal(rows, size.1, caret.position);
        let column = self
            .preferred_column
            .unwrap_or_else(|| rows.column_at(text, row, caret.position));
        let target = row
            .saturating_add_signed(distance)
            .min(rows.ranges.len() - 1);
        self.move_to(caret, rows.hit(text, target, column), extend);
        self.preferred_column = Some(column);
    }

    /// Place the caret at a zero-based viewport row and column. All cells of
    /// a wide grapheme hit its start. Clicking below the text hits its end.
    pub fn place_caret(
        &mut self,
        buffer: &mut EditorBuffer,
        row: usize,
        column: usize,
        size: (usize, usize),
        extend: bool,
    ) {
        let caret = self.caret_for(buffer.text());
        let (text, rows) = buffer.layout(size.0);
        self.reveal(rows, size.1, caret.position);
        let row = self.top + row.min(size.1.saturating_sub(1));
        self.move_to(caret, rows.hit(text, row, column), extend);
    }

    /// Scroll the viewport by a signed number of wrapped rows without moving
    /// the caret. Returns whether the text is taller than the viewport.
    pub fn scroll_rows(
        &mut self,
        buffer: &mut EditorBuffer,
        distance: isize,
        size: (usize, usize),
    ) -> bool {
        let caret = self.caret_for(buffer.text());
        let (_, rows) = buffer.layout(size.0);
        self.reveal(rows, size.1, caret.position);
        let limit = rows.ranges.len().saturating_sub(size.1.max(1));
        if limit == 0 {
            return false;
        }
        self.follow = false;
        self.top = self.top.saturating_add_signed(distance).min(limit);
        true
    }

    fn caret_for(&self, text: &str) -> Caret {
        let position = floor_boundary(text, self.caret.position);
        let anchor = if self.caret.anchor == self.caret.position {
            position
        } else {
            floor_boundary(text, self.caret.anchor)
        };
        Caret { anchor, position }
    }

    fn reveal(&mut self, rows: &Rows, height: usize, position: usize) -> usize {
        let row = rows.row_at(position);
        let height = height.max(1);
        self.top = self.top.min(rows.ranges.len().saturating_sub(height));
        if self.follow {
            self.top = self.top.clamp((row + 1).saturating_sub(height), row);
        }
        row
    }

    fn move_to(&mut self, caret: Caret, position: usize, extend: bool) {
        self.set_selection(Caret {
            anchor: if extend { caret.anchor } else { position },
            position,
        });
    }

    fn set_selection(&mut self, caret: Caret) {
        self.caret = caret;
        self.preferred_column = None;
        self.follow = true;
    }

    fn delete(&mut self, buffer: &mut EditorBuffer, motion: EditorMotion) -> bool {
        let text = buffer.text();
        let caret = self.caret_for(text);
        let range = caret.selection().unwrap_or_else(|| {
            let target = motion.target(text, caret.position);
            caret.position.min(target)..caret.position.max(target)
        });
        self.replace(buffer, caret, range, "")
    }

    fn replace(
        &mut self,
        buffer: &mut EditorBuffer,
        before: Caret,
        range: Range<usize>,
        inserted: &str,
    ) -> bool {
        let (changed, after) = buffer.replace(range, inserted, before);
        self.set_selection(after);
        changed
    }

    fn history(&mut self, buffer: &mut EditorBuffer, redo: bool) -> bool {
        let Some(caret) = buffer.history(redo) else {
            return false;
        };
        self.set_selection(caret);
        true
    }
}

impl EditorMotion {
    fn target(self, text: &str, at: usize) -> usize {
        match self {
            Self::Left => text[..at]
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(i, _)| i),
            Self::Right => at + text[at..].graphemes(true).next().map_or(0, str::len),
            Self::WordLeft => word_start(text, at),
            Self::WordRight => word_end(text, at),
            Self::LineStart => text[..at].rfind('\n').map_or(0, |i| i + 1),
            Self::LineEnd => text[at..].find('\n').map_or(text.len(), |i| at + i),
            Self::DocumentStart => 0,
            Self::DocumentEnd => text.len(),
        }
    }
}

fn floor_boundary(text: &str, position: usize) -> usize {
    let position = text.floor_char_boundary(position);
    let mut cursor = GraphemeCursor::new(position, text.len(), true);
    // The cursor has the whole string, so it never needs another chunk.
    if cursor.is_boundary(text, 0).expect("complete text") {
        position
    } else {
        cursor
            .prev_boundary(text, 0)
            .expect("complete text")
            .unwrap_or(0)
    }
}

// A word is a run of graphemes whose first character is alphanumeric or an
// underscore. This keeps a base and its combining marks in the same word.
fn word_grapheme(grapheme: &str) -> bool {
    grapheme
        .chars()
        .next()
        .is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
}

// Skip separators first, then the run of word graphemes. The caret stays put
// when no word remains in that direction.
fn word_start(text: &str, at: usize) -> usize {
    let mut start = at;
    let mut in_word = false;
    for (index, grapheme) in text[..at].grapheme_indices(true).rev() {
        if word_grapheme(grapheme) {
            in_word = true;
            start = index;
        } else if in_word {
            break;
        }
    }
    start
}

fn word_end(text: &str, at: usize) -> usize {
    let mut end = at;
    let mut in_word = false;
    for (index, grapheme) in text[at..].grapheme_indices(true) {
        if word_grapheme(grapheme) {
            in_word = true;
            end = at + index + grapheme.len();
        } else if in_word {
            break;
        }
    }
    end
}

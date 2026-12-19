//! The shared draft and its undo and redo history.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use super::layout::Rows;

/// The text and edit history shared by one or more [`super::EditorView`]s.
/// Apply edits through the active view to record its selection with the edit.
/// The buffer caches the most recently requested wrap width.
pub struct EditorBuffer {
    text: String,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    rows: Rows,
}

#[derive(Clone, Copy)]
pub(super) struct Caret {
    pub(super) anchor: usize,
    pub(super) position: usize,
}

impl Caret {
    pub(super) fn at(position: usize) -> Self {
        Self {
            anchor: position,
            position,
        }
    }

    pub(super) fn range(self) -> Range<usize> {
        self.anchor.min(self.position)..self.anchor.max(self.position)
    }

    pub(super) fn selection(self) -> Option<Range<usize>> {
        let range = self.range();
        (!range.is_empty()).then_some(range)
    }
}

// The changed byte spans can end inside a grapheme after the splice, for
// example when a combining mark joins the previous character.
struct Edit {
    start: usize,
    removed: String,
    inserted: String,
    before: Caret,
    after: Caret,
}

pub(super) fn normalize(mut text: String) -> String {
    if text.contains('\r') {
        text = text.replace("\r\n", "\n").replace('\r', "\n");
    }
    text.retain(|ch| matches!(ch, '\n' | '\t') || !ch.is_control());
    text
}

impl EditorBuffer {
    /// Start with an empty edit history. Normalize CRLF and CR to LF and
    /// discard controls other than LF and tab.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: normalize(text.into()),
            undo: Vec::new(),
            redo: Vec::new(),
            rows: Rows::default(),
        }
    }

    /// The complete text without soft line breaks.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether an edit is waiting to be undone.
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Whether an undone edit is waiting to be redone.
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub(super) fn layout(&mut self, width: usize) -> (&str, &Rows) {
        self.rows.reflow(&self.text, width);
        (&self.text, &self.rows)
    }

    pub(super) fn replace(
        &mut self,
        range: Range<usize>,
        inserted: &str,
        before: Caret,
    ) -> (bool, Caret) {
        let end = range.start + inserted.len();
        if &self.text[range.clone()] == inserted {
            return (false, Caret::at(end));
        }
        let removed = self.text[range.clone()].to_owned();
        let start = range.start;
        self.splice(range, inserted);
        // Joining lines or inserting a joiner can merge clusters across the
        // splice. Advance to the first whole-grapheme boundary at or after it.
        let position = if end == self.text.len() {
            end
        } else {
            self.text
                .grapheme_indices(true)
                .find(|(i, _)| *i >= end)
                .map_or(self.text.len(), |(i, _)| i)
        };
        let after = Caret::at(position);
        self.undo.push(Edit {
            start,
            removed,
            inserted: inserted.into(),
            before,
            after,
        });
        self.redo.clear();
        (true, after)
    }

    pub(super) fn history(&mut self, redo: bool) -> Option<Caret> {
        let edit = if redo {
            self.redo.pop()
        } else {
            self.undo.pop()
        }?;
        let (old, new, caret) = if redo {
            (&edit.removed, &edit.inserted, edit.after)
        } else {
            (&edit.inserted, &edit.removed, edit.before)
        };
        self.splice(edit.start..edit.start + old.len(), new);
        if redo {
            self.undo.push(edit);
        } else {
            self.redo.push(edit);
        }
        Some(caret)
    }

    fn splice(&mut self, range: Range<usize>, inserted: &str) {
        self.text.replace_range(range, inserted);
        self.rows.invalidate();
    }
}

//! A multiline text editor for [`crate::Widget::component`].

use std::ops::Range;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{Frame, layout::Rect};
use unicode_segmentation::UnicodeSegmentation;

use crate::{Component, ComponentContext, Dispatch, PanelEvent, text::grapheme_width};

/// A soft-wrapping editor. Mount with `Widget::component("draft", Editor::new(""))`.
///
/// Enter inserts a newline. Ctrl+Enter submits the entire draft without clearing it.
/// Each edit (including a multiline paste) emits one [`PanelEvent::Changed`].
/// Ctrl+Z undoes an edit and Ctrl+Y or Ctrl+Shift+Z redoes it.
///
/// Arrows move by grapheme or display row, Ctrl+Left/Right by word, Page Up/Down
/// by viewport, and Home/End to the logical line boundaries (document boundaries
/// with Ctrl). Hold Shift to extend the selection, drag with the left button, or
/// press Ctrl+A to select all. Ctrl+Backspace and Ctrl+Delete remove a word.
/// Scrolling the wheel leaves the caret in place until the next edit or movement.
pub struct Editor {
    text: String,
    caret: Caret,
    preferred_column: Option<usize>,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    rows: Vec<Range<usize>>,
    width: usize,
    top: usize,
    follow: bool,
}

#[derive(Clone, Copy)]
struct Caret {
    anchor: usize,
    position: usize,
}

impl Caret {
    fn at(position: usize) -> Self {
        Self {
            anchor: position,
            position,
        }
    }

    fn range(self) -> Range<usize> {
        self.anchor.min(self.position)..self.anchor.max(self.position)
    }
}

// Store only the changed bytes. Their boundaries may lie inside a grapheme after
// an edit, for example when a combining mark joins the previous character.
struct Edit {
    start: usize,
    removed: String,
    inserted: String,
    before: Caret,
    after: Caret,
}

fn normalize(mut text: String) -> String {
    if text.contains('\r') {
        text = text.replace("\r\n", "\n").replace('\r', "\n");
    }
    text.retain(|ch| matches!(ch, '\n' | '\t') || !ch.is_control());
    text
}

// A word is a run of graphemes whose first character is alphanumeric or an
// underscore. The first character decides so a grapheme that joins a base with
// combining marks stays one word character instead of splitting the cluster.
fn word_grapheme(grapheme: &str) -> bool {
    grapheme
        .chars()
        .next()
        .is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
}

// A narrow viewport still needs a visible, addressable cell for each cluster.
fn display(grapheme: &str, width: usize) -> (&str, usize) {
    let cells = grapheme_width(grapheme);
    if grapheme == "\t" {
        let spaces = cells.min(width);
        (&"   "[..spaces], spaces)
    } else if cells == 0 || cells > width {
        ("�", 1)
    } else {
        (grapheme, cells)
    }
}

impl Editor {
    /// Start with the caret at the end. Initial text and paste normalize CRLF
    /// and CR to LF and discard control characters other than LF and tab.
    pub fn new(text: impl Into<String>) -> Self {
        let text = normalize(text.into());
        Self {
            caret: Caret::at(text.len()),
            text,
            preferred_column: None,
            undo: Vec::new(),
            redo: Vec::new(),
            rows: Vec::new(),
            width: 0,
            top: 0,
            follow: true,
        }
    }

    /// The complete draft, without soft line breaks.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The selected UTF-8 byte range in [`Self::text`], in document order.
    pub fn selection(&self) -> Option<Range<usize>> {
        let range = self.caret.range();
        (!range.is_empty()).then_some(range)
    }

    /// The caret's UTF-8 byte offset in [`Self::text`].
    pub fn caret(&self) -> usize {
        self.caret.position
    }

    // The operations below let a view that paints its own rows keep the buffer,
    // the selection and the undo history this editor owns. Moves update the
    // caret and selection; edits return whether the text changed, which is when
    // the host reports a change.

    /// Move the caret to `position`, clamped to a grapheme boundary. `extend`
    /// keeps the anchor, so the move grows or shrinks the selection.
    pub fn set_caret(&mut self, position: usize, extend: bool) {
        let position = position.min(self.text.len());
        let mut boundary = 0;
        for (index, grapheme) in self.text.grapheme_indices(true) {
            if index > position {
                break;
            }
            boundary = if index + grapheme.len() <= position {
                index + grapheme.len()
            } else {
                index
            };
        }
        self.move_to(boundary, extend);
    }

    /// Move the caret to the start of the previous word. Without `extend` a
    /// selection collapses to its start instead of moving past it.
    pub fn move_word_left(&mut self, extend: bool) {
        let position = if extend {
            self.word_start()
        } else {
            self.selection()
                .map_or_else(|| self.word_start(), |range| range.start)
        };
        self.move_to(position, extend);
    }

    /// Move the caret to the end of the next word. Without `extend` a selection
    /// collapses to its end instead of moving past it.
    pub fn move_word_right(&mut self, extend: bool) {
        let position = if extend {
            self.word_end()
        } else {
            self.selection()
                .map_or_else(|| self.word_end(), |range| range.end)
        };
        self.move_to(position, extend);
    }

    /// Insert `text` at the caret, replacing the selection.
    pub fn insert(&mut self, text: &str) -> bool {
        let range = self.caret.range();
        self.replace(range, &normalize(text.to_owned()))
    }

    /// Delete the grapheme or the selection before the caret.
    pub fn delete_backward(&mut self) -> bool {
        let range = self
            .selection()
            .unwrap_or_else(|| self.adjacent(false)..self.caret.position);
        self.replace(range, "")
    }

    /// Delete the grapheme or the selection after the caret.
    pub fn delete_forward(&mut self) -> bool {
        let range = self
            .selection()
            .unwrap_or_else(|| self.caret.position..self.adjacent(true));
        self.replace(range, "")
    }

    // The word deletions take the same replace path as the grapheme deletions,
    // so a selection is replaced and the whole deletion is one undoable edit.
    /// Delete to the start of the previous word, or replace the selection.
    /// Reports whether the text changed.
    pub fn delete_word_backward(&mut self) -> bool {
        let range = self
            .selection()
            .unwrap_or_else(|| self.word_start()..self.caret.position);
        self.replace(range, "")
    }

    /// Delete to the end of the next word, or replace the selection. Reports
    /// whether the text changed.
    pub fn delete_word_forward(&mut self) -> bool {
        let range = self
            .selection()
            .unwrap_or_else(|| self.caret.position..self.word_end());
        self.replace(range, "")
    }

    /// Whether an edit is waiting to be undone.
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Whether an undone edit is waiting to be redone.
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Undo the last edit, reporting whether anything was undone.
    pub fn undo(&mut self) -> bool {
        self.history(false)
    }

    /// Redo the last undone edit, reporting whether anything was redone.
    pub fn redo(&mut self) -> bool {
        self.history(true)
    }

    /// Select the whole draft with the caret at its end.
    pub fn select_all(&mut self) {
        self.caret.anchor = 0;
        self.move_to(self.text.len(), true);
    }

    fn move_to(&mut self, position: usize, extend: bool) {
        if !extend {
            self.caret.anchor = position;
        }
        self.caret.position = position;
        self.preferred_column = None;
        self.follow = true;
    }

    fn replace(&mut self, range: Range<usize>, inserted: &str) -> bool {
        let end = range.start + inserted.len();
        if &self.text[range.clone()] == inserted {
            self.move_to(end, false);
            return false;
        }
        let before = self.caret;
        let removed = self.text[range.clone()].to_owned();
        self.text.replace_range(range.clone(), inserted);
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
        self.move_to(position, false);
        self.undo.push(Edit {
            start: range.start,
            removed,
            inserted: inserted.into(),
            before,
            after: self.caret,
        });
        self.redo.clear();
        true
    }

    fn history(&mut self, redo: bool) -> bool {
        let (from, to) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        let Some(edit) = from.pop() else { return false };
        let (old, new, caret) = if redo {
            (&edit.removed, &edit.inserted, edit.after)
        } else {
            (&edit.inserted, &edit.removed, edit.before)
        };
        self.text
            .replace_range(edit.start..edit.start + old.len(), new);
        self.caret = caret;
        self.preferred_column = None;
        self.follow = true;
        to.push(edit);
        true
    }

    fn adjacent(&self, forward: bool) -> usize {
        let at = self.caret.position;
        if forward {
            at + self.text[at..].graphemes(true).next().map_or(0, str::len)
        } else {
            self.text[..at]
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(i, _)| i)
        }
    }

    // A word boundary on either side of the caret: separators are skipped first,
    // then the run of word graphemes, so no step ever stops inside a word or a
    // cluster. The caret stays put when no word remains in that direction.
    fn word_start(&self) -> usize {
        let at = self.caret.position;
        let mut start = at;
        let mut in_word = false;
        for (index, grapheme) in self.text[..at].grapheme_indices(true).rev() {
            if word_grapheme(grapheme) {
                in_word = true;
                start = index;
            } else if in_word {
                break;
            }
        }
        start
    }

    fn word_end(&self) -> usize {
        let at = self.caret.position;
        let mut end = at;
        let mut in_word = false;
        for (index, grapheme) in self.text[at..].grapheme_indices(true) {
            if word_grapheme(grapheme) {
                in_word = true;
                end = at + index + grapheme.len();
            } else if in_word {
                break;
            }
        }
        end
    }

    // Painting, hit testing and vertical movement share the same visual rows.
    // A soft break belongs to the following row, a newline to the preceding one.
    fn layout(&mut self, area: Rect) -> usize {
        let width = usize::from(area.width.max(1));
        if self.rows.is_empty() || self.width != width {
            self.width = width;
            self.rows.clear();
            let mut start = 0;
            let mut column = 0;
            for (index, g) in self.text.grapheme_indices(true) {
                if g == "\n" {
                    self.rows.push(start..index);
                    start = index + 1;
                    column = 0;
                    continue;
                }
                let cells = display(g, width).1;
                if column + cells > width {
                    self.rows.push(start..index);
                    start = index;
                    column = 0;
                }
                column += cells;
            }
            self.rows.push(start..self.text.len());
        }
        let row = self
            .rows
            .partition_point(|r| r.start <= self.caret.position)
            - 1;
        let height = usize::from(area.height.max(1));
        self.top = self.top.min(self.rows.len().saturating_sub(height));
        if self.follow {
            self.top = self.top.clamp((row + 1).saturating_sub(height), row);
        }
        row
    }

    fn column(&self, row: usize) -> usize {
        self.text[self.rows[row].start..self.caret.position]
            .graphemes(true)
            .map(|g| display(g, self.width).1)
            .sum()
    }

    fn hit(&self, row: usize, column: usize) -> usize {
        let Some(range) = self.rows.get(row) else {
            return self.text.len();
        };
        let mut x = 0;
        let mut last = range.start;
        for (index, g) in self.text[range.clone()].grapheme_indices(true) {
            last = range.start + index;
            x += display(g, self.width).1;
            if column < x {
                return last;
            }
        }
        if self
            .rows
            .get(row + 1)
            .is_some_and(|next| next.start == range.end)
        {
            last
        } else {
            range.end
        }
    }

    fn navigate(&mut self, code: KeyCode, modifiers: KeyModifiers, area: Rect) -> bool {
        let extend = modifiers.contains(KeyModifiers::SHIFT);
        let ctrl = modifiers.contains(KeyModifiers::CONTROL);
        let at = self.caret.position;
        let position = match code {
            KeyCode::Home if ctrl => 0,
            KeyCode::End if ctrl => self.text.len(),
            // Guarded Ctrl arms must precede the plain Ctrl fallback below.
            KeyCode::Left | KeyCode::Right if ctrl => {
                if code == KeyCode::Right {
                    self.move_word_right(extend);
                } else {
                    self.move_word_left(extend);
                }
                return true;
            }
            _ if ctrl => return false,
            KeyCode::Home => self.text[..at].rfind('\n').map_or(0, |i| i + 1),
            KeyCode::End => self.text[at..]
                .find('\n')
                .map_or(self.text.len(), |i| at + i),
            KeyCode::Left | KeyCode::Right => {
                let forward = code == KeyCode::Right;
                if !extend && let Some(range) = self.selection() {
                    if forward { range.end } else { range.start }
                } else {
                    self.adjacent(forward)
                }
            }
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {
                let row = self.layout(area);
                let column = self.preferred_column.unwrap_or_else(|| self.column(row));
                let page = usize::from(area.height.max(1));
                let target = match code {
                    KeyCode::Up => row.saturating_sub(1),
                    KeyCode::Down => row + 1,
                    KeyCode::PageUp => row.saturating_sub(page),
                    _ => row + page,
                }
                .min(self.rows.len() - 1);
                self.move_to(self.hit(target, column), extend);
                self.preferred_column = Some(column);
                return true;
            }
            _ => return false,
        };
        self.move_to(position, extend);
        true
    }

    fn mouse(&mut self, mouse: MouseEvent, area: Rect) -> Dispatch {
        if !area.contains((mouse.column, mouse.row).into()) {
            return Dispatch::Ignored;
        }
        self.layout(area);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left) => {
                let extend = mouse.modifiers.contains(KeyModifiers::SHIFT)
                    || mouse.kind == MouseEventKind::Drag(MouseButton::Left);
                let row = self.top + usize::from(mouse.row - area.y);
                self.move_to(self.hit(row, usize::from(mouse.column - area.x)), extend);
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let limit = self.rows.len().saturating_sub(usize::from(area.height));
                if limit == 0 {
                    return Dispatch::Ignored;
                }
                self.follow = false;
                self.top = if mouse.kind == MouseEventKind::ScrollUp {
                    self.top.saturating_sub(3)
                } else {
                    (self.top + 3).min(limit)
                };
            }
            _ => return Dispatch::Ignored,
        }
        Dispatch::Handled
    }
}

impl Component for Editor {
    fn event(&mut self, event: &Event, cx: &ComponentContext<'_>) -> Dispatch {
        let changed = match event {
            Event::Mouse(mouse) => return self.mouse(*mouse, cx.area),
            _ if !cx.focused => return Dispatch::Ignored,
            Event::Paste(text) => {
                let text = normalize(text.clone());
                !text.is_empty() && self.replace(self.caret.range(), &text)
            }
            Event::Key(KeyEvent {
                code,
                modifiers,
                kind,
                ..
            }) if *kind != KeyEventKind::Release
                && (KeyModifiers::CONTROL | KeyModifiers::SHIFT).contains(*modifiers) =>
            {
                let ctrl = modifiers.contains(KeyModifiers::CONTROL);
                let shift = modifiers.contains(KeyModifiers::SHIFT);
                match *code {
                    KeyCode::Enter if ctrl && !shift => {
                        return Dispatch::Event(PanelEvent::Submitted {
                            id: cx.id.to_owned(),
                            value: self.text.clone(),
                        });
                    }
                    KeyCode::Char('a' | 'A') if ctrl && !shift => {
                        self.caret.anchor = 0;
                        self.move_to(self.text.len(), true);
                        false
                    }
                    KeyCode::Char('z' | 'Z') if ctrl => self.history(shift),
                    KeyCode::Char('y' | 'Y') if ctrl && !shift => self.history(true),
                    KeyCode::Enter if !ctrl => self.replace(self.caret.range(), "\n"),
                    KeyCode::Char(ch) if !ctrl && !ch.is_control() => {
                        self.replace(self.caret.range(), ch.encode_utf8(&mut [0; 4]))
                    }
                    KeyCode::Backspace | KeyCode::Delete if !ctrl && !shift => {
                        let range = self.selection().unwrap_or_else(|| {
                            let at = self.caret.position;
                            if *code == KeyCode::Delete {
                                at..self.adjacent(true)
                            } else {
                                self.adjacent(false)..at
                            }
                        });
                        self.replace(range, "")
                    }
                    KeyCode::Backspace if ctrl => self.delete_word_backward(),
                    KeyCode::Delete if ctrl => self.delete_word_forward(),
                    _ if self.navigate(*code, *modifiers, cx.area) => false,
                    _ => return Dispatch::Ignored,
                }
            }
            _ => return Dispatch::Ignored,
        };
        if !changed {
            return Dispatch::Handled;
        }
        self.rows.clear();
        Dispatch::Event(PanelEvent::Changed {
            id: cx.id.to_owned(),
            value: self.text.clone(),
        })
    }

    fn render(&mut self, frame: &mut Frame<'_>, cx: &ComponentContext<'_>) {
        let area = cx.area;
        if area.is_empty() {
            return;
        }
        let caret_row = self.layout(area);
        let selection = self.caret.range();
        let buffer = frame.buffer_mut();
        buffer.set_style(area, cx.style);
        for (y, range) in (area.y..area.bottom()).zip(&self.rows[self.top..]) {
            let mut x = area.x;
            for (index, g) in self.text[range.clone()].grapheme_indices(true) {
                let (symbol, width) = display(g, self.width);
                let style = if selection.contains(&(range.start + index)) {
                    cx.style.patch(cx.highlight)
                } else {
                    cx.style
                };
                buffer.set_stringn(x, y, symbol, width, style);
                x += width as u16;
            }
            if x < area.right()
                && selection.contains(&range.end)
                && self.text[range.end..].starts_with('\n')
            {
                buffer[(x, y)].set_style(cx.highlight);
            }
        }
        if cx.focused && (self.top..self.top + usize::from(area.height)).contains(&caret_row) {
            let x = self.column(caret_row).min(self.width - 1) as u16;
            frame.set_cursor_position((area.x + x, area.y + (caret_row - self.top) as u16));
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{
        Terminal,
        backend::TestBackend,
        layout::Position,
        style::{Color, Style},
    };

    use super::*;

    fn context() -> ComponentContext<'static> {
        ComponentContext {
            id: "draft",
            area: Rect::new(2, 1, 4, 2),
            content_offset: 0,
            focused: true,
            style: Style::default(),
            highlight: Style::default().bg(Color::Blue),
        }
    }

    fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }

    fn press(editor: &mut Editor, code: KeyCode, modifiers: KeyModifiers) -> Dispatch {
        editor.event(&key(code, modifiers), &context())
    }

    fn changed(value: &str) -> Dispatch {
        Dispatch::Event(PanelEvent::Changed {
            id: "draft".into(),
            value: value.into(),
        })
    }

    #[test]
    fn paste_replaces_a_grapheme_selection_in_one_undoable_edit() {
        let mut panel =
            crate::Panel::new(crate::Widget::component("draft", Editor::new("ae\u{301}")));
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(
            panel.route(&key(KeyCode::Left, KeyModifiers::SHIFT)),
            Dispatch::Handled
        );
        assert_eq!(
            panel.route(&Event::Paste("b\r\nc".into())),
            changed("ab\nc")
        );
        assert_eq!(
            panel.route(&key(KeyCode::Char('z'), ctrl)),
            changed("ae\u{301}")
        );
        let editor = panel.component::<Editor>("draft").unwrap();
        assert_eq!(&editor.text()[editor.selection().unwrap()], "e\u{301}");
        assert_eq!(
            panel.route(&key(KeyCode::Char('y'), ctrl)),
            changed("ab\nc")
        );
        assert_eq!(
            panel.route(&key(KeyCode::Enter, KeyModifiers::NONE)),
            changed("ab\nc\n")
        );
        assert_eq!(
            panel.route(&key(KeyCode::Enter, ctrl)),
            Dispatch::Event(PanelEvent::Submitted {
                id: "draft".into(),
                value: "ab\nc\n".into(),
            })
        );
        assert_eq!(
            panel.component::<Editor>("draft").unwrap().text(),
            "ab\nc\n"
        );
    }

    #[test]
    fn inserting_a_joiner_keeps_backspace_on_grapheme_boundaries() {
        let mut editor = Editor::new("a👩💻");
        let mut press = |code| editor.event(&key(code, KeyModifiers::NONE), &context());
        assert_eq!(press(KeyCode::Left), Dispatch::Handled);
        assert_eq!(press(KeyCode::Char('\u{200d}')), changed("a👩‍💻"));
        assert_eq!(press(KeyCode::Backspace), changed("a"));
    }

    #[test]
    fn wrapped_rows_share_mouse_selection_and_terminal_cursor_geometry() {
        let mut editor = Editor::new("a界bcde\nx\nend");
        let mut cx = context();
        let mut terminal = Terminal::new(TestBackend::new(10, 4)).unwrap();
        let mouse = |kind, column, row| {
            Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        terminal.draw(|frame| editor.render(frame, &cx)).unwrap();
        assert_eq!(terminal.backend().cursor_position(), Position::new(5, 2));
        assert_eq!(
            editor.event(&mouse(MouseEventKind::ScrollUp, 2, 1), &cx),
            Dispatch::Handled
        );
        terminal.draw(|frame| editor.render(frame, &cx)).unwrap();
        assert!(!terminal.backend().cursor_visible());
        assert_eq!(terminal.backend().buffer()[(3, 1)].symbol(), "界");
        for (kind, x, y) in [
            (MouseEventKind::Down(MouseButton::Left), 4, 1),
            (MouseEventKind::Drag(MouseButton::Left), 3, 2),
        ] {
            assert_eq!(editor.event(&mouse(kind, x, y), &cx), Dispatch::Handled);
        }
        assert_eq!(&editor.text()[editor.selection().unwrap()], "界bc");
        cx.area.width = 7;
        terminal.draw(|frame| editor.render(frame, &cx)).unwrap();
        assert_eq!(terminal.backend().buffer()[(6, 1)].bg, Color::Blue);
        assert_eq!(terminal.backend().cursor_position(), Position::new(7, 1));
        for _ in 0..2 {
            assert_eq!(
                editor.event(&key(KeyCode::Down, KeyModifiers::NONE), &cx),
                Dispatch::Handled
            );
        }
        assert_eq!(
            editor.event(&key(KeyCode::Char('!'), KeyModifiers::NONE), &cx),
            changed("a界bcde\nx\nend!")
        );
    }

    // A view that paints its own rows keeps the buffer this editor owns.
    #[test]
    fn a_custom_view_drives_the_edits_and_undo_history() {
        let mut editor = Editor::new("abc");
        assert!(editor.insert("界def"));
        assert_eq!(editor.text(), "abc界def");
        assert_eq!(editor.caret(), 9);

        // Undo restores the text and the caret the edit started from.
        assert!(editor.undo());
        assert_eq!(editor.text(), "abc");
        assert_eq!(editor.caret(), 3);

        assert!(editor.redo());
        assert_eq!(editor.text(), "abc界def");

        // The caret lands on a grapheme boundary, never inside a wide character.
        editor.set_caret(4, false);
        assert_eq!(editor.caret(), 3);
        assert_eq!(editor.selection(), None);
        // The end of the draft is a boundary, not the start of its last grapheme.
        editor.set_caret(usize::MAX, false);
        assert_eq!(editor.caret(), editor.text().len());
        editor.set_caret(3, false);

        assert!(editor.delete_forward());
        assert_eq!(editor.text(), "abcdef");
        assert!(editor.delete_backward());
        assert_eq!(editor.text(), "abdef");

        editor.select_all();
        assert_eq!(editor.selection(), Some(0..5));
        assert!(editor.insert("x"));
        assert_eq!(editor.text(), "x");
        assert_eq!(editor.selection(), None);
    }

    #[test]
    fn word_moves_cross_punctuation_and_extend_the_selection() {
        let mut editor = Editor::new("alpha beta,\ngamma");
        editor.move_word_left(false);
        assert_eq!(editor.caret(), 12);
        editor.move_word_left(false);
        assert_eq!(editor.caret(), 6);

        editor.move_word_left(true);
        assert_eq!(editor.selection(), Some(0..6));
        assert_eq!(&editor.text()[editor.selection().unwrap()], "alpha ");

        // A move without extension collapses to the selection edge first.
        editor.move_word_right(false);
        assert_eq!(editor.caret(), 6);
        assert_eq!(editor.selection(), None);
        editor.move_word_right(false);
        assert_eq!(editor.caret(), 10);
        editor.move_word_right(false);
        assert_eq!(editor.caret(), 17);
        editor.move_word_right(false);
        assert_eq!(editor.caret(), 17);
    }

    #[test]
    fn word_deletions_replace_the_selection_and_undo_as_one_edit() {
        let mut editor = Editor::new("one two, three");
        assert!(editor.delete_word_backward());
        assert_eq!(editor.text(), "one two, ");
        assert_eq!(editor.caret(), 9);

        // The whole deletion is one undo step and restores the caret.
        assert!(editor.undo());
        assert_eq!(editor.text(), "one two, three");
        assert_eq!(editor.caret(), 14);
        assert_eq!(editor.selection(), None);

        editor.set_caret(0, false);
        assert!(editor.delete_word_forward());
        assert_eq!(editor.text(), " two, three");
        assert!(editor.undo());
        assert_eq!(editor.text(), "one two, three");
        assert_eq!(editor.caret(), 0);

        // A selection is replaced, not extended past, and undo restores it.
        editor.select_all();
        assert!(editor.delete_word_forward());
        assert_eq!(editor.text(), "");
        assert!(!editor.delete_word_forward());
        assert!(editor.undo());
        assert_eq!(editor.text(), "one two, three");
        assert_eq!(editor.selection(), Some(0..14));

        // Nothing left in either direction reports no change.
        editor.set_caret(0, false);
        assert!(!editor.delete_word_backward());
        let end = editor.text().len();
        editor.set_caret(end, false);
        assert!(!editor.delete_word_forward());
    }

    #[test]
    fn word_operations_keep_cjk_and_joined_graphemes_whole() {
        let mut editor = Editor::new("你好 世界");
        editor.move_word_left(false);
        assert_eq!(editor.caret(), 7);
        assert!(editor.delete_word_backward());
        assert_eq!(editor.text(), "世界");
        assert!(editor.undo());
        assert_eq!(editor.text(), "你好 世界");
        assert_eq!(editor.caret(), 7);

        // An unpunctuated CJK run is one word, so a word move spans all of it.
        let mut editor = Editor::new("你好世界");
        editor.set_caret(0, false);
        editor.move_word_right(true);
        assert_eq!(editor.selection(), Some(0..12));
        editor.move_word_left(false);
        assert_eq!(editor.caret(), 0);
        assert_eq!(editor.selection(), None);

        // A joined emoji separates words and is never split by word editing.
        let mut editor = Editor::new("a👩‍💻界");
        editor.move_word_left(false);
        assert_eq!(editor.caret(), 12);
        editor.move_word_right(false);
        assert_eq!(editor.caret(), 15);
        assert!(editor.delete_word_backward());
        assert_eq!(editor.text(), "a👩‍💻");
    }

    #[test]
    fn ctrl_arrows_move_by_word_across_spaces_punctuation_and_newlines() {
        let mut editor = Editor::new("alpha beta,\ngamma");
        let ctrl = KeyModifiers::CONTROL;
        for (code, caret) in [
            (KeyCode::Left, 12),
            (KeyCode::Left, 6),
            (KeyCode::Left, 0),
            (KeyCode::Left, 0),
            (KeyCode::Right, 5),
            (KeyCode::Right, 10),
            (KeyCode::Right, 17),
            (KeyCode::Right, 17),
        ] {
            assert_eq!(press(&mut editor, code, ctrl), Dispatch::Handled);
            assert_eq!(editor.caret(), caret);
        }
    }

    #[test]
    fn ctrl_shift_extends_by_word_and_a_plain_move_collapses_the_selection() {
        let mut editor = Editor::new("alpha beta, gamma");
        let ctrl = KeyModifiers::CONTROL;
        let shift = KeyModifiers::SHIFT;
        assert_eq!(
            press(&mut editor, KeyCode::Left, ctrl | shift),
            Dispatch::Handled
        );
        assert_eq!(editor.selection(), Some(12..17));
        assert_eq!(&editor.text()[editor.selection().unwrap()], "gamma");
        assert_eq!(
            press(&mut editor, KeyCode::Left, ctrl | shift),
            Dispatch::Handled
        );
        assert_eq!(&editor.text()[editor.selection().unwrap()], "beta, gamma");

        // A move without Shift collapses the selection to the direction's edge.
        assert_eq!(press(&mut editor, KeyCode::Right, ctrl), Dispatch::Handled);
        assert_eq!(editor.caret(), 17);
        assert_eq!(editor.selection(), None);
        assert_eq!(
            press(&mut editor, KeyCode::Left, ctrl | shift),
            Dispatch::Handled
        );
        assert_eq!(editor.selection(), Some(12..17));
        assert_eq!(press(&mut editor, KeyCode::Left, ctrl), Dispatch::Handled);
        assert_eq!(editor.caret(), 12);
        assert_eq!(editor.selection(), None);
    }

    #[test]
    fn ctrl_backspace_deletes_to_the_previous_word_start_as_one_edit() {
        let mut editor = Editor::new("one two, three");
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(
            press(&mut editor, KeyCode::Backspace, ctrl),
            changed("one two, ")
        );
        assert_eq!(editor.caret(), 9);

        // Undo restores the entire word deletion and the caret it started from.
        assert_eq!(
            press(&mut editor, KeyCode::Char('z'), ctrl),
            changed("one two, three")
        );
        assert_eq!(editor.caret(), 14);
        assert_eq!(
            press(&mut editor, KeyCode::Backspace, ctrl),
            changed("one two, ")
        );
        assert_eq!(
            press(&mut editor, KeyCode::Backspace, ctrl),
            changed("one ")
        );
        assert_eq!(press(&mut editor, KeyCode::Backspace, ctrl), changed(""));
        assert_eq!(
            press(&mut editor, KeyCode::Backspace, ctrl),
            Dispatch::Handled
        );

        // A selection is replaced instead of extending the deletion past it.
        let mut editor = Editor::new("one two three");
        editor.select_all();
        assert_eq!(press(&mut editor, KeyCode::Backspace, ctrl), changed(""));
        assert_eq!(
            press(&mut editor, KeyCode::Char('z'), ctrl),
            changed("one two three")
        );
        assert_eq!(editor.selection(), Some(0..13));
    }

    #[test]
    fn ctrl_delete_deletes_to_the_next_word_end_as_one_edit() {
        let mut editor = Editor::new("one two, three");
        editor.set_caret(0, false);
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(
            press(&mut editor, KeyCode::Delete, ctrl),
            changed(" two, three")
        );
        assert_eq!(
            press(&mut editor, KeyCode::Delete, ctrl),
            changed(", three")
        );
        assert_eq!(press(&mut editor, KeyCode::Delete, ctrl), changed(""));
        assert_eq!(press(&mut editor, KeyCode::Delete, ctrl), Dispatch::Handled);

        // A selection in either direction is replaced.
        let mut editor = Editor::new("one two three");
        assert_eq!(
            press(&mut editor, KeyCode::Left, ctrl | KeyModifiers::SHIFT),
            Dispatch::Handled
        );
        assert_eq!(editor.selection(), Some(8..13));
        assert_eq!(
            press(&mut editor, KeyCode::Delete, ctrl),
            changed("one two ")
        );
        assert_eq!(
            press(&mut editor, KeyCode::Char('z'), ctrl),
            changed("one two three")
        );
        assert_eq!(editor.selection(), Some(8..13));
    }

    #[test]
    fn ctrl_word_editing_keeps_cjk_and_joined_graphemes_whole() {
        let mut editor = Editor::new("你好 世界");
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(press(&mut editor, KeyCode::Left, ctrl), Dispatch::Handled);
        assert_eq!(editor.caret(), 7);
        assert_eq!(
            press(&mut editor, KeyCode::Backspace, ctrl),
            changed("世界")
        );
        assert_eq!(
            press(&mut editor, KeyCode::Backspace, ctrl),
            Dispatch::Handled
        );
        assert_eq!(press(&mut editor, KeyCode::Delete, ctrl), changed(""));

        // CJK graphemes are word characters, so an unpunctuated run is one word.
        let mut editor = Editor::new("你好世界");
        assert_eq!(press(&mut editor, KeyCode::Left, ctrl), Dispatch::Handled);
        assert_eq!(editor.caret(), 0);
        assert_eq!(press(&mut editor, KeyCode::Right, ctrl), Dispatch::Handled);
        assert_eq!(editor.caret(), 12);

        // A joined emoji separates words and is never split by word editing.
        let mut editor = Editor::new("a👩‍💻界");
        assert_eq!(press(&mut editor, KeyCode::Left, ctrl), Dispatch::Handled);
        assert_eq!(editor.caret(), 12);
        assert_eq!(press(&mut editor, KeyCode::Right, ctrl), Dispatch::Handled);
        assert_eq!(editor.caret(), 15);
        assert_eq!(press(&mut editor, KeyCode::Backspace, ctrl), changed("a👩‍💻"));
        assert_eq!(press(&mut editor, KeyCode::Backspace, ctrl), changed(""));
    }

    // A view that draws its own status row needs the history state up front.
    #[test]
    fn the_history_reports_whether_undo_and_redo_are_waiting() {
        let mut editor = Editor::new("");
        assert!(!editor.can_undo() && !editor.can_redo());
        assert!(editor.insert("draft"));
        assert!(editor.can_undo());
        assert!(!editor.can_redo());
        assert!(editor.undo());
        assert!(!editor.can_undo());
        assert!(editor.can_redo());
        assert!(editor.redo());
        assert!(editor.can_undo() && !editor.can_redo());
        assert!(editor.delete_backward());
        assert!(editor.can_undo());
    }
}

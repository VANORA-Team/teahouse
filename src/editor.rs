//! A multiline editor with reusable text, navigation, and layout.
//!
//! [`Editor`] includes default bindings and painting for a [`crate::Panel`]. An
//! application with its own view can drive [`EditorBuffer`] and [`EditorView`]
//! directly. Use [`EditorLayout`] when the application owns the draft and caret.

mod buffer;
mod layout;
mod view;

pub use buffer::EditorBuffer;
pub use layout::{EditorLayout, FullWidthCaret};
pub use view::{EditorMotion, EditorView, EditorViewport};

use std::ops::Range;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{Frame, layout::Rect};
use unicode_segmentation::UnicodeSegmentation;

use crate::{Component, ComponentContext, Dispatch, PanelEvent};

use self::{buffer::normalize, layout::display};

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
    buffer: EditorBuffer,
    view: EditorView,
}

impl Editor {
    /// Start with the caret at the end. Initial text and paste normalize CRLF
    /// and CR to LF and discard control characters other than LF and tab.
    pub fn new(text: impl Into<String>) -> Self {
        let buffer = EditorBuffer::new(text);
        let view = EditorView::new(buffer.text().len());
        Self { buffer, view }
    }

    /// The complete draft, without soft line breaks.
    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    /// The selected UTF-8 byte range in [`Self::text`], in document order.
    pub fn selection(&self) -> Option<Range<usize>> {
        self.view.selection(&self.buffer)
    }

    /// The caret's UTF-8 byte offset in [`Self::text`].
    pub fn caret(&self) -> usize {
        self.view.caret(&self.buffer)
    }

    /// Move the caret to `position`, clamped to a grapheme boundary. `extend`
    /// keeps the anchor, so the move grows or shrinks the selection.
    pub fn set_caret(&mut self, position: usize, extend: bool) {
        self.view.set_caret(&self.buffer, position, extend);
    }

    /// Move the caret to the start of the previous word. Without `extend` a
    /// selection collapses to its start instead of moving past it.
    pub fn move_word_left(&mut self, extend: bool) {
        self.view
            .move_caret(&self.buffer, EditorMotion::WordLeft, extend);
    }

    /// Move the caret to the end of the next word. Without `extend` a selection
    /// collapses to its end instead of moving past it.
    pub fn move_word_right(&mut self, extend: bool) {
        self.view
            .move_caret(&self.buffer, EditorMotion::WordRight, extend);
    }

    /// Insert `text` at the caret, replacing the selection.
    pub fn insert(&mut self, text: &str) -> bool {
        self.view.insert(&mut self.buffer, text)
    }

    /// Delete the grapheme or the selection before the caret.
    pub fn delete_backward(&mut self) -> bool {
        self.view.delete_backward(&mut self.buffer)
    }

    /// Delete the grapheme or the selection after the caret.
    pub fn delete_forward(&mut self) -> bool {
        self.view.delete_forward(&mut self.buffer)
    }

    /// Delete to the start of the previous word, or replace the selection.
    /// Reports whether the text changed.
    pub fn delete_word_backward(&mut self) -> bool {
        self.view.delete_word_backward(&mut self.buffer)
    }

    /// Delete to the end of the next word, or replace the selection. Reports
    /// whether the text changed.
    pub fn delete_word_forward(&mut self) -> bool {
        self.view.delete_word_forward(&mut self.buffer)
    }

    /// Whether an edit is waiting to be undone.
    pub fn can_undo(&self) -> bool {
        self.buffer.can_undo()
    }

    /// Whether an undone edit is waiting to be redone.
    pub fn can_redo(&self) -> bool {
        self.buffer.can_redo()
    }

    /// Undo the last edit, reporting whether anything was undone.
    pub fn undo(&mut self) -> bool {
        self.view.undo(&mut self.buffer)
    }

    /// Redo the last undone edit, reporting whether anything was redone.
    pub fn redo(&mut self) -> bool {
        self.view.redo(&mut self.buffer)
    }

    /// Select the whole draft with the caret at its end.
    pub fn select_all(&mut self) {
        self.view.select_all(&self.buffer);
    }

    fn navigate(&mut self, code: KeyCode, modifiers: KeyModifiers, area: Rect) -> bool {
        let extend = modifiers.contains(KeyModifiers::SHIFT);
        let ctrl = modifiers.contains(KeyModifiers::CONTROL);
        let motion = match (ctrl, code) {
            (true, KeyCode::Home) => EditorMotion::DocumentStart,
            (true, KeyCode::End) => EditorMotion::DocumentEnd,
            (true, KeyCode::Left) => EditorMotion::WordLeft,
            (true, KeyCode::Right) => EditorMotion::WordRight,
            (false, KeyCode::Home) => EditorMotion::LineStart,
            (false, KeyCode::End) => EditorMotion::LineEnd,
            (false, KeyCode::Left) => EditorMotion::Left,
            (false, KeyCode::Right) => EditorMotion::Right,
            (false, KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown) => {
                let page = isize::try_from(area.height.max(1)).expect("terminal height fits isize");
                let distance = match code {
                    KeyCode::Up => -1,
                    KeyCode::Down => 1,
                    KeyCode::PageUp => -page,
                    _ => page,
                };
                self.view
                    .move_rows(&mut self.buffer, distance, dimensions(area), extend);
                return true;
            }
            _ => return false,
        };
        self.view.move_caret(&self.buffer, motion, extend);
        true
    }

    fn mouse(&mut self, mouse: MouseEvent, area: Rect) -> Dispatch {
        if !area.contains((mouse.column, mouse.row).into()) {
            return Dispatch::Ignored;
        }
        let size = dimensions(area);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left) => {
                let extend = mouse.modifiers.contains(KeyModifiers::SHIFT)
                    || mouse.kind == MouseEventKind::Drag(MouseButton::Left);
                self.view.place_caret(
                    &mut self.buffer,
                    usize::from(mouse.row - area.y),
                    usize::from(mouse.column - area.x),
                    size,
                    extend,
                );
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let distance = if mouse.kind == MouseEventKind::ScrollUp {
                    -3
                } else {
                    3
                };
                if !self.view.scroll_rows(&mut self.buffer, distance, size) {
                    return Dispatch::Ignored;
                }
            }
            _ => return Dispatch::Ignored,
        }
        Dispatch::Handled
    }
}

fn dimensions(area: Rect) -> (usize, usize) {
    (usize::from(area.width), usize::from(area.height))
}

impl Component for Editor {
    fn event(&mut self, event: &Event, cx: &ComponentContext<'_>) -> Dispatch {
        let changed = match event {
            Event::Mouse(mouse) => return self.mouse(*mouse, cx.area),
            _ if !cx.focused => return Dispatch::Ignored,
            Event::Paste(text) => {
                let text = normalize(text.clone());
                !text.is_empty() && self.view.insert_normalized(&mut self.buffer, &text)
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
                            value: self.text().to_owned(),
                        });
                    }
                    KeyCode::Char('a' | 'A') if ctrl && !shift => {
                        self.select_all();
                        false
                    }
                    KeyCode::Char('z' | 'Z') if ctrl => {
                        if shift {
                            self.redo()
                        } else {
                            self.undo()
                        }
                    }
                    KeyCode::Char('y' | 'Y') if ctrl && !shift => self.redo(),
                    KeyCode::Enter if !ctrl => self.view.insert_normalized(&mut self.buffer, "\n"),
                    KeyCode::Char(ch) if !ctrl && !ch.is_control() => self
                        .view
                        .insert_normalized(&mut self.buffer, ch.encode_utf8(&mut [0; 4])),
                    KeyCode::Backspace if !ctrl && !shift => self.delete_backward(),
                    KeyCode::Delete if !ctrl && !shift => self.delete_forward(),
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
        Dispatch::Event(PanelEvent::Changed {
            id: cx.id.to_owned(),
            value: self.text().to_owned(),
        })
    }

    fn render(&mut self, frame: &mut Frame<'_>, cx: &ComponentContext<'_>) {
        let area = cx.area;
        if area.is_empty() {
            return;
        }
        let viewport = self.view.viewport(&mut self.buffer, dimensions(area));
        let selection = viewport.selection.unwrap_or(0..0);
        let width = usize::from(area.width);
        let buffer = frame.buffer_mut();
        buffer.set_style(area, cx.style);
        for (y, range) in (area.y..area.bottom()).zip(viewport.rows) {
            let mut x = area.x;
            for (index, g) in viewport.text[range.clone()].grapheme_indices(true) {
                let (symbol, cells) = display(g, width);
                let style = if selection.contains(&(range.start + index)) {
                    cx.style.patch(cx.highlight)
                } else {
                    cx.style
                };
                buffer.set_stringn(x, y, symbol, cells, style);
                x += cells as u16;
            }
            if x < area.right()
                && selection.contains(&range.end)
                && viewport.text[range.end..].starts_with('\n')
            {
                buffer[(x, y)].set_style(cx.highlight);
            }
        }
        if cx.focused
            && let Some((row, column)) = viewport.caret
        {
            let x = column.min(width - 1) as u16;
            frame.set_cursor_position((area.x + x, area.y + row as u16));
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

    #[test]
    fn host_edits_reflow_a_rendered_editor_at_the_same_width() {
        let mut editor = Editor::new("abcd");
        let cx = context();
        let mut terminal = Terminal::new(TestBackend::new(10, 4)).unwrap();
        terminal.draw(|frame| editor.render(frame, &cx)).unwrap();

        type Mutation = fn(&mut Editor) -> bool;
        let edits: [(&str, Mutation, &str); 4] = [
            ("insert", |editor| editor.insert("界"), "界"),
            ("delete", Editor::delete_backward, " "),
            ("undo", Editor::undo, "界"),
            ("redo", Editor::redo, " "),
        ];
        for (name, edit, expected) in edits {
            assert!(edit(&mut editor));
            terminal.draw(|frame| editor.render(frame, &cx)).unwrap();
            assert_eq!(
                terminal.backend().buffer()[(cx.area.x, cx.area.y + 1)].symbol(),
                expected,
                "wrapped row after {name}"
            );
        }
    }

    #[test]
    fn custom_views_share_history_and_keep_independent_carets_and_viewports() {
        let mut buffer = EditorBuffer::new("abc");
        let mut draft = EditorView::new(3);
        let mut preview = EditorView::new(0);
        assert!(draft.insert(&mut buffer, "界def"));
        assert_eq!(buffer.text(), "abc界def");
        assert_eq!(draft.caret(&buffer), 9);

        let viewport = preview.viewport(&mut buffer, (5, 1));
        assert_eq!(&viewport.text[viewport.rows[0].clone()], "abc界");
        assert_eq!(viewport.caret, Some((0, 0)));
        let viewport = draft.viewport(&mut buffer, (6, 1));
        assert_eq!(viewport.first_row, 1);
        assert_eq!(&viewport.text[viewport.rows[0].clone()], "ef");
        assert_eq!(viewport.caret, Some((0, 2)));

        // Undo from either view restores the selection of the original edit.
        assert!(preview.undo(&mut buffer));
        assert_eq!(buffer.text(), "abc");
        assert_eq!(preview.caret(&buffer), 3);
        assert!(draft.redo(&mut buffer));
        assert_eq!(draft.caret(&buffer), 9);
        assert_eq!(preview.caret(&buffer), 3);

        // A custom caller can extend the selection by whole graphemes, even
        // when starting by setting the caret inside a wide character's bytes.
        draft.set_caret(&buffer, 4, false);
        draft.move_caret(&buffer, EditorMotion::Right, true);
        assert_eq!(&buffer.text()[draft.selection(&buffer).unwrap()], "界");
        assert!(draft.delete_forward(&mut buffer));
        assert_eq!(buffer.text(), "abcdef");
        assert!(draft.delete_backward(&mut buffer));
        assert_eq!(buffer.text(), "abdef");

        draft.set_caret(&buffer, usize::MAX, false);
        assert_eq!(draft.caret(&buffer), buffer.text().len());
        draft.select_all(&buffer);
        assert_eq!(draft.selection(&buffer), Some(0..5));
        assert!(draft.insert(&mut buffer, "x"));
        assert_eq!(buffer.text(), "x");
        assert_eq!(draft.selection(&buffer), None);
        assert_eq!(preview.caret(&buffer), 1);
    }

    #[test]
    fn a_host_owned_caret_can_wrap_to_the_next_row_at_full_width() {
        for (text, width, lines, positions) in [
            (
                "\u{301}\t界a\n👩‍💻x界界",
                4,
                &["\u{301}\t界a", "👩‍💻x", "界界", ""][..],
                &[
                    (0, 0),
                    (0, 0),
                    (0, 1),
                    (0, 3),
                    (1, 0),
                    (1, 0),
                    (1, 2),
                    (2, 0),
                    (2, 2),
                    (3, 0),
                ][..],
            ),
            ("界", 1, &["界", ""][..], &[(0, 0), (1, 0)][..]),
        ] {
            let layout =
                EditorLayout::with_grapheme_width(text, width, FullWidthCaret::NextRow, |g| {
                    if g == "\t" {
                        1
                    } else {
                        crate::text::grapheme_width(g)
                    }
                });
            assert_eq!(layout.lines().collect::<Vec<_>>(), lines);
            assert_eq!(
                layout.caret_position(usize::MAX),
                *positions.last().unwrap()
            );
            assert_eq!(layout.into_cursor_positions(), positions);
        }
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

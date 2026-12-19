//! A draft the view owns and paints itself.
//!
//! The application keeps the [`Editor`] and hands it the terminal events, then
//! paints the same draft into a `Widget::surface`: a gutter with line numbers,
//! the selected bytes in reverse video and the caret where the terminal cursor
//! goes. The status row reads the editor's own queries, so drawing and editing
//! agree without the component painting anything. Esc quits.

use std::time::Instant;

use unicode_width::UnicodeWidthChar;

use anyhow::Result;
use teahouse::{
    Component, ComponentContext, Dispatch, Editor, FrameClock, Panel, Role, ScreenMode,
    TerminalEvents, TerminalOptions, TerminalRuntime, TerminalSession, TerminationSignal, Widget,
    crossterm::{
        event::{Event, KeyCode, KeyEventKind},
        terminal,
    },
    ratatui::{
        layout::Rect,
        style::{Modifier, Style},
        text::{Line, Span},
        widgets::Paragraph,
    },
};

const ID: &str = "draft";

/// The columns a gutter takes, including its bar and one space.
const GUTTER: usize = 6;

#[tokio::main]
async fn main() -> Result<()> {
    let signal = TerminationSignal::new()?;
    let signal = signal.wait();
    tokio::pin!(signal);
    let session = TerminalSession::enter(
        TerminalOptions {
            mode: ScreenMode::Fullscreen,
            ..TerminalOptions::default()
        },
        (),
    )?;
    let io = session.terminal_io();
    let mut runtime = TerminalRuntime::new(&io)?;
    let mut events = TerminalEvents::new(Vec::new());
    let mut clock = FrameClock::new();
    let mut size = terminal::size()?;
    let mut editor = Editor::new("The view owns this draft.\nType, select, undo.");
    let mut panel = Panel::new(Widget::column(vec![
        Widget::surface("view").grow(1),
        Widget::text("Ctrl+Z undo  Ctrl+Y redo  Ctrl+A all  Esc quit")
            .length(1)
            .role(Role::Muted),
    ]));
    let mut dirty = true;

    'ui: loop {
        for event in events.drain()? {
            if let Event::Resize(width, height) = event {
                size = (width, height);
                dirty = true;
                continue;
            }
            if let Event::Key(key) = event
                && key.kind != KeyEventKind::Release
                && key.code == KeyCode::Esc
            {
                break 'ui;
            }
            let context = ComponentContext {
                id: ID,
                area: Rect::new(0, 0, size.0, size.1),
                content_offset: 0,
                focused: true,
                style: Style::default().add_modifier(Modifier::DIM),
                highlight: Style::default().add_modifier(Modifier::REVERSED),
            };
            // The editor is not mounted in the panel: the application hands it
            // the keys and paints its buffer, so both read one draft.
            if Component::event(&mut editor, &event, &context) != Dispatch::Ignored {
                dirty = true;
            }
        }

        if dirty && clock.is_due(Instant::now()) {
            let rows = view_rows(&editor);
            let caret = caret_position(&editor);
            runtime.draw(
                &io,
                size,
                |_| Vec::new(),
                |frame| {
                    panel.draw_with(frame, frame.area(), |name, area, frame| {
                        if name == "view" {
                            frame.render_widget(Paragraph::new(rows.clone()), area);
                            if let Some((row, column)) = caret {
                                frame.set_cursor_position((
                                    area.x + column.min(area.width.saturating_sub(1)),
                                    area.y + row.min(area.height.saturating_sub(1)),
                                ));
                            }
                        }
                    });
                },
                |_| Vec::new(),
            )?;
            clock.mark(Instant::now());
            dirty = false;
        }

        tokio::select! {
            wake = events.notified() => {
                if wake.is_none() {
                    break;
                }
            }
            _ = tokio::time::sleep_until(clock.deadline(Instant::now()).into()), if dirty => {}
            _ = &mut signal => break,
        }
    }
    Ok(())
}

/// The draft as rows: a line-number gutter, then the text with the selection
/// reversed, plus a status row the editor's queries fill.
fn view_rows(editor: &Editor) -> Vec<Line<'static>> {
    let text = editor.text();
    let selection = editor.selection();
    let gutter = Style::default().add_modifier(Modifier::DIM);
    let highlight = Style::default().add_modifier(Modifier::REVERSED);
    let mut rows = Vec::new();
    let mut offset = 0;
    for (index, source) in text.split('\n').enumerate() {
        let start = offset;
        let end = start + source.len();
        offset = end + 1;
        let mut spans = vec![Span::styled(format!("{:>3} │ ", index + 1), gutter)];
        match selection
            .as_ref()
            .map(|range| (range.start.max(start), range.end.min(end)))
        {
            Some((from, to)) if from < to => {
                let (from, to) = (from - start, to - start);
                spans.push(Span::raw(source[..from].to_owned()));
                spans.push(Span::styled(source[from..to].to_owned(), highlight));
                spans.push(Span::raw(source[to..].to_owned()));
            }
            _ => spans.push(Span::raw(source.to_owned())),
        }
        rows.push(Line::from(spans));
    }
    let selected = selection.map_or(0, |range| range.end - range.start);
    rows.push(Line::styled(
        format!(
            "caret {}  selected {selected}  undo {}  redo {}",
            editor.caret(),
            if editor.can_undo() { "yes" } else { "no" },
            if editor.can_redo() { "yes" } else { "no" },
        ),
        Style::default().add_modifier(Modifier::DIM),
    ));
    rows
}

/// The caret's row and column inside the painted text.
fn caret_position(editor: &Editor) -> Option<(u16, u16)> {
    let caret = editor.caret();
    let text = editor.text();
    let row = text[..caret]
        .chars()
        .filter(|character| *character == '\n')
        .count();
    let line_start = text[..caret].rfind('\n').map_or(0, |index| index + 1);
    let column: usize = text[line_start..caret]
        .chars()
        .map(|character| character.width().unwrap_or(0).max(1))
        .sum();
    Some((
        u16::try_from(row).ok()?,
        u16::try_from(GUTTER + column).ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use teahouse::ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn highlighting_a_selection_keeps_the_other_draft_lines_visible() -> Result<()> {
        let mut editor = Editor::new("first\nsecond");
        editor.set_caret(0, false);
        editor.set_caret(1, true);
        let mut terminal = Terminal::new(TestBackend::new(20, 3))?;
        terminal.draw(|frame| {
            frame.render_widget(Paragraph::new(view_rows(&editor)), frame.area());
        })?;
        let buffer = terminal.backend().buffer();
        let selected = &buffer[(GUTTER as u16, 0)];
        assert_eq!(selected.symbol(), "f");
        assert!(selected.modifier.contains(Modifier::REVERSED));
        let other = &buffer[(GUTTER as u16, 1)];
        assert_eq!(other.symbol(), "s");
        assert!(!other.modifier.contains(Modifier::REVERSED));
        Ok(())
    }
}

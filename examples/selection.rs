//! A document window with a selection a reader drags and copies.
//!
//! The arrows move a caret through the laid-out rows, Shift with the arrows
//! extends a selection from where it started, and `y` copies what the selection
//! covers. The rows come from `Document::rows_from`, so only the window is laid
//! out, and the highlight comes from `Selection::paint`, so it names the same
//! text columns a copy takes, translating them to display cells for painting.
//! Esc quits and prints the last copy.

use std::time::Instant;

use anyhow::Result;
use teahouse::{
    Document, FrameClock, Panel, Role, ScreenMode, Selection, Signal, TerminalEvents,
    TerminalOptions, TerminalRuntime, TerminalSession, TerminationSignal, Widget,
    crossterm::{
        event::{
            Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
        },
        terminal,
    },
    ratatui::{layout::Rect, style::Style, widgets::Paragraph},
    text::grapheme_width,
};
use unicode_segmentation::UnicodeSegmentation;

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

    let mut document = Document::new();
    document.push_markdown("# Notes worth selecting");
    document.push_markdown("Open [the notes](https://example.com/notes) for the source.");
    for index in 1..=40 {
        document.push_text(format!(
            "Line {index}: the window lays out only the rows it shows."
        ));
    }

    let status = Signal::new(String::new());
    let mut panel = Panel::new(view(&status));
    let mut offset = 0usize;
    let mut caret = (0usize, 0usize);
    let mut selection = Selection::new(0, 0);
    let mut extending = false;
    let mut copied = String::new();
    let mut dirty = true;
    refresh(&status, &document, caret, &selection);

    'ui: loop {
        for event in events.drain()? {
            if let Event::Resize(width, height) = event {
                size = (width, height);
                dirty = true;
                continue;
            }
            if let Event::Mouse(mouse) = event {
                if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                    let window = Rect::new(0, 0, size.0, size.1.saturating_sub(1));
                    let link =
                        document.link_at_screen(mouse.column, mouse.row, window, offset, size.0);
                    status.set(match link {
                        Some(url) => format!("link: {url}"),
                        None => "no link there".to_owned(),
                    });
                    dirty = true;
                }
                continue;
            }
            let Event::Key(key) = event else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            dirty = true;
            match key.code {
                KeyCode::Esc => break 'ui,
                KeyCode::Char('y') => {
                    copied = selection.text(&mut document, size.0);
                    if copied.is_empty() {
                        copied = document.row_text(caret.0, size.0).unwrap_or_default();
                    }
                    status.set(format!("copied {} chars", copied.chars().count()));
                    continue;
                }
                KeyCode::Left
                | KeyCode::Right
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::PageUp
                | KeyCode::PageDown => {}
                _ => {
                    dirty = false;
                    continue;
                }
            }
            let page = usize::from(size.1.saturating_sub(1).max(1));
            let lines = document.line_count(size.0);
            let shift = key.modifiers.contains(KeyModifiers::SHIFT);
            // A fresh Shift press starts the selection where the caret is;
            // a plain arrow drops it.
            if !extending {
                selection = Selection::new(caret.0, caret.1);
            }
            extending = shift;
            caret = step(&mut document, caret, &key, page, lines, size.0);
            if shift {
                selection.extend(caret.0, caret.1);
            }
            if caret.0 < offset {
                offset = caret.0;
            } else if caret.0 >= offset + page {
                offset = caret.0 + 1 - page;
            }
            refresh(&status, &document, caret, &selection);
        }

        if dirty && clock.is_due(Instant::now()) {
            let page = usize::from(size.1.saturating_sub(1).max(1));
            let rows = document.rows_from(offset, page, size.0);
            let marked = selection;
            let caret_row = caret.0;
            let caret_column = caret.1;
            let covered = !selection.is_empty();
            runtime.draw(
                &io,
                size,
                |_| Vec::new(),
                |frame| {
                    panel.draw_with(frame, frame.area(), |name, area, frame| {
                        if name != "doc" {
                            return;
                        }
                        frame.render_widget(Paragraph::new(rows.clone()), area);
                        if covered {
                            marked.paint(
                                &mut document,
                                size.0,
                                area,
                                offset,
                                frame.buffer_mut(),
                                Style::new().reversed(),
                            );
                        } else {
                            mark_caret(
                                &mut document,
                                size.0,
                                frame.buffer_mut(),
                                area,
                                offset,
                                caret_row,
                                caret_column,
                            );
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

    drop(runtime);
    drop(session);
    if !copied.is_empty() {
        println!("{copied}");
    }
    Ok(())
}

/// Where the caret lands after `key`, clamped to the document.
fn step(
    document: &mut Document,
    caret: (usize, usize),
    key: &KeyEvent,
    page: usize,
    lines: usize,
    width: u16,
) -> (usize, usize) {
    let (row, column) = caret;
    let row = match key.code {
        KeyCode::Up => row.saturating_sub(1),
        KeyCode::Down => (row + 1).min(lines.saturating_sub(1)),
        KeyCode::PageUp => row.saturating_sub(page),
        KeyCode::PageDown => (row + page).min(lines.saturating_sub(1)),
        _ => row,
    };
    let line = document.row_text(row, width).unwrap_or_default();
    let column = match key.code {
        KeyCode::Left => move_column(&line, column, false),
        KeyCode::Right => move_column(&line, column, true),
        _ => column.min(last_caret_column(&line)),
    };
    (row, column)
}

/// Move by one whole grapheme, expressed in character columns.
fn move_column(line: &str, column: usize, forward: bool) -> usize {
    let mut boundaries: Vec<usize> = vec![0];
    let mut current: usize = 0;
    for grapheme in line.graphemes(true) {
        current = current.saturating_add(grapheme.chars().count());
        boundaries.push(current);
    }
    let column = column.min(current);
    let last = boundaries
        .get(boundaries.len().saturating_sub(2))
        .copied()
        .unwrap_or(0);
    if forward {
        boundaries
            .into_iter()
            .find(|boundary| *boundary > column)
            .unwrap_or(current)
            .min(last)
    } else {
        boundaries
            .into_iter()
            .rev()
            .find(|boundary| *boundary < column)
            .unwrap_or(0)
    }
}

/// The last addressable caret column, without splitting the final grapheme.
fn last_caret_column(line: &str) -> usize {
    let mut boundaries: Vec<usize> = vec![0];
    let mut current: usize = 0;
    for grapheme in line.graphemes(true) {
        current = current.saturating_add(grapheme.chars().count());
        boundaries.push(current);
    }
    boundaries
        .get(boundaries.len().saturating_sub(2))
        .copied()
        .unwrap_or(0)
}

/// Convert a character-column caret to the terminal cell it occupies.
fn display_column(line: &str, column: usize) -> usize {
    let mut characters: usize = 0;
    let mut display: usize = 0;
    for grapheme in line.graphemes(true) {
        if characters >= column {
            break;
        }
        display = display.saturating_add(grapheme_width(grapheme));
        characters = characters.saturating_add(grapheme.chars().count());
    }
    display
}

fn mark_caret(
    document: &mut Document,
    width: u16,
    buffer: &mut teahouse::ratatui::buffer::Buffer,
    area: teahouse::ratatui::layout::Rect,
    offset: usize,
    row: usize,
    column: usize,
) {
    if row < offset || row >= offset + usize::from(area.height) {
        return;
    }
    let line = document.row_text(row, width).unwrap_or_default();
    let column = display_column(&line, column);
    let y = area.y + u16::try_from(row - offset).unwrap_or_default();
    let x = area
        .x
        .saturating_add(u16::try_from(column).unwrap_or(u16::MAX));
    if x < area.right() {
        buffer[(x, y)].set_style(Style::new().reversed());
    }
}

fn view(status: &Signal<String>) -> Widget {
    Widget::column(vec![
        Widget::surface("doc").grow(1),
        status
            .bind(|text| Widget::text(text.clone()))
            .length(1)
            .role(Role::Muted),
    ])
}

fn refresh(
    status: &Signal<String>,
    document: &Document,
    caret: (usize, usize),
    selection: &Selection,
) {
    let rows = selection.rows();
    let selected = rows.end.saturating_sub(rows.start);
    status.set(format!(
        "{} blocks · row {} · {selected} rows selected · Shift+arrows select · y copies · Esc quits",
        document.len(),
        caret.0 + 1,
    ));
}

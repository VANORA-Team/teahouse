//! A document window with a selection that survives resizing and scrolling.
//!
//! The arrows move a caret in display columns, Shift with the arrows extends
//! the selection, and `y` copies its readable text, including offscreen rows.
//! `Selection::from_document` and `Selection::extend_in_document` bind the
//! endpoints to the source. `Selection::paint` highlights that source in the
//! current window. Esc quits and prints the last copy.

use std::time::Instant;

use anyhow::Result;
use teahouse::{
    Document, FrameClock, Panel, Role, ScreenMode, Selection, Signal, TerminalEvents,
    TerminalOptions, TerminalRuntime, TerminalSession, TerminationSignal, Widget,
    crossterm::{
        event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind},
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
    document.push_markdown("- Try selecting the 👩‍💻 and some words, then resize and copy them.");
    for index in 1..=40 {
        document.push_text(format!(
            "Line {index}: the window lays out only the rows it shows."
        ));
    }

    let status = Signal::new(String::new());
    let mut panel = Panel::new(view(&status));
    let mut offset = 0usize;
    let mut caret = (0usize, 0usize);
    let mut selection = None;
    let mut copied = String::new();
    let mut dirty = true;
    refresh(&status, &document, caret, selection.as_ref());

    'ui: loop {
        for event in events.drain()? {
            if let Event::Resize(width, height) = event {
                let top = document.anchor_at(offset, size.0);
                let caret_row = document.anchor_at(caret.0, size.0);
                size = (width, height);
                offset = top
                    .and_then(|anchor| document.resolve_anchor(&anchor, width))
                    .unwrap_or(0);
                caret.0 = caret_row
                    .and_then(|anchor| document.resolve_anchor(&anchor, width))
                    .unwrap_or(0);
                let line = document.row_text(caret.0, width).unwrap_or_default();
                caret.1 = move_column(&line, caret.1, KeyCode::Down);
                refresh(&status, &document, caret, selection.as_ref());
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
                    copied = if let Some(selected) = active_selection(selection.as_ref()) {
                        selected.text(&mut document, size.0)
                    } else {
                        document.row_text(caret.0, size.0).unwrap_or_default()
                    };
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
            let shift = key.modifiers.contains(KeyModifiers::SHIFT);
            if shift {
                if selection.is_none() {
                    selection = Selection::from_document(&mut document, caret.0, caret.1, size.0);
                }
            } else {
                selection = None;
            }
            caret = step(&mut document, caret, key.code, page, size.0);
            if let Some(selection) = &mut selection {
                selection.extend_in_document(&mut document, caret.0, caret.1, size.0);
            }
            if caret.0 < offset {
                offset = caret.0;
            } else if caret.0 >= offset + page {
                offset = caret.0 + 1 - page;
            }
            refresh(&status, &document, caret, selection.as_ref());
        }

        if dirty && clock.is_due(Instant::now()) {
            let page = usize::from(size.1.saturating_sub(1).max(1));
            let rows = document.rows_from(offset, page, size.0);
            let marked = active_selection(selection.as_ref());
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
                        if let Some(marked) = marked {
                            marked.paint(
                                &mut document,
                                size.0,
                                area,
                                offset,
                                frame.buffer_mut(),
                                Style::new().reversed(),
                            );
                        } else {
                            mark_caret(frame.buffer_mut(), area, offset, caret);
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

/// Where the caret lands after the key, clamped to the document.
fn step(
    document: &mut Document,
    caret: (usize, usize),
    key: KeyCode,
    page: usize,
    width: u16,
) -> (usize, usize) {
    let (row, column) = caret;
    let target = match key {
        KeyCode::Up => row.saturating_sub(1),
        KeyCode::Down => row + 1,
        KeyCode::PageUp => row.saturating_sub(page),
        KeyCode::PageDown => row + page,
        _ => row,
    };
    let (row, line) = if let Some(line) = document.row_text(target, width) {
        (target, line)
    } else {
        let last = document.line_count(width).saturating_sub(1);
        (last, document.row_text(last, width).unwrap_or_default())
    };
    (row, move_column(&line, column, key))
}

/// Move by complete graphemes, counting terminal display columns.
fn move_column(line: &str, column: usize, key: KeyCode) -> usize {
    let boundaries = line.graphemes(true).scan(0, |column, grapheme| {
        *column += grapheme_width(grapheme);
        Some(*column)
    });
    if key == KeyCode::Right {
        let mut last = 0;
        for boundary in boundaries {
            last = boundary;
            if boundary > column {
                break;
            }
        }
        last
    } else {
        boundaries
            .take_while(|&boundary| {
                boundary < column || (key != KeyCode::Left && boundary == column)
            })
            .last()
            .unwrap_or(0)
    }
}

fn mark_caret(
    buffer: &mut teahouse::ratatui::buffer::Buffer,
    area: Rect,
    offset: usize,
    (row, column): (usize, usize),
) {
    if row < offset || row - offset >= usize::from(area.height) || column >= usize::from(area.width)
    {
        return;
    }
    let x = area.x + u16::try_from(column).expect("column is in the viewport");
    let y = area.y + u16::try_from(row - offset).expect("row is in the viewport");
    buffer[(x, y)].set_style(Style::new().reversed());
}

fn active_selection(selection: Option<&Selection>) -> Option<&Selection> {
    selection.filter(|selection| !selection.is_empty())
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
    selection: Option<&Selection>,
) {
    let selected = if active_selection(selection).is_some() {
        " · selection active"
    } else {
        ""
    };
    status.set(format!(
        "{} blocks · row {}{selected} · Shift+arrows select · y copies · Esc quits",
        document.len(),
        caret.0 + 1,
    ));
}

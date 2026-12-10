//! An independent terminal chat using only the framework's public API.
//!
//! Type a line and press Enter to send it. A simulated worker streams the reply in
//! chunks, so the transcript follows the text while the input keeps its draft and
//! focus. PageUp and PageDown scroll the transcript.

use std::time::{Duration, Instant};

use anyhow::Result;
use teahouse::{
    FrameClock, Panel, PanelEvent, ScreenMode, TerminalEvents, TerminalOptions, TerminalRuntime,
    TerminalSession, TerminationSignal, Transcript, Widget,
    crossterm::{
        event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
        terminal,
    },
    ratatui::{
        layout::{Constraint, Layout},
        style::{Color, Modifier, Style},
    },
};
use tokio::sync::mpsc;

const REPLY: &str = "Streaming replies arrive as small chunks. Each chunk extends the last \
line, so the transcript grows without rebuilding earlier text. Enter sends the next message, \
and the draft and focus stay where they were while the reply is still arriving.";

/// Chunks are the reply split into words, sent with a short delay between them.
const CHUNK_DELAY: Duration = Duration::from_millis(40);

/// How many rows the panel below the transcript occupies.
const FORM_ROWS: u16 = 4;

enum Stream {
    Chunk(String),
    Done,
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = TerminalOptions {
        mode: ScreenMode::Fullscreen,
        ..TerminalOptions::default()
    };
    let mut transcript = Transcript::new();
    transcript.push_entry("Chat with an assistant that streams its reply.");
    let mut draft = String::new();
    let mut status = "Type a message. Enter sends it.".to_owned();
    let mut panel = Panel::new(view(&draft, &status));
    let address = panel.root_address();
    let (tx, mut stream) = mpsc::channel(8);

    let signal = TerminationSignal::new()?;
    let signal = signal.wait();
    tokio::pin!(signal);
    let session = TerminalSession::enter(options, ())?;
    let io = session.terminal_io();
    let mut runtime = TerminalRuntime::new(&io)?;
    let mut events = TerminalEvents::new(Vec::new());
    let mut clock = FrameClock::new();
    let mut size = terminal::size()?;
    let mut dirty = true;
    let mut streaming = false;
    let mut panel_dirty = false;

    'chat: loop {
        for event in events.drain()? {
            if let Event::Resize(width, height) = event {
                size = (width, height);
                dirty = true;
                continue;
            }
            // Scrolling keys are handled here so the panel input keeps its editing keys.
            if let Some(delta) = scroll_delta(&event, transcript_rows(size)) {
                transcript.scroll_rows(delta, size.0, transcript_rows(size));
                dirty = true;
                continue;
            }
            let Some(event) = panel.dispatch(&event) else {
                dirty = true;
                continue;
            };
            match event {
                PanelEvent::Submitted { id, .. } if id == "prompt" => {
                    if streaming {
                        status = "Wait for the reply to finish.".to_owned();
                    } else if draft.trim().is_empty() {
                        status = "Type a message first.".to_owned();
                    } else {
                        transcript.push_entry(format!("> {}", draft.trim()));
                        transcript.push_chunk("\nassistant: ");
                        draft.clear();
                        status = "Streaming reply…".to_owned();
                        streaming = true;
                        let tx = tx.clone();
                        tokio::spawn(async move {
                            for chunk in REPLY.split_inclusive(' ') {
                                if tx.send(Stream::Chunk(chunk.to_owned())).await.is_err() {
                                    return;
                                }
                                tokio::time::sleep(CHUNK_DELAY).await;
                            }
                            let _ = tx.send(Stream::Done).await;
                        });
                    }
                }
                PanelEvent::Changed { id, value } if id == "prompt" => draft = value,
                PanelEvent::Cancel => break 'chat,
                _ => {}
            }
            panel.replace(view(&draft, &status));
            panel_dirty = false;
            // The prompt id survives the replacement, so its address stays valid and
            // the draft keeps its cursor while the reply streams.
            debug_assert!(panel.accepts(&address));
            dirty = true;
        }

        if dirty && clock.is_due(Instant::now()) {
            if panel_dirty {
                // Keep the visible panel's click regions until its replacement draws.
                panel.replace(view(&draft, &status));
                panel_dirty = false;
            }
            runtime.draw(
                &io,
                size,
                |_| Vec::new(),
                |frame| {
                    let [body, form] =
                        Layout::vertical([Constraint::Min(0), Constraint::Length(FORM_ROWS)])
                            .areas(frame.area());
                    transcript.paint(body, frame.buffer_mut());
                    panel.draw(frame, form);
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
            message = stream.recv(), if streaming => {
                match message {
                    Some(Stream::Chunk(chunk)) => {
                        transcript.push_chunk(chunk);
                    }
                    Some(Stream::Done) | None => {
                        streaming = false;
                        status = "Type a message. Enter sends it.".to_owned();
                        panel_dirty = true;
                    }
                }
                dirty = true;
            }
            _ = tokio::time::sleep_until(clock.deadline(Instant::now()).into()), if dirty => {}
            _ = &mut signal => break,
        }
    }
    Ok(())
}

/// The focused input, a status line, and a key hint.
fn view(draft: &str, status: &str) -> Widget {
    let muted = Style::default().fg(Color::DarkGray);
    Widget::column(vec![
        Widget::input("prompt", draft)
            .placeholder("Message")
            .style(Style::default().add_modifier(Modifier::BOLD)),
        Widget::text(status.to_owned())
            .length(1)
            .style(Style::default().fg(Color::Yellow)),
        Widget::text("Enter Send   PageUp/PageDown Scroll   Esc Quit")
            .length(1)
            .style(muted),
    ])
}

fn transcript_rows(size: (u16, u16)) -> u16 {
    size.1.saturating_sub(FORM_ROWS)
}

fn scroll_delta(event: &Event, rows: u16) -> Option<isize> {
    let Event::Key(KeyEvent {
        code,
        modifiers: KeyModifiers::NONE | KeyModifiers::SHIFT,
        kind: KeyEventKind::Press | KeyEventKind::Repeat,
        ..
    }) = event
    else {
        return None;
    };
    let rows = isize::try_from(rows.max(1)).unwrap_or(isize::MAX);
    match code {
        KeyCode::PageUp => Some(-rows),
        KeyCode::PageDown => Some(rows),
        _ => None,
    }
}

#[test]
fn a_page_key_release_does_not_scroll() {
    let release =
        KeyEvent::new_with_kind(KeyCode::PageUp, KeyModifiers::NONE, KeyEventKind::Release);
    assert_eq!(scroll_delta(&Event::Key(release), 4), None);
}

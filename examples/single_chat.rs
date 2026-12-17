//! An independent terminal chat using only the framework's public API.
//!
//! Type a line and press Enter to send it. A simulated worker streams the reply in
//! chunks, so the transcript follows the text while the input keeps its draft and
//! focus. PageUp and PageDown scroll the transcript.

use std::time::{Duration, Instant};

use anyhow::Result;
use teahouse::{
    Dispatch, FrameClock, Panel, PanelEvent, ScreenMode, Signal, TerminalEvents, TerminalOptions,
    TerminalRuntime, TerminalSession, TerminationSignal, Transcript, Widget,
    crossterm::{
        event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
        terminal,
    },
    ratatui::style::{Color, Modifier, Style},
};
use tokio::sync::mpsc;

const REPLY: &str = "Streaming replies arrive as small chunks. Each chunk extends the last \
line, so the transcript grows without rebuilding earlier text. Enter sends the next message, \
and the draft and focus stay where they were while the reply is still arriving.";

/// Chunks are the reply split into words, sent with a short delay between them.
const CHUNK_DELAY: Duration = Duration::from_millis(40);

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
    let status = Signal::new("Type a message. Enter sends it.");
    let mut panel = Panel::new(view(&status));
    let mut transcript_area = teahouse::ratatui::layout::Rect::default();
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

    'chat: loop {
        for event in events.drain()? {
            if let Event::Resize(width, height) = event {
                size = (width, height);
                dirty = true;
                continue;
            }
            let action = match panel.route(&event) {
                Dispatch::Ignored => {
                    if let Some(delta) = scroll_delta(&event, transcript_area.height) {
                        transcript.scroll_rows(
                            delta,
                            transcript_area.width,
                            transcript_area.height,
                        );
                        dirty = true;
                    }
                    continue;
                }
                Dispatch::Handled => {
                    dirty = true;
                    continue;
                }
                Dispatch::Event(action) => action,
            };
            match action {
                PanelEvent::Submitted { id, value } if id == "prompt" => {
                    if streaming {
                        status.set("Wait for the reply to finish.");
                    } else if value.trim().is_empty() {
                        status.set("Type a message first.");
                    } else {
                        transcript.push_entry(format!("> {}", value.trim()));
                        transcript.push_chunk("\nassistant: ");
                        panel.replace(view(&status));
                        status.set("Streaming reply…");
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
                PanelEvent::Cancel => break 'chat,
                _ => {}
            }
            dirty = true;
        }

        if dirty && clock.is_due(Instant::now()) {
            runtime.draw(
                &io,
                size,
                |_| Vec::new(),
                |frame| {
                    panel.draw_with(frame, frame.area(), |_, area, frame| {
                        transcript_area = area;
                        transcript.paint(area, frame.buffer_mut());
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
            _ = panel.changed(), if !dirty => dirty = true,
            message = stream.recv(), if streaming => {
                match message {
                    Some(Stream::Chunk(chunk)) => {
                        transcript.push_chunk(chunk);
                        dirty = true;
                    }
                    Some(Stream::Done) | None => {
                        streaming = false;
                        status.set("Type a message. Enter sends it.");
                    }
                }
            }
            _ = tokio::time::sleep_until(clock.deadline(Instant::now()).into()), if dirty => {}
            _ = &mut signal => break,
        }
    }
    Ok(())
}

/// The transcript and its controls share a single layout.
fn view(status: &Signal<&'static str>) -> Widget {
    let muted = Style::default().fg(Color::DarkGray);
    Widget::column(vec![
        Widget::surface("transcript"),
        Widget::input("prompt", "")
            .placeholder("Message")
            .style(Style::default().add_modifier(Modifier::BOLD)),
        status
            .bind(|text| Widget::text(*text))
            .length(1)
            .style(Style::default().fg(Color::Yellow)),
        Widget::text("Enter Send   PageUp/PageDown Scroll   Esc Quit")
            .length(1)
            .style(muted),
        Widget::text("").length(1),
    ])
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

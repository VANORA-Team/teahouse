//! A document that grows while the reader scrolls it.
//!
//! Blocks arrive one at a time from a worker, the way a transcript grows during
//! a reply. Only the rows in the viewport are laid out, so the tail below the
//! window costs nothing to paint. Page Up and Page Down move the window by a
//! page; reaching the bottom follows the newest block again. Esc quits.

use std::time::{Duration, Instant};

use anyhow::Result;
use teahouse::{
    BlockKind, Document, FrameClock, Panel, Role, ScreenMode, Signal, TerminalEvents,
    TerminalOptions, TerminalRuntime, TerminalSession, TerminationSignal, Widget,
    crossterm::{
        event::{Event, KeyCode, KeyEventKind},
        terminal,
    },
    ratatui::widgets::Paragraph,
};
use tokio::sync::mpsc;

/// How often the worker adds a block.
const TICK: Duration = Duration::from_millis(240);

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
    document.push_markdown("# Streamed notes");
    document.push_text("Each block arrives on its own and the window only lays out what it shows.");
    let status = Signal::new(String::new());
    let mut panel = Panel::new(view(&status));
    let mut offset = 0usize;
    let mut follow = true;
    let mut dirty = true;
    let (tx, mut stream) = mpsc::channel(8);
    tokio::spawn(async move {
        for index in 0..400 {
            tokio::time::sleep(TICK).await;
            let block = if index % 3 == 0 {
                (
                    BlockKind::Markdown,
                    format!(
                        "## Step {}\n\nMarkdown wraps at the width it is given.",
                        index + 1
                    ),
                )
            } else {
                (
                    BlockKind::Text,
                    format!(
                        "Plain block {} streams in without re-laying out the rest.",
                        index + 1
                    ),
                )
            };
            if tx.send(block).await.is_err() {
                return;
            }
        }
    });

    'ui: loop {
        for event in events.drain()? {
            if let Event::Resize(width, height) = event {
                size = (width, height);
                dirty = true;
                continue;
            }
            let Event::Key(key) = event else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            let page = usize::from(size.1.saturating_sub(1).max(1));
            let lines = document.line_count(size.0);
            let max = lines.saturating_sub(page);
            match key.code {
                KeyCode::Esc => break 'ui,
                KeyCode::PageUp => {
                    follow = false;
                    offset = offset.saturating_sub(page);
                    dirty = true;
                }
                KeyCode::PageDown => {
                    offset = (offset + page).min(max);
                    follow = offset == max;
                    dirty = true;
                }
                _ => {}
            }
            refresh(&document, offset, max, &status);
        }
        if let Ok(block) = stream.try_recv() {
            document.push(block.0, &block.1);
            dirty = true;
        }

        let page = usize::from(size.1.saturating_sub(1).max(1));
        let lines = document.line_count(size.0);
        let max = lines.saturating_sub(page);
        if follow {
            offset = max;
        } else {
            offset = offset.min(max);
        }
        if dirty && clock.is_due(Instant::now()) {
            refresh(&document, offset, max, &status);
            let rows = document.rows_from(offset, page, size.0);
            runtime.draw(
                &io,
                size,
                |_| Vec::new(),
                |frame| {
                    panel.draw_with(frame, frame.area(), |name, area, frame| {
                        if name == "doc" {
                            frame.render_widget(Paragraph::new(rows.clone()), area);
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
            message = stream.recv() => {
                if let Some((kind, source)) = message {
                    document.push(kind, &source);
                    dirty = true;
                }
            }
            _ = tokio::time::sleep_until(clock.deadline(Instant::now()).into()), if dirty => {}
            _ = &mut signal => break,
        }
    }
    Ok(())
}

/// The document and the row that reports where the window sits.
fn view(status: &Signal<String>) -> Widget {
    Widget::column(vec![
        Widget::surface("doc").grow(1),
        status
            .bind(|text| Widget::text(text.clone()))
            .length(1)
            .role(Role::Muted),
    ])
}

fn refresh(document: &Document, offset: usize, max: usize, status: &Signal<String>) {
    status.set(format!(
        "{} blocks · offset {offset}/{max} · PageUp/PageDown scroll · Esc quit",
        document.len()
    ));
}

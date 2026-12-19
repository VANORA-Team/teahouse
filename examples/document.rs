//! A document that grows while the reader scrolls it.
//!
//! A worker sends blocks and extends Markdown replies as they arrive. The
//! document measures scroll offsets and keeps a bounded cache of painted rows.
//! Page Up and Page Down scroll by a page. Reaching the bottom follows the
//! stream again. When browsing earlier blocks, resizing restores the top row
//! from its block and source location. Esc quits.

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

/// The worker sends new blocks and chunks of its current reply in order.
enum Update {
    Start(BlockKind, String),
    Append(&'static str),
}

impl Update {
    fn apply(self, document: &mut Document) {
        match self {
            Self::Start(kind, source) => {
                document.push(kind, source);
            }
            Self::Append(chunk) => {
                document.append(document.len() - 1, chunk);
            }
        }
    }
}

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
    let mut document = Document::new().with_cache_limit(256);
    document.push_markdown("# Streamed notes");
    let status = Signal::new(String::new());
    let mut panel = Panel::new(view(&status));
    let mut offset = 0usize;
    let mut follow = true;
    let mut dirty = true;
    let (tx, mut stream) = mpsc::channel(8);
    tokio::spawn(async move {
        for index in 0..400 {
            tokio::time::sleep(TICK).await;
            let kind = if index % 3 == 0 {
                BlockKind::Markdown
            } else {
                BlockKind::Text
            };
            let source = if kind == BlockKind::Markdown {
                format!(
                    "## Step {}\n\nMarkdown wraps at the width it is given.\n\n",
                    index + 1
                )
            } else {
                format!("Plain block {}", index + 1)
            };
            if tx.send(Update::Start(kind, source)).await.is_err() {
                return;
            }
            if kind == BlockKind::Markdown {
                tokio::time::sleep(TICK).await;
                if tx
                    .send(Update::Append("- A new chunk extends the current block."))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
    });

    'ui: loop {
        for event in events.drain()? {
            if let Event::Resize(width, height) = event {
                if !follow
                    && size.0 != width
                    && let Some(anchor) = document.anchor_at(offset, size.0)
                {
                    offset = document.resolve_anchor(&anchor, width).unwrap_or_default();
                }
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
        if let Ok(update) = stream.try_recv() {
            update.apply(&mut document);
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
                if let Some(update) = message {
                    update.apply(&mut document);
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

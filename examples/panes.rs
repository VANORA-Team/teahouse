//! An editor and a self-drawn preview composed two ways.
//!
//! Ctrl+L switches between stacking the panes and placing them side by side,
//! and the draft and its caret stay where they were. The preview is painted by
//! the application through `Widget::surface`, so the same tree can show any
//! Ratatui widget. Esc quits.

use std::time::Instant;

use anyhow::Result;
use teahouse::{
    Dispatch, Editor, FrameClock, Panel, PanelEvent, Role, ScreenMode, TerminalEvents,
    TerminalOptions, TerminalRuntime, TerminalSession, TerminationSignal, Widget,
    crossterm::{
        event::{Event, KeyCode, KeyEventKind, KeyModifiers},
        terminal,
    },
    ratatui::widgets::Paragraph,
};

const DRAFT: &str = "draft";
const PREVIEW: &str = "preview";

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
    let mut horizontal = true;
    let mut panel = Panel::new(view(horizontal));
    let mut dirty = true;

    'ui: loop {
        for event in events.drain()? {
            if let Event::Resize(width, height) = event {
                size = (width, height);
                dirty = true;
                continue;
            }
            // The editor leaves Ctrl+L to the application, which owns the tree
            // and can therefore replace it.
            if let Event::Key(key) = event
                && key.kind != KeyEventKind::Release
                && key.code == KeyCode::Char('l')
                && key.modifiers == KeyModifiers::CONTROL
            {
                horizontal = !horizontal;
                panel.replace(view(horizontal));
                dirty = true;
                continue;
            }
            match panel.route(&event) {
                Dispatch::Ignored => {}
                Dispatch::Event(PanelEvent::Cancel) => break 'ui,
                Dispatch::Handled | Dispatch::Event(_) => dirty = true,
            }
        }

        if dirty && clock.is_due(Instant::now()) {
            let draft = panel
                .component::<Editor>(DRAFT)
                .map(|editor| editor.text().to_owned())
                .unwrap_or_default();
            runtime.draw(
                &io,
                size,
                |_| Vec::new(),
                |frame| {
                    panel.draw_with(frame, frame.area(), |name, area, frame| {
                        if name == PREVIEW {
                            frame.render_widget(Paragraph::new(preview(&draft)), area);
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

/// The editor above a pane that the application draws itself.
fn view(horizontal: bool) -> Widget {
    let draft = titled("Draft", Widget::component(DRAFT, Editor::new("")));
    let preview = titled("Preview", Widget::surface(PREVIEW));
    let panes = if horizontal {
        Widget::row(vec![draft.min_width(8), preview.min_width(8)])
    } else {
        Widget::column(vec![draft.min_height(3), preview.min_height(3)])
    };
    Widget::column(vec![
        panes.grow(1),
        Widget::text(format!(
            "{} · Ctrl+L switch · Esc quit",
            if horizontal {
                "Side by side"
            } else {
                "Stacked"
            }
        ))
        .length(1)
        .role(Role::Muted),
    ])
}

fn titled(title: &'static str, body: Widget) -> Widget {
    Widget::column(vec![
        Widget::text(title).length(1).role(Role::Accent),
        body.grow(1),
    ])
}

/// What the application decides to show for the current draft.
fn preview(draft: &str) -> String {
    if draft.trim().is_empty() {
        return "Type in the draft.\nCtrl+L switches the panes.".to_owned();
    }
    draft.to_uppercase()
}

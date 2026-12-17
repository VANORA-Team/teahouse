//! Browse a million generated entries and edit a scratch note without losing it
//! when the selection changes. F1 opens help. Esc closes help or exits.

use std::time::Instant;

use anyhow::Result;
use teahouse::{
    Dispatch, Editor, FrameClock, Overlay, OverlayStack, Panel, PanelEvent, Role, ScreenMode,
    Signal, TerminalEvents, TerminalOptions, TerminalRuntime, TerminalSession, TerminationSignal,
    Theme, VirtualList, Widget,
    crossterm::{
        event::{Event, KeyCode, KeyEventKind},
        terminal,
    },
};

#[tokio::main]
async fn main() -> Result<()> {
    let shutdown = TerminationSignal::new()?;
    let shutdown = shutdown.wait();
    tokio::pin!(shutdown);
    let session = TerminalSession::enter(
        TerminalOptions {
            mode: ScreenMode::Fullscreen,
            ..Default::default()
        },
        (),
    )?;
    let io = session.terminal_io();
    let mut runtime = TerminalRuntime::new(&io)?;
    let mut events = TerminalEvents::new(Vec::new());
    let mut clock = FrameClock::new();
    let mut size = terminal::size()?;
    let theme = Theme::terminal(session.capabilities().colors);

    let rows = VirtualList::from_text(1_000_000, |index, width| {
        let number = index + 1;
        let detail = if width >= 18 && number % 5 == 0 {
            "\n  Milestone"
        } else {
            ""
        };
        format!("Entry {number}{detail}").into()
    });
    let selected = Signal::new(1usize);
    let heading = selected.map(|n| format!("Entry {n} of 1000000"));
    let lines = Signal::new(1usize);
    let count = lines.clone();
    let mut base = Panel::new(Widget::column(vec![
        Widget::reactive(move || {
            Widget::text(format!("{} | Lines {}", heading.get(), count.get())).role(Role::Accent)
        }),
        Widget::row(vec![
            Widget::component("entries", rows)
                .min_width(8)
                .max_width(24),
            Widget::component("note", Editor::new("")).min_width(8),
        ])
        .gap(1),
        Widget::text("Tab Switch   F1 Help   Esc Quit").role(Role::Muted),
    ]));
    base.set_theme(theme.clone());
    let mut stack = OverlayStack::new(base);
    let mut dirty = true;
    'app: loop {
        for event in events.drain()? {
            dirty = true;
            if let Event::Resize(w, h) = event {
                size = (w, h);
                continue;
            }
            match stack.route(&event) {
                Dispatch::Event(PanelEvent::Cancel) => break 'app,
                Dispatch::Event(PanelEvent::Selected { index, .. }) => selected.set(index + 1),
                Dispatch::Event(PanelEvent::Changed { value, .. }) => {
                    lines.set(value.split('\n').count())
                }
                Dispatch::Event(PanelEvent::Submitted { id, .. }) if id == "entries" => {
                    stack.base_mut().focus("note");
                }
                Dispatch::Ignored if matches!(event, Event::Key(key) if key.code == KeyCode::F(1) && key.kind != KeyEventKind::Release) =>
                {
                    let mut help = Panel::new(Widget::popup(
                        "Notebook",
                        44,
                        7,
                        Widget::text(
                            "Home / End   First / last entry\nTab          Switch panes\nCtrl+Z / Y   Undo / redo\nEsc          Close help\nThe draft is temporary.",
                        ),
                    ));
                    help.set_theme(theme.clone());
                    stack.push(help, Overlay::Modal, 44, 7);
                }
                _ => {}
            }
        }
        if dirty && clock.is_due(Instant::now()) {
            runtime.draw(
                &io,
                size,
                |_| Vec::new(),
                |frame| stack.draw(frame, frame.area()),
                |_| Vec::new(),
            )?;
            clock.mark(Instant::now());
            dirty = false;
        }
        tokio::select! {
            wake = events.notified() => if wake.is_none() { break; },
            _ = stack.changed(), if !dirty => dirty = true,
            _ = tokio::time::sleep_until(clock.deadline(Instant::now()).into()), if dirty => {},
            _ = &mut shutdown => break,
        }
    }
    Ok(())
}

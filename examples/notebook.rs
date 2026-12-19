//! Browse a million generated entries and edit a scratch note. The notebook
//! draws its own list rows and uses stable entry numbers to keep the selection
//! and scroll position when F2 toggles the milestone filter. F1 opens help.

use std::time::Instant;

use anyhow::Result;
use teahouse::{
    Component, ComponentContext, Dispatch, Editor, FrameClock, Overlay, OverlayStack, Panel,
    PanelEvent, Role, ScreenMode, Signal, TerminalEvents, TerminalOptions, TerminalRuntime,
    TerminalSession, TerminationSignal, Theme, VirtualItem, VirtualList, Widget,
    crossterm::{
        event::{Event, KeyCode, KeyEventKind},
        terminal,
    },
    ratatui::{Frame, layout::Rect},
};

const ENTRY_COUNT: usize = 1_000_000;

fn entries(milestones_only: bool) -> VirtualList {
    let step = if milestones_only { 5 } else { 1 };
    VirtualList::new(ENTRY_COUNT / step, move |index, width| {
        let number = (index + 1) * step;
        let detail = if width >= 18 && number % 5 == 0 {
            "\n    Milestone"
        } else {
            ""
        };
        VirtualItem::new(number.to_string(), format!("  Entry {number}{detail}"))
    })
    .with_index(move |id| {
        let number = id.parse::<usize>().ok()?;
        (number > 0 && number % step == 0).then(|| number / step - 1)
    })
}

struct Entries {
    rows: VirtualList,
    milestones_only: bool,
}

impl Component for Entries {
    fn render(&mut self, frame: &mut Frame<'_>, cx: &ComponentContext<'_>) {
        let area = cx.area;
        for (offset, row) in self.rows.visible_rows(area.width, area.height).enumerate() {
            let rect = Rect::new(area.x, area.y + offset as u16, area.width, 1);
            let style = if row.selected {
                cx.style.patch(cx.highlight)
            } else {
                cx.style
            };
            frame.buffer_mut().set_style(rect, style);
            if let Some(line) = row.item.text.lines.get(row.line) {
                frame.render_widget(line, rect);
            }
            if row.selected && row.line == 0 {
                frame.buffer_mut().set_string(rect.x, rect.y, "›", style);
            }
        }
    }

    fn event(&mut self, event: &Event, cx: &ComponentContext<'_>) -> Dispatch {
        if let Event::Key(key) = event
            && key.kind != KeyEventKind::Release
            && key.modifiers.is_empty()
        {
            match key.code {
                KeyCode::F(2) => {
                    self.milestones_only = !self.milestones_only;
                    self.rows.replace_source(entries(self.milestones_only));
                    if let Some(index) = self.rows.selected()
                        && let Some(item) = self.rows.selected_id()
                    {
                        return Dispatch::Event(PanelEvent::Selected {
                            id: cx.id.to_owned(),
                            index,
                            item: item.to_owned(),
                        });
                    }
                    return Dispatch::Handled;
                }
                KeyCode::F(3) => {
                    self.rows.follow_bottom();
                    return Dispatch::Handled;
                }
                KeyCode::Char('j' | 'k') => {
                    let delta = if key.code == KeyCode::Char('k') {
                        -1
                    } else {
                        1
                    };
                    self.rows.scroll_rows(delta, cx.area.width, cx.area.height);
                    return Dispatch::Handled;
                }
                _ => {}
            }
        }
        self.rows.event(event, cx)
    }
}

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

    let rows = Entries {
        rows: entries(false),
        milestones_only: false,
    };
    let selected = Signal::new("1".to_owned());
    let heading = selected.map(|n| format!("Entry {n} of {ENTRY_COUNT}"));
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
        Widget::text("Tab Switch  F1 Help  F2 Milestones  Esc Quit").role(Role::Muted),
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
                Dispatch::Event(PanelEvent::Selected { item, .. }) => selected.set(item),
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
                        10,
                        Widget::text(
                            "Home / End   First / last entry\nj / k        Scroll entries\nF2           Toggle milestones\nF3           Follow the last row\nTab          Switch panes\nCtrl+Z / Y   Undo / redo\nEsc          Close help\nThe draft is temporary.",
                        ),
                    ));
                    help.set_theme(theme.clone());
                    stack.push(help, Overlay::Modal, 44, 10);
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

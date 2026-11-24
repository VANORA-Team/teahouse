//! An independent terminal application using only the framework's public API.

use std::{path::PathBuf, time::Instant};

use anyhow::{Context, Result, bail};
use tokio::sync::oneshot;
use vanora_tui_sdk::{
    FrameClock, ListItem, Panel, PanelEvent, ScreenMode, TerminalEvents, TerminalOptions,
    TerminalRuntime, TerminalSession, TerminationSignal, Widget,
    crossterm::{event::Event, terminal},
    ratatui::{
        style::{Color, Style},
        text::Text,
    },
};

const SAMPLE: &str = "09:41:00 INFO  Started the log viewer
09:41:02 DEBUG Loading local preferences
09:41:08 WARN  Retry scheduled in 250 ms
09:41:09 INFO  Connection established
09:42:17 ERROR Disk quota exceeded
09:42:43 INFO  Background job finished";

#[derive(Default)]
struct Viewer {
    lines: Vec<String>,
    matches: Vec<usize>,
    filter: String,
    detail: Option<usize>,
    selected: usize,
    status: String,
}

impl Viewer {
    fn set_source(&mut self, result: Result<String>) {
        match result {
            Ok(contents) => {
                self.lines = contents
                    .lines()
                    .map(|line| {
                        line.chars()
                            .map(|ch| if ch.is_control() { ' ' } else { ch })
                            .collect()
                    })
                    .collect();
                self.refresh();
            }
            Err(error) => self.status = format!("{error:#}"),
        }
    }

    fn refresh(&mut self) {
        let query = self.filter.to_lowercase();
        self.matches = self
            .lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| line.to_lowercase().contains(&query).then_some(index))
            .collect();
        self.selected = 0;
        self.status = format!("{} of {} lines", self.matches.len(), self.lines.len());
    }

    fn view(&self) -> Widget {
        let muted = Style::default().fg(Color::Gray);
        if let Some(line) = self.detail.and_then(|index| self.lines.get(index)) {
            return Widget::popup(
                "Log entry",
                78,
                10,
                Widget::column(vec![
                    Widget::scroll("detail", Widget::text(Text::from(line.clone()))),
                    Widget::text("Esc Back").style(muted),
                ]),
            );
        }

        let items = self
            .matches
            .iter()
            .map(|&index| ListItem::new(index.to_string(), self.lines[index].clone()))
            .collect();
        Widget::column(vec![
            Widget::text("Log viewer").style(Style::default().fg(Color::Cyan)),
            Widget::row(vec![
                Widget::text("Filter ").length(7),
                Widget::input("filter", &self.filter).placeholder("Type to filter"),
            ])
            .length(1),
            Widget::list("logs", items, self.selected),
            Widget::text(self.status.clone()).style(muted),
            Widget::text("Tab Change focus   Enter View entry   Esc Quit").style(muted),
        ])
    }

    fn handle(&mut self, event: PanelEvent, panel: &mut Panel) -> bool {
        match event {
            PanelEvent::Changed { id, value } | PanelEvent::Submitted { id, value }
                if id == "filter" =>
            {
                if value != self.filter {
                    self.filter = value;
                    self.refresh();
                    panel.replace(self.view());
                } else {
                    panel.focus("logs");
                }
            }
            PanelEvent::Selected { index, .. } => self.selected = index,
            PanelEvent::Submitted { id, value } if id == "logs" => {
                self.detail = value.parse().ok();
                panel.replace(self.view());
            }
            PanelEvent::Cancel if self.detail.is_some() => {
                self.detail = None;
                panel.replace(self.view());
                panel.focus("logs");
            }
            PanelEvent::Cancel => return false,
            _ => {}
        }
        true
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut options = TerminalOptions::default();
    let mut path = None;
    for arg in std::env::args_os().skip(1) {
        if arg == "--regular" {
            options.mode = ScreenMode::Regular;
        } else if arg == "--help" || arg == "-h" {
            println!("Usage: log_viewer [--regular] [file.log]");
            return Ok(());
        } else if path.is_some() {
            bail!("expected one log file");
        } else {
            path = Some(PathBuf::from(arg));
        }
    }

    let mut viewer = Viewer {
        status: "Loading log…".to_owned(),
        ..Viewer::default()
    };
    let mut panel = Panel::new(viewer.view());
    let address = panel.root_address();
    let (source, mut loaded) = oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let result = match path {
            Some(path) => {
                std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))
            }
            None => Ok(SAMPLE.to_owned()),
        };
        let _ = source.send((address, result));
    });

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
    let mut loading = true;
    'viewer: loop {
        for event in events.drain()? {
            if let Event::Resize(width, height) = event {
                size = (width, height);
            }
            if let Some(event) = panel.dispatch(&event)
                && !viewer.handle(event, &mut panel)
            {
                break 'viewer;
            }
            dirty = true;
        }
        if dirty && clock.is_due(Instant::now()) {
            runtime.draw(
                &io,
                size,
                |_| Vec::new(),
                |frame| panel.draw(frame, frame.area()),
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
            delivery = &mut loaded, if loading => {
                loading = false;
                if let Ok((address, result)) = delivery
                    && let Some(result) = panel.deliver(address, result)
                {
                    viewer.set_source(result.value);
                    panel.replace(viewer.view());
                    dirty = true;
                }
            }
            _ = tokio::time::sleep_until(clock.deadline(Instant::now()).into()), if dirty => {}
            _ = &mut signal => break,
        }
    }
    Ok(())
}

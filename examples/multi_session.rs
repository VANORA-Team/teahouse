//! An independent multi-session monitor using only the framework's public API.
//!
//! Each session streams simulated output into a transcript of its own. The list selects
//! which transcript fills the monitor, and a stream arriving in a session that is not
//! selected is marked unread. The filter input keeps its draft while the streams arrive.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use anyhow::Result;
use teahouse::{
    FrameClock, ListItem, Panel, PanelEvent, ScreenMode, TerminalEvents, TerminalOptions,
    TerminalRuntime, TerminalSession, TerminationSignal, Transcript, Widget,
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

/// How often a session emits the next word of its simulated output.
const TICK: Duration = Duration::from_millis(120);
const LIST_WIDTH: u16 = 18;

/// The lines one session streams, one word at a time.
const LINES: [&str; 4] = [
    "index entries as they appear",
    "watching the worker queue",
    "collecting retry statistics",
    "tail of the build output",
];

struct Session {
    id: usize,
    name: String,
    transcript: Transcript,
    unread: usize,
}

impl Session {
    /// Whether the name matches the filter, ignoring case.
    fn matches(&self, filter: &str) -> bool {
        self.name
            .to_lowercase()
            .contains(&filter.trim().to_lowercase())
    }

    fn new(id: usize, name: &str) -> Self {
        let mut transcript = Transcript::new();
        transcript.push_entry(format!("{name}: waiting for output"));
        transcript.push_chunk("\n");
        Self {
            id,
            name: name.to_owned(),
            transcript,
            unread: 0,
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = TerminalOptions {
        mode: ScreenMode::Fullscreen,
        ..TerminalOptions::default()
    };
    let mut sessions = vec![
        Session::new(1, "api"),
        Session::new(2, "worker"),
        Session::new(3, "build"),
    ];
    // The selection is a session id, so it survives the list narrowing under a filter.
    let mut selected = sessions[0].id;
    let mut filter = String::new();
    let mut panel = Panel::new(view(&sessions, selected, &filter));
    let root = panel.root_address();
    let (tx, mut stream) = mpsc::channel(64);
    for session in &sessions {
        let id = session.id;
        let tx = tx.clone();
        tokio::spawn(async move {
            for index in 0.. {
                tokio::time::sleep(TICK).await;
                let line = LINES[(index + id) % LINES.len()];
                let piece = format!("{}. ", index + 1);
                if tx.send((id, piece)).await.is_err() {
                    return;
                }
                if tx.send((id, format!("{line}\n"))).await.is_err() {
                    return;
                }
            }
        });
    }

    let signal = TerminationSignal::new()?;
    let signal = signal.wait();
    tokio::pin!(signal);
    let session = TerminalSession::enter(options, ())?;
    let io = session.terminal_io();
    let mut runtime = TerminalRuntime::new(&io)?;
    let mut events = TerminalEvents::new(Vec::new());
    let mut clock = FrameClock::new();
    let mut size = terminal::size()?;
    let mut pending = VecDeque::new();
    let mut dirty = true;
    let mut panel_dirty = false;

    'monitor: loop {
        for event in events.drain()? {
            if let Event::Resize(width, height) = event {
                size = (width, height);
                dirty = true;
                continue;
            }
            if let Some(delta) = scroll_delta(&event, monitor_rows(size)) {
                if let Some(session) = sessions.iter_mut().find(|session| session.id == selected) {
                    session.transcript.scroll_rows(
                        delta,
                        size.0.saturating_sub(LIST_WIDTH),
                        monitor_rows(size),
                    );
                }
                dirty = true;
                continue;
            }
            let Some(event) = panel.dispatch(&event) else {
                dirty = true;
                continue;
            };
            match event {
                PanelEvent::Selected { id, item, .. } if id == "sessions" => {
                    // The list row value is the session id, not its position in the filter.
                    if let Ok(id) = item.parse::<usize>() {
                        selected = id;
                        select_session(&mut sessions, selected);
                    }
                }
                PanelEvent::Changed { id, value } if id == "filter" => {
                    filter = value;
                    selected = visible_selection(&sessions, selected, &filter);
                    select_session(&mut sessions, selected);
                }
                PanelEvent::Submitted { id, .. } if id == "sessions" => {
                    if let Some(session) =
                        sessions.iter_mut().find(|session| session.id == selected)
                    {
                        session.transcript.follow_bottom();
                    }
                }
                PanelEvent::Cancel => break 'monitor,
                _ => {}
            }
            panel.replace(view(&sessions, selected, &filter));
            panel_dirty = false;
            debug_assert!(panel.accepts(&root));
            dirty = true;
        }

        if dirty && clock.is_due(Instant::now()) {
            if panel_dirty {
                // Drain pending input against the panel that was actually visible.
                panel.replace(view(&sessions, selected, &filter));
                panel_dirty = false;
            }
            runtime.draw(
                &io,
                size,
                |_| Vec::new(),
                |frame| {
                    let [list, monitor] =
                        Layout::horizontal([Constraint::Length(LIST_WIDTH), Constraint::Min(0)])
                            .areas(frame.area());
                    panel.draw(frame, list);
                    // `paint` follows the newest rows on its own; no scroll call needed.
                    if let Some(session) =
                        sessions.iter_mut().find(|session| session.id == selected)
                    {
                        session.transcript.paint(monitor, frame.buffer_mut());
                    }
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
                let Some((id, piece)) = message else {
                    break;
                };
                pending.push_back((id, piece));
            }
            _ = tokio::time::sleep_until(clock.deadline(Instant::now()).into()), if dirty || !pending.is_empty() => {}
            _ = &mut signal => break,
        }

        // Apply the whole batch before painting so a burst of stream pieces is one frame.
        let selected_now = selected;
        while let Some((id, piece)) = pending.pop_front() {
            let Some(session) = sessions.iter_mut().find(|session| session.id == id) else {
                continue;
            };
            session.transcript.push_chunk(piece);
            if session.id != selected_now && session.unread == 0 {
                session.unread = 1;
                panel_dirty = true;
            }
            dirty = true;
        }
    }
    Ok(())
}

/// The session to show while `filter` narrows the list.
///
/// The current selection stays when it is still visible, so filtering never moves the
/// transcript; otherwise the first matching session takes over.
fn visible_selection(sessions: &[Session], selected: usize, filter: &str) -> usize {
    if sessions
        .iter()
        .any(|session| session.id == selected && session.matches(filter))
    {
        return selected;
    }
    sessions
        .iter()
        .find(|session| session.matches(filter))
        .map_or(selected, |session| session.id)
}

/// Selects a session by id and clears its unread marker.
fn select_session(sessions: &mut [Session], id: usize) {
    if let Some(session) = sessions.iter_mut().find(|session| session.id == id) {
        session.unread = 0;
    }
}

/// The session list on the left and the selected transcript on the right.
///
/// The filter narrows the list rows, while the selected id keeps the right pane on the
/// same session even when that session is filtered out.
fn view(sessions: &[Session], selected: usize, filter: &str) -> Widget {
    let visible: Vec<&Session> = sessions
        .iter()
        .filter(|session| session.matches(filter))
        .collect();
    let selected_row = visible
        .iter()
        .position(|session| session.id == selected)
        .unwrap_or_default();
    let entries = visible
        .iter()
        .map(|session| {
            let marker = if session.unread > 0 { "*" } else { " " };
            // The row value is the session id, so selection survives filtering.
            ListItem::new(session.id.to_string(), format!("{marker} {}", session.name))
        })
        .collect();
    Widget::column(vec![
        Widget::text(format!("{} of {} sessions", visible.len(), sessions.len()))
            .length(1)
            .style(Style::default().add_modifier(Modifier::BOLD)),
        Widget::list("sessions", entries, selected_row),
        Widget::text("Filter")
            .length(1)
            .style(Style::default().fg(Color::DarkGray)),
        Widget::input("filter", filter)
            .placeholder("name")
            .length(1),
        Widget::text("Tab focus  Enter tail  PgUp/PgDn scroll  Esc quit")
            .length(1)
            .style(Style::default().fg(Color::DarkGray)),
    ])
}

fn monitor_rows(size: (u16, u16)) -> u16 {
    size.1.max(1)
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
        KeyEvent::new_with_kind(KeyCode::PageDown, KeyModifiers::NONE, KeyEventKind::Release);
    assert_eq!(scroll_delta(&Event::Key(release), 4), None);
}

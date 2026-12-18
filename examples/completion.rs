//! A search box whose candidates come from a fixed catalog.
//!
//! Typing filters the catalog, prefix matches first. The box and the list sit
//! in one focus group, so Tab moves between them instead of out of the search.
//! The arrows move the highlighted candidate, Tab or Enter on the list appends
//! the chosen word to the log above the box, and Enter in the box keeps the
//! best match. Esc quits.

use std::time::Instant;

use anyhow::Result;
use teahouse::{
    Completion, Dispatch, FrameClock, ListItem, Panel, PanelEvent, Role, ScreenMode,
    TerminalEvents, TerminalOptions, TerminalRuntime, TerminalSession, TerminationSignal, Widget,
    crossterm::{event::Event, terminal},
};

const QUERY: &str = "query";
const PICK: &str = "pick";
const GROUP: &str = "search";
const LOG_ROWS: u16 = 3;

/// The words the search box offers, in the order the list prefers them.
const CATALOG: &[&str] = &[
    "aperture", "apricot", "archive", "atlas", "canvas", "canyon", "carbon", "cargo", "cascade",
    "ember", "engine", "lantern", "ledger", "matrix", "meridian", "orbit", "palette", "pixel",
    "quartz", "scarlet", "signal", "socket", "token", "trail", "vector", "violet", "widget",
];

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
    let mut query = String::new();
    let mut log: Vec<String> = Vec::new();
    let mut panel = Panel::new(view(&query, &log));
    panel.set_focus_group(Some(GROUP));
    let mut dirty = true;

    'ui: loop {
        for event in events.drain()? {
            if let Event::Resize(width, height) = event {
                size = (width, height);
                dirty = true;
                continue;
            }
            match panel.route(&event) {
                Dispatch::Ignored => {}
                Dispatch::Event(PanelEvent::Cancel) => break 'ui,
                Dispatch::Event(PanelEvent::Changed { id, value }) if id == QUERY => {
                    query = value;
                    refresh(&mut panel, &query);
                    dirty = true;
                }
                Dispatch::Event(PanelEvent::Submitted { id, value }) if id == PICK => {
                    // The list accepted the candidate the arrows highlighted.
                    log.push(value);
                    panel.replace(view(&query, &log));
                    refresh(&mut panel, &query);
                    panel.focus(QUERY);
                    dirty = true;
                }
                Dispatch::Event(PanelEvent::Submitted { id, value }) if id == QUERY => {
                    // Enter in the box keeps the best match for what was typed,
                    // which leaves the list showing the words it matches.
                    if let Some(best) = best_match(&value) {
                        query = best.to_owned();
                        panel.replace(view(&query, &log));
                        refresh(&mut panel, &query);
                        panel.focus(QUERY);
                    }
                    dirty = true;
                }
                Dispatch::Handled | Dispatch::Event(_) => dirty = true,
            }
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
            _ = tokio::time::sleep_until(clock.deadline(Instant::now()).into()), if dirty => {}
            _ = &mut signal => break,
        }
    }
    Ok(())
}

/// The log above the box and the search controls below it.
fn view(query: &str, log: &[String]) -> Widget {
    Widget::column(vec![
        Widget::text("Completion").length(1).role(Role::Accent),
        Widget::text(log_text(log))
            .length(LOG_ROWS)
            .role(Role::Muted),
        Widget::column(vec![
            Widget::input(QUERY, query).placeholder("Type to search"),
            Widget::component(PICK, Completion::new(candidates(query))).grow(1),
        ])
        .focus_group(GROUP)
        .grow(1),
        Widget::text("Type to filter   Up/Down Select   Tab/Enter Accept   Esc Quit")
            .length(1)
            .role(Role::Muted),
    ])
}

/// Point the mounted list at the candidates for `query` and highlight the best.
///
/// Replacing the tree keeps the mounted control and the items it already has,
/// so the application refreshes them here instead of rebuilding `Completion`.
/// A new query re-ranks the list, which is why the highlight restarts at the
/// best match.
fn refresh(panel: &mut Panel, query: &str) {
    if let Some(completion) = panel.component_mut::<Completion>(PICK) {
        completion.set_items(candidates(query));
        completion.select(0);
    }
}

/// The words matching `query`, prefix matches before the ones containing it.
/// An empty query matches nothing, so the list waits for the first keystroke.
fn matches(query: &str) -> Vec<&'static str> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let prefix = CATALOG
        .iter()
        .copied()
        .filter(|word| word.starts_with(&query));
    let contains = CATALOG
        .iter()
        .copied()
        .filter(|word| !word.starts_with(&query) && word.contains(&query));
    prefix.chain(contains).collect()
}

fn candidates(query: &str) -> Vec<ListItem> {
    matches(query)
        .into_iter()
        .map(|word| ListItem::new(word, word))
        .collect()
}

/// The best match for `query`: the first candidate in the filtered order.
fn best_match(query: &str) -> Option<&'static str> {
    matches(query).into_iter().next()
}

/// The newest picks the log has room for, one word per row.
fn log_text(log: &[String]) -> String {
    if log.is_empty() {
        return "Nothing picked yet".to_owned();
    }
    let rows = usize::from(LOG_ROWS);
    let first = log.len().saturating_sub(rows);
    log[first..]
        .iter()
        .map(|word| format!("Picked {word}"))
        .collect::<Vec<_>>()
        .join("\n")
}

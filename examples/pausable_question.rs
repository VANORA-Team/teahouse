//! A report workspace with a question that can be paused and resumed.
//!
//! Up/Down choose an option. Enter or Tab moves from the list to the optional
//! note, where Enter inserts a newline. Tab and Shift+Tab switch focus.
//! F2 pauses the question so the scratchpad can receive input, and F2 resumes
//! the question at its previous focus. Ctrl+Z/Y undo and redo in either editor.
//! F3 (or Ctrl+Enter in the note) submits the answer and returns to the
//! scratchpad. Esc quits.
//!
//! ```sh
//! cargo run --locked --example pausable_question
//! ```

use std::time::Instant;

use anyhow::Result;
use teahouse::{
    Dispatch, Editor, FrameClock, ListItem, Overlay, OverlayId, OverlayStack, Panel, PanelEvent,
    Role, ScreenMode, TerminalEvents, TerminalOptions, TerminalRuntime, TerminalSession,
    TerminationSignal, Theme, Widget,
    crossterm::{
        event::{Event, KeyCode, KeyEventKind},
        terminal,
    },
    ratatui::{
        Frame,
        widgets::{Padding, Paragraph, Wrap},
    },
};

const SCRATCHPAD: &str = "scratchpad";
const STATUS: &str = "status";
const CHOICE: &str = "choice";
const NOTE: &str = "note";
const OPTIONS: [&str; 3] = ["Write an outline", "Draft sections", "Review the draft"];
const QUESTION_WIDTH: u16 = 60;
const QUESTION_HEIGHT: u16 = 14;

/// The application decides when the pending question is visible. A paused panel
/// stays mounted and holds the list selection, focus and entire editor state.
enum PendingQuestion {
    Open(OverlayId),
    Paused(Box<Panel>),
}

#[derive(Debug, PartialEq, Eq)]
struct Answer {
    choice: &'static str,
    note: String,
}

struct App {
    stack: OverlayStack,
    pending: Option<PendingQuestion>,
    answer: Option<Answer>,
}

impl App {
    fn new(theme: Theme) -> Self {
        let mut base = Panel::new(base_view());
        base.set_theme(theme.clone());
        let mut question = Panel::new(question_view());
        question.set_theme(theme);
        let mut stack = OverlayStack::new(base);
        let id = stack.push(question, Overlay::Modal, QUESTION_WIDTH, QUESTION_HEIGHT);
        Self {
            stack,
            pending: Some(PendingQuestion::Open(id)),
            answer: None,
        }
    }

    fn toggle_question(&mut self) {
        self.pending = match self.pending.take() {
            Some(PendingQuestion::Open(id)) => {
                // Removing the overlay returns the panel with its controls still
                // mounted. Holding it here keeps the caret and undo history too.
                let panel = self.stack.remove(id).expect("open question");
                Some(PendingQuestion::Paused(Box::new(panel)))
            }
            Some(PendingQuestion::Paused(panel)) => {
                let id = self
                    .stack
                    .push(*panel, Overlay::Modal, QUESTION_WIDTH, QUESTION_HEIGHT);
                Some(PendingQuestion::Open(id))
            }
            None => None,
        };
    }

    fn submit(&mut self) {
        let Some(PendingQuestion::Open(id)) = self.pending.as_ref() else {
            return;
        };
        let panel = self.stack.remove(*id).expect("open question");
        let choice = panel
            .list_selection(CHOICE)
            .and_then(|selection| selection.selected())
            .expect("question has options");
        let note = panel.component::<Editor>(NOTE).expect("answer editor");
        // Both fields form one answer. Completing the question resumes the
        // workspace with the chosen report plan and any additional instructions.
        self.answer = Some(Answer {
            choice: OPTIONS[choice],
            note: note.text().to_owned(),
        });
        self.pending = None;
    }

    /// Returns false when the application should exit.
    fn handle(&mut self, event: &Event) -> bool {
        // Handle the global keys before the modal consumes unhandled input or
        // dismisses the overlay on Escape. Local keys go to its focused widget.
        if let Event::Key(key) = event
            && key.kind != KeyEventKind::Release
            && key.modifiers.is_empty()
        {
            match key.code {
                KeyCode::Esc => return false,
                KeyCode::F(2) => {
                    if key.kind == KeyEventKind::Press {
                        self.toggle_question();
                    }
                    return true;
                }
                KeyCode::F(3) => {
                    self.submit();
                    return true;
                }
                _ => {}
            }
        }
        match self.stack.route(event) {
            Dispatch::Event(PanelEvent::Submitted { id, .. }) if id == CHOICE => {
                self.stack.active_mut().focus(NOTE);
            }
            Dispatch::Event(PanelEvent::Submitted { id, .. }) if id == NOTE => self.submit(),
            _ => {}
        }
        true
    }

    fn draw(&mut self, frame: &mut Frame<'_>) {
        let status = if let Some(answer) = &self.answer {
            format!("Next step: {}\nNote: {}", answer.choice, answer.note)
        } else if matches!(self.pending, Some(PendingQuestion::Paused(_))) {
            "Question paused. Edit the scratchpad, then press F2 to resume.".to_owned()
        } else {
            "Waiting for an answer about the report.".to_owned()
        };
        self.stack
            .draw_with(frame, frame.area(), |layer, name, area, frame| {
                if layer.is_none() && name == STATUS {
                    frame.render_widget(
                        Paragraph::new(status.as_str()).wrap(Wrap { trim: false }),
                        area,
                    );
                }
            });
    }
}

fn base_view() -> Widget {
    Widget::column(vec![
        Widget::text("Report workspace").role(Role::Accent),
        Widget::surface(STATUS).length(3),
        Widget::text("Scratchpad").role(Role::Accent),
        Widget::component(SCRATCHPAD, Editor::new("")).grow(1),
        Widget::text("F2 Pause/Resume  Ctrl+Z/Y Undo/Redo  Esc Quit").role(Role::Muted),
    ])
    .padding(Padding::uniform(1))
}

fn question_view() -> Widget {
    let choices = OPTIONS
        .iter()
        .map(|&choice| ListItem::new(choice, choice))
        .collect();
    Widget::popup(
        "Question",
        QUESTION_WIDTH,
        QUESTION_HEIGHT,
        Widget::column(vec![
            Widget::text("What should we do next with the report?").role(Role::Accent),
            Widget::list(CHOICE, choices, 0).length(OPTIONS.len() as u16),
            Widget::text("Additional instructions (optional)").role(Role::Muted),
            Widget::component(NOTE, Editor::new("")).grow(1),
            Widget::text("Up/Down Choose  Tab Focus  Ctrl+Z/Y Undo/Redo").role(Role::Muted),
            Widget::text("F2 Pause  F3 Submit  Esc Quit").role(Role::Muted),
        ]),
    )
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
    let mut app = App::new(Theme::terminal(session.capabilities().colors));
    let mut dirty = true;

    'ui: loop {
        for event in events.drain()? {
            if let Event::Resize(width, height) = event {
                size = (width, height);
            } else if !app.handle(&event) {
                break 'ui;
            }
            dirty = true;
        }
        if dirty && clock.is_due(Instant::now()) {
            runtime.draw(
                &io,
                size,
                |_| Vec::new(),
                |frame| app.draw(frame),
                |_| Vec::new(),
            )?;
            clock.mark(Instant::now());
            dirty = false;
        }
        tokio::select! {
            wake = events.notified() => if wake.is_none() { break; },
            _ = tokio::time::sleep_until(clock.deadline(Instant::now()).into()), if dirty => {},
            _ = &mut signal => break,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use teahouse::{
        crossterm::event::{KeyEvent, KeyModifiers},
        ratatui::{Terminal, backend::TestBackend},
    };

    #[test]
    fn a_paused_question_resumes_its_choice_focus_caret_and_history() -> Result<()> {
        let mut app = App::new(Theme::default());
        let mut terminal = Terminal::new(TestBackend::new(80, 24))?;
        terminal.draw(|frame| app.draw(frame))?;
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        let ctrl = |ch| Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL));

        for event in [
            key(KeyCode::Down),
            key(KeyCode::Tab),
            Event::Paste("Use sources".into()),
            key(KeyCode::Char('!')),
            ctrl('z'),
            key(KeyCode::Home),
            key(KeyCode::Right),
            key(KeyCode::F(2)),
        ] {
            assert!(app.handle(&event));
        }
        terminal.draw(|frame| app.draw(frame))?;
        assert_eq!(app.stack.active().focused(), Some(SCRATCHPAD));
        assert!(app.handle(&Event::Paste("Research notes".into())));
        // A paused question cannot be submitted by the workspace's keys.
        assert!(app.handle(&key(KeyCode::F(3))));
        assert!(app.handle(&key(KeyCode::F(2))));
        terminal.draw(|frame| app.draw(frame))?;

        let panel = app.stack.active();
        assert_eq!(panel.focused(), Some(NOTE));
        assert_eq!(panel.list_selection(CHOICE).unwrap().selected(), Some(1));
        let editor = panel.component::<Editor>(NOTE).unwrap();
        assert_eq!(editor.text(), "Use sources");
        assert_eq!(editor.caret(), 1);

        // Undo the original paste, then redo both edits made before the pause.
        assert!(app.handle(&ctrl('z')));
        assert_eq!(
            app.stack.active().component::<Editor>(NOTE).unwrap().text(),
            ""
        );
        assert!(app.handle(&ctrl('y')));
        assert!(app.handle(&ctrl('y')));
        assert!(app.handle(&key(KeyCode::F(3))));
        terminal.draw(|frame| app.draw(frame))?;
        assert_eq!(
            app.answer,
            Some(Answer {
                choice: "Draft sections",
                note: "Use sources!".into(),
            })
        );
        assert_eq!(app.stack.active().focused(), Some(SCRATCHPAD));
        assert_eq!(
            app.stack
                .active()
                .component::<Editor>(SCRATCHPAD)
                .unwrap()
                .text(),
            "Research notes"
        );
        Ok(())
    }
}

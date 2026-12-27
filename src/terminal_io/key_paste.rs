//! Pastes a terminal delivers as keys.
//!
//! Crossterm reports a paste as one `Event::Paste` only where the terminal brackets it, and only
//! on Unix. On Windows crossterm reads the console's key records, so Windows Terminal's paste
//! (Ctrl+Shift+V, a right click) arrives as one key press per character, and every line break
//! as an Enter that an application would take as "submit". The reader folds such a run back into
//! the paste it was: a terminal types the whole clipboard into the input buffer at once, so the
//! keys behind the first one are already waiting, while a person's keys arrive one by one, tens
//! of milliseconds apart.

use std::{
    io,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};

/// How long the reader waits for the next key of a run it is folding into a paste.
///
/// The console writes a long paste in chunks with sub-millisecond gaps between them; the window
/// bridges those gaps, while the next key a person types is much further away. It only delays the
/// end of a run that already looks like a paste, never a key typed by hand.
pub(super) const PASTE_KEY_GAP: Duration = Duration::from_millis(15);

/// Where the reader takes its events from: the terminal in the application, a script in tests.
pub(super) trait EventSource {
    /// The next event if one arrives within `timeout`, `Ok(None)` when none does.
    fn next_event(&mut self, timeout: Duration) -> io::Result<Option<Event>>;
}

/// Crossterm's terminal input, read until the reader is asked to stop.
struct TerminalInput<'a> {
    stop: &'a AtomicBool,
}

pub(super) fn terminal_input(stop: &AtomicBool) -> impl EventSource {
    let input = TerminalInput { stop };
    #[cfg(windows)]
    let input =
        super::windows_input::ConsoleInput::new(input, super::windows_input::restore_record_input);
    input
}

impl EventSource for TerminalInput<'_> {
    fn next_event(&mut self, timeout: Duration) -> io::Result<Option<Event>> {
        // A stopped reader leaves waiting input to whatever takes the terminal over (an editor, a
        // suspended shell), so it checks again between the wait and the read.
        if crossterm::event::poll(timeout)? && !self.stop.load(Ordering::Acquire) {
            super::read_event().map(Some)
        } else {
            Ok(None)
        }
    }
}

/// What the reader delivers for `first`, and the event that ended the run, if one did.
///
/// A key that types text, with more input already waiting behind it, opens a run: the text keys
/// that follow within `PASTE_KEY_GAP` of each other join it, and their releases are dropped. A run
/// of two or more keys is delivered as one `Event::Paste` holding their text, with each Enter as a
/// line break and each Tab as a tab, so a pasted line break never submits. A run of one key is
/// delivered as the events it read, unchanged. Any other event, or a key typed with nothing
/// waiting behind it, goes through as it came.
pub(super) fn fold_key_paste(
    source: &mut impl EventSource,
    first: Event,
) -> (Vec<Event>, Option<Event>) {
    let Some(character) = pasted_character(&first) else {
        return (vec![first], None);
    };
    // An error ends the run here; the reader meets it again on its next read and stops there.
    let Some(mut next) = source.next_event(Duration::ZERO).ok().flatten() else {
        return (vec![first], None);
    };
    let mut text = String::from(character);
    let mut presses = 1usize;
    let mut read = vec![first];
    let ended_by = loop {
        if let Some(character) = pasted_character(&next) {
            text.push(character);
            presses += 1;
            read.push(next);
        } else if is_key_release(&next) {
            read.push(next);
        } else {
            break Some(next);
        }
        let Some(event) = source.next_event(PASTE_KEY_GAP).ok().flatten() else {
            break None;
        };
        next = event;
    };
    if presses < 2 {
        return (read, ended_by);
    }
    (vec![Event::Paste(text)], ended_by)
}

/// The character a key press types into a paste: its character, a line break for Enter, a tab
/// for Tab. A key held with Ctrl, Alt or a platform modifier is a shortcut and types none; AltGr,
/// which Windows reports as Ctrl+Alt, types the character of the layout. The console can type a
/// paste with another layout than the window has, so Ctrl+Alt is AltGr here even where
/// [`super::read_event`] left it as a shortcut. The console types the line feed of a clipboard as
/// Ctrl+Enter, so Enter keeps its line break with Ctrl or Shift.
fn pasted_character(event: &Event) -> Option<char> {
    let Event::Key(key) = event else {
        return None;
    };
    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
        return None;
    }
    let mut modifiers = key.modifiers.difference(KeyModifiers::SHIFT);
    match key.code {
        KeyCode::Char(character) => {
            let alt_gr = KeyModifiers::CONTROL | KeyModifiers::ALT;
            if modifiers.contains(alt_gr) {
                modifiers.remove(alt_gr);
            }
            modifiers.is_empty().then_some(character)
        }
        KeyCode::Enter => modifiers
            .difference(KeyModifiers::CONTROL)
            .is_empty()
            .then_some('\n'),
        KeyCode::Tab => key.modifiers.is_empty().then_some('\t'),
        _ => None,
    }
}

fn is_key_release(event: &Event) -> bool {
    matches!(event, Event::Key(key) if key.kind == KeyEventKind::Release)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};

    use super::*;

    /// A terminal whose input is a script: each entry is an event and whether it was already
    /// waiting when the reader asked (`true`) or arrives later than any window the reader waits.
    struct Script(VecDeque<(Event, bool)>);

    impl EventSource for Script {
        fn next_event(&mut self, timeout: Duration) -> io::Result<Option<Event>> {
            match self.0.front() {
                Some((_, ready)) if *ready || timeout == Duration::MAX => {
                    Ok(self.0.pop_front().map(|(event, _)| event))
                }
                _ => Ok(None),
            }
        }
    }

    fn press(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new_with_kind(
            code,
            modifiers,
            KeyEventKind::Press,
        ))
    }

    fn release(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new_with_kind(
            code,
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ))
    }

    /// The press and release records a Windows console writes for each character of `text`.
    fn console_keys(text: &str) -> Vec<Event> {
        text.chars()
            .flat_map(|character| {
                let (code, modifiers) = match character {
                    '\r' | '\n' => (KeyCode::Enter, KeyModifiers::NONE),
                    '\t' => (KeyCode::Tab, KeyModifiers::NONE),
                    upper if upper.is_ascii_uppercase() => {
                        (KeyCode::Char(upper), KeyModifiers::SHIFT)
                    }
                    other => (KeyCode::Char(other), KeyModifiers::NONE),
                };
                [press(code, modifiers), release(code)]
            })
            .collect()
    }

    /// Runs the reader's loop over `script` and returns everything it delivered.
    fn deliver(mut script: impl EventSource) -> Vec<Event> {
        let mut delivered = Vec::new();
        let mut pending = None;
        while let Some(event) = pending
            .take()
            .or_else(|| script.next_event(Duration::MAX).unwrap())
        {
            let (events, ended_by) = fold_key_paste(&mut script, event);
            delivered.extend(events);
            pending = ended_by;
        }
        delivered
    }

    fn waiting(events: Vec<Event>) -> Script {
        Script(events.into_iter().map(|event| (event, true)).collect())
    }

    #[test]
    fn a_multiline_paste_typed_as_keys_is_one_paste() {
        // Windows Terminal turns each CRLF of the clipboard into one CR before it types it.
        let delivered = deliver(waiting(console_keys("Fix this\r\tand That\r\r")));
        assert_eq!(
            delivered,
            [Event::Paste("Fix this\n\tand That\n\n".to_owned())],
            "every Enter stays a line break of the paste, the trailing one included"
        );
    }

    #[test]
    fn queued_console_reports_do_not_enter_a_paste_or_swallow_backspace() {
        // ConPTY writes raw VT bytes as unmodified key presses. Crossterm drops their ESC,
        // unlike the press/release pairs a console paste produces.
        let raw = |ch| press(KeyCode::Char(ch), KeyModifiers::NONE);
        let mut script = waiting("a[<35;56;21M".chars().map(raw).collect());
        // A nonblocking read can consume just the second ESC, with '[' still waiting.
        script.0.push_back((raw('['), false));
        script.0.extend(
            "<65;56;21M[<0;4;2mb[<x\u{7f}"
                .chars()
                .map(|ch| (raw(ch), true)),
        );
        script.0.extend(waiting(console_keys("[<35;56;21M")).0);
        let mut vt_enabled = true;
        let input = super::super::windows_input::ConsoleInput::new(script, || {
            std::mem::take(&mut vt_enabled)
        });
        let delivered = deliver(input);
        assert_eq!(
            delivered,
            [
                raw('a'),
                Event::Paste("b[<x".to_owned()),
                press(KeyCode::Backspace, KeyModifiers::NONE),
                Event::Paste("[<35;56;21M".to_owned()),
            ]
        );
    }

    #[test]
    fn keys_typed_by_hand_go_through_one_by_one() {
        let keys = console_keys("hi\r");
        // A person's next key is never waiting when the reader looks behind a key.
        let script = Script(keys.iter().cloned().map(|event| (event, false)).collect());
        assert_eq!(deliver(script), keys);
    }

    #[test]
    fn a_single_key_with_its_release_waiting_is_delivered_unchanged() {
        let keys = console_keys("\r");
        assert_eq!(
            deliver(waiting(keys.clone())),
            keys,
            "a lone Enter still submits"
        );
    }

    #[test]
    fn the_event_that_ends_a_run_is_delivered_after_the_paste() {
        let mouse = Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: 2,
            modifiers: KeyModifiers::NONE,
        });
        let mut events = console_keys("a\rb");
        events.push(mouse.clone());
        events.extend(console_keys("c"));
        assert_eq!(
            deliver(waiting(events)),
            [Event::Paste("a\nb".to_owned()), mouse.clone()]
                .into_iter()
                .chain(console_keys("c"))
                .collect::<Vec<_>>()
        );

        let escape = press(KeyCode::Esc, KeyModifiers::NONE);
        let mut events = console_keys("xy");
        events.push(escape.clone());
        assert_eq!(
            deliver(waiting(events)),
            [Event::Paste("xy".to_owned()), escape]
        );
    }

    #[test]
    fn a_run_ends_when_the_next_key_is_not_waiting() {
        let mut script = waiting(console_keys("ab"));
        script
            .0
            .extend(console_keys("\r").into_iter().map(|event| (event, false)));
        let enter = console_keys("\r");
        assert_eq!(
            deliver(script),
            [Event::Paste("ab".to_owned())]
                .into_iter()
                .chain(enter)
                .collect::<Vec<_>>(),
            "an Enter typed after the paste settled submits"
        );
    }

    #[test]
    fn shortcuts_are_not_pasted_text() {
        let ctrl_c = press(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let alt_x = press(KeyCode::Char('x'), KeyModifiers::ALT);
        let back_tab = press(KeyCode::BackTab, KeyModifiers::SHIFT);
        for shortcut in [ctrl_c, alt_x, back_tab] {
            assert_eq!(pasted_character(&shortcut), None, "{shortcut:?}");
        }
        let alt_gr_at = press(
            KeyCode::Char('@'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        );
        assert_eq!(pasted_character(&alt_gr_at), Some('@'));
        let line_feed = press(KeyCode::Enter, KeyModifiers::CONTROL);
        assert_eq!(pasted_character(&line_feed), Some('\n'));
        let upper = press(KeyCode::Char('Q'), KeyModifiers::SHIFT);
        assert_eq!(pasted_character(&upper), Some('Q'));
    }
}

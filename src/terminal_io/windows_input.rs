//! Keep the Windows console in the record mode that Crossterm reads.

use std::{collections::VecDeque, io, time::Duration};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind};

use super::key_paste::EventSource;

/// A process sharing the console can switch it to VT input after fullscreen entry.
/// Only undo that switch while we own mouse capture. Crossterm restores the original
/// console mode when the session gives the terminal back.
#[cfg(windows)]
pub(super) fn restore_record_input() -> bool {
    use std::{ffi::c_void, os::windows::io::AsRawHandle, sync::atomic::Ordering};

    const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleMode(input: *mut c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(input: *mut c_void, mode: u32) -> i32;
    }

    if super::ACTIVE_FULLSCREEN_SESSIONS.load(Ordering::Acquire) == 0 {
        return false;
    }
    let stdin = io::stdin();
    let input = stdin.as_raw_handle();
    let mut mode = 0;
    // SAFETY: stdin owns the handle for both calls and the mode pointer is writable.
    unsafe {
        if GetConsoleMode(input, &mut mode) == 0 || mode & ENABLE_VIRTUAL_TERMINAL_INPUT == 0 {
            return false;
        }
        // Even if the console rejects the change, the queued reports still need decoding.
        SetConsoleMode(input, mode & !ENABLE_VIRTUAL_TERMINAL_INPUT);
    }
    true
}

pub(super) struct ConsoleInput<S, F> {
    source: S,
    restore: F,
    recovering: bool,
    pending: VecDeque<Event>,
}

impl<S: EventSource, F: FnMut() -> bool> ConsoleInput<S, F> {
    pub(super) fn new(source: S, restore: F) -> Self {
        Self {
            source,
            restore,
            recovering: false,
            pending: VecDeque::new(),
        }
    }

    /// ConPTY queues one key press per VT character. Crossterm discards the ESC
    /// but leaves the rest of the report. Keep the lookahead on a mismatch, including
    /// key releases, which distinguish a console paste from a converted report.
    fn take_mouse_report(&mut self) -> io::Result<bool> {
        let mut field = 0;
        let mut digits = 0;
        while let Some(event) = self.source.next_event(Duration::ZERO)? {
            let character = raw_character(&event);
            self.pending.push_back(event);
            match character {
                Some('<') if field == 0 => field = 1,
                Some('0'..='9') if field > 0 && digits < 5 => digits += 1,
                Some(';') if digits > 0 && field < 3 => {
                    field += 1;
                    digits = 0;
                }
                Some('M' | 'm') if field == 3 && digits > 0 => {
                    self.pending.clear();
                    return Ok(true);
                }
                _ => break,
            }
        }
        Ok(false)
    }
}

fn raw_character(event: &Event) -> Option<char> {
    match event {
        Event::Key(KeyEvent {
            code: KeyCode::Char(ch),
            modifiers,
            kind: KeyEventKind::Press,
            ..
        }) if modifiers.is_empty() => Some(*ch),
        _ => None,
    }
}

impl<S: EventSource, F: FnMut() -> bool> EventSource for ConsoleInput<S, F> {
    fn next_event(&mut self, timeout: Duration) -> io::Result<Option<Event>> {
        let mut wait = timeout;
        loop {
            let next = match self.pending.pop_front() {
                Some(event) => Some(event),
                None => self.source.next_event(wait)?,
            };
            let Some(event) = next else {
                // A zero-time poll can discard just the ESC between reports.
                // Only a real idle gap marks the end of the converted input.
                if !wait.is_zero() {
                    self.recovering = (self.restore)();
                }
                return Ok(None);
            };
            let Some(ch @ ('[' | '\x7f')) = raw_character(&event) else {
                return Ok(Some(event));
            };
            // A shared process can change the mode while the reader is blocked.
            self.recovering |= (self.restore)();
            if !self.recovering {
                return Ok(Some(event));
            }
            if ch == '\x7f' {
                return Ok(Some(Event::Key(KeyCode::Backspace.into())));
            }
            if !self.take_mouse_report()? {
                return Ok(Some(event));
            }
            wait = Duration::ZERO;
        }
    }
}

//! Characters typed with AltGr on Windows.
//!
//! Windows reports AltGr as Ctrl and Alt held together, so `@` on a German keyboard arrives as
//! Ctrl+Alt+@, and an application that keeps Ctrl for its shortcuts would never see it typed. The
//! keyboard layout tells such a character from a real Ctrl+Alt shortcut: the console has no text
//! for a shortcut, which therefore carries the character that its key types alone.

use crossterm::event::{Event, KeyCode, KeyModifiers};

const ALT_GR: KeyModifiers = KeyModifiers::CONTROL.union(KeyModifiers::ALT);

/// `event` as plain text when AltGr typed its character, and unchanged otherwise.
///
/// `types` tells whether some key of the layout types a character while the given modifiers are
/// held. A character that no key types alone cannot come from a shortcut either.
pub(super) fn as_text(mut event: Event, types: impl Fn(char, KeyModifiers) -> bool) -> Event {
    if let Event::Key(key) = &mut event
        && let KeyCode::Char(character) = key.code
        && key.modifiers.contains(ALT_GR)
        && (types(character, key.modifiers) || !types(character, KeyModifiers::NONE))
    {
        key.modifiers.remove(ALT_GR);
    }
    event
}

#[cfg(windows)]
pub(super) use layout::types;

#[cfg(windows)]
mod layout {
    use std::{ffi::c_void, ptr};

    use crossterm::event::KeyModifiers;

    /// The virtual keys that stand for the modifiers a character can need.
    const MODIFIER_KEYS: [(KeyModifiers, usize); 3] = [
        (KeyModifiers::SHIFT, 0x10),
        (KeyModifiers::CONTROL, 0x11),
        (KeyModifiers::ALT, 0x12),
    ];
    const KEY_DOWN: u8 = 0x80;
    /// Asks for the character without touching a dead key that waits for its letter.
    const KEEP_KEYBOARD_STATE: u32 = 1 << 2;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindowThreadProcessId(window: *mut c_void, process: *mut u32) -> u32;
        fn GetKeyboardLayout(thread: u32) -> *mut c_void;
        fn ToUnicodeEx(
            virtual_key: u32,
            scan_code: u32,
            key_state: *const u8,
            text: *mut u16,
            text_len: i32,
            flags: u32,
            layout: *mut c_void,
        ) -> i32;
    }

    /// Whether some key of the active layout types `character` while `modifiers` are held. Caps
    /// Lock may have changed the case of a letter, so the case does not count.
    pub(in super::super) fn types(character: char, modifiers: KeyModifiers) -> bool {
        let mut key_state = [0_u8; 256];
        for (modifier, key) in MODIFIER_KEYS {
            if modifiers.contains(modifier) {
                key_state[key] = KEY_DOWN;
            }
        }
        // The layout belongs to the window that has the keyboard, which is where crossterm looks
        // for it too. Without such a window this is the layout of the current thread.
        // SAFETY: none of these calls keeps a pointer, and a null process ID is allowed.
        let layout = unsafe {
            GetKeyboardLayout(GetWindowThreadProcessId(
                GetForegroundWindow(),
                ptr::null_mut(),
            ))
        };
        let wanted = character.to_lowercase().collect::<String>();
        (0x20_u32..0xff).any(|virtual_key| {
            let mut text = [0_u16; 8];
            // SAFETY: the key state holds the 256 bytes that the call reads, and the call writes
            // at most the length of `text` that it is given.
            let written = unsafe {
                ToUnicodeEx(
                    virtual_key,
                    0,
                    key_state.as_ptr(),
                    text.as_mut_ptr(),
                    text.len() as i32,
                    KEEP_KEYBOARD_STATE,
                    layout,
                )
            };
            // A dead key reports a negative count: it has typed nothing yet.
            usize::try_from(written)
                .ok()
                .and_then(|written| text.get(..written))
                .is_some_and(|typed| String::from_utf16_lossy(typed).to_lowercase() == wanted)
        })
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyEvent;

    use super::*;

    fn press(character: char, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(KeyCode::Char(character), modifiers))
    }

    #[test]
    fn alt_gr_types_text_while_ctrl_alt_shortcuts_keep_their_modifiers() {
        // `]` is AltGr+9 on a German keyboard and a key of its own on a US one.
        let german = |character: char, modifiers: KeyModifiers| {
            let typed = if modifiers.contains(ALT_GR) {
                "@€[]{}\\|~"
            } else {
                "q79"
            };
            typed.contains(character)
        };
        let us = |character: char, modifiers: KeyModifiers| {
            modifiers.is_empty() && "q79[]\\".contains(character)
        };
        for character in ['@', '€', ']', '\\'] {
            assert_eq!(
                as_text(press(character, ALT_GR), german),
                press(character, KeyModifiers::NONE),
                "{character}"
            );
        }
        assert_eq!(
            as_text(press('Ą', ALT_GR | KeyModifiers::SHIFT), us),
            press('Ą', KeyModifiers::SHIFT),
            "a shortcut never carries a character that no key types alone"
        );

        let shortcut = press('q', ALT_GR);
        assert_eq!(as_text(shortcut.clone(), german), shortcut);
        let shortcut = press(']', ALT_GR);
        assert_eq!(as_text(shortcut.clone(), us), shortcut);
        let ctrl = press('@', KeyModifiers::CONTROL);
        assert_eq!(as_text(ctrl.clone(), german), ctrl);
    }
}

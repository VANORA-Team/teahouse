//! Terminal lifecycle, rendering, and event acquisition.

// Only the Unix mouse-tracking choice reads the environment.
#[cfg(unix)]
use std::env;
use std::{
    collections::VecDeque,
    io::{self, Write},
    sync::{
        Arc, Mutex, MutexGuard, Once,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{Context, Result};
#[cfg(unix)]
use crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::{
    cursor::{Hide, Show},
    event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind,
    },
    execute,
    style::{Print, ResetColor},
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    Frame, Terminal,
    backend::{CrosstermBackend, TestBackend},
    layout::Rect,
};

use crate::{
    capabilities::TerminalCapabilities,
    main_screen::{MainScreenRenderer, buffer_to_lines},
};

#[cfg(any(windows, test))]
mod alt_gr;
mod key_paste;
#[cfg(any(windows, test))]
mod windows_input;

use key_paste::EventSource;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ScreenMode {
    Regular,
    #[default]
    Fullscreen,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TerminalOptions {
    pub mode: ScreenMode,
    pub show_hardware_cursor: bool,
    pub clear_on_shrink: bool,
}

/// Application-owned terminal effects that must be cleared before handing the terminal back.
pub trait TerminalEffects: Send {
    fn clear(&mut self) -> Vec<String>;
}

impl TerminalEffects for () {
    fn clear(&mut self) -> Vec<String> {
        Vec::new()
    }
}

pub struct TerminalSession<E: TerminalEffects = ()> {
    terminal_io: TerminalIo<E>,
    keyboard_support: Option<KeyboardSupport>,
    // Render callbacks can read the profile while the terminal I/O lock is held.
    capabilities: Mutex<TerminalCapabilities>,
}

/// Result of a terminal's startup keyboard query, including a timed-out query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyboardSupport {
    Kitty,
    Legacy,
    Unknown,
}

pub struct TerminalIo<E: TerminalEffects = ()>(Arc<Mutex<TerminalState<E>>>);

impl<E: TerminalEffects> Clone for TerminalIo<E> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

struct TerminalState<E> {
    pub restored: bool,
    pub tui_mode: ScreenMode,
    /// Row history for `tuiMode=regular`; unused in fullscreen mode.
    pub main_screen: MainScreenRenderer,
    pub terminal_focused: bool,
    pub keyboard_enhancement_pushed: bool,
    pub modify_other_keys_active: bool,
    // Bumped whenever the alternate screen is entered or left, so the frame
    // loop knows the terminal no longer shows the previous frame.
    pub generation: u64,
    // The OSC 7501 status, window title, and OSC 9;4 progress the terminal was
    // told last. They outlive the alternate screen, so the session clears and
    // re-reports them.
    effects: E,
    clear_on_shrink: bool,
    panic_registered: bool,
}

static PANIC_HOOK: Once = Once::new();
static ACTIVE_SESSIONS: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_FULLSCREEN_SESSIONS: AtomicUsize = AtomicUsize::new(0);

fn register_active_session(mode: ScreenMode) {
    ACTIVE_SESSIONS.fetch_add(1, Ordering::AcqRel);
    if mode == ScreenMode::Fullscreen {
        ACTIVE_FULLSCREEN_SESSIONS.fetch_add(1, Ordering::AcqRel);
    }
}

fn unregister_active_session(mode: ScreenMode) {
    ACTIVE_SESSIONS.fetch_sub(1, Ordering::AcqRel);
    if mode == ScreenMode::Fullscreen {
        ACTIVE_FULLSCREEN_SESSIONS.fetch_sub(1, Ordering::AcqRel);
    }
}

fn restore_terminal_on_panic() {
    let active = ACTIVE_SESSIONS.load(Ordering::Acquire) > 0;
    let fullscreen = ACTIVE_FULLSCREEN_SESSIONS.load(Ordering::Acquire) > 0;
    if active || terminal::is_raw_mode_enabled().unwrap_or(false) {
        let mode = if fullscreen || !active {
            ScreenMode::Fullscreen
        } else {
            ScreenMode::Regular
        };
        restore_terminal(mode, true, true, &[]);
    }
}

fn install_panic_hook() {
    PANIC_HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // Restore the terminal before the previous hook prints so the panic
            // message lands on the normal screen in cooked mode.
            restore_terminal_on_panic();
            previous(info);
        }));
    });
}

impl<E: TerminalEffects> TerminalIo<E> {
    fn lock(&self) -> MutexGuard<'_, TerminalState<E>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn generation(&self) -> u64 {
        self.lock().generation
    }

    pub fn tui_mode(&self) -> ScreenMode {
        self.lock().tui_mode
    }

    pub fn is_terminal_focused(&self) -> bool {
        self.lock().terminal_focused
    }

    pub fn set_terminal_focused(&self, focused: bool) {
        self.lock().terminal_focused = focused;
    }

    pub fn set_clear_on_shrink(&self, enabled: bool) {
        self.lock().clear_on_shrink = enabled;
    }

    pub fn restore(&self) {
        let mut state = self.lock();
        if !state.restored {
            state.restored = true;
            let program_status = state.effects.clear();
            if state.tui_mode == ScreenMode::Regular {
                // Leave the shell prompt below the last main-screen frame. The
                // frame itself stays on screen and in scrollback.
                let finish = state.main_screen.finish();
                if !finish.is_empty() {
                    let mut stdout = io::stdout();
                    let _ = stdout.write_all(finish.as_bytes());
                    let _ = stdout.flush();
                }
            }
            restore_terminal(
                state.tui_mode,
                state.keyboard_enhancement_pushed,
                state.modify_other_keys_active,
                &program_status,
            );
            if state.panic_registered {
                state.panic_registered = false;
                unregister_active_session(state.tui_mode);
            }
            state.generation = state.generation.wrapping_add(1);
        }
    }
}

/// The mouse tracking modes fullscreen leaves on after crossterm's `EnableMouseCapture` outside a
/// terminal multiplexer: all-motion tracking (1003) reports every pointer move, which the hover
/// needs, while button-event tracking (1002) still reports drags and the wheel.
#[cfg(any(unix, test))]
const MOUSE_TRACKING_ALL_MOTION: &str = "\x1b[?1003h\x1b[?1002h";

/// The modes inside a terminal multiplexer, which forwards pointer reports to its own panes: button
/// drags and the wheel stay, and all-motion tracking stays off so pointing the mouse reports
/// nothing.
#[cfg(any(unix, test))]
const MOUSE_TRACKING_BUTTON_MOTION: &str = "\x1b[?1003l\x1b[?1002h";

/// The exit sequence that turns all-motion tracking off again before `DisableMouseCapture` drops
/// the remaining mouse modes.
#[cfg(any(unix, test))]
pub const MOUSE_TRACKING_OFF: &str = "\x1b[?1003l";

/// The mouse tracking sequence fullscreen writes after crossterm's `EnableMouseCapture`.
///
/// A bare terminal reports every pointer move (1003), which the scrollbar hover follows. Pi keeps
/// 1002 only under `tmux`, `zellij`, and `screen`, where every report is forwarded through the
/// multiplexer; this mirrors that choice.
#[cfg(any(unix, test))]
pub fn mouse_tracking_sequence(tmux: bool, zellij: bool, sty: bool, term: &str) -> &'static str {
    let multiplexed =
        tmux || zellij || sty || term.starts_with("tmux") || term.starts_with("screen");
    if multiplexed {
        MOUSE_TRACKING_BUTTON_MOTION
    } else {
        MOUSE_TRACKING_ALL_MOTION
    }
}

#[cfg(unix)]
fn terminal_mouse_tracking_sequence() -> &'static str {
    mouse_tracking_sequence(
        env::var_os("TMUX").is_some(),
        env::var_os("ZELLIJ").is_some(),
        env::var_os("STY").is_some(),
        &env::var("TERM").unwrap_or_default().to_ascii_lowercase(),
    )
}

impl<E: TerminalEffects> TerminalSession<E> {
    pub fn enter(options: TerminalOptions, effects: E) -> Result<Self> {
        Self::enter_with_detection(options, effects, None)
    }

    /// Use a result collected by the application before taking the terminal lease.
    pub fn enter_with_keyboard_support(
        options: TerminalOptions,
        effects: E,
        keyboard_support: KeyboardSupport,
    ) -> Result<Self> {
        Self::enter_with_detection(options, effects, Some(keyboard_support))
    }

    fn enter_with_detection(
        options: TerminalOptions,
        effects: E,
        keyboard_support: Option<KeyboardSupport>,
    ) -> Result<Self> {
        install_panic_hook();
        terminal::enable_raw_mode().context("enable terminal raw mode")?;
        register_active_session(options.mode);
        let mut capabilities = TerminalCapabilities::detect();
        capabilities.mouse &= options.mode == ScreenMode::Fullscreen;
        let session = Self {
            capabilities: Mutex::new(capabilities),
            terminal_io: TerminalIo(Arc::new(Mutex::new(TerminalState {
                tui_mode: options.mode,
                main_screen: MainScreenRenderer::default(),
                restored: false,
                terminal_focused: false,
                keyboard_enhancement_pushed: false,
                modify_other_keys_active: false,
                generation: 0,
                effects,
                clear_on_shrink: options.clear_on_shrink,
                panic_registered: true,
            }))),
            keyboard_support,
        };
        if let Err(error) = session.enter_modes(options.show_hardware_cursor) {
            session.terminal_io.restore();
            return Err(error);
        }
        Ok(session)
    }

    pub fn reenter(&self, show_hardware_cursor: bool) -> Result<()> {
        terminal::enable_raw_mode().context("enable terminal raw mode")?;
        {
            let mut state = self.terminal_io.lock();
            state.restored = false;
            if !state.panic_registered {
                state.panic_registered = true;
                register_active_session(state.tui_mode);
            }
        }
        if let Err(error) = self.enter_modes(show_hardware_cursor) {
            self.terminal_io.restore();
            return Err(error);
        }
        Ok(())
    }

    fn enter_modes(&self, show_hardware_cursor: bool) -> Result<()> {
        #[cfg(not(unix))]
        let keyboard = self.keyboard_support.unwrap_or(KeyboardSupport::Unknown);
        #[cfg(unix)]
        let keyboard;
        let mut stdout = io::stdout();
        #[cfg(unix)]
        let mut keyboard_enhancement_pushed = false;
        #[cfg(not(unix))]
        let keyboard_enhancement_pushed = false;
        #[cfg(unix)]
        let mut modify_other_keys_active = false;
        #[cfg(not(unix))]
        let modify_other_keys_active = false;
        // Crossterm only emits Event::Paste after bracketed paste mode is enabled.
        // Without it, a multi-line clipboard paste can arrive as ordinary keys,
        // where Enter can trigger the application's submit action.
        let tui_mode = self.terminal_io.tui_mode();
        // The main screen keeps scrollback, so regular mode never enters the
        // alternate screen and never captures the mouse; the terminal's own
        // wheel scrolling moves the scrollback instead. It always hides the
        // hardware cursor because `draw` paints the fake cursor into the frame.
        let enter_result = if tui_mode == ScreenMode::Regular {
            execute!(stdout, Hide, EnableBracketedPaste, Print("\x1b[?1004h"))
        } else {
            match show_hardware_cursor {
                true => {
                    execute!(
                        stdout,
                        EnterAlternateScreen,
                        EnableBracketedPaste,
                        EnableMouseCapture,
                        Print("\x1b[?1004h")
                    )
                }
                false => {
                    execute!(
                        stdout,
                        EnterAlternateScreen,
                        Hide,
                        EnableBracketedPaste,
                        EnableMouseCapture,
                        Print("\x1b[?1004h")
                    )
                }
            }
        };
        if let Err(error) = enter_result {
            restore_terminal(
                tui_mode,
                keyboard_enhancement_pushed,
                modify_other_keys_active,
                &[],
            );
            return Err(error).context("enter alternate screen");
        }
        #[cfg(unix)]
        {
            // Keep Shift modifiers intact for existing TUI key bindings while
            // requesting unambiguous keys and press/repeat/release event kinds.
            // Kitty terminals ignore unsupported progressive-enhancement flags.
            if let Err(error) = execute!(
                stdout,
                PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                        | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                        | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                )
            ) {
                restore_terminal(tui_mode, false, modify_other_keys_active, &[]);
                return Err(error).context("enable enhanced terminal keyboard input");
            }
            keyboard_enhancement_pushed = true;
            // Crossterm's query uses the same Kitty flags reply + DA sentinel as
            // Pi, while retaining unrelated input events in its event reader.
            // Query after pushing so a supported terminal reports the active
            // flags. Fall back to xterm modifyOtherKeys only when the query
            // confirms Kitty is unsupported; a timeout leaves input mode alone.
            keyboard = self.keyboard_support.unwrap_or_else(|| {
                match terminal::supports_keyboard_enhancement() {
                    Ok(true) => KeyboardSupport::Kitty,
                    Ok(false) => KeyboardSupport::Legacy,
                    Err(_) => KeyboardSupport::Unknown,
                }
            });
            if keyboard == KeyboardSupport::Legacy {
                // Xterm normally sends CSI 27;modifier;key~, which Crossterm 0.29 drops.
                // Request CSI-u before enabling modified keys, including Ctrl+J and Ctrl+B.
                if let Err(error) = execute!(stdout, Print("\x1b[>4;1f\x1b[>4;2m")) {
                    restore_terminal(tui_mode, keyboard_enhancement_pushed, true, &[]);
                    return Err(error).context("enable modifyOtherKeys fallback");
                }
                modify_other_keys_active = true;
            }
        }
        #[cfg(unix)]
        // EnableMouseCapture turns on normal tracking (1000), button-event tracking (1002) and
        // all-motion tracking (1003). Fullscreen keeps drag and wheel reports and adds every
        // pointer move outside a multiplexer, which is what the scrollbar hover reads; inside one
        // the tracking stops at button drags, because a multiplexer forwards each report to its
        // own panes. Main-screen mode leaves the mouse to the terminal so its wheel and selection
        // operate on the scrollback.
        if tui_mode == ScreenMode::Fullscreen
            && let Err(error) = execute!(stdout, Print(terminal_mouse_tracking_sequence()))
        {
            restore_terminal(
                tui_mode,
                keyboard_enhancement_pushed,
                modify_other_keys_active,
                &[],
            );
            return Err(error).context("enable pointer-motion tracking for the scrollbar hover");
        }
        let mut state = self.terminal_io.lock();
        state.restored = false;
        state.terminal_focused = true;
        state.keyboard_enhancement_pushed = keyboard_enhancement_pushed;
        state.modify_other_keys_active = modify_other_keys_active;
        state.generation = state.generation.wrapping_add(1);
        self.capabilities
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keyboard = keyboard;
        Ok(())
    }

    /// Returns the last successful entry's profile and the current cell dimensions.
    /// Reading the window size does not send a terminal query or consume input.
    pub fn capabilities(&self) -> TerminalCapabilities {
        let mut profile = *self.capabilities.lock().unwrap_or_else(|e| e.into_inner());
        profile.cell_pixels = terminal::window_size().ok().and_then(|window| {
            let width = window.width.checked_div(window.columns)?;
            let height = window.height.checked_div(window.rows)?;
            (width > 0 && height > 0).then_some((width, height))
        });
        profile
    }

    pub fn terminal_io(&self) -> TerminalIo<E> {
        self.terminal_io.clone()
    }
}

impl<E: TerminalEffects> Drop for TerminalSession<E> {
    fn drop(&mut self) {
        self.terminal_io.restore();
    }
}

fn restore_terminal(
    tui_mode: ScreenMode,
    _keyboard_enhancement_pushed: bool,
    modify_other_keys_active: bool,
    program_status: &[String],
) {
    let mut stdout = io::stdout();
    // Restore each terminal mode independently so one failed escape write does
    // not prevent the remaining best-effort cleanup actions.
    // A panic can unwind through a frame whose synchronized update was begun
    // but never ended; end it first so the restored terminal actually shows
    // what comes next, including the panic message. Ending one that never
    // began is harmless.
    let _ = execute!(stdout, terminal::EndSynchronizedUpdate);
    // The program status and title are terminal state rather than screen content,
    // so they are cleared here: leaving them behind would keep a stale "working"
    // marker in the tab and tmux titles after the TUI is gone.
    for sequence in program_status {
        let _ = write!(stdout, "{sequence}");
    }
    let _ = write!(stdout, "\x1b[?1004l");
    let _ = execute!(stdout, DisableBracketedPaste);
    if tui_mode == ScreenMode::Fullscreen {
        // `DisableMouseCapture` already turns 1003 off; writing it first keeps the terminal from
        // reporting every pointer move even if the remaining mouse modes outlive a failed restore.
        #[cfg(unix)]
        let _ = execute!(stdout, Print(MOUSE_TRACKING_OFF));
        let _ = execute!(stdout, DisableMouseCapture);
    }
    #[cfg(unix)]
    if _keyboard_enhancement_pushed {
        // Pop before leaving the alternate screen; Kitty stores these flags
        // per screen and this preserves the terminal's previous state.
        let _ = execute!(stdout, PopKeyboardEnhancementFlags);
    }
    if modify_other_keys_active {
        let _ = execute!(stdout, Print("\x1b[>4;0m\x1b[>4f"));
    }
    let _ = execute!(stdout, ResetColor);
    let _ = execute!(stdout, Show);
    if tui_mode == ScreenMode::Fullscreen {
        let _ = execute!(stdout, LeaveAlternateScreen);
    }
    let _ = stdout.flush();
    let _ = terminal::disable_raw_mode();
}

pub struct TerminationSignal {
    #[cfg(unix)]
    pub interrupt: tokio::signal::unix::Signal,
    #[cfg(unix)]
    pub terminate: tokio::signal::unix::Signal,
    #[cfg(unix)]
    pub hangup: tokio::signal::unix::Signal,
    #[cfg(unix)]
    pub quit: tokio::signal::unix::Signal,
    #[cfg(windows)]
    pub ctrl_c: tokio::signal::windows::CtrlC,
    #[cfg(windows)]
    pub ctrl_break: tokio::signal::windows::CtrlBreak,
    #[cfg(windows)]
    pub ctrl_close: tokio::signal::windows::CtrlClose,
    #[cfg(windows)]
    pub ctrl_logoff: tokio::signal::windows::CtrlLogoff,
    #[cfg(windows)]
    pub ctrl_shutdown: tokio::signal::windows::CtrlShutdown,
}

impl TerminationSignal {
    pub fn new() -> Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self {
                interrupt:
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
                        .context("listen for SIGINT")?,
                terminate:
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                        .context("listen for SIGTERM")?,
                hangup: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
                    .context("listen for SIGHUP")?,
                quit: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::quit())
                    .context("listen for SIGQUIT")?,
            })
        }
        #[cfg(not(unix))]
        {
            #[cfg(windows)]
            {
                Ok(Self {
                    ctrl_c: tokio::signal::windows::ctrl_c().context("listen for Ctrl+C")?,
                    ctrl_break: tokio::signal::windows::ctrl_break()
                        .context("listen for Ctrl+Break")?,
                    ctrl_close: tokio::signal::windows::ctrl_close()
                        .context("listen for console close")?,
                    ctrl_logoff: tokio::signal::windows::ctrl_logoff()
                        .context("listen for logoff")?,
                    ctrl_shutdown: tokio::signal::windows::ctrl_shutdown()
                        .context("listen for system shutdown")?,
                })
            }
            #[cfg(not(windows))]
            {
                Ok(Self {})
            }
        }
    }

    pub async fn wait(mut self) -> Result<i32> {
        #[cfg(unix)]
        {
            tokio::select! {
                _ = self.interrupt.recv() => Ok(130),
                _ = self.terminate.recv() => Ok(143),
                _ = self.hangup.recv() => Ok(129),
                _ = self.quit.recv() => Ok(131),
            }
        }
        #[cfg(windows)]
        {
            tokio::select! {
                _ = self.ctrl_c.recv() => Ok(130),
                _ = self.ctrl_break.recv() => Ok(131),
                _ = self.ctrl_close.recv() => Ok(1),
                _ = self.ctrl_logoff.recv() => Ok(1),
                _ = self.ctrl_shutdown.recv() => Ok(1),
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            tokio::signal::ctrl_c()
                .await
                .context("listen for Ctrl+C")
                .map(|()| 130)
        }
    }
}

/// The terminal events one loop iteration applies.
///
/// The startup palette bytes come first, then whatever a handler put back, then the events the
/// terminal already delivered. A key burst is drained as one batch so the loop applies the keys
/// that arrived before it paints once: pi reads a block of stdin and renders the result, and a
/// slow paint must not leave keys waiting in the tty after the user released the key. A pointer
/// drag is folded into its newest sample because the handlers place the pointer by position, and
/// a run of resizes into the last size for the same reason.
pub fn drain_terminal_events(
    deferred: &mut VecDeque<Event>,
    pending_input: &mut VecDeque<u8>,
    terminal_rx: &std::sync::mpsc::Receiver<Event>,
) -> Result<Vec<Event>> {
    let mut events = Vec::new();
    while let Some(event) = pending_input_event(pending_input) {
        let key = is_key_press(&event);
        events.push(event);
        if !key || events.len() >= MAX_DRAINED_KEY_EVENTS {
            return Ok(events);
        }
    }
    while let Some(event) = deferred.pop_front() {
        let key = is_key_press(&event);
        events.push(event);
        if !key || events.len() >= MAX_DRAINED_KEY_EVENTS {
            return Ok(events);
        }
    }
    while events.len() < MAX_DRAINED_KEY_EVENTS {
        let Ok(event) = terminal_rx.try_recv() else {
            break;
        };
        // A pointer that reports every cell would otherwise queue one frame per sample: a drag
        // would trail the pointer and keep moving after the button is released. The handlers
        // place the pointer by position, so only the newest sample is worth painting. A window
        // being resized reports every size it passes through, and each one lays the whole
        // view out again at its width, so only the size the terminal ends on is applied.
        if is_pointer_motion(&event) || matches!(event, Event::Resize(..)) {
            let mut latest = event;
            for _ in 0..MAX_COALESCED_EVENTS {
                let Ok(pending) = terminal_rx.try_recv() else {
                    break;
                };
                match coalesce_repeated_event(&latest, pending) {
                    Ok(newest) => latest = newest,
                    Err(queued_event) => {
                        deferred.push_front(queued_event);
                        break;
                    }
                }
            }
            events.push(latest);
            break;
        }
        let key = is_key_press(&event);
        events.push(event);
        if !key {
            break;
        }
    }
    Ok(events)
}

/// The most key presses one loop iteration applies before it paints.
pub const MAX_DRAINED_KEY_EVENTS: usize = 64;

/// Whether `event` is a key press or repeat.
fn is_key_press(event: &Event) -> bool {
    matches!(
        event,
        Event::Key(key) if matches!(key.kind, crossterm::event::KeyEventKind::Press | crossterm::event::KeyEventKind::Repeat)
    )
}

/// The most motion samples or resizes one loop iteration folds into a single paint.
const MAX_COALESCED_EVENTS: usize = 256;

/// Whether `event` moves the pointer without changing the buttons or the wheel.
fn is_pointer_motion(event: &Event) -> bool {
    matches!(
        event,
        Event::Mouse(mouse)
            if matches!(
                mouse.kind,
                MouseEventKind::Moved | MouseEventKind::Drag(MouseButton::Left)
            )
    )
}

/// Folds one waiting event into a batch of pointer motion or of resizes.
///
/// The newest motion sample replaces the one the batch kept, so a drag that reported ten cells
/// ends on the tenth, and the newest size replaces an older one. Any other event ends the batch and
/// goes back to the caller, which queues it for the next iteration: a press, a release, a key, or a
/// wheel step all change something the dropped samples could not.
fn coalesce_repeated_event(latest: &Event, pending: Event) -> std::result::Result<Event, Event> {
    let same_kind = if is_pointer_motion(latest) {
        is_pointer_motion(&pending)
    } else {
        matches!(latest, Event::Resize(..)) && matches!(pending, Event::Resize(..))
    };
    if same_kind { Ok(pending) } else { Err(pending) }
}

/// Turn bytes cached by the startup palette query back into the keys they
/// encode, so a key pressed while the terminal answered is not swallowed.
fn pending_input_event(pending: &mut VecDeque<u8>) -> Option<Event> {
    loop {
        let first = *pending.front()?;
        if first == 0x1b {
            if pending.len() == 1 {
                pending.pop_front();
                return Some(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
            }
            match pending.get(1).copied() {
                Some(b']') => {
                    // Consume OSC reply/control sequences (BEL or ST terminated)
                    // instead of surfacing their payload bytes as typed keys.
                    let mut index = 2;
                    let mut end = None;
                    while index < pending.len() {
                        if pending[index] == 0x07 {
                            end = Some(index + 1);
                            break;
                        }
                        if pending[index] == 0x1b && pending.get(index + 1) == Some(&b'\\') {
                            end = Some(index + 2);
                            break;
                        }
                        index += 1;
                    }
                    let Some(end) = end else {
                        pending.clear();
                        return None;
                    };
                    for _ in 0..end {
                        pending.pop_front();
                    }
                    continue;
                }
                Some(b'[') => {
                    let final_index = (2..pending.len()).find(|&idx| {
                        let byte = pending[idx];
                        (0x40..=0x7e).contains(&byte)
                    });
                    let Some(final_index) = final_index else {
                        pending.clear();
                        return None;
                    };
                    let mut sequence = Vec::with_capacity(final_index + 1);
                    for _ in 0..=final_index {
                        if let Some(byte) = pending.pop_front() {
                            sequence.push(byte);
                        }
                    }
                    let final_byte = sequence[sequence.len() - 1];
                    let params = &sequence[2..sequence.len() - 1];
                    if let Some(key) = decode_csi_key(params, final_byte) {
                        return Some(Event::Key(key));
                    }
                    continue;
                }
                Some(b'O') => {
                    if pending.len() < 3 {
                        pending.clear();
                        return None;
                    }
                    pending.pop_front();
                    pending.pop_front();
                    let code = pending.pop_front()?;
                    if let Some(key) = decode_ss3_key(code) {
                        return Some(Event::Key(key));
                    }
                    continue;
                }
                Some(0x1b) => {
                    pending.pop_front();
                    return Some(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
                }
                Some(_) => {
                    pending.pop_front();
                    let mut key = decode_plain_pending_key(pending)?;
                    key.modifiers |= KeyModifiers::ALT;
                    return Some(Event::Key(key));
                }
                None => unreachable!(),
            }
        }
        return decode_plain_pending_key(pending).map(Event::Key);
    }
}

fn decode_plain_pending_key(pending: &mut VecDeque<u8>) -> Option<KeyEvent> {
    let first = *pending.front()?;
    let key = match first {
        // In raw mode LF is Ctrl+J. Only CR is an unmodified Enter.
        b'\r' => {
            pending.pop_front();
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
        }
        b'\t' => {
            pending.pop_front();
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)
        }
        0x7f => {
            pending.pop_front();
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)
        }
        0x1b => {
            pending.pop_front();
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
        }
        0x00 => {
            pending.pop_front();
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)
        }
        0x01..=0x1a => {
            pending.pop_front();
            KeyEvent::new(
                KeyCode::Char(char::from(b'a' + first - 1)),
                KeyModifiers::CONTROL,
            )
        }
        0x1c..=0x1f => {
            pending.pop_front();
            KeyEvent::new(
                KeyCode::Char(char::from(b'4' + first - 0x1c)),
                KeyModifiers::CONTROL,
            )
        }
        _ => {
            let width = utf8_char_width(first);
            if pending.len() < width {
                pending.clear();
                return Some(KeyEvent::new(KeyCode::Char('\u{FFFD}'), KeyModifiers::NONE));
            }
            let bytes = pending.iter().copied().take(width).collect::<Vec<_>>();
            let decoded = std::str::from_utf8(&bytes).ok();
            for _ in 0..width {
                pending.pop_front();
            }
            let character = decoded
                .and_then(|text| text.chars().next())
                .unwrap_or('\u{FFFD}');
            let modifiers = if character.is_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            KeyEvent::new(KeyCode::Char(character), modifiers)
        }
    };
    Some(key)
}

fn decode_csi_modifiers(param: Option<u32>) -> KeyModifiers {
    let Some(bits) = param.and_then(|value| value.checked_sub(1)) else {
        return KeyModifiers::NONE;
    };
    let mut modifiers = KeyModifiers::NONE;
    if bits & 1 != 0 {
        modifiers |= KeyModifiers::SHIFT;
    }
    if bits & 2 != 0 {
        modifiers |= KeyModifiers::ALT;
    }
    if bits & 4 != 0 {
        modifiers |= KeyModifiers::CONTROL;
    }
    if bits & 8 != 0 {
        modifiers |= KeyModifiers::SUPER;
    }
    modifiers
}

fn parse_csi_part(part: &str) -> Option<u32> {
    let primary = part.split(':').next().unwrap_or(part);
    if primary.is_empty() {
        return None;
    }
    primary.parse::<u32>().ok()
}

fn decode_csi_key(params: &[u8], final_byte: u8) -> Option<KeyEvent> {
    let params_str = std::str::from_utf8(params).ok()?;
    if params_str
        .bytes()
        .any(|byte| !matches!(byte, b'0'..=b'9' | b';' | b':'))
    {
        return None;
    }
    let parts = if params_str.is_empty() {
        Vec::new()
    } else {
        params_str.split(';').collect::<Vec<_>>()
    };
    let first = parts.first().copied().and_then(parse_csi_part);
    if parts
        .get(1)
        .and_then(|part| part.split(':').nth(1))
        .is_some_and(|event_type| event_type == "3")
    {
        return None;
    }
    let second = parts.get(1).copied().and_then(parse_csi_part);
    match final_byte {
        b'A' => Some(KeyEvent::new(KeyCode::Up, decode_csi_modifiers(second))),
        b'B' => Some(KeyEvent::new(KeyCode::Down, decode_csi_modifiers(second))),
        b'C' => Some(KeyEvent::new(KeyCode::Right, decode_csi_modifiers(second))),
        b'D' => Some(KeyEvent::new(KeyCode::Left, decode_csi_modifiers(second))),
        b'H' => Some(KeyEvent::new(KeyCode::Home, decode_csi_modifiers(second))),
        b'F' => Some(KeyEvent::new(KeyCode::End, decode_csi_modifiers(second))),
        b'Z' => Some(KeyEvent::new(
            KeyCode::BackTab,
            decode_csi_modifiers(second) | KeyModifiers::SHIFT,
        )),
        b'~' if first == Some(27) && parts.len() == 3 => {
            // A startup query may have buffered input in xterm's original format.
            modified_key(parse_csi_part(parts[2])?, second?)
        }
        b'~' => {
            let code = match first? {
                1 | 7 => KeyCode::Home,
                2 => KeyCode::Insert,
                3 => KeyCode::Delete,
                4 | 8 => KeyCode::End,
                5 => KeyCode::PageUp,
                6 => KeyCode::PageDown,
                11..=15 => KeyCode::F((first? - 10) as u8),
                17..=21 => KeyCode::F((first? - 11) as u8),
                23..=24 => KeyCode::F((first? - 12) as u8),
                _ => return None,
            };
            Some(KeyEvent::new(code, decode_csi_modifiers(second)))
        }
        b'u' => modified_key(first?, second.unwrap_or(1)),
        _ => None,
    }
}

fn modified_key(codepoint: u32, modifier: u32) -> Option<KeyEvent> {
    let modifiers = decode_csi_modifiers(Some(modifier));
    let code = match codepoint {
        9 if modifiers.contains(KeyModifiers::SHIFT) => KeyCode::BackTab,
        9 => KeyCode::Tab,
        13 => KeyCode::Enter,
        27 => KeyCode::Esc,
        127 => KeyCode::Backspace,
        cp => KeyCode::Char(char::from_u32(cp)?),
    };
    Some(KeyEvent::new(code, modifiers))
}

fn decode_ss3_key(code: u8) -> Option<KeyEvent> {
    let key = match code {
        b'P' => KeyCode::F(1),
        b'Q' => KeyCode::F(2),
        b'R' => KeyCode::F(3),
        b'S' => KeyCode::F(4),
        b'H' => KeyCode::Home,
        b'F' => KeyCode::End,
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        _ => return None,
    };
    Some(KeyEvent::new(key, KeyModifiers::NONE))
}

fn utf8_char_width(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if (0xc0..=0xdf).contains(&first) {
        2
    } else if (0xe0..=0xef).contains(&first) {
        3
    } else if (0xf0..=0xf7).contains(&first) {
        4
    } else {
        1
    }
}

// Buffer a whole fullscreen frame so a large repaint does not reach the terminal in 1 KiB writes.
const FRAME_WRITE_BUFFER_BYTES: usize = 256 * 1024;

enum Screen {
    Regular(Option<Terminal<TestBackend>>),
    Fullscreen(Terminal<CrosstermBackend<io::BufWriter<io::Stdout>>>),
}

/// Renders the same Ratatui frame to either screen while holding the terminal lease.
pub struct TerminalRuntime {
    screen: Screen,
    generation: u64,
}

impl TerminalRuntime {
    pub fn new<E: TerminalEffects>(io: &TerminalIo<E>) -> Result<Self> {
        let screen = match io.tui_mode() {
            ScreenMode::Regular => Screen::Regular(None),
            ScreenMode::Fullscreen => Screen::Fullscreen(
                Terminal::new(CrosstermBackend::new(std::io::BufWriter::with_capacity(
                    FRAME_WRITE_BUFFER_BYTES,
                    std::io::stdout(),
                )))
                .context("create terminal")?,
            ),
        };
        Ok(Self {
            screen,
            generation: io.generation(),
        })
    }

    /// Writes `after_fullscreen` after the cells and before ending the synchronized update.
    /// Returns `None` if the terminal has been restored while the application was working.
    pub fn draw<E: TerminalEffects, T>(
        &mut self,
        terminal: &TerminalIo<E>,
        size: (u16, u16),
        before: impl FnOnce(&mut E) -> Vec<String>,
        render: impl FnOnce(&mut Frame<'_>) -> T,
        after_fullscreen: impl FnOnce(&T) -> Vec<u8>,
    ) -> Result<Option<T>> {
        let mut state = terminal.lock();
        if state.restored {
            return Ok(None);
        }
        let mut stdout = io::stdout();
        let effects = before(&mut state.effects);
        if !effects.is_empty() {
            for sequence in effects {
                stdout
                    .write_all(sequence.as_bytes())
                    .context("write terminal effects")?;
            }
            stdout.flush().context("flush terminal effects")?;
        }
        let (width, height) = (size.0.max(1), size.1.max(1));
        if self.generation != state.generation {
            self.generation = state.generation;
            match &mut self.screen {
                Screen::Regular(buffer) => {
                    *buffer = None;
                    state.main_screen.reset();
                }
                Screen::Fullscreen(terminal) => {
                    terminal
                        .resize(Rect::new(0, 0, width, height))
                        .context("reset terminal after re-enter")?;
                }
            }
        }
        let result = match &mut self.screen {
            Screen::Regular(buffer) => {
                if buffer.as_ref().is_none_or(|terminal| {
                    let area = terminal.backend().buffer().area();
                    (area.width, area.height) != (width, height)
                }) {
                    *buffer = Some(
                        Terminal::new(TestBackend::new(width, height))
                            .context("create main-screen terminal")?,
                    );
                }
                let terminal = buffer.as_mut().expect("initialized offscreen buffer");
                let mut result = None;
                terminal
                    .draw(|frame| result = Some(render(frame)))
                    .context("draw main-screen frame")?;
                let lines = buffer_to_lines(terminal.backend().buffer());
                let clear_on_shrink = state.clear_on_shrink;
                state.main_screen.set_clear_on_shrink(clear_on_shrink);
                // Android soft keyboards resize the terminal each time they open or close.
                state
                    .main_screen
                    .set_preserve_scrollback_on_height_change(cfg!(target_os = "android"));
                // The offscreen cursor marks the input method position. Keep the real
                // cursor hidden because the main screen paints its own cursor cell.
                let backend = terminal.backend();
                let caret = backend.cursor_visible().then(|| {
                    let position = backend.cursor_position();
                    (position.x, position.y)
                });
                let output =
                    state
                        .main_screen
                        .render_with_caret(lines, width.into(), height.into(), caret);
                if !output.is_empty() {
                    stdout
                        .write_all(output.as_bytes())
                        .context("write main-screen frame")?;
                    stdout.flush().context("flush main-screen frame")?;
                }
                result
            }
            Screen::Fullscreen(terminal) => {
                Some(draw_fullscreen(terminal, render, after_fullscreen)?)
            }
        };
        Ok(result)
    }
}

fn draw_fullscreen<W: Write, T>(
    terminal: &mut Terminal<CrosstermBackend<W>>,
    render: impl FnOnce(&mut Frame<'_>) -> T,
    after_fullscreen: impl FnOnce(&T) -> Vec<u8>,
) -> Result<T> {
    crossterm::queue!(terminal.backend_mut(), terminal::BeginSynchronizedUpdate)
        .context("begin synchronized frame")?;
    let draw: Result<T> = (|| {
        let mut result = None;
        terminal
            .draw(|frame| result = Some(render(frame)))
            .context("draw fullscreen frame")?;
        let result = result.expect("fullscreen frame was rendered");
        // Konsole updates the input method's cursor rectangle at the end of the sync.
        // Write the caret move on the same backend so it is applied before that update.
        terminal
            .backend_mut()
            .write_all(&after_fullscreen(&result))
            .context("write fullscreen frame effects")?;
        Ok(result)
    })();
    let end = execute!(terminal.backend_mut(), terminal::EndSynchronizedUpdate);
    let result = draw?;
    end.context("end synchronized frame")?;
    Ok(result)
}

type ReaderParts = (
    std::sync::mpsc::Receiver<Event>,
    tokio::sync::mpsc::UnboundedReceiver<()>,
    JoinHandle<()>,
);

#[cfg(test)]
type ReaderSpawner = Arc<dyn Fn(Arc<AtomicBool>) -> ReaderParts + Send + Sync>;

/// Waits for the next terminal event, for a screen that reads its input without
/// [`TerminalEvents`].
///
/// Windows reports AltGr as Ctrl+Alt. A character typed with it arrives without these modifiers,
/// here and from [`TerminalEvents`], so every consumer takes it as text. A Ctrl+Alt shortcut keeps
/// them.
pub fn read_event() -> io::Result<Event> {
    let event = crossterm::event::read()?;
    #[cfg(windows)]
    let event = alt_gr::as_text(event, alt_gr::types);
    Ok(event)
}

/// The terminal reader wakes the application without polling its render loop.
pub struct TerminalEvents {
    deferred: VecDeque<Event>,
    pending_input: VecDeque<u8>,
    rx: std::sync::mpsc::Receiver<Event>,
    wake: tokio::sync::mpsc::UnboundedReceiver<()>,
    stop: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
    #[cfg(test)]
    spawner: ReaderSpawner,
}

impl TerminalEvents {
    fn spawn_terminal_reader(stop: Arc<AtomicBool>) -> ReaderParts {
        let (tx, rx) = std::sync::mpsc::channel();
        let (wake_tx, wake) = tokio::sync::mpsc::unbounded_channel();
        let reader = thread::spawn(move || {
            let mut input = key_paste::terminal_input(&stop);
            // The event that ended a run of pasted keys, still to be delivered. It goes out before
            // the reader stops, so a suspend never drops an event the reader already took.
            let mut pending = None;
            loop {
                let event = match pending.take() {
                    Some(event) => event,
                    None if stop.load(Ordering::Acquire) => break,
                    None => match input.next_event(Duration::from_millis(50)) {
                        Ok(Some(event)) => event,
                        Ok(None) => continue,
                        Err(_) => break,
                    },
                };
                // A terminal that types a paste as keys gets it delivered as one paste, so its
                // line breaks never reach the application as Enter presses.
                let (events, ended_by) = key_paste::fold_key_paste(&mut input, event);
                pending = ended_by;
                if events.into_iter().any(|event| tx.send(event).is_err()) {
                    break;
                }
                let _ = wake_tx.send(());
            }
        });
        (rx, wake, reader)
    }

    pub fn new(pending_input: Vec<u8>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (rx, wake, reader) = Self::spawn_terminal_reader(Arc::clone(&stop));
        Self {
            deferred: VecDeque::new(),
            pending_input: pending_input.into(),
            rx,
            wake,
            stop,
            reader: Some(reader),
            #[cfg(test)]
            spawner: Arc::new(Self::spawn_terminal_reader),
        }
    }

    /// Stops and joins the background stdin reader so external tools or a
    /// suspended shell do not race with it for TTY input.
    pub fn suspend(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }

    /// Restarts the background stdin reader after a suspend, keeping any
    /// already-deferred or buffered startup events intact.
    pub fn resume(&mut self) {
        if self.reader.is_some() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        #[cfg(not(test))]
        let (rx, wake, reader) = Self::spawn_terminal_reader(Arc::clone(&stop));
        #[cfg(test)]
        let (rx, wake, reader) = (self.spawner)(Arc::clone(&stop));
        self.rx = rx;
        self.wake = wake;
        self.stop = stop;
        self.reader = Some(reader);
    }

    pub fn defer(&mut self, event: Event) {
        self.deferred.push_back(event);
    }

    pub fn drain(&mut self) -> Result<Vec<Event>> {
        drain_terminal_events(&mut self.deferred, &mut self.pending_input, &self.rx)
    }

    pub async fn notified(&mut self) -> Option<()> {
        if !self.deferred.is_empty() || !self.pending_input.is_empty() {
            return Some(());
        }
        self.wake.recv().await
    }
}

impl Drop for TerminalEvents {
    fn drop(&mut self) {
        self.suspend();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn streaming_fullscreen_frames_restore_the_caret_before_ending_sync() {
        use ratatui::{TerminalOptions, Viewport, widgets::Paragraph};

        let mut bytes = Vec::new();
        let mut terminal = Terminal::with_options(
            CrosstermBackend::new(io::BufWriter::new(&mut bytes)),
            TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, 0, 8, 4)),
            },
        )
        .unwrap();
        for text in ["Q", "QR"] {
            draw_fullscreen(
                &mut terminal,
                |frame| frame.render_widget(Paragraph::new(text), Rect::new(0, 0, 8, 1)),
                |()| b"\x1b[4;2H".to_vec(),
            )
            .unwrap();
        }
        drop(terminal);

        let output = String::from_utf8(bytes).unwrap();
        let mut updates = output.split("\x1b[?2026h");
        assert_eq!(updates.next(), Some(""));
        for cell in ['Q', 'R'] {
            let update = updates.next().unwrap();
            let (paint, _) = update.split_once("\x1b[?2026l").unwrap();
            assert!(paint.contains(cell), "missing cell update: {update:?}");
            assert!(
                paint.ends_with("\x1b[4;2H"),
                "caret was not restored inside the update: {update:?}"
            );
        }
        assert!(updates.next().is_none());
    }

    struct TestEventsHarness {
        events: TerminalEvents,
        spawns: Arc<AtomicUsize>,
        active: Arc<AtomicUsize>,
        senders: Arc<Mutex<Vec<std::sync::mpsc::Sender<Event>>>>,
        wakes: Arc<Mutex<Vec<tokio::sync::mpsc::UnboundedSender<()>>>>,
    }

    fn test_events_with_counter() -> TestEventsHarness {
        let spawns = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let senders = Arc::new(Mutex::new(Vec::new()));
        let wakes = Arc::new(Mutex::new(Vec::new()));

        let spawner: ReaderSpawner = {
            let spawns = Arc::clone(&spawns);
            let active = Arc::clone(&active);
            let senders = Arc::clone(&senders);
            let wakes = Arc::clone(&wakes);
            Arc::new(move |stop: Arc<AtomicBool>| {
                spawns.fetch_add(1, Ordering::AcqRel);
                let (tx, rx) = std::sync::mpsc::channel();
                let (wake_tx, wake) = tokio::sync::mpsc::unbounded_channel();
                senders.lock().unwrap().push(tx);
                wakes.lock().unwrap().push(wake_tx);
                let active = Arc::clone(&active);
                active.fetch_add(1, Ordering::AcqRel);
                let reader = thread::spawn(move || {
                    while !stop.load(Ordering::Acquire) {
                        thread::sleep(Duration::from_millis(5));
                    }
                    active.fetch_sub(1, Ordering::AcqRel);
                });
                (rx, wake, reader)
            })
        };

        let stop = Arc::new(AtomicBool::new(false));
        let (rx, wake, reader) = spawner(Arc::clone(&stop));
        let events = TerminalEvents {
            deferred: VecDeque::new(),
            pending_input: VecDeque::new(),
            rx,
            wake,
            stop,
            reader: Some(reader),
            spawner,
        };
        TestEventsHarness {
            events,
            spawns,
            active,
            senders,
            wakes,
        }
    }

    #[tokio::test]
    async fn suspend_stops_reader_and_resume_restarts_preserving_deferred_events() {
        let TestEventsHarness {
            mut events,
            spawns,
            active,
            senders,
            wakes,
        } = test_events_with_counter();
        assert_eq!(spawns.load(Ordering::Acquire), 1);
        assert_eq!(active.load(Ordering::Acquire), 1);

        let deferred_event = Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        events.defer(deferred_event.clone());

        events.suspend();
        assert!(events.reader.is_none());
        assert_eq!(active.load(Ordering::Acquire), 0);

        // Calling suspend twice is a safe no-op.
        events.suspend();
        assert!(events.reader.is_none());
        assert_eq!(active.load(Ordering::Acquire), 0);

        events.resume();
        assert!(events.reader.is_some());
        assert_eq!(spawns.load(Ordering::Acquire), 2);
        assert_eq!(active.load(Ordering::Acquire), 1);

        // Calling resume while already running does not spawn a second reader.
        events.resume();
        assert_eq!(spawns.load(Ordering::Acquire), 2);
        assert_eq!(active.load(Ordering::Acquire), 1);

        // Deferred events survived the suspend/resume cycle.
        assert_eq!(events.notified().await, Some(()));
        assert_eq!(events.drain().unwrap(), vec![deferred_event]);

        // The restarted reader delivers new events on its fresh channels.
        let resumed_event = Event::Key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        senders
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .send(resumed_event.clone())
            .unwrap();
        let _ = wakes.lock().unwrap().last().unwrap().send(());
        assert_eq!(events.notified().await, Some(()));
        assert_eq!(events.drain().unwrap(), vec![resumed_event]);

        drop(events);
        assert_eq!(active.load(Ordering::Acquire), 0);
    }

    #[test]
    fn panic_hook_installs_once_and_preserves_unwinding() {
        install_panic_hook();
        install_panic_hook();
        let caught = std::panic::catch_unwind(|| {
            panic!("expected test panic");
        });
        assert!(caught.is_err());
    }

    #[test]
    fn pending_input_decodes_escape_keys_and_drops_osc_or_unknown_sequences() {
        let mut bytes: VecDeque<u8> =
            b"\x1b]11;rgb:0000/0000/0000\x07\x1b[A\x1b[1;5C\x1b[Z\x1b[3~\x1b[13;2u\x1bOP\x1bb\x1b[?1;2cx\x1b"
                .iter()
                .copied()
                .collect();
        let mut decoded = Vec::new();
        while let Some(event) = pending_input_event(&mut bytes) {
            decoded.push(event);
        }
        assert_eq!(
            decoded,
            vec![
                Event::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)),
                Event::Key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL)),
                Event::Key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
                Event::Key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE)),
                Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
                Event::Key(KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE)),
                Event::Key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT)),
                Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
                Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            ]
        );

        // Input buffered during negotiation must reach the application like live raw input.
        let mut startup = VecDeque::from(b"\n\r\x1b[27;5;98~\x1b[27;2;13~\x1b[9;2u".to_vec());
        let (_, rx) = std::sync::mpsc::channel();
        assert_eq!(
            drain_terminal_events(&mut VecDeque::new(), &mut startup, &rx).unwrap(),
            vec![
                Event::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL)),
                Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                Event::Key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL)),
                Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
                Event::Key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
            ]
        );

        let mut incomplete_osc: VecDeque<u8> = b"\x1b]11;rgb:00".iter().copied().collect();
        assert_eq!(pending_input_event(&mut incomplete_osc), None);
        assert!(incomplete_osc.is_empty());

        // ESC followed by a CSI arrow sequence must emit bare Esc then Up, and
        // Kitty key-release events (`:3`) must be ignored rather than replayed as presses.
        let mut esc_and_release: VecDeque<u8> = b"\x1b\x1b[A\x1b[97;1:3u\x1b[13;1:1u"
            .iter()
            .copied()
            .collect();
        let mut extra = Vec::new();
        while let Some(event) = pending_input_event(&mut esc_and_release) {
            extra.push(event);
        }
        assert_eq!(
            extra,
            vec![
                Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
                Event::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)),
                Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            ]
        );
    }
}

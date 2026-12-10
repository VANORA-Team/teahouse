//! A terminal runtime and component toolkit for Ratatui and Crossterm applications.

pub mod frame;
pub mod main_screen;
pub mod paint;
pub mod panel;
pub mod terminal_io;
pub mod text;
pub mod transcript;

pub use crossterm;
pub use frame::FrameClock;
pub use panel::{
    ComponentAddress, ComponentResult, ListItem, ListSelection, Panel, PanelEvent, Widget,
};
pub use ratatui;
pub use terminal_io::{
    ScreenMode, TerminalEffects, TerminalEvents, TerminalOptions, TerminalRuntime, TerminalSession,
    TerminationSignal,
};
pub use transcript::{Transcript, TranscriptCursor};

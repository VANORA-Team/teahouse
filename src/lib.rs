//! A terminal runtime and component toolkit for Ratatui and Crossterm applications.

pub mod capabilities;
pub mod completion;
pub mod diff;
pub mod document;
pub mod editor;
pub mod frame;
pub mod main_screen;
pub mod markdown;
pub mod overlay;
pub mod paint;
pub mod panel;
pub mod selection;
pub mod terminal_io;
pub mod text;
pub mod theme;
pub mod transcript;
pub mod virtual_list;

pub use capabilities::{ColorDepth, TerminalCapabilities};
pub use completion::Completion;
pub use crossterm;
pub use document::{BlockKind, Document};
pub use editor::Editor;
pub use frame::FrameClock;
pub use markdown::{MarkdownStyle, lines as markdown_lines};
pub use overlay::{Overlay, OverlayId, OverlayStack};
pub use panel::{
    Align, Component, ComponentAddress, ComponentContext, ComponentResult, ComponentWake, Dispatch,
    Justify, ListItem, ListSelection, Memo, Panel, PanelEvent, Signal, Widget,
};
pub use ratatui;
pub use selection::Selection;
pub use terminal_io::{
    ScreenMode, TerminalEffects, TerminalEvents, TerminalOptions, TerminalRuntime, TerminalSession,
    TerminationSignal,
};
pub use theme::{Role, Theme};
pub use transcript::{Transcript, TranscriptCursor};
pub use virtual_list::{VirtualItem, VirtualList};

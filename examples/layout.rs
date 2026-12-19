//! The layout builders a panel exposes, one variant at a time.
//!
//! Number keys 1–6 switch between the built-in layout builders and a custom
//! layout that rearranges two retained editors as the terminal resizes. Esc quits.

use std::time::Instant;

use anyhow::Result;
use teahouse::{
    Align, Dispatch, Editor, FrameClock, Justify, Panel, PanelEvent, Role, ScreenMode,
    TerminalEvents, TerminalOptions, TerminalRuntime, TerminalSession, TerminationSignal, Widget,
    crossterm::{
        event::{Event, KeyCode, KeyEventKind},
        terminal,
    },
    panel::{LayoutRect, WidgetKey},
    ratatui::{
        Frame,
        layout::Rect,
        style::{Color, Style},
        text::Line,
        widgets::{Block, Paragraph},
    },
    text::wrap_line,
};

const HINT: &str = "1 Align  2 Justify  3 Shrink  4 Wrap  5 Rows For  6 Custom  ·  Esc Quit";

const PARAGRAPH: &str = "Text that wraps measures the rows it breaks into at \
the width it is painted at. Inside a scroll region that measurement happens \
before the content is laid out, so a row placed after the paragraph keeps its \
place instead of sliding up under it. Resize the terminal and the same words \
take more or fewer rows: the marker below stays on the row that follows the \
last wrapped row, while anything past the bottom of the scroll region can be \
reached with the arrow keys or the wheel.";

const PREVIEW: &str = "preview";

const PREVIEW_BODY: &str = "A surface paints nothing of its own: the \
application draws this rectangle from the draw callback. rows_for tells the \
enclosing scroll how many rows to reserve at the width it passes in, so the \
row after the preview starts below it at every terminal width. This sentence \
wraps by itself, which is what makes the answer depend on the width.";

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
    let mut variant = Variant::Align;
    let mut panel = Panel::new(view(variant));
    let mut dirty = true;

    'ui: loop {
        for event in events.drain()? {
            if let Event::Resize(width, height) = event {
                size = (width, height);
                dirty = true;
                continue;
            }
            // The panel owns neither the variant nor the tree, so the keys that
            // replace the tree are handled before the panel sees the event.
            if let Event::Key(key) = event
                && key.kind != KeyEventKind::Release
                && key.modifiers.is_empty()
                && let Some(next) = Variant::from_key(key.code)
            {
                variant = next;
                panel.replace(view(variant));
                if variant == Variant::Custom {
                    panel.focus_key(&WidgetKey::from_segments(["left", "draft"]));
                }
                dirty = true;
                continue;
            }
            match panel.route(&event) {
                Dispatch::Ignored => {}
                Dispatch::Event(PanelEvent::Cancel) => break 'ui,
                Dispatch::Handled | Dispatch::Event(_) => dirty = true,
            }
        }

        if dirty && clock.is_due(Instant::now()) {
            runtime.draw(
                &io,
                size,
                |_| Vec::new(),
                |frame| {
                    panel.draw_with(frame, frame.area(), |name, area, frame| {
                        if name == PREVIEW {
                            draw_preview(frame, area);
                        }
                    });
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
            _ = tokio::time::sleep_until(clock.deadline(Instant::now()).into()), if dirty => {}
            _ = &mut signal => break,
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Variant {
    Align,
    Justify,
    Shrink,
    Wrap,
    Rows,
    Custom,
}

impl Variant {
    fn from_key(code: KeyCode) -> Option<Self> {
        match code {
            KeyCode::Char('1') => Some(Self::Align),
            KeyCode::Char('2') => Some(Self::Justify),
            KeyCode::Char('3') => Some(Self::Shrink),
            KeyCode::Char('4') => Some(Self::Wrap),
            KeyCode::Char('5') => Some(Self::Rows),
            KeyCode::Char('6') => Some(Self::Custom),
            _ => None,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Align => "Widget::align",
            Self::Justify => "Widget::justify",
            Self::Shrink => "Widget::shrink",
            Self::Wrap => "Widget::wrap",
            Self::Rows => "Widget::rows_for",
            Self::Custom => "Widget::custom_layout",
        }
    }

    fn summary(self) -> &'static str {
        match self {
            Self::Align => "short children in a tall row",
            Self::Justify => "fixed children spread across the row",
            Self::Shrink => "three fixed children share a short row",
            Self::Wrap => "a wrapped paragraph reserves its rows",
            Self::Rows => "a preview surface reserves its rows",
            Self::Custom => "Tab between drafts and resize to rearrange them",
        }
    }

    fn number(self) -> u8 {
        match self {
            Self::Align => 1,
            Self::Justify => 2,
            Self::Shrink => 3,
            Self::Wrap => 4,
            Self::Rows => 5,
            Self::Custom => 6,
        }
    }

    fn view(self) -> Widget {
        match self {
            Self::Align => align_view(),
            Self::Justify => justify_view(),
            Self::Shrink => shrink_view(),
            Self::Wrap => wrap_view(),
            Self::Rows => rows_view(),
            Self::Custom => custom_view(),
        }
    }
}

/// One panel: the name of the variant, its view, and the keys that switch it.
fn view(variant: Variant) -> Widget {
    let status = format!(
        "{} · {} · {} of 6",
        variant.title(),
        variant.summary(),
        variant.number()
    );
    Widget::column(vec![
        Widget::text(status).role(Role::Accent).length(1),
        variant.view().grow(1),
        Widget::text(HINT).role(Role::Muted).length(1),
    ])
}

/// Cross-axis placement: each child keeps one row and moves inside a tall row.
fn align_view() -> Widget {
    Widget::column(vec![
        Widget::row(vec![Widget::text(
            "Align::Center · one row of text, centered in a tall row",
        )])
        .align(Align::Center)
        .grow(1),
        Widget::row(vec![Widget::text(
            "Align::End · the same child, pushed to the bottom row",
        )])
        .align(Align::End)
        .grow(1),
    ])
}

/// Main-axis distribution: the space fixed children leave over moves the rest.
fn justify_view() -> Widget {
    Widget::column(vec![
        justify_case("Justify::Center", Justify::Center),
        justify_case("Justify::End", Justify::End),
        justify_case("Justify::SpaceBetween", Justify::SpaceBetween),
    ])
    .gap(1)
}

fn justify_case(label: &'static str, justify: Justify) -> Widget {
    Widget::column(vec![
        Widget::text(label).role(Role::Muted),
        Widget::row(vec![
            Widget::text("[one]").length(8),
            Widget::text("[two]").length(8),
            Widget::text("[three]").length(8),
        ])
        .justify(justify),
    ])
    .length(2)
}

/// Shrinking: a row that cannot fit its fixed children cuts the weighted ones.
fn shrink_view() -> Widget {
    Widget::column(vec![
        Widget::text("Three children ask for 12 columns each in a 30-column row.")
            .role(Role::Muted),
        Widget::row(vec![
            Widget::text("AAAAAAAAAAAA").length(12),
            Widget::text("BBBBBBBBBBBB").length(12),
            Widget::text("CCCCCCCCCCCC").length(12),
        ])
        .max_width(30)
        .length(1),
        Widget::text(""),
        Widget::text("With shrink(1), the same row gives each child 10 columns.").role(Role::Muted),
        Widget::row(vec![
            Widget::text("AAAAAAAAAAAA").length(12).shrink(1),
            Widget::text("BBBBBBBBBBBB").length(12).shrink(1),
            Widget::text("CCCCCCCCCCCC").length(12).shrink(1),
        ])
        .max_width(30)
        .length(1),
    ])
}

/// Wrapping: the scroll measures the paragraph first, so the marker keeps its place.
fn wrap_view() -> Widget {
    Widget::scroll(
        "paragraph",
        Widget::column(vec![
            Widget::text(PARAGRAPH).wrap(),
            Widget::text("→ the marker row follows the last row the paragraph wrapped to")
                .role(Role::Accent),
        ]),
    )
}

/// Reservation: the surface reports its rows before the scroll lays the content out.
fn rows_view() -> Widget {
    Widget::scroll(
        "reserved",
        Widget::column(vec![
            Widget::surface(PREVIEW).rows_for(preview_rows),
            Widget::text("→ the marker row follows the rows the preview reserved")
                .role(Role::Accent),
        ]),
    )
}

fn custom_view() -> Widget {
    let draft = |title, scope| {
        Widget::column(vec![
            Widget::text(title).role(Role::Accent),
            Widget::component("draft", Editor::new("")),
        ])
        .key_scope(scope)
    };
    Widget::custom_layout(
        vec![draft("Left draft", "left"), draft("Right draft", "right")],
        |cx| {
            let height = cx.height.unwrap_or(6);
            if cx.width >= 48 {
                let left = (cx.width - 1) / 2;
                vec![
                    LayoutRect::new(0, 0, left, height),
                    LayoutRect::new(left + 1, 0, cx.width - left - 1, height),
                ]
            } else {
                let top = height.saturating_sub(1) / 2;
                vec![
                    LayoutRect::new(0, 0, cx.width, top),
                    LayoutRect::new(0, top + 1, cx.width, height.saturating_sub(top + 1)),
                ]
            }
        },
    )
    .highlight_style(Style::new().fg(Color::Black).bg(Color::LightBlue))
}

/// The border plus the body rows that fit in the surface's inner width.
fn preview_rows(width: u16) -> u16 {
    u16::try_from(preview_lines(width).len() + 2).unwrap_or(u16::MAX)
}

fn preview_lines(width: u16) -> Vec<Line<'static>> {
    let inner = width.saturating_sub(2).max(1);
    PREVIEW_BODY
        .lines()
        .flat_map(|line| wrap_line(&Line::from(line), usize::from(inner)))
        .collect()
}

/// What the application paints in the surface; `rows_for` reserved exactly this.
fn draw_preview(frame: &mut Frame<'_>, area: Rect) {
    frame.render_widget(
        Paragraph::new(preview_lines(area.width)).block(Block::bordered().title(format!(
            "surface · rows_for → {} rows, painted {} at width {}",
            preview_rows(area.width),
            area.height,
            area.width
        ))),
        area,
    );
}

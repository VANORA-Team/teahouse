//! A Markdown document rendered by the crate and scrolled with the keyboard.
//!
//! The rows come from `teahouse::markdown`, so headings, lists, a quote, a
//! table and inline markup keep their styles, and `MarkdownStyle` gives the
//! whole document its colors. One fence declares `rust`, which the example's
//! `FenceRenderer` draws as a box, while every other fence keeps its lines as
//! written. The document is laid out once at 78 columns, so a narrower terminal
//! clips its right edge. PageUp and PageDown scroll it and Esc quits.

use std::time::Instant;

use anyhow::Result;
use teahouse::{
    Dispatch, FrameClock, Panel, PanelEvent, ScreenMode, TerminalEvents, TerminalOptions,
    TerminalRuntime, TerminalSession, TerminationSignal, Widget,
    crossterm::{event::Event, terminal},
    markdown::{
        FenceRenderer, MarkdownOptions, MarkdownState, MarkdownStyle, lines_with, render_stateful,
    },
    ratatui::{
        style::{Color, Modifier, Style},
        text::{Line, Text},
    },
    text::visible_width,
};

/// The columns the document wraps at. The rows go into a text widget, which
/// clips them on a terminal narrower than this.
const WIDTH: u16 = 78;

/// The document renders one block per source line, so each run of adjacent
/// literals below is one Markdown line, however the source wraps it.
const DOCUMENT: &str = concat!(
    "# Teahouse Markdown\n",
    "\n",
    "The renderer turns this document into rows, so a paragraph wraps at the ",
    "width it is given. Inline *emphasis*, **strong**, `code` and a ~~struck~~ ",
    "word keep their styles, and a [link](https://example.com/markdown) keeps ",
    "only its label.\n",
    "\n",
    "## Blocks\n",
    "\n",
    "- A bullet whose text runs past the width, so its second row lines up ",
    "under the first row's text instead of under the bullet.\n",
    "- A second bullet with `inline code` and an escaped \\* asterisk.\n",
    "\n",
    "1. The numbered list starts here.\n",
    "2. It continues here with **bold** text.\n",
    "\n",
    "> A quote long enough to wrap, so the bar marks every row it covers.\n",
    "\n",
    "| Construct | Style | Note |\n",
    "| --- | --- | --- |\n",
    "| heading | bold | one row |\n",
    "| list | indented | the marker owns the first row |\n",
    "| table | ruled | columns share the width |\n",
    "\n",
    "## Fences\n",
    "\n",
    "```\n",
    "plain fences keep their lines as written,\n",
    "    indentation included.\n",
    "```\n",
    "\n",
    "```rust\n",
    "fn main() {\n",
    "    let rows = 3;\n",
    "}\n",
    "```\n",
    "\n",
    "The box above is this example's fence renderer; the plain fence is the ",
    "renderer's default.\n",
);

#[tokio::main]
async fn main() -> Result<()> {
    // A transcript renders each arriving segment on its own, so the example
    // checks that the streamed rows and the whole-document rows agree before
    // it paints the latter.
    assert_eq!(
        streamed_document(),
        document().lines,
        "the streamed segments must render like the whole document"
    );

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
    let mut panel = Panel::new(view());
    let mut dirty = true;

    'document: loop {
        for event in events.drain()? {
            if let Event::Resize(width, height) = event {
                size = (width, height);
                dirty = true;
                continue;
            }
            // The scroll region is the only focus stop, so it owns the page
            // keys, and Esc reaches the panel before any built-in control.
            match panel.route(&event) {
                Dispatch::Ignored => {}
                Dispatch::Event(PanelEvent::Cancel) => break 'document,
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

/// The document above its one-line hint row.
fn view() -> Widget {
    Widget::column(vec![
        Widget::scroll("doc", Widget::text(document())).grow(1),
        Widget::text("PageUp/PageDown Scroll   Esc Quit")
            .length(1)
            .style(Style::default().fg(Color::DarkGray)),
    ])
}

/// The document's palette, which the renderer applies as it splits each line
/// into spans.
fn document_style() -> MarkdownStyle {
    MarkdownStyle {
        text: Style::default().fg(Color::Gray),
        heading: Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
        emphasis: Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::ITALIC),
        strong: Style::default()
            .fg(Color::LightYellow)
            .add_modifier(Modifier::BOLD),
        strike: Style::default()
            .fg(Color::DarkGray)
            .add_modifier(Modifier::CROSSED_OUT),
        code: Style::default().fg(Color::Green),
        quote: Style::default()
            .fg(Color::Blue)
            .add_modifier(Modifier::ITALIC),
        marker: Style::default().fg(Color::Magenta),
        quote_marker: Style::default().fg(Color::Blue),
        table_border: Style::default().fg(Color::DarkGray),
        table_header: Style::default()
            .fg(Color::Gray)
            .add_modifier(Modifier::BOLD),
        ..MarkdownStyle::default()
    }
}

/// The document's rows, rendered once for the text widget to paint.
fn document() -> Text<'static> {
    let style = document_style();
    let fences = Boxed { style: style.code };
    Text::from(lines_with(DOCUMENT, WIDTH, &style, &fences))
}

/// Render the same document as two streamed segments.
///
/// A transcript paints text as it arrives. The first call renders up to the
/// first cut `render_stateful` reports, and the second renders the rest with
/// the `MarkdownState` the first left behind. A reference definition or an
/// open fence crosses a cut through that state; this document's first cut
/// falls after the heading, so the two segments check that the split itself
/// leaves every row as the whole document renders it.
fn streamed_document() -> Vec<Line<'static>> {
    let style = document_style();
    let fences = Boxed { style: style.code };
    let mut state = MarkdownState::default();
    let first = render_stateful(
        DOCUMENT,
        WIDTH,
        &style,
        &fences,
        MarkdownOptions::default(),
        &mut state,
        true,
    );
    let used = first
        .used_lines
        .expect("the document continues after its first block");
    let rest: String = DOCUMENT.split_inclusive('\n').skip(used).collect();
    let second = render_stateful(
        &rest,
        WIDTH,
        &style,
        &fences,
        MarkdownOptions::default(),
        &mut state,
        false,
    );
    let mut lines = first.lines;
    lines.extend(second.lines);
    lines
}

/// Draws the `rust` fence as a box and leaves every other language to the
/// renderer's default.
struct Boxed {
    style: Style,
}

impl FenceRenderer for Boxed {
    fn render(&self, language: &str, source: &[&str], _: usize) -> Option<Vec<Line<'static>>> {
        if language != "rust" {
            return None;
        }
        // The example's code lines fit the width, so the box grows to its
        // widest line rather than wrapping one.
        let inner = source
            .iter()
            .map(|line| visible_width(line))
            .max()
            .unwrap_or(0);
        let label = format!(" {language} ");
        let fill = (inner + 2).saturating_sub(visible_width(&label));
        let mut rows = Vec::with_capacity(source.len() + 2);
        rows.push(Line::styled(
            format!("+{label}{}+", "-".repeat(fill)),
            self.style,
        ));
        for line in source {
            let padding = " ".repeat(inner.saturating_sub(visible_width(line)));
            rows.push(Line::styled(format!("| {line}{padding} |"), self.style));
        }
        rows.push(Line::styled(
            format!("+{}+", "-".repeat(inner + 2)),
            self.style,
        ));
        Some(rows)
    }
}

//! A Markdown document rendered in two streamed segments and printed as rows.
//!
//! The first call to `render_stateful` stops at the first cut and reports the
//! source lines its rows cover. The second call renders the rest with the
//! `MarkdownState` the first one left behind, so both segments share the
//! reference definitions and any fence a cut leaves open. The example's
//! `FenceRenderer` frames each fenced block through `open`, `close` and
//! `code`, and every row goes to stdout, so it runs without a terminal.
//!
//! ```sh
//! cargo run --locked --example stream
//! ```

use teahouse::{
    markdown::{FenceRenderer, MarkdownOptions, MarkdownState, MarkdownStyle, render_stateful},
    ratatui::text::Line,
};

/// The columns each segment lays its rows out at.
const WIDTH: u16 = 60;

/// The document the stream carries. Its reference definition sits in the first
/// segment, and the block that uses it arrives with the second.
const DOCUMENT: &str = concat!(
    "[guide]: https://example.com/stream\n",
    "# Streamed rows\n",
    "\n",
    "The [stream guide][guide] label resolves through the definition the first ",
    "segment left in the state.\n",
    "\n",
    "```rust\n",
    "fn main() {\n",
    "    let rows = stream();\n",
    "}\n",
    "```\n",
);

fn main() {
    let style = MarkdownStyle::default();
    let fences = Framed;
    let options = MarkdownOptions::default();
    let mut state = MarkdownState::default();

    // The first call stops at the cut after the heading. `used_lines` counts
    // the source lines those rows cover, so the second call continues exactly
    // where the first one stopped.
    let first = render_stateful(DOCUMENT, WIDTH, &style, &fences, options, &mut state, true);
    let used = first
        .used_lines
        .expect("the document continues after its first segment");
    let rest: String = DOCUMENT.split_inclusive('\n').skip(used).collect();
    let second = render_stateful(&rest, WIDTH, &style, &fences, options, &mut state, false);

    print!("{}", segment("segment 1", &first.lines));
    print!("{}", segment("segment 2", &second.lines));
}

/// One segment's rows under the label that says which piece of the stream
/// printed them.
fn segment(label: &str, rows: &[Line<'_>]) -> String {
    let mut out = format!("--- {label} ---\n");
    for row in rows {
        out.push_str(&row.to_string());
        out.push('\n');
    }
    out
}

/// Draws every fence as a framed code block.
struct Framed;

impl FenceRenderer for Framed {
    // Returning `None` leaves the whole block to the frame hooks below instead
    // of replacing its rows.
    fn render(&self, _: &str, _: &[&str], _: usize) -> Option<Vec<Line<'static>>> {
        None
    }

    fn open(&self, language: &str) -> Option<Line<'static>> {
        let label = if language.is_empty() {
            String::new()
        } else {
            format!(" {language}")
        };
        Some(Line::raw(format!("╭─{label}")))
    }

    fn close(&self) -> Option<Line<'static>> {
        Some(Line::raw("╰──"))
    }

    fn code(&self, _: &str, line: &str) -> Option<Line<'static>> {
        Some(Line::raw(format!("│ {line}")))
    }
}

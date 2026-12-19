//! A document painted as a stream shows the rows its whole text renders.
//!
//! A transcript hands `render_stateful` the text as it arrives. The call stops
//! at a cut, reports the fence the piece leaves open and joins the reference
//! definitions to `MarkdownState`, so the next piece continues from there and
//! the pieces together match a single render of the whole text.

use teahouse::markdown::{
    FenceRenderer, MarkdownOptions, MarkdownState, MarkdownStyle, TableStyle, render_stateful,
    render_with_options,
};
use teahouse::ratatui::text::Line;

const WIDTH: u16 = 44;

/// The document a transcript receives in pieces: a heading, a reference link
/// whose definition arrives later, a boxed table and a fence the stream ends
/// inside of.
const DOCUMENT: &str = concat!(
    "# Streamed notes\n",
    "\n",
    "See the [late reference][guide].\n",
    "\n",
    "| Term | Meaning |\n",
    "| --- | --- |\n",
    "| cut | a row later text cannot change |\n",
    "\n",
    "[guide]: https://example.com/guide\n",
    "\n",
    "```rust\n",
    "fn open() {}\n",
);

fn boxed() -> MarkdownOptions {
    MarkdownOptions {
        table: TableStyle::Box,
        ..MarkdownOptions::default()
    }
}

/// Frames the code a host keeps, including the bottom row of a block whose
/// closing fence has not arrived yet.
struct Framed;

impl FenceRenderer for Framed {
    fn render(&self, _: &str, _: &[&str], _: usize) -> Option<Vec<Line<'static>>> {
        None
    }

    fn open(&self, language: &str) -> Option<Line<'static>> {
        Some(Line::raw(format!("╭─ {language}")))
    }

    fn close(&self) -> Option<Line<'static>> {
        Some(Line::raw("╰──"))
    }

    fn code(&self, _: &str, line: &str) -> Option<Line<'static>> {
        Some(Line::raw(format!("│ {line}")))
    }
}

fn rows(lines: &[Line<'static>]) -> Vec<String> {
    lines.iter().map(ToString::to_string).collect()
}

#[test]
fn streamed_segments_paint_like_the_whole_document() {
    let style = MarkdownStyle::default();
    let options = boxed();
    let fences = Framed;
    let whole = rows(&render_with_options(DOCUMENT, WIDTH, &style, &fences, options).lines);
    assert_eq!(whole[0], "Streamed notes");
    assert!(
        whole.iter().any(|row| row.starts_with('┌')),
        "TableStyle::Box draws the table's top border"
    );

    let mut state = MarkdownState::default();
    let mut streamed = Vec::new();
    let mut first = 0;
    loop {
        let rest: String = DOCUMENT.split_inclusive('\n').skip(first).collect();
        let rendered = render_stateful(&rest, WIDTH, &style, &fences, options, &mut state, true);
        streamed.extend(rows(&rendered.lines));
        match rendered.used_lines {
            Some(used) => first += used,
            None => break,
        }
    }

    assert_eq!(
        streamed, whole,
        "the streamed pieces repaint the whole text"
    );
    assert!(state.fence_open(), "the document ends inside a fence");
    assert_eq!(
        state.close_open_fence(&fences).map(|row| row.to_string()),
        Some("╰──".to_owned())
    );
    assert!(
        !whole.contains(&"╰──".to_owned()),
        "an open fence has no closing row in the text itself"
    );
}

#[test]
fn an_appended_delimiter_can_give_a_blank_line_a_table_header() {
    let style = MarkdownStyle::default();
    let options = boxed();
    let fences = Framed;
    let source = "Intro\n\n| --- |\n| x |\n";
    let whole = rows(&render_with_options(source, WIDTH, &style, &fences, options).lines);
    assert_eq!(
        whole,
        ["Intro", "┌───┐", "│   │", "├───┤", "│ x │", "└───┘"]
    );

    for prefix in ["Intro\n\n", "Intro\n\n| --"] {
        let mut checkpoint = MarkdownState::default();
        let mut provisional = checkpoint.clone();
        let first = render_stateful(
            prefix,
            WIDTH,
            &style,
            &fences,
            options,
            &mut provisional,
            true,
        );
        let (mut committed, consumed) = if let Some(used) = first.used_lines {
            checkpoint = provisional;
            let consumed = prefix.split_inclusive('\n').take(used).map(str::len).sum();
            (rows(&first.lines), consumed)
        } else {
            (Vec::new(), 0)
        };
        let rest = render_stateful(
            &source[consumed..],
            WIDTH,
            &style,
            &fences,
            options,
            &mut checkpoint,
            false,
        );
        committed.extend(rows(&rest.lines));
        assert_eq!(committed, whole, "after appending to {prefix:?}");
    }
}

#[test]
fn a_late_definition_marks_the_earlier_rows_stale() {
    let style = MarkdownStyle::default();
    let options = boxed();
    let fences = Framed;
    let paragraph = "See the [late reference][guide].\n\n";
    let mut state = MarkdownState::default();
    let first = render_stateful(paragraph, WIDTH, &style, &fences, options, &mut state, true);
    assert!(!first.definitions_changed);
    assert_eq!(
        first.lines[0].to_string(),
        "See the [late reference][guide].",
        "without the definition the source stays as written"
    );

    let definition = render_stateful(
        "[guide]: https://example.com/guide\n",
        WIDTH,
        &style,
        &fences,
        options,
        &mut state,
        false,
    );
    assert!(
        definition.definitions_changed,
        "the earlier rows are stale once the destination arrives"
    );
    assert!(definition.lines.is_empty(), "a definition takes no row");

    let again = render_stateful(paragraph, WIDTH, &style, &fences, options, &mut state, true);
    assert_eq!(
        again.lines[0].to_string(),
        "See the late reference.",
        "the state resolves the link the first segment could not"
    );
    let whole = render_with_options(DOCUMENT, WIDTH, &style, &fences, options);
    assert_eq!(again.lines[0].to_string(), whole.lines[2].to_string());
}

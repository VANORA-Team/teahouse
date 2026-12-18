//! Drawing a panel into memory instead of a terminal.
//!
//! A `TestBackend` gives a panel a fixed size and hands back the buffer it
//! painted, so a view can be checked, compared or printed in a test, in CI or
//! on a machine with no terminal at all. This example paints a document window,
//! appends a block and paints again, printing both frames.
//!
//! ```sh
//! cargo run --locked --example headless
//! ```

use anyhow::Result;
use teahouse::{
    Document, Panel, Signal, Widget,
    ratatui::{Terminal, backend::TestBackend, buffer::Buffer, widgets::Paragraph},
};

const WIDTH: u16 = 48;
const HEIGHT: u16 = 8;

fn main() -> Result<()> {
    let mut document = Document::new();
    document.push_markdown("# Headless frame");
    document.push_text("A document paints into memory as it does on a terminal.");

    let status = Signal::new(String::new());
    let mut panel = Panel::new(Widget::column(vec![
        Widget::surface("doc").grow(1),
        status.bind(|text| Widget::text(text.clone())).length(1),
    ]));
    print!("{}", paint(&mut panel, &mut document, &status)?);

    document.push_text("A second paragraph arrives after the first frame.");
    print!("{}", paint(&mut panel, &mut document, &status)?);
    Ok(())
}

/// Paint one frame and return it as text, framed so blank rows stay visible.
fn paint(panel: &mut Panel, document: &mut Document, status: &Signal<String>) -> Result<String> {
    status.set(format!("{} blocks", document.len()));
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT))?;
    let rows = document.rows_from(0, usize::from(HEIGHT - 1), WIDTH);
    terminal.draw(|frame| {
        panel.draw_with(frame, frame.area(), |name, area, frame| {
            if name == "doc" {
                frame.render_widget(Paragraph::new(rows.clone()), area);
            }
        });
    })?;
    Ok(frame_text(terminal.backend().buffer()))
}

fn frame_text(buffer: &Buffer) -> String {
    let area = buffer.area;
    let mut out = String::new();
    for row in 0..area.height {
        let line: String = (0..area.width)
            .map(|column| buffer[(column, row)].symbol())
            .collect();
        out.push_str("| ");
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

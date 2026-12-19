//! Style logical rows from a diff the application has already computed.

use std::borrow::Cow;

use ratatui::{
    style::Style,
    text::{Line, Span},
};

/// The styles for the four kinds of diff row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffStyle {
    /// A row starting with `+`.
    pub added: Style,
    /// A row starting with `-`.
    pub removed: Style,
    /// A row starting with a space.
    pub context: Style,
    /// Other rows, such as a hunk header starting with `@@`.
    pub metadata: Style,
}

/// Style one display-ready row of a line diff, keeping its marker and text as supplied.
///
/// The result is a logical row. A caller that needs visual rows can pass it to
/// [`crate::text::wrap_line`].
pub fn line<'a>(text: impl Into<Cow<'a, str>>, style: &DiffStyle) -> Line<'a> {
    let text = text.into();
    let style = match text.as_bytes().first() {
        Some(b'+') => style.added,
        Some(b'-') => style.removed,
        Some(b' ') => style.context,
        _ => style.metadata,
    };
    Line::from(Span::styled(text, style))
}

#[cfg(test)]
mod tests {
    use ratatui::style::{Color, Modifier};

    use super::*;

    #[test]
    fn diff_rows_keep_their_markers_and_use_the_callers_styles() {
        let style = DiffStyle {
            added: Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            removed: Style::new().fg(Color::Magenta),
            context: Style::new().fg(Color::Gray),
            metadata: Style::new().add_modifier(Modifier::ITALIC),
        };
        for (text, expected) in [
            ("+    new", style.added),
            ("-    old", style.removed),
            (" unchanged", style.context),
            ("@@ -1,2 +1,2 @@", style.metadata),
        ] {
            let row = line(text, &style);
            assert_eq!(row.to_string(), text);
            assert!(
                row.spans.iter().all(|span| span.style == expected),
                "{row:?}"
            );
        }
    }
}

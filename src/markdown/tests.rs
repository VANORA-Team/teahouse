use super::*;

struct Custom;

impl FenceRenderer for Custom {
    fn render(&self, language: &str, source: &[&str], width: usize) -> Option<Vec<Line<'static>>> {
        match language {
            "upper" => Some(
                source
                    .iter()
                    .map(|line| Line::raw(line.to_uppercase()))
                    .collect(),
            ),
            "size" => Some(vec![Line::raw(format!("{width}"))]),
            _ => None,
        }
    }
}

fn rows(text: &str, width: u16) -> Vec<String> {
    lines(text, width, &MarkdownStyle::default())
        .iter()
        .map(|line| line.to_string())
        .collect()
}

#[test]
fn blocks_render_headings_lists_quotes_and_fences() {
    let source = "# Title\n\n- one\n- two\n\n1. first\n\n> quoted\n\n```rs\nlet x = 1;\n```\n";
    assert_eq!(
        rows(source, 20),
        [
            "Title",
            "",
            "• one",
            "• two",
            "",
            "1. first",
            "",
            "│ quoted",
            "",
            "let x = 1;"
        ]
    );
}

#[test]
fn inline_markers_pair_and_unmatched_ones_stay() {
    let rendered = lines("a **b** c *d* `e` 2*3", 40, &MarkdownStyle::default());
    assert_eq!(rendered.len(), 1);
    let text: String = rendered[0]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    assert_eq!(text, "a b c d e 2*3");
    let styled = |content: &str, modifier| {
        rendered[0]
            .spans
            .iter()
            .any(|span| span.content == content && span.style.add_modifier.contains(modifier))
    };
    assert!(styled("b", Modifier::BOLD));
    assert!(styled("d", Modifier::ITALIC));
    assert!(styled("e", Modifier::DIM));
}

// A reference link takes its destination from a definition line, which
// takes no row of its own, and an image shows its alt text.
#[test]
fn a_reference_link_resolves_and_its_definition_takes_no_row() {
    let style = MarkdownStyle::default();
    let source = "See [the docs][docs] and [plain](https://plain.example)\n\n[docs]: https://example.com/docs\n";
    let rendered = render(source, 80, &style);
    assert_eq!(rendered.lines[0].to_string(), "See the docs and plain");
    assert_eq!(rendered.lines.len(), 2, "the definition row stays out");
    assert_eq!(rendered.link_at(0, 4), Some("https://example.com/docs"));
    assert_eq!(rendered.link_at(0, 20), Some("https://plain.example"));

    let missing = render("See [the docs][nope] here", 80, &style);
    assert_eq!(missing.lines[0].to_string(), "See [the docs][nope] here");
    assert!(missing.links.is_empty());

    let image = render(
        "An ![diagram](https://example.com/a.png) inline",
        80,
        &style,
    );
    assert_eq!(image.lines[0].to_string(), "An diagram inline");
    assert!(image.links.is_empty(), "an image fetches nothing to open");
}

// A footnote's text, and prose that starts like a definition, once vanished with the
// definitions of links.
#[test]
fn footnotes_and_prose_that_looks_like_a_definition_keep_their_text() {
    let source = "Fast[^1] and safe[^why][^1], not [^this].\n\n[Note]: see the log first\n\n[^1]: Measured on *one* machine.\n[^why]: No `unsafe` code.\n";
    assert_eq!(
        rows(source, 80),
        [
            "Fast[1] and safe[why][1], not [^this].",
            "",
            "[Note]: see the log first",
            "",
            "[1] Measured on one machine.",
            "[why] No unsafe code.",
        ]
    );
}

// Nothing on a static page jumps to a section, opens a file or folds a block, so those
// elements read as text that says where to look.
#[test]
fn a_static_page_names_the_targets_it_cannot_open() {
    let style = MarkdownStyle::default();
    let options = MarkdownOptions {
        static_page: true,
        show_link_destination: true,
        hyperlinks: true,
        ..MarkdownOptions::default()
    };
    let source = "[Host policy](#host-policy), [below](#host-policy), [the parser](src/parse.rs), \
         [src/a.rs](src/a.rs), [site](https://example.com) and <a href=\"https://b.example\">B</a><a id=\"x\"></a>\n\n\
         <details>\n<summary><b>Full log</b></summary>\n\nIt *passed*.\n\n</details>\n\nDone.\n";
    let rendered = render_with_options(source, 200, &style, &Plain, options);
    let shown: Vec<String> = rendered.lines.iter().map(ToString::to_string).collect();
    assert_eq!(
        shown,
        [
            "Host policy, below (§ host policy), the parser (src/parse.rs), src/a.rs, site and B",
            "",
            "▾ Full log",
            "",
            "It passed.",
            "",
            "Done.",
        ]
    );
    assert_eq!(
        rendered
            .links
            .iter()
            .map(|link| link.url.as_str())
            .collect::<Vec<_>>(),
        ["https://example.com", "https://b.example"]
    );
}

#[test]
fn static_page_links_safe_local_files_and_host_resolved_paths() {
    struct Resolver;
    impl MarkdownExtensions for Resolver {
        fn resolve_link(&self, href: &str) -> Option<String> {
            (href == "src/lib.rs").then(|| "file:///work/src/lib.rs".to_owned())
        }
    }

    let style = MarkdownStyle::default();
    let options = MarkdownOptions {
        static_page: true,
        show_link_destination: true,
        hyperlinks: true,
        ..MarkdownOptions::default()
    };
    let renderer = MarkdownRenderer {
        style: &style,
        options,
        fences: &Plain,
        extensions: &Resolver,
    };
    let source = "[readme](file:///work/README.md#L10), [remote](file://evil.com/share/x), \
         [lib](src/lib.rs) and [missing](src/other.rs)\n";
    let rendered = renderer.render(source, 200);
    assert_eq!(
        rendered
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["readme, remote (file://evil.com/share/x), lib and missing (src/other.rs)"]
    );
    assert_eq!(
        rendered
            .links
            .iter()
            .map(|link| link.url.as_str())
            .collect::<Vec<_>>(),
        ["file:///work/README.md#L10", "file:///work/src/lib.rs"]
    );
}

#[test]
fn definitions_inside_fences_do_not_resolve_external_links() {
    let style = MarkdownStyle::default();
    let rendered = render(
        "```md\n[docs]: https://bad.example\n```\n\n[docs][docs]\n",
        80,
        &style,
    );
    assert_eq!(
        rendered
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["[docs]: https://bad.example", "", "[docs][docs]"]
    );
    assert!(rendered.links.is_empty());
}

#[test]
fn wide_link_labels_use_display_columns() {
    let style = MarkdownStyle::default();
    let rendered = render("见[文档](https://example.com)", 80, &style);
    assert_eq!(rendered.lines[0].to_string(), "见文档");
    assert_eq!(rendered.link_at(0, 1), None, "the preceding wide glyph");
    assert_eq!(rendered.link_at(0, 2), Some("https://example.com"));
    assert_eq!(rendered.link_at(0, 5), Some("https://example.com"));
    assert_eq!(rendered.link_at(0, 6), None, "after the label");

    let wrapped = render("见[文档](https://example.com) 好", 4, &style);
    assert_eq!(wrapped.link_at(0, 3), Some("https://example.com"));
    assert_eq!(wrapped.link_at(1, 1), Some("https://example.com"));
    assert_eq!(wrapped.link_at(0, 1), None);
    assert_eq!(wrapped.link_at(1, 2), None);

    let emoji = render("a[👩‍💻](https://example.com)b", 80, &style);
    assert_eq!(emoji.link_at(0, 1), Some("https://example.com"));
    assert_eq!(emoji.link_at(0, 2), Some("https://example.com"));
    assert_eq!(emoji.link_at(0, 3), None);
}

#[test]
fn table_links_keep_their_hit_regions() {
    let style = MarkdownStyle::default();
    let rendered = render(
        "| [docs](https://example.com) |\n| --- |\n| x |\n",
        80,
        &style,
    );
    assert_eq!(rendered.lines[0].to_string(), "docs");
    assert_eq!(rendered.link_at(0, 0), Some("https://example.com"));
    assert_eq!(rendered.link_at(0, 3), Some("https://example.com"));
    assert_eq!(rendered.link_at(0, 4), None);

    let multiple = render(
        "| [docs](https://example.com) | [other](https://other.example) |\n| --- | --- |\n| x | y |\n",
        80,
        &style,
    );
    assert_eq!(multiple.lines[0].to_string(), "docs │ other");
    assert_eq!(multiple.link_at(0, 3), Some("https://example.com"));
    assert_eq!(multiple.link_at(0, 4), None, "the column separator");
    assert_eq!(multiple.link_at(0, 7), Some("https://other.example"));
    assert_eq!(multiple.link_at(0, 11), Some("https://other.example"));
    assert_eq!(multiple.link_at(0, 12), None);

    let clipped = render(
        "| 🇺<!--x-->🇸[docs](https://example.com) | z |\n| --- | --- |\n| x | y |\n",
        8,
        &style,
    );
    assert_eq!(clipped.lines[0].to_string(), "🇺🇸do │ z");
    assert_eq!(clipped.link_at(0, 1), None, "the flag is outside the link");
    assert_eq!(clipped.link_at(0, 2), Some("https://example.com"));
    assert_eq!(clipped.link_at(0, 3), Some("https://example.com"));
    assert_eq!(clipped.link_at(0, 4), None, "the clipped label ends here");

    let wide = render(
        "| 见[文档](https://example.com) | x |\n| --- | --- |\n| a | b |\n",
        80,
        &style,
    );
    assert_eq!(wide.lines[0].to_string(), "见文档 │ x");
    assert_eq!(wide.link_at(0, 1), None);
    assert_eq!(wide.link_at(0, 2), Some("https://example.com"));
    assert_eq!(wide.link_at(0, 5), Some("https://example.com"));
    assert_eq!(wide.link_at(0, 6), None, "the column separator");
}

// A link keeps its label in the rows and reports the columns the label
// covers, so a click can open the destination the label stands for.
#[test]
fn a_link_reports_the_columns_its_label_was_painted_at() {
    let style = MarkdownStyle::default();
    let rendered = render("see [docs](https://example.com) now", 80, &style);
    assert_eq!(rendered.lines[0].to_string(), "see docs now");
    assert_eq!(rendered.link_at(0, 4), Some("https://example.com"));
    assert_eq!(rendered.link_at(0, 7), Some("https://example.com"));
    assert_eq!(rendered.link_at(0, 3), None, "before the label");
    assert_eq!(rendered.link_at(0, 8), None, "after the label");

    // The label keeps its columns when the paragraph wraps around it, and
    // a label that wraps reports each row it covers.
    let wrapped = render("see [docs](https://example.com) now", 8, &style);
    assert_eq!(
        wrapped
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["see docs", "now"]
    );
    assert_eq!(wrapped.link_at(0, 4), Some("https://example.com"));
    assert_eq!(wrapped.link_at(1, 0), None);

    // A prefix the block adds moves the label's columns with it.
    let quoted = render("> [docs](https://example.com)", 40, &style);
    assert_eq!(quoted.lines[0].to_string(), "│ docs");
    assert_eq!(quoted.link_at(0, 2), Some("https://example.com"));
    assert_eq!(quoted.link_at(0, 1), None, "the quote bar");

    let split = render("[aaaa bbbb](https://example.com)", 6, &style);
    assert_eq!(
        split.links,
        [
            Link {
                row: 0,
                columns: 0..4,
                url: "https://example.com".to_owned()
            },
            Link {
                row: 1,
                columns: 0..4,
                url: "https://example.com".to_owned()
            }
        ]
    );
}

#[test]
fn wrapped_link_underlines_stay_on_the_label() {
    use ratatui::{buffer::Buffer, layout::Rect};

    let style = MarkdownStyle {
        link: Style::new()
            .fg(Color::Blue)
            .add_modifier(Modifier::UNDERLINED),
        ..MarkdownStyle::default()
    };
    let options = MarkdownOptions {
        hyperlinks: true,
        quote_rail: true,
        table: TableStyle::Box,
        ..MarkdownOptions::default()
    };
    let target = "https://example.com";
    // A list inserts an indentation, a quote repeats its rail, and a table
    // fills the cell's third col with padding when only one wide glyph fits.
    for (source, width, fragments) in [
        (
            "1. 见[文档](https://example.com)",
            7,
            [(0, 5..7), (1, 3..5)],
        ),
        ("> [文档](https://example.com)", 4, [(0, 2..4), (1, 2..4)]),
        (
            "| [文档](https://example.com) |\n| --- |",
            7,
            [(1, 2..4), (2, 2..4)],
        ),
    ] {
        let rendered = render_with_options(source, width, &style, &Plain, options);
        let lines = rendered.protocol_lines();
        let mut buffer = Buffer::empty(Rect::new(0, 0, width, 1));
        for (row, label) in fragments {
            crate::paint::paint_text_line(&mut buffer, 0, &lines[row]);
            // Each linked wide glyph paints from its first column.
            let underlined: Vec<_> = (0..width)
                .filter(|&col| buffer[(col, 0)].modifier.contains(Modifier::UNDERLINED))
                .collect();
            assert_eq!(
                underlined,
                [label.start],
                "underline in {source:?}, row {row}"
            );
            for col in 0..width {
                assert_eq!(
                    rendered.link_at(row, usize::from(col)),
                    label.contains(&col).then_some(target),
                    "link target in {source:?}, row {row}, column {col}"
                );
            }
        }
    }
}

// The choices the transcript needs: logical rows it wraps itself, headings
// that keep their markers, and a quote that repeats its bar.
#[test]
fn a_host_can_keep_logical_rows_markers_and_the_quote_rail() {
    let style = MarkdownStyle::default();
    let source = "### Step 0\n\nA paragraph that is longer than the width it is given.\n\n> quoted text that wraps a little further than the line\n";
    let options = MarkdownOptions {
        wrap: false,
        heading_markers: true,
        quote_rail: true,
        ..MarkdownOptions::default()
    };
    let rendered = render_with_options(source, 24, &style, &Plain, options);
    let rows: Vec<String> = rendered.lines.iter().map(ToString::to_string).collect();
    // The paragraph stays one logical row; the quote still breaks under
    // its own marker because its text is longer than the width.
    assert_eq!(rows[0], "### Step 0");
    assert_eq!(rows[1], "");
    assert_eq!(
        rows[2],
        "A paragraph that is longer than the width it is given."
    );
    assert_eq!(rows[3], "");
    assert!(rows[4].starts_with("│ quoted text that wraps"));
    assert!(
        rows[5..].iter().all(|row| row.starts_with("│ ")),
        "{rows:?}"
    );

    // Wrapping and stripped markers stay the default.
    let default: Vec<String> = render(source, 24, &style)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(default[0], "Step 0");
    assert!(!default[2].contains('\n') && default[2] != rows[2]);
}

#[test]
fn a_host_can_keep_the_source_bullet() {
    let style = MarkdownStyle::default();
    let source = "- one\n- two\n";
    let options = MarkdownOptions {
        bullet: '-',
        ..MarkdownOptions::default()
    };
    let rendered = render_with_options(source, 20, &style, &Plain, options);
    assert_eq!(
        rendered
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["- one", "- two"]
    );
    assert_eq!(rows(source, 20), ["• one", "• two"]);
}

#[test]
fn a_nested_item_keeps_its_depth_and_indents_its_continuation() {
    assert_eq!(
        rows("- parent\n  - child wraps here and continues", 20),
        ["• parent", "  • child wraps here", "    and continues"]
    );
    assert_eq!(
        rows("1. parent\n   1. child", 20),
        ["1. parent", "   1. child"]
    );
}

#[test]
fn row_only_rendering_can_keep_a_list_marker_separate_from_text() {
    struct KeepDecorations;

    impl MarkdownExtensions for KeepDecorations {
        fn separate_decoration_spans(&self) -> bool {
            true
        }
    }

    let style = MarkdownStyle {
        marker: Style::default(),
        ..MarkdownStyle::default()
    };
    let renderer = MarkdownRenderer {
        extensions: &KeepDecorations,
        ..MarkdownRenderer::new(&style, MarkdownOptions::default(), &Plain)
    };
    let source = "- \u{301}topic";
    let rows = renderer.render_rows(source, 20, &mut MarkdownState::default(), false);
    let mapped = renderer.render(source, 20);
    let mut buffer = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 20, 1));
    for row in [&rows.lines[0], &mapped.lines[0]] {
        crate::paint::paint_text_line(&mut buffer, 0, row);
        assert_eq!(buffer[(1, 0)].symbol(), " ");
        assert_eq!(buffer[(2, 0)].symbol(), "t");
    }
}

#[test]
fn list_items_wrap_under_their_marker_and_code_stays_whole() {
    assert_eq!(
        rows("- alpha beta gamma", 10),
        ["• alpha", "  beta", "  gamma"]
    );
    assert_eq!(
        rows("```\nlet x = 1; let y = 2;\n```", 8),
        ["let x = 1; let y = 2;"]
    );

    let logical = ["• alpha beta", "  gamma delta"];
    let wrapped = ["• alpha", "  beta", "  gamma", "  delta"];
    for (wrap, list_wrap, expected) in [
        (false, false, logical.as_slice()),
        (true, false, wrapped.as_slice()),
        (false, true, wrapped.as_slice()),
    ] {
        let options = MarkdownOptions {
            wrap,
            list_wrap,
            ..MarkdownOptions::default()
        };
        let rendered = render_with_options(
            "- alpha beta\n  gamma delta",
            8,
            &MarkdownStyle::default(),
            &Plain,
            options,
        );
        assert_eq!(
            rendered
                .lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            expected,
            "wrap={wrap}, list_wrap={list_wrap}"
        );
    }
}

#[test]
fn an_open_fence_reports_the_row_that_would_close_it() {
    struct Framed;

    impl FenceRenderer for Framed {
        fn render(&self, _: &str, _: &[&str], _: usize) -> Option<Vec<Line<'static>>> {
            None
        }

        fn close(&self) -> Option<Line<'static>> {
            Some(Line::raw("╰─"))
        }
    }

    let style = MarkdownStyle::default();
    let mut state = MarkdownState::default();
    assert!(state.close_open_fence(&Framed).is_none());
    render_stateful(
        "```rust\nlet x = 1;\n",
        40,
        &style,
        &Framed,
        MarkdownOptions::default(),
        &mut state,
        true,
    );
    assert!(state.fence_open());
    assert_eq!(
        state.close_open_fence(&Framed).map(|row| row.to_string()),
        Some("╰─".to_owned())
    );
}

#[test]
fn a_fence_renderer_can_frame_the_code_it_keeps() {
    struct Framed;

    impl FenceRenderer for Framed {
        fn render(&self, _: &str, _: &[&str], _: usize) -> Option<Vec<Line<'static>>> {
            None
        }

        fn open(&self, language: &str) -> Option<Line<'static>> {
            Some(Line::raw(format!("╭─ {language}")))
        }

        fn close(&self) -> Option<Line<'static>> {
            Some(Line::raw("╰─"))
        }

        fn code(&self, _: &str, line: &str) -> Option<Line<'static>> {
            Some(Line::raw(format!("│ {line}")))
        }
    }

    let style = MarkdownStyle::default();
    let rendered = render_with_options(
        "```rust\nlet x = 1;\n```\n",
        40,
        &style,
        &Framed,
        MarkdownOptions::default(),
    );
    assert_eq!(
        rendered
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["╭─ rust", "│ let x = 1;", "╰─"]
    );

    // A fence that keeps streaming gets its top row but no bottom one yet.
    let mut state = MarkdownState::default();
    let streamed = render_stateful(
        "```rust\nlet x = 1;\n",
        40,
        &style,
        &Framed,
        MarkdownOptions::default(),
        &mut state,
        true,
    );
    assert_eq!(
        streamed
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["╭─ rust", "│ let x = 1;"]
    );
}

#[test]
fn a_fence_renderer_replaces_the_languages_it_handles() {
    let source = "```upper\nabc\n```\n\n```size\nignored\n```\n\n```rs\nlet x = 1;\n```";
    let rendered = lines_with(source, 20, &MarkdownStyle::default(), &Custom);
    let rows: Vec<String> = rendered.iter().map(|line| line.to_string()).collect();
    assert_eq!(rows, ["ABC", "", "20", "", "let x = 1;"]);
}

#[test]
fn each_row_records_the_source_it_came_from() {
    let source = "# Title\n\n- alpha beta gamma\n\n```rs\nlet x = 1;\n```\n";
    let rendered = render(source, 10, &MarkdownStyle::default());
    let rows: Vec<(&str, bool, bool)> = rendered
        .rows
        .iter()
        .map(|row| (&source[row.source.clone()], row.wrapped, row.literal))
        .collect();
    let item = "- alpha beta gamma";
    assert_eq!(
        rows,
        [
            ("# Title", false, false),
            ("", false, false),
            (item, false, false),
            (item, true, false),
            (item, true, false),
            ("", false, false),
            ("let x = 1;", false, true),
        ]
    );
    // A block wrapped into three rows copies once, in its own source bytes.
    assert_eq!(rendered.source_of(2..5, source), "- alpha beta gamma\n");
}

#[test]
fn mapped_rows_keep_source_columns_and_copy_after_wrapping() {
    let source = "> [文档](https://example.com) echo  done";
    let rendered = render(source, 9, &MarkdownStyle::default());
    let first = &rendered.mappings[0];
    let word = first.glyph_at(2).unwrap();
    assert_eq!(&source[word.source.clone()], "文");
    assert_eq!(word.columns, 2..4);
    assert_eq!(rendered.link_at(0, 3), Some("https://example.com"));
    assert_eq!(rendered.copy_row(0, 0..6).as_deref(), Some("文档"));
    let mut copied = String::new();
    for (row, mapping) in rendered.mappings.iter().enumerate() {
        if row > 0 {
            copied.push_str(mapping.join.as_deref().unwrap_or("\n"));
        }
        copied.push_str(&rendered.copy_row(row, 0..usize::MAX).unwrap());
    }
    assert_eq!(copied, "文档 echo  done");
    let tab = render("a\tb", 20, &MarkdownStyle::default());
    assert_eq!(tab.mappings[0].glyph_at(1).unwrap().source, 1..2);
    assert_eq!(tab.mappings[0].glyph_at(3).unwrap().source, 1..2);
    assert_eq!(tab.mappings[0].glyph_at(4).unwrap().source, 2..3);

    let source = "abc界👩‍💻def\\*ghi";
    let mixed = render(source, 40, &MarkdownStyle::default());
    for (columns, expected) in [(1..3, "bc"), (4..6, "界👩‍💻"), (8..10, "ef"), (10..13, "*gh")]
    {
        assert_eq!(mixed.copy_row(0, columns).as_deref(), Some(expected));
    }
    let map = &mixed.mappings[0];
    assert_eq!(&source[map.glyph_at(4).unwrap().source], "界");
    assert_eq!(&source[map.glyph_at(6).unwrap().source], "👩‍💻");
    assert_eq!(&source[map.glyph_at(8).unwrap().source], "e");
    assert_eq!(&source[map.glyph_at(10).unwrap().source], "\\*");
}

#[test]
fn a_source_selection_copies_the_visible_content_of_literal_html() {
    for (source, original) in [
        ("<div>hello</div>", "hello"),
        (
            "<div><!--before-->hel<!--middle-->lo</div>  ",
            "hel<!--middle-->lo",
        ),
    ] {
        let mut document = crate::Document::new();
        document.push_markdown(source);
        let mut selection = crate::Selection::from_document(&mut document, 0, 5, 20).unwrap();
        assert!(selection.extend_in_document(&mut document, 0, 10, 20));
        assert_eq!(selection.text(&mut document, 20), "hello", "{source}");
        assert_eq!(selection.source(&mut document, 20), original, "{source}");
    }
}

#[test]
fn a_streamed_document_renders_like_the_whole_text() {
    let style = MarkdownStyle::default();
    let source = "# Title\n\nA paragraph with a [link](https://example.com).\n\n- one\n- two\n\n```rust\nlet x = 1;\n```\n\nafter\n";
    let whole: Vec<String> =
        render_with_options(source, 40, &style, &Plain, MarkdownOptions::default())
            .lines
            .iter()
            .map(ToString::to_string)
            .collect();

    let mut state = MarkdownState::default();
    let mut rows = Vec::new();
    let mut first = 0;
    let mut consumed = 0;
    loop {
        let rest: String = source
            .split_inclusive('\n')
            .skip(first)
            .collect::<Vec<_>>()
            .join("");
        let rendered = render_stateful(
            &rest,
            40,
            &style,
            &Plain,
            MarkdownOptions::default(),
            &mut state,
            true,
        );
        rows.extend(rendered.lines.iter().map(ToString::to_string));
        match rendered.used_lines {
            Some(used) => {
                first += used;
                consumed += used;
            }
            None => break,
        }
        assert!(consumed <= source.lines().count());
    }
    assert_eq!(rows, whole);
}

// A definition that arrives after a link changes what the earlier rows
// mean, so the state reports it and the caller re-renders from the start.
// The segment that continues a fence must not draw its opening row twice.
#[test]
fn a_continued_fence_draws_its_opening_row_once() {
    struct Framed;

    impl FenceRenderer for Framed {
        fn render(&self, _: &str, _: &[&str], _: usize) -> Option<Vec<Line<'static>>> {
            None
        }

        fn open(&self, language: &str) -> Option<Line<'static>> {
            Some(Line::raw(format!("open {language}")))
        }

        fn close(&self) -> Option<Line<'static>> {
            Some(Line::raw("close"))
        }

        fn code(&self, _: &str, line: &str) -> Option<Line<'static>> {
            Some(Line::raw(format!("code {line}")))
        }
    }

    let style = MarkdownStyle::default();
    let mut state = MarkdownState::default();
    let first = render_stateful(
        "```rust\nlet x = 1;\n",
        40,
        &style,
        &Framed,
        MarkdownOptions::default(),
        &mut state,
        true,
    );
    assert_eq!(
        first
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["open rust", "code let x = 1;"]
    );

    let second = render_stateful(
        "let y = 2;\n```\n",
        40,
        &style,
        &Framed,
        MarkdownOptions::default(),
        &mut state,
        false,
    );
    assert_eq!(
        second
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["code let y = 2;", "close"],
        "the continuation adds no second opening row"
    );
}

#[test]
fn a_later_definition_asks_for_the_earlier_rows_again() {
    let style = MarkdownStyle::default();
    let mut state = MarkdownState::default();
    let first = render_stateful(
        "See [the docs][docs] now\n\n",
        40,
        &style,
        &Plain,
        MarkdownOptions::default(),
        &mut state,
        true,
    );
    assert!(!first.definitions_changed);
    assert_eq!(first.lines[0].to_string(), "See [the docs][docs] now");

    let second = render_stateful(
        "[docs]: https://example.com\n",
        40,
        &style,
        &Plain,
        MarkdownOptions::default(),
        &mut state,
        false,
    );
    assert!(second.definitions_changed, "the earlier rows are stale now");
    assert!(second.lines.is_empty(), "a definition takes no row");

    let again = render_stateful(
        "See [the docs][docs] now\n\n",
        40,
        &style,
        &Plain,
        MarkdownOptions::default(),
        &mut state,
        true,
    );
    assert_eq!(again.lines[0].to_string(), "See the docs now");
}

#[test]
fn a_fence_open_across_segments_keeps_its_code_rows() {
    let style = MarkdownStyle::default();
    for (source, expected) in [
        (
            "```rust\nlet x = 1;\nlet y = 2;\n```\n\nafter\n",
            ["let x = 1;", "let y = 2;", "", "after"].as_slice(),
        ),
        ("```rs\nx\n", ["x"].as_slice()),
        ("```rs\nx\n\n", ["x", ""].as_slice()),
    ] {
        let mut state = MarkdownState::default();
        let mut rows: Vec<String> = Vec::new();
        let mut rest = source;
        loop {
            let rendered = render_stateful(
                rest,
                40,
                &style,
                &Plain,
                MarkdownOptions::default(),
                &mut state,
                true,
            );
            rows.extend(rendered.lines.iter().map(ToString::to_string));
            let Some(used) = rendered.used_lines else {
                break;
            };
            let consumed: usize = rest.split_inclusive('\n').take(used).map(str::len).sum();
            rest = &rest[consumed..];
        }
        assert_eq!(rows, expected, "streaming {source:?}");
    }
}

#[test]
fn stateful_cuts_count_original_lines_even_when_osc_removes_newlines() {
    let style = MarkdownStyle::default();
    let options = MarkdownOptions::default();
    let start = "```rs\nfirst\n";
    let middle = "\x1b]title\nmore\x07second\n";
    let source = format!("{start}{middle}```\nafter\n");
    let mut rest = source.as_str();
    let mut state = MarkdownState::default();
    for (expected, physical_lines) in [("first", 2), ("second", 2)] {
        let cut = render_stateful(rest, 40, &style, &Plain, options, &mut state, true);
        assert_eq!(cut.lines[0].to_string(), expected);
        assert_eq!(cut.used_lines, Some(physical_lines), "after {expected}");
        let consumed: usize = rest
            .split_inclusive('\n')
            .take(physical_lines)
            .map(str::len)
            .sum();
        rest = &rest[consumed..];
    }
    let tail = render_stateful(rest, 40, &style, &Plain, options, &mut state, true);
    assert_eq!(tail.lines[0].to_string(), "after");
    assert!(!state.fence_open());

    let mut state = MarkdownState::default();
    let renderer = MarkdownRenderer::new(&style, options, &Plain);
    let text = MarkdownText::new(&source);
    let prepared = MarkdownSource::new(&text, &mut state, renderer);
    let first = prepared.render(0, &mut state, 40, true).used_lines.unwrap();
    let second = prepared.render(first, &mut state, 40, true);
    assert_eq!(second.rendered.lines[0].to_string(), "second");
    assert_eq!(second.used_lines, Some(1));
    assert_eq!(prepared.byte_at_line(first + 1), start.len() + middle.len());
}

#[test]
fn a_definition_carries_to_the_segment_that_links_it() {
    let style = MarkdownStyle::default();
    let mut state = MarkdownState::default();
    let first = render_stateful(
        "[docs]: https://example.com\n",
        40,
        &style,
        &Plain,
        MarkdownOptions::default(),
        &mut state,
        false,
    );
    assert!(first.lines.is_empty(), "a definition takes no row");
    let second = render_stateful(
        "See [the docs][docs] now\n",
        40,
        &style,
        &Plain,
        MarkdownOptions::default(),
        &mut state,
        false,
    );
    assert_eq!(
        second.lines[0].to_string(),
        "See the docs now",
        "the later segment resolves the earlier definition"
    );
}

#[test]
fn hyperlinks_wrap_only_the_label_and_keep_its_columns() {
    let style = MarkdownStyle::default();
    let source = "see\t[文👩‍💻](https://example.com) now";
    let plain = render(source, 80, &style);
    let options = MarkdownOptions {
        hyperlinks: true,
        ..MarkdownOptions::default()
    };
    let linked = render_with_options(source, 80, &style, &Plain, options);
    let painted = render_stateful(
        source,
        80,
        &style,
        &Plain,
        options,
        &mut MarkdownState::default(),
        false,
    );
    let open = "\x1b]8;;https://example.com\x1b\\";
    let close = "\x1b]8;;\x1b\\";
    let protocol = linked.protocol_lines();
    assert_eq!(
        protocol[0].to_string(),
        format!("see   {open}文👩‍💻{close} now")
    );
    assert_eq!(
        linked.link_at(0, 6),
        Some("https://example.com"),
        "the wrapper paints no cells"
    );
    assert_eq!(plain.lines[0].to_string(), "see   文👩‍💻 now");
    assert_eq!(painted.lines, linked.lines);
    assert_eq!(painted.links, linked.links);
    assert_eq!(painted.into_protocol_rows().lines, protocol);

    let source = "🇺<!--x-->🇸[docs](https://example.com)";
    let unwrapped = MarkdownOptions {
        wrap: false,
        ..options
    };
    let joined = render_with_options(source, 80, &style, &Plain, unwrapped);
    assert_eq!(joined.lines[0].to_string(), "🇺🇸docs");
    assert_eq!(joined.links[0].columns, 2..6);
    assert_eq!(joined.copy_row(0, 1..2).as_deref(), Some("🇺🇸"));
    assert_eq!(joined.copy_row(0, 2..6).as_deref(), Some("docs"));
    let glyph = joined.mappings[0].glyph_at(1).unwrap();
    assert_eq!(&source[glyph.source], "🇺<!--x-->🇸");
    let expected = format!("🇺🇸{open}docs{close}");
    assert_eq!(joined.protocol_lines()[0].to_string(), expected);
    let row_only = render_stateful(
        source,
        80,
        &style,
        &Plain,
        unwrapped,
        &mut MarkdownState::default(),
        false,
    );
    assert_eq!(row_only.links, joined.links);
    assert_eq!(row_only.into_protocol_rows().lines[0].to_string(), expected);
    assert_eq!(rows(source, 2), ["🇺🇸", "do", "cs"]);

    let unsafe_url = render_with_options(
        "see [docs](javascript:alert) now",
        80,
        &style,
        &Plain,
        MarkdownOptions {
            hyperlinks: true,
            ..MarkdownOptions::default()
        },
    );
    assert_eq!(
        unsafe_url.lines[0].to_string(),
        "see docs now",
        "an unsafe destination stays plain"
    );
}

#[test]
fn a_boxed_table_draws_edges_and_rules() {
    let style = MarkdownStyle::default();
    let options = MarkdownOptions {
        table: TableStyle::Box,
        ..MarkdownOptions::default()
    };
    let source = "| 🇺<!--x-->🇸 | b |\n| --- | --- |\n| 1 | 2 |\n";
    let rendered = render_with_options(source, 40, &style, &Plain, options);
    assert_eq!(
        rendered
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        [
            "┌────┬───┐",
            "│ 🇺🇸 │ b │",
            "├────┼───┤",
            "│ 1  │ 2 │",
            "└────┴───┘"
        ]
    );
    // The default keeps the lighter separator row.
    assert_eq!(rows(source, 40), ["🇺🇸 │ b", "1  │ 2"]);
}

#[test]
fn tables_line_up_and_narrow_to_the_width() {
    let source = "| a | b |\n| --- | --- |\n| 1 | 22 |\n";
    assert_eq!(rows(source, 40), ["a │ b", "1 │ 22"]);
    // One column loses a cell so the row fits six columns.
    assert_eq!(rows(source, 5), ["a │ b", "1 │ 2"]);
}

#[test]
fn backslash_escapes_show_markers_as_text() {
    let cases = [
        (r"\\", "\\"),
        (r"\*", "*"),
        (r"\_", "_"),
        (r"\`", "`"),
        (r"\~", "~"),
    ];
    for (source, expected) in cases {
        let rendered = lines(source, 40, &MarkdownStyle::default());
        assert_eq!(rendered.len(), 1, "{source}");
        let text: String = rendered[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(text, expected, "{source}");
        assert!(
            rendered[0]
                .spans
                .iter()
                .all(|span| span.style.add_modifier.is_empty()),
            "{source}"
        );
    }
}

#[test]
fn a_backslash_before_an_ordinary_character_stays() {
    assert_eq!(rows(r"a\qb", 40), [r"a\qb"]);
}

#[test]
fn an_escape_inside_a_code_span_stays_literal() {
    let rendered = lines(r"`\*`", 40, &MarkdownStyle::default());
    assert_eq!(rendered.len(), 1);
    let text: String = rendered[0]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    assert_eq!(text, r"\*");
    assert!(
        rendered[0]
            .spans
            .iter()
            .all(|span| span.style.add_modifier.contains(Modifier::DIM))
    );
}

#[test]
fn strikethrough_styles_its_text() {
    let rendered = lines("a ~~b~~ c", 40, &MarkdownStyle::default());
    assert_eq!(rendered.len(), 1);
    let text: String = rendered[0]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    assert_eq!(text, "a b c");
    assert!(rendered[0].spans.iter().any(|span| {
        span.content == "b" && span.style.add_modifier.contains(Modifier::CROSSED_OUT)
    }));
}

#[test]
fn an_unmatched_strikethrough_stays() {
    assert_eq!(rows("a ~~b c", 40), ["a ~~b c"]);
}

#[test]
fn links_keep_their_label_and_malformed_ones_stay() {
    assert_eq!(
        rows("see [docs](https://example.com) now", 80),
        ["see docs now"]
    );
    assert_eq!(
        rows("[unclosed](https://example.com and more", 80),
        ["[unclosed](https://example.com and more"]
    );
}

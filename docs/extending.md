# Extending Teahouse

Teahouse is a library before it is an application runtime. Everything below is
public, and each section names the example or test that already uses it.

## Add a control

A control is a type that implements `Component` and is mounted with
`Widget::component(id, value)`. The panel keeps it across rebuilds, hands it an
area to paint, and routes events to it when it is focused.

```rust
use ratatui::{Frame, layout::Rect};
use teahouse::{Component, ComponentContext, Dispatch, Widget, crossterm::event::Event};

struct Gauge {
    value: u16,
}

impl Component for Gauge {
    fn render(&mut self, frame: &mut Frame<'_>, cx: &ComponentContext<'_>) {
        let width = cx.area.width.saturating_sub(2);
        let filled = width.min(self.value);
        let row = Rect::new(cx.area.x, cx.area.y, cx.area.width, 1);
        frame.buffer_mut().set_string(
            row.x,
            row.y,
            "█".repeat(usize::from(filled)),
            cx.style.patch(cx.highlight),
        );
    }

    fn event(&mut self, event: &Event, _: &ComponentContext<'_>) -> Dispatch {
        Dispatch::Ignored
    }
}

let spec = Widget::component("gauge", Gauge { value: 3 }).grow(1);
```

The panel calls these methods to lay out, update, and route input to a control.

| Method | Use it for |
| --- | --- |
| `measure(width)` | Reserving the rows the control will paint, so a scroll region places what follows correctly. `Widget::rows_for` does the same from the application side. |
| `set_allocated_height(height)` | Receiving the full height before drawing when the control has its own viewport. |
| `captures_key(key)` | Taking a key before the panel's Tab navigation. `Completion` takes plain Tab while it has candidates. |
| `mounted(wake)` | Keeping a `ComponentWake` to request a frame or a re-measure from a worker. |
| `update(next)` | Adopting new configuration when the parent rebuilds with the same id and type. |

`ComponentContext` reports the `area` that is on screen, the `focused` state and
the resolved `style` and `highlight`. A control taller than a scrolling viewport
gets a clipped `area`; `content_offset` says how many of its rows are hidden
above, and `content_row(screen_row)` converts a screen row back into the
control's own row. `examples/panes.rs` and `examples/notebook.rs` use these.

Event routing ends in `Dispatch`: `Ignored` lets the panel keep looking,
`Handled` stops the event because the control used it, and `Event(PanelEvent)`
tells the application to act. A control that returns `Ignored` for F1 leaves the
key to the host, which is what the panel tests fix.

## Compose a layout

`Widget` builds the tree: `column`, `row`, `surface`, `text`, `input`, `list`,
`scroll` and `popup`. Each child takes `length` for a fixed size or `grow` for a
share of the space, and `shrink` for how much it gives up when space runs short.
`wrap` breaks a child's rows at the width it gets, `align` and `justify` place
children that do not stretch, and `focus_group` keeps Tab inside a subtree.
`Widget::custom_layout` receives a `LayoutContext` with the available space and
the children's row measurements at widths the host chooses. Return one
`LayoutRect` per child. The panel clips drawing and hit testing to the assigned
rectangles and reveals the focused child in a scroll region.

Assign a `key_scope` to each reusable group that uses local IDs. The full
`WidgetKey` stays the same when layout moves the group. Use `Panel::focus_key`
and `Panel::address_key` to find a particular instance, and `route_with_key`
when an event handler needs the full key alongside the local ID. Mode 6 of
[`layout`](../examples/layout.rs) shows two editors with the same local ID.

## Use an editor or list outside a panel

`EditorBuffer` owns the draft and editing history. `EditorView` supplies caret,
selection and scrolling state and edits a shared buffer through the same
operations used by the default `Editor`. Use `EditorLayout` directly if the
application already owns its draft and needs wrapped rows and caret coordinates.
[`editor`](../examples/editor.rs) draws its own editor.

`VirtualList::with_index` takes a stable item ID resolver. Publish filtered or
reordered data with `replace_source` to retain the selected item and the
window's first item when they survive. Render and navigate the list using
`visible_rows`, `move_selection`, `scroll_rows` and `follow_bottom`.
[`notebook`](../examples/notebook.rs) uses these operations over a generated
million-entry list.

## Replace the Markdown typesetting

`teahouse::markdown::render(source, width, &style)` returns the rows, the source
range behind every row and whether a row is a wrapped continuation or verbatim
code. `Rendered::source_of` turns a row range back into source, and
`Rendered::link_at` maps a row and display-cell column to the link destination
painted there, which is what a click needs. `Document::link_at` does the same
across blocks, including links in table cells. Each `RowMapping` records the
source bytes and copyability of its visible columns and any whitespace omitted
when wrapping. Its `columns` contain compact ranges of adjacent graphemes.
Use `glyph_at` for a single display cell, `glyphs` to visit individual
graphemes, or `spans_in_columns` to take a column range while preserving
grapheme boundaries. `Rendered::copy_row` applies that mapping to a column
range.

Use `MarkdownOptions` to choose wrapping, block spacing, and boxed or separated
table cells. `MarkdownStyle` supplies a style per role. Build both with
`..Default::default()` to customize individual fields. The ordinary rows
contain readable labels and can be painted by Ratatui. With `hyperlinks`
enabled, call `Rendered::protocol_lines` when handing rows to a painter that
understands OSC 8. The protocol conversion accepts HTTP, HTTPS and mailto
targets. A host that handles mouse clicks can use the typed links directly.
For views that only paint rows and follow links, `MarkdownRenderer::render_rows`
omits the original-source mappings. `StatefulRows::into_protocol_rows` attaches
OSC 8 links to those rows for a protocol-aware painter.

`MarkdownState` carries parser state across pieces. `render_stateful` can stop
at a stable cut, such as a completed paragraph boundary or a code row inside a
plain fence. `StatefulRows::used_lines` reports how many original source lines were
consumed, with `None` indicating that rendering reached the end of the input.
Prepare a `MarkdownSource` once when walking repeated cuts within one input.
If the reference environment changes, `definitions_changed` tells the host to
re-render earlier rows from the start of the affected Markdown source. Keep a
checkpoint before the provisional suffix so it can be re-rendered after an
append or replacement. `fence_open` and `close_open_fence` report whether the
document still needs the fence renderer's closing row.

A host that renders fences itself implements `FenceRenderer` and passes it to
`render_with`; returning `None` falls back to the default. `render` replaces a
whole fence's rows; `open` and `close` add rows before and after its code, and
`code` replaces each code row as it is drawn, where highlighting or a rail
belongs. A fence still streaming has no closing row yet. The
`markdown::code` module supplies syntax highlighting with a host palette, and
`MarkdownExtensions` can substitute math or paragraph segments.
[`markdown`](../examples/markdown.rs) replaces one language and frames another.

## Paint a long document

`Document` keeps text or Markdown in keyed blocks. `rows_from` stops measuring
at the end of the window. `with_cache_limit` bounds retained rendered rows
between calls, and measurements survive row eviction. Use `append` to update
an open block and `replace` for a revised source. `anchor_at` and
`resolve_anchor` preserve a reading position across a change in width.
[`document`](../examples/document.rs) uses these operations while streaming.

Start a resize-safe selection with `Selection::from_document` and move its
endpoint with `extend_in_document`. Both take display-cell columns. `text`
keeps hard line breaks, restores whitespace at soft wraps and skips decorated
columns. `source` reads the corresponding Markdown. A replacement within the
selected range invalidates the selection. `paint` clips the highlight to the
current window, and `link_at_screen` resolves a click there. The row-oriented
`Selection::new` and `extend` remain available for fixed layouts.
[`selection`](../examples/selection.rs) exercises copy after scroll and resize.

## Run it

`TerminalSession` enters the alternate screen and restores it on drop,
`TerminalRuntime` draws frames, `TerminalEvents` turns terminal input into
events, and `TerminalOptions` chooses `ScreenMode::Fullscreen` or a main-screen
mode that keeps the terminal's own scrollback. `FrameClock` caps how often a
frame is drawn so a busy producer cannot starve the keyboard.

An application that already owns its loop needs none of this: build a `Panel`,
pass it `Frame`s from the host, call `dispatch` with the host's events, and wait
on `Panel::changed`. A control or a worker can request a frame through
`ComponentWake`.

## Test it

A `TestBackend` paints a panel into memory, so a view is checked without a
terminal:

```rust
use ratatui::{Terminal, backend::TestBackend};
use teahouse::Panel;

let mut terminal = Terminal::new(TestBackend::new(40, 8))?;
terminal.draw(|frame| panel.draw(frame, frame.area()))?;
assert_eq!(terminal.backend().buffer()[(0, 0)].symbol(), "H");
```

`examples/headless.rs` prints the frames it gets. The document tests stream one
block through every prefix of a source that holds Chinese text, a link, a table
and an unfinished fence, painting between chunks and comparing the result with
the same text arriving whole; that is the check a partial-parsing cache has to
keep passing. Document costs are measured by the ignored benchmark in
`tests/perf_bench.rs`; see the README for the command and the numbers one machine
reported.

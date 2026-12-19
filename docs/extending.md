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

Four methods besides `render` and `event` change how the panel treats a control:

| Method | Use it for |
| --- | --- |
| `measure(width)` | Reserving the rows the control will paint, so a scroll region places what follows correctly. `Widget::rows_for` does the same from the application side. |
| `captures_key(key)` | Taking a key before the panel's Tab navigation. `Completion` takes Tab while it has candidates. |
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
`examples/layout.rs` shows the combinations; `examples/panes.rs` moves the same
editor between two arrangements without losing its draft.

## Replace the Markdown typesetting

`teahouse::markdown::render(source, width, &style)` returns the rows, the source
range behind every row and whether a row is a wrapped continuation or verbatim
code. `Rendered::source_of` turns a row range back into source, and
`Rendered::link_at` maps a row and display-cell column to the link destination
painted there, which is what a click needs. `Document::link_at` does the same
across blocks, including links in table cells.

`MarkdownOptions` carries the choices a host makes without changing styles: a
`bullet` character, `hyperlinks` wrapping each label in OSC 8 for plain
`http(s)` destinations only, and `table` choosing `TableStyle::Separators`
(runs between cells, no outer border, the default) or `TableStyle::Box`
(edges and rules). `render_with_options` takes them.

`MarkdownState` carries a streamed document between pieces, and
`render_stateful` stops at the first cut: the end of a blank line outside a
fence, or the end of a line inside one. The rows before a cut do not depend on
the text after it. `StatefulRows` reports how many input lines they cover
(`used_lines`, `None` when it rendered the rest of the input) and whether the
piece ended with a newline; `definitions_changed` is the late-definition
signal. When it is set, a caller that already painted earlier rows re-renders
from the start, because a link before the definition may now resolve.
`fence_open` says whether the piece leaves a fence open, and
`close_open_fence` returns the row a complete document would close it with,
when the renderer draws one.

A host that renders fences itself implements `FenceRenderer` and passes it to
`render_with`; returning `None` falls back to the default. `render` replaces a
whole fence's rows; `open` and `close` add rows before and after its code, and
`code` replaces each code row as it is drawn, where highlighting or a rail
belongs. A fence still streaming has no closing row yet. `MarkdownStyle`
carries one `Style` per role, so an application keeps its own palette rather
than adopting a theme. `examples/markdown.rs` replaces one language and leaves
the rest alone.

## Paint a long document

`Document` holds text and Markdown blocks, lays each one out once per width and
keeps its rows in an `Arc`. Pushing or replacing a block re-renders only that
block; `rows_from` stops at the end of the window, so a viewport never pays for
the tail; `with_cache_limit` bounds what stays cached between frames, and
geometry-only prefixes do not pin that budget during deep reads. `row_text`
reads a painted row back, `find` reports matching rows and `source_of` returns
the source behind a row range.

`Selection` names two points in those rows using character columns. `text`
copies complete graphemes between them through `row_text`, `source` copies the
same rows as Markdown, `spans` reports the character columns it covers, and
`paint` translates them to display cells in a buffer for the window and offset
the viewport already tracks.
`link_at_screen` turns a click in that window into the destination painted there.
A selection names rows rather than a window, so scrolling and re-laying out do
not move it.
`examples/document.rs` and `examples/selection.rs` cover the two halves.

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

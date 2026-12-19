# Teahouse

`teahouse` provides a terminal session, a Ratatui renderer, frame pacing,
and a panel toolkit for Rust terminal applications. It depends on Ratatui and
Crossterm for terminal rendering and input and on Tokio for event delivery.

## Install

Add the [GitHub release](https://github.com/VANORA-Team/teahouse/releases)
to your application's `Cargo.toml` and commit the resulting `Cargo.lock` to pin
the resolved commit.

```toml
[dependencies]
teahouse = { git = "https://github.com/VANORA-Team/teahouse.git", tag = "v0.1.0", version = "=0.1.0" }
```

Cargo builds the library for your target. For local development, use a path
dependency and run the commands below from the Teahouse checkout.

## Run the log viewer

```sh
cargo run --locked --example log_viewer
cargo run --locked --example log_viewer -- --regular /path/to/app.log
cargo tree --locked --edges normal --depth 1
```

The example opens sample entries when given no path and loads a UTF-8 file
asynchronously when given a path. Type to filter the entries. Tab moves between
the filter and results. Use the arrow keys to select an entry and Enter to open
it. Esc returns from the entry or exits from the results.

## Run the streaming examples

```sh
cargo run --locked --example single_chat
cargo run --locked --example multi_session
```

`single_chat` sends the typed line on Enter and streams a simulated reply into a
transcript. `multi_session` streams three simulated sessions into separate
transcripts and shows the selected one; a stream arriving in another session is
marked unread. Both examples keep the input's draft and focus while text arrives,
and use Page Up and Page Down to scroll the transcript.

## Try the notebook

```sh
cargo run --locked --example notebook
```

Use End to jump to the last of a million generated entries. Tab switches
between the list and a multiline scratch editor. Enter inserts a line break,
Shift+arrows select text, Ctrl+arrows move by word, Ctrl+Backspace and
Ctrl+Delete remove one, and Ctrl+Z and Ctrl+Y undo and redo edits. F1 opens
help. Esc dismisses help or exits. The draft stays in memory only.

## Compose panes

```sh
cargo run --locked --example panes
```

`panes` puts an editor and a preview side by side. Ctrl+L stacks them and keeps
the draft and its caret. The application paints the preview itself through
`Widget::surface`, so the same tree can show any Ratatui widget. Esc quits.

## Render Markdown

`markdown::lines` turns a document into styled rows at the width it is given.
The subset is headings, paragraphs with inline emphasis, code and links,
fenced code, bullet and numbered lists, blockquotes and tables; a nested list
item keeps the depth it was written at, and a construct the renderer does not
know keeps the text the author wrote. A link keeps its label and reports the
display-cell columns the label was painted at, so `Rendered::link_at` finds its
destination even after the paragraph wrapped, a reference link resolves against
definitions outside fenced code in the same text and those lines take no row,
an image shows its alt text and fetches nothing, and a table narrows its widest
columns until its rows fit the width. Table links retain their hit regions too. Code keeps its lines unwrapped, because wrapping source
would move what the reader copies.

```rust
use teahouse::markdown::{self, MarkdownStyle};

let rows = markdown::lines("# Notes\n\n- first\n- second\n", 40, &MarkdownStyle::default());
```

`MarkdownStyle` sets the style of each part, so an application keeps its own
palette. Paint the rows with any Ratatui widget, or hand them to
`Widget::text(rows)` once they fit the space.

`markdown::lines_with` hands each fenced block to a `FenceRenderer`, which
receives the language, the source lines and the width. It returns its own rows
for a language it handles and `None` to keep the block as written, which is
where syntax highlighting, diagrams or a copy action belong.

The fence renderer also frames a block a host keeps: `open`, `close` and `code`
return the rows of a border or a rail, while `None` keeps the plain block. A
fence that is still streaming gets its opening row and no closing one yet.

`MarkdownOptions` carries the choices a host makes without changing styles: the
bullet character, OSC 8 hyperlinks for plain http(s) destinations, and a boxed
table instead of separator rows. `render_with_options` reads them.

`markdown::render` returns the rows together with a `SourceRow` for each: the
bytes of the source it came from, whether it continues a wrapped block, and
whether it shows source as written. `Rendered::source_of` turns a range of rows
back into the Markdown the author wrote, which is what copying a selection as
source needs.

```rust
use teahouse::markdown::{MarkdownOptions, MarkdownState, TableStyle, render_stateful};

let mut state = MarkdownState::default();
let first = render_stateful(
    "```rust\nlet x = 1;\n",
    40,
    &style,
    &fences,
    MarkdownOptions { bullet: '-', hyperlinks: true, table: TableStyle::Box },
    &mut state,
    true,
);
// The rows before the cut do not depend on the text after it: feed the rest
// with the same state, and re-render from the start when it reports a late
// reference definition.
```

`render_stateful` stops at the first cut (the end of a blank line, or a code
row inside a fence) and reports the lines it used; `MarkdownState` carries the
open fence and the reference definitions into the next segment, so a stream
parses once instead of again on every frame.

```sh
cargo run --locked --example markdown
```

`markdown` renders a document that exercises the whole subset, colors it from
every `MarkdownStyle` field, boxes one fenced block through a custom
`FenceRenderer` and leaves another verbatim. Page Up and Page Down scroll, Esc
quits.

## See the layout builders

```sh
cargo run --locked --example layout
```

`layout` switches between five variants: children placed by `align` in a tall
row, fixed children spread by `justify`, three children sharing a short row with
and without `shrink`, a paragraph wrapped by `wrap`, and a surface whose
`rows_for` reservation matches the rows it paints. Press 1–5 to switch and Esc
to quit.

## Try the completion list

```sh
cargo run --locked --example completion
```

`completion` filters a word catalog from an input inside one focus group. The
arrows move the highlight, Tab enters and accepts a candidate, Enter in the
input keeps the best match, and each accepted word joins the log above. Esc
quits.

## Own the editor buffer

```sh
cargo run --locked --example editor
```

`editor` keeps the draft in an `Editor` and paints it itself: a gutter with line
numbers, the selected bytes reversed, the caret where the terminal cursor goes,
and a status row built from `caret`, `selection`, `can_undo` and `can_redo`. The
application hands the editor the keys directly, so one buffer feeds both the
editing and the painting.

## Stream a document

`Document` keeps a list of blocks and renders them to rows at a width. A block
is plain text or Markdown, and each block keeps its own cached rows: pushing or
replacing one block re-renders only that block, and the rows of an unchanged
block stay the same allocation.

```rust
use teahouse::Document;

let mut document = Document::new();
document.push_markdown("# Notes");
document.push_text("A paragraph that wraps at the width it is given.");
let rows = document.rows(40);
```

```sh
cargo run --locked --example document
```

`document` appends a block every few hundred milliseconds from a worker and
paints only the window the reader sees, so the tail never costs a layout. Page
Up and Page Down move the window and reaching the bottom follows the newest
block again; the status row reports the block count and the offset. Esc quits.

`replace` swaps a block's source and `block_rows` hands back one block's cached
rows, which is what a viewport needs to paint or scroll a single block again.
`rows_from` returns one window of rows and stops laying out at its end, so a
long document paints without touching the tail; `line_count` and `row_of_block`
give the geometry a scrollbar or an anchor needs. A width change re-renders
every block; nothing else does. `with_cache_limit` bounds the rows kept between
calls: the blocks a call lays out stay, and the least recently used ones go
first. Viewport and single-row reads do not pin the geometry-only prefix before
them; full-document operations such as `rows`, `line_count` and `find` may still
exceed the budget for their call. `row_text` reads one painted row back as plain text, which is what a copy
or a diagnostic shows, and `find` returns the rows that contain a needle without
case, paying for the whole document because search reads every row;
`find_from` and `find_before` step through those matches and wrap at the ends.
`link_at`
finds the link destination painted under a row and display column, whichever
block owns that row, and `link_at_screen` does the same for a click in a scrolled
window.
`source_of`
turns a row range back into the source behind it, keeping the Markdown markers a
selection was written with, so copying a visible range yields text a user can
paste back.

`Selection::new(row, column)` and `extend` name the two ends of what a reader
dragged, and `text` copies it through `row_text`: the first row runs from the
anchor character column, the rows between come whole, the last stops at the
cursor, a column past a short line clamps, and the same range drawn backwards
copies the same text. Endpoints inside a grapheme expand to its complete
boundary, so a copy never splits a cluster. `source` copies the same rows as
Markdown instead, markers intact. Because a selection names rows rather than the
window that showed them, it survives scrolling and re-layout. `spans` gives the
character columns it covers in each row, and `paint` translates them to display
cells in a buffer for the window and offset a scrolled caller already tracks,
clipping to the window's rectangle.

```sh
cargo run --locked --example selection
```

`selection` fills a document with lines, moves a caret with the arrows, extends
a selection with Shift and the arrows, and copies it with `y`. The window shows
that the highlight and the copy come from the same rows, and quitting prints the
last copy after the terminal is restored. The document also carries a link:
clicking its label puts the destination in the status row, and a click anywhere
else says there is none.

## Extend it

`docs/extending.md` walks through the public extension points: writing a
`Component` and choosing what it does with a key, composing a layout, replacing
the Markdown typesetter or a fence renderer, painting a long document and its
selection, running or joining an event loop, and checking a view without a
terminal.

## Draw without a terminal

```sh
cargo run --locked --example headless
```

`headless` paints a document window into a `TestBackend`, prints the buffer it
got back, appends a block and paints again. The same calls run in a unit test, in
CI or on a machine with no terminal, which is how a view can be checked without a
TTY in the loop.

## Measure a document

```sh
cargo test --release --locked -p teahouse --test perf_bench -- --ignored --nocapture --test-threads=1
```

The ignored benchmark lays out 2000 Markdown blocks at width 120 and prints the
best and mean of seven rounds per case, each round repeating the setup its unit
of work needs so a cached call from an earlier round cannot look cheap. On one
machine it reported 22000 rows and:

| workload | best |
| --- | --- |
| build and lay out 2000 blocks | 53 ms |
| build a document, paint its first window | 0.49 ms |
| width change relayout | 51 ms |
| append one block, repaint every row | 0.01 ms |
| replace one block, repaint every row | 0.03 ms |
| scroll one window down | 0.11 ms |
| copy a 40-row selection | 0.05 ms |

The first window of a document costs a thousandth of a full layout because
`rows_from` stops at the window, and a later append or replace costs a thousandth
because every other block keeps its rows.

## Bind a view to a value

A `Signal` can update one part of a panel while another holds an unsent draft.
For example, a worker can clone `status` and call `set` when its work finishes.

```rust
use teahouse::{Panel, Signal, Widget};

let status = Signal::new("Loading…");
let panel = Panel::new(Widget::column(vec![
    Widget::surface("document"),
    status.bind(|message| Widget::text(*message)),
    Widget::input("draft", ""),
]));
status.set("Ready");
```

Wait on `panel.changed()` alongside terminal events when no frame is pending.
It stays ready until a draw. `Panel::draw` and `Panel::draw_with` refresh changed
bindings before layout. Writes between frames coalesce, so use a queue for
messages that must all be delivered. `bind` subscribes to its source only.
Reading another signal inside its callback takes a snapshot. Keep builders free of
side effects and put editable controls outside a binding unless its value
includes their latest edits. The panel keeps its last painted mouse targets
until the next draw.

Use `Widget::reactive` to follow all signals and memos read during a build.
`Memo::new` and `Signal::map` cache a derived value until a dependency changes.
Only reads on the chosen branch are tracked. A new build replaces the old
subscriptions. A changed subtree invalidates its enclosing layout, while
unaffected containers can reuse their measurements. The panel still paints
each visible widget into the current Ratatui frame.

```rust
use teahouse::{Signal, Widget};

let lines = Signal::new(0usize);
let label = lines.map(|n| format!("{n} lines"));
let loading = Signal::new(true);
let busy = loading.clone();
let status = Widget::reactive(move || {
    if *busy.get() { Widget::text("Loading…") }
    else { Widget::text(label.get().to_string()) }
});
```

## Compose interactive views

- `Widget::component(id, control)` mounts a `Component`. A matching id and
  Rust type preserve the current instance on a tree replacement. Implement
  `update` to accept changes from the new specification. `mounted` receives a
  `ComponentWake` that workers can use to request a frame. `unmounted` runs
  when the control leaves the panel, changes type or the panel is dropped.
  `Panel::component` and `component_mut` provide typed access to the instance.
  A viewport that scrolls a taller control passes the rows it hides as
  `ComponentContext::content_offset`, and `content_row` maps a screen row to
  the control's own row. A viewport measures its content again only when the
  tree or the width it lays out at changes; call `ComponentWake::remeasure`
  when the rows a control needs change.
- `Editor::new(text)` takes the initial draft. It wraps by grapheme, accepts
  multiline pastes as one edit and reports changes through `PanelEvent`.
  Ctrl+Enter submits when the terminal distinguishes it from Enter. Hosts can
  also read `Editor::text()` directly. The selection is a UTF-8 byte range.
  A view that paints its own rows keeps the draft in an `Editor` and drives it
  with `insert`, `delete_backward`, `delete_forward`, `move_word_left`,
  `move_word_right`, `delete_word_backward`, `delete_word_forward`, `undo`,
  `redo`, `select_all` and `set_caret`, then draws from `text`, `caret` and
  `selection`.
- `Completion::new(items)` lists candidates for an input. Enter and Tab submit
  the selected one as `PanelEvent::Submitted`, the arrows and page keys move the
  selection and the list keeps it in view, and a click selects a row. While it
  has candidates it takes Tab before the panel's focus cycle. `filter(query)`
  keeps the labels that contain the query without case and leaves the selection
  on the same candidate while it still matches, so a host can drive it straight
  from an input; a host that ranks matches itself reorders `set_items` instead.
- `VirtualList::new(len, source)` requests `VirtualItem`s by index and width.
  Supply a line per display row. The list retains the top index and line as
  its scroll anchor. Call `set_len` for tail changes, `invalidate_item` after
  editing an item, and `invalidate` after reordering the source. A list whose
  ids must survive reordering or a longer history takes an index resolver with
  `with_index`; `select_id` then selects and reveals an item without measuring
  the rows before it, and `scroll_to_id` moves the anchor alone.
- `OverlayStack::new(base)` keeps each panel's focus separate. `Modal` blocks
  input to lower layers. `Popover` accepts keyboard input and allows clicks
  outside its bounds to pass through. `Tooltip` and `Toast` are passive.
  Route events through the stack, wait on `stack.changed()` when idle, and
  draw the stack after input or layer changes. Esc removes the top interactive
  layer. Remove notifications by their `OverlayId` on the host's schedule.
- `TerminalCapabilities::detect()` reads environment hints. After entering a
  session, use `session.capabilities()` for the keyboard negotiation result
  and cell size where available. Optional graphics and hyperlink protocols
  are estimates, particularly behind multiplexers.
- `panel.set_theme(Theme::terminal(session.capabilities().colors))` chooses a
  palette respecting `NO_COLOR`. Use `Widget::role` for semantic styles and
  `Theme::with` to customize roles. Children inherit styles. Explicit styles
  override the theme and are left unchanged by `Theme::adapted`.

## Run a UI

- Enter a `TerminalSession` with `TerminalOptions`. `ScreenMode::Fullscreen` uses
  the alternate screen and mouse reporting. `ScreenMode::Regular` uses the main
  screen, where the terminal owns native selection and scrollback.
- Build a `TerminalRuntime` and `TerminalEvents` for the session. Apply batches
  from `TerminalEvents::drain` and wait on `TerminalEvents::notified` alongside
  application events and the next `FrameClock` deadline. A dirty frame is eligible
  at most once every 16 ms.
- On Unix, Teahouse requests CSI-u encoding when falling back to xterm's
  `modifyOtherKeys`. On terminals that support `formatOtherKeys`, this keeps
  modified keys such as Shift+Enter distinct from Enter. Other terminals and
  multiplexers may still send identical bytes for those keys.
- A paste always arrives as one `Event::Paste`. Crossterm reports one only for a
  bracketed paste on Unix; Windows Terminal types a paste into the console as one
  key per character. `TerminalEvents` folds a run of text keys that arrive faster
  than a person types back into the paste, so its line breaks never reach the
  application as Enter presses. A key typed by hand is delivered unchanged.
- Render with `TerminalRuntime::draw`. Its callback gets a normal Ratatui frame,
  regardless of which screen owns the output. The runtime serializes writes with
  session restoration and sends fullscreen frame effects after the cells, inside
  the same synchronized update. Provide `()` for the effects state when the app
  has no terminal-specific cleanup. Dropping a session restores terminal modes.
  Continuous applications can use `TerminationSignal` to restore on common OS
  termination signals.
- With a `Panel`, compose styled `Widget::text`, rows, columns, single-line
  inputs, lists, vertical scroll regions, and centered popups. Text follows the
  supplied Ratatui lines, with clipping at the widget boundary; `Widget::wrap`
  breaks it at spaces instead, and between graphemes when a word is longer than
  the row. Containers
  distribute remaining cells across their flexible children. Use
  `Widget::length` for fixed dimensions on the container axis. `Widget::grow`
  sets a relative share of the remaining space. For example, two siblings with
  weights 2 and 1 divide nine free columns into six and three. A vertical scroll
  region measures its content at natural height. A widget whose height depends
  on the width it is given reports it with `Widget::rows_for`, or a mounted
  control implements `Component::measure`.
- Use `min_width` and `max_width` in a row or `min_height` and `max_height`
  in a column. A container reserves fixed sizes and minima, reduces its `gap`
  if necessary, then shares the remaining space by weight. A capped pane returns
  its excess to the other flexible panes. If the minima alone exceed the space,
  children are clipped in order. `padding` takes a Ratatui `Padding` and insets
  a container's children. For example, `Widget::row(vec![sidebar.max_width(18),
  document.min_width(12)]).gap(1)` keeps the sidebar at most 18 columns wide.
  `align` keeps each child of a row at its own height and places it at the top,
  middle or bottom; the default stretches every child to the row's height.
  `justify` spreads the space fixed children leave over: `Center`, `End`,
  `SpaceBetween` and `SpaceAround` offset or separate them, and `Start` keeps
  them together at the beginning. When the fixed children do not fit, `shrink`
  gives a child a share of the shortfall and keeps it at its minimum; children
  without a weight are still clipped in order.
- Route an active panel's terminal events to `Panel::dispatch`. Tab and Shift+Tab
  cycle through visible controls. Mark a subtree with `Widget::focus_group` and
  select it with `Panel::set_focus_group` to cycle inside a dialog that stays
  mounted; the rest is still reachable through `Panel::focus`. The focused control handles editing and
  navigation. The panel emits change, selection, submit, and cancel events.
  `Panel::draw` records the clipped geometry that subsequent mouse events and
  scroll bounds use. Schedule a redraw for terminal events even when there is no
  semantic event, since moving focus, the cursor, or the viewport changes the
  frame. When sharing input with an application handler, use `Panel::route`
  in place of `dispatch`. Forward only `Dispatch::Ignored` events. `Handled`
  covers local actions like moving a cursor. `Event` carries the same semantic
  `PanelEvent` as `dispatch`. Single-line inputs and ordinary lists leave
  modified shortcuts such as Ctrl+Tab and Shift+Enter to the application
  when the terminal distinguishes them. Custom controls can bind these keys.
- Lists keep the selection in view across resizes. A scroll region also follows
  a focused editor or list as the surrounding layout changes. Scrolling with
  the wheel lets you browse independently until you navigate or select again.
  A fully clipped control keeps its draft and cursor but receives no keyboard
  or paste input. Focus resumes when the control reappears unless you moved it.
- For streamed plain text, use a `Transcript`. `push_entry` appends a complete
  message and `push_chunk` extends its last line, so a token stream grows without
  rebuilding earlier text. It paints plain, un-styled text: `push_line` keeps the
  characters of a Ratatui line but drops its span styles. The transcript draws
  itself into a `Rect` with `paint`, which wraps at word boundaries for that
  rectangle's width and returns the end of the last text row. Use
  `Widget::surface("document")` to reserve space inside a panel. Pass a closure
  to `panel.draw_with(frame, area, |name, rect, frame| { ... })` that paints
  the transcript into `rect` with `frame.buffer_mut()`. The rectangle is clipped
  to the visible region. The application owns the contents and their scrolling.
  A surface adds no focus stop. See `examples/single_chat.rs` for the complete loop.
  New text follows the newest line until the reader
  scrolls back; `scroll_rows`, `scroll_to_top`, and `follow_bottom` change or
  restore that, and `scroll_rows(0, rows)` only resolves the visible page without
  changing the mode. A transcript is plain text and owns no session state: the
  application decides which session a chunk belongs to. An append re-wraps only the
  last line it touched; a width change re-wraps every line once.
- Assign stable, unique, non-empty IDs to interactive widgets. `Panel::replace`
  keeps focus, input cursors, scroll state, and component mounts where IDs and
  kinds stay present. The new specification supplies the current input values
  and list selections. Retain those values in application state when applying
  semantic events.
- For asynchronous work, capture `Panel::address(id)` or `Panel::root_address()`
  when it starts, and send that address back with the result. `Panel::deliver`
  accepts only results for a matching mount. Dropping a panel or unmounting a
  component invalidates its addresses. The app owns the task and may cancel it
  when the component closes.

## Release

Push a tag matching `v<version>` in `Cargo.toml` to run CI and publish a GitHub
Release with source archives and generated notes. To create a draft or
pre-release, run **Release** from the Actions tab on the release commit.
An existing tag must point to that commit. Teahouse is distributed through Git,
and the manifest disables publishing to crates.io.

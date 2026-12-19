//! A lazy, selectable list of variable-height items for [`crate::Panel`].
//!
//! ```
//! use teahouse::{Panel, VirtualItem, VirtualList, Widget};
//!
//! let list = VirtualList::new(1_000_000, |index, width| {
//!     let label = if width >= 24 {
//!         format!("Entry {index}\nDetails for {index}")
//!     } else {
//!         index.to_string()
//!     };
//!     VirtualItem::new(format!("entry-{index}"), label)
//! });
//! let mut panel = Panel::new(Widget::component("entries", list));
//! let entries = panel.component_mut::<VirtualList>("entries").unwrap();
//! entries.select(950_000);
//! entries.set_len(1_000_001);
//! ```

use std::collections::HashMap;

use crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::{Frame, layout::Rect, text::Text};

use crate::{Component, ComponentContext, Dispatch, PanelEvent};

/// A stable value for selection and submission, and its width-specific display lines.
pub struct VirtualItem {
    pub id: String,
    pub text: Text<'static>,
}

impl VirtualItem {
    pub fn new(id: impl Into<String>, text: impl Into<Text<'static>>) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
        }
    }

    fn height(&self) -> usize {
        self.text.lines.len().max(1)
    }
}

/// A row in the viewport returned by [`VirtualList::visible_rows`].
#[derive(Clone, Copy)]
pub struct VisibleRow<'a> {
    /// Zero-based index of the item in the source.
    pub index: usize,
    /// Zero-based line within the item. An empty item has one blank row.
    pub line: usize,
    pub item: &'a VirtualItem,
    pub selected: bool,
}

// An item-relative position lets a seek start at its destination. No prefix of
// the document has to be measured, even if a single item exceeds u16::MAX rows.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Position {
    index: usize,
    line: usize,
}

impl Position {
    fn start(index: usize) -> Self {
        Self { index, line: 0 }
    }
}

type IndexResolver = Box<dyn Fn(&str) -> Option<usize> + Send + Sync>;

#[derive(Default)]
struct Location {
    position: Position,
    id: Option<String>,
}

impl Location {
    // Returns whether a surviving id moved, which can invalidate cached indices.
    fn rebase(&mut self, len: usize, resolve: Option<&IndexResolver>) -> bool {
        if len == 0 {
            *self = Self::default();
            return false;
        }
        if let (Some(resolve), Some(id)) = (resolve, &self.id) {
            if let Some(index) = resolve(id).filter(|&index| index < len) {
                let moved = self.position.index != index;
                self.position.index = index;
                return moved;
            }
            // Use the successor at the old slot, or the new last item. A
            // line offset into the removed item has no meaning in its replacement.
            self.position = Position::start(self.position.index.min(len - 1));
        } else if self.position.index >= len {
            self.position = Position::start(len - 1);
        }
        self.id = None;
        false
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Reveal,
    Selection,
    Anchor,
    Bottom,
}

/// A list backed by an indexed application data source.
///
/// Each text line occupies one row. Empty items occupy one blank row. The
/// callback can wrap or abbreviate text for the supplied width. Longer lines
/// are clipped. The list retains visible items between frames and can request
/// them again after scrolling or resizing.
///
/// The default component moves by item with the arrows and by screen rows with
/// Page Up/Down. Home/End jump to either end, Enter submits the selected id,
/// and a click selects the item on that row. The wheel scrolls independently of
/// selection and bubbles when the viewport cannot move. Hosts can use the
/// navigation methods and [`Self::visible_rows`] for their own input handling
/// and drawing.
///
/// Selection and the viewport use item-relative indices and lines, so seeks
/// never measure a prefix. With [`Self::with_index`], data updates also resolve
/// the selected and top item by stable id. A surviving anchor keeps its line
/// offset, clamped to the item's height during layout. The viewport still
/// backs up to fill the final screen when needed. If an id is gone, the new
/// item at its previous index takes its place, or the last item if the old
/// index is out of bounds. A fallback starts at the item's first line. An
/// empty list has no selection or anchor.
///
/// Use [`Self::set_len`] for tail changes, [`Self::invalidate_item`] after
/// editing an item, and [`Self::invalidate`] after reordering the source.
/// [`Self::replace_source`] also adopts a new source and resolver. Replacing
/// the component under the same panel id uses the same update path.
pub struct VirtualList {
    len: usize,
    source: Box<dyn FnMut(usize, u16) -> VirtualItem + Send + Sync>,
    index: Option<IndexResolver>,
    width: u16,
    items: HashMap<usize, VirtualItem>,
    top: Location,
    selected: Location,
    view: View,
    hits: Vec<Position>,
}

impl VirtualList {
    /// Creates a list without reading any items. The first item starts selected.
    pub fn new(
        len: usize,
        source: impl FnMut(usize, u16) -> VirtualItem + Send + Sync + 'static,
    ) -> Self {
        Self {
            len,
            source: Box::new(source),
            index: None,
            width: 1,
            items: HashMap::new(),
            top: Location::default(),
            selected: Location::default(),
            view: View::Reveal,
            hits: Vec::new(),
        }
    }

    /// Uses decimal indices for ids when the source supplies only text.
    pub fn from_text(
        len: usize,
        mut source: impl FnMut(usize, u16) -> Text<'static> + Send + Sync + 'static,
    ) -> Self {
        Self::new(len, move |index, width| {
            VirtualItem::new(index.to_string(), source(index, width))
        })
    }

    /// Installs an id resolver for seeks and to retain item identity on updates.
    ///
    /// The closure receives a unique, width-independent id and returns its
    /// current index, or `None` if the item is absent. Out-of-bounds indices
    /// are treated as absent. Installing a resolver captures the ids of the
    /// current selection and viewport anchor, using width one before layout.
    pub fn with_index(
        mut self,
        index: impl Fn(&str) -> Option<usize> + Send + Sync + 'static,
    ) -> Self {
        self.index = Some(Box::new(index));
        self.capture_ids();
        self
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Updates the length, keeping cached items in the unchanged prefix.
    /// Use [`Self::invalidate`] as well if retained items changed contents.
    pub fn set_len(&mut self, len: usize) {
        if len == self.len {
            return;
        }
        if let Some(resolve) = &self.index {
            // A filtered source can also change length. Reuse an item only
            // while its id still maps to the cache slot.
            self.items
                .retain(|&index, item| index < len && resolve(&item.id) == Some(index));
            if self
                .hits
                .iter()
                .any(|pos| pos.index < len && !self.items.contains_key(&pos.index))
            {
                self.hits.clear();
            }
        } else if len < self.len {
            self.items.retain(|&index, _| index < len);
        }
        self.hits.retain(|pos| pos.index < len);
        self.len = len;
        self.rebase();
    }

    /// Drops cached text and heights and reconciles positions with the source.
    pub fn invalidate(&mut self) {
        self.clear_cache();
        self.rebase();
    }

    /// Requests fresh text for this index when it is next needed.
    pub fn invalidate_item(&mut self, index: usize) {
        if self.items.remove(&index).is_some() || self.hits.iter().any(|pos| pos.index == index) {
            self.hits.clear();
        }
        self.rebase();
    }

    /// Adopts `next`'s length, source, and resolver, keeping this list's view state.
    pub fn replace_source(&mut self, next: Self) {
        self.len = next.len;
        self.source = next.source;
        self.index = next.index;
        self.invalidate();
    }

    /// Returns the selected index, or `None` if the list is empty.
    pub fn selected(&self) -> Option<usize> {
        (!self.is_empty()).then_some(self.selected.position.index)
    }

    /// Returns the identifier that activating the selected item would submit.
    pub fn selected_id(&mut self) -> Option<&str> {
        if self.selected.id.is_some() {
            return self.selected.id.as_deref();
        }
        let index = self.selected()?;
        Some(&self.item(index).id)
    }

    /// Selects and reveals an item on the next layout, clamping to the list bounds.
    pub fn select(&mut self, index: usize) {
        self.select_position(Position::start(index.min(self.len.saturating_sub(1))));
    }

    /// Selects and reveals the last line of the last item on the next layout.
    pub fn select_last(&mut self) {
        if let Some(index) = self.len.checked_sub(1) {
            self.select_position(Position {
                index,
                line: usize::MAX,
            });
        }
    }

    /// Moves selection by items and reveals the destination on the next layout.
    pub fn move_selection(&mut self, delta: isize) {
        if let Some(index) = self.selected() {
            self.select(index.saturating_add_signed(delta));
        }
    }

    /// Moves selection by display rows at `width` and reveals the destination.
    pub fn move_selection_rows(&mut self, delta: isize, width: u16) {
        if width == 0 || self.is_empty() {
            return;
        }
        self.set_width(width);
        self.trim_navigation_cache();
        let position = self.clamp_line(self.selected.position);
        let position = self.offset(position, delta);
        self.select_position(position);
    }

    /// Selects and reveals the item with this id on the next layout.
    ///
    /// Returns `false` and leaves the selection and anchor untouched when no
    /// resolver is installed, the id is unknown, or the resolved index is past
    /// the current length.
    pub fn select_id(&mut self, id: &str) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        self.selected = Location {
            position: Position::start(index),
            id: Some(id.to_owned()),
        };
        self.view = View::Reveal;
        true
    }

    /// Selects the item at the zero-based row of the last [`Self::visible_rows`]
    /// layout, preserving the viewport. Returns `false` if the row is unknown.
    pub fn select_row(&mut self, row: usize) -> bool {
        let Some(&position) = self.hits.get(row) else {
            return false;
        };
        self.select_position(position);
        self.view = View::Anchor;
        true
    }

    /// Places an item and a zero-based line within it at the top on the next
    /// layout. The view shifts back if necessary to fill the last screen.
    pub fn scroll_to(&mut self, index: usize, line: usize) {
        self.set_top(Position {
            index: index.min(self.len.saturating_sub(1)),
            line,
        });
        self.view = View::Anchor;
    }

    /// Moves the scroll anchor to the first line of the item with this id on
    /// the next layout, leaving the selection where it is.
    ///
    /// Returns `false` and leaves the selection and anchor untouched when no
    /// resolver is installed, the id is unknown, or the resolved index is past
    /// the current length.
    pub fn scroll_to_id(&mut self, id: &str) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        self.top = Location {
            position: Position::start(index),
            id: Some(id.to_owned()),
        };
        self.view = View::Anchor;
        true
    }

    /// Scrolls independently of selection by display rows. The size is the
    /// viewport's actual width and height in cells.
    pub fn scroll_rows(&mut self, delta: isize, width: u16, height: u16) {
        if delta == 0 || width == 0 || height == 0 || self.is_empty() {
            return;
        }
        self.set_width(width);
        self.trim_navigation_cache();
        let anchor = self.scroll_anchor();
        let position = if self.is_following_bottom() {
            self.window_at(anchor, usize::from(height)).0
        } else {
            self.clamp_line(anchor)
        };
        let position = self.offset(position, delta);
        self.set_top(position);
        self.view = View::Anchor;
    }

    /// Pins the viewport to the last row, including when data is appended.
    /// Selection is unchanged. Navigation, explicit scrolling, or a wheel
    /// gesture that moves the viewport unpins it.
    pub fn follow_bottom(&mut self) {
        self.view = View::Bottom;
    }

    /// Whether the viewport is pinned to the last row.
    pub fn is_following_bottom(&self) -> bool {
        self.view == View::Bottom
    }

    /// Returns the top item and line. Pending moves are resolved during layout.
    pub fn anchor(&self) -> Option<(usize, usize)> {
        let pos = self.top.position;
        (!self.is_empty()).then_some((pos.index, pos.line))
    }

    /// Lays out the viewport and borrows just its rows in screen order. The
    /// resulting positions are also the hit map for [`Self::select_row`].
    pub fn visible_rows(
        &mut self,
        width: u16,
        height: u16,
    ) -> impl ExactSizeIterator<Item = VisibleRow<'_>> {
        self.hits.clear();
        if width != 0 && height != 0 && !self.is_empty() {
            self.set_width(width);
            let last = self.layout(usize::from(height));
            let top = self.top.position;
            for index in top.index..=last.index {
                let start = if index == top.index { top.line } else { 0 };
                let item = self.items.get_mut(&index).expect("measured visible item");
                let end = if index == last.index {
                    last.line + 1
                } else {
                    item.height()
                };
                if let Some(alignment) = item.text.alignment
                    && let Some(lines) = item.text.lines.get_mut(start..end)
                {
                    for line in lines {
                        line.alignment.get_or_insert(alignment);
                    }
                }
                self.hits
                    .extend((start..end).map(|line| Position { index, line }));
            }
        }
        self.hits.iter().map(|pos| VisibleRow {
            index: pos.index,
            line: pos.line,
            item: &self.items[&pos.index],
            selected: pos.index == self.selected.position.index,
        })
    }

    fn index_of(&self, id: &str) -> Option<usize> {
        let index = self.index.as_ref().and_then(|resolve| resolve(id))?;
        (index < self.len).then_some(index)
    }

    fn rebase(&mut self) {
        let top_moved = self.top.rebase(self.len, self.index.as_ref());
        let selection_moved = self.selected.rebase(self.len, self.index.as_ref());
        if top_moved || selection_moved {
            self.clear_cache();
        }
        self.capture_ids();
        if self.index.is_some() && self.view == View::Selection {
            // Once a reveal has been laid out, keep the reading position through
            // updates even if the selected item has moved offscreen.
            self.view = View::Anchor;
        }
    }

    fn capture_ids(&mut self) {
        if self.top.id.is_none() {
            self.top.id = self.id_at(self.top.position.index);
        }
        if self.selected.id.is_none() {
            self.selected.id = if self.selected.position.index == self.top.position.index {
                self.top.id.clone()
            } else {
                self.id_at(self.selected.position.index)
            };
        }
    }

    fn id_at(&mut self, index: usize) -> Option<String> {
        if self.index.is_none() || index >= self.len {
            return None;
        }
        // An index seek needs the current id before any in-place source edit.
        // Avoid extending the layout cache when the host only needs the id.
        Some(match self.items.get(&index) {
            Some(item) => item.id.clone(),
            None => (self.source)(index, self.width).id,
        })
    }

    fn select_position(&mut self, position: Position) {
        self.selected = Location {
            position,
            id: self.id_at(position.index),
        };
        self.view = View::Reveal;
    }

    fn set_top(&mut self, position: Position) {
        if self.top.position.index != position.index {
            self.top.id = self.id_at(position.index);
        }
        self.top.position = position;
    }

    fn clear_cache(&mut self) {
        self.items.clear();
        self.hits.clear();
    }

    fn set_width(&mut self, width: u16) {
        if self.width != width {
            self.clear_cache();
            self.width = width;
        }
    }

    fn trim_navigation_cache(&mut self) {
        // Input can arrive faster than layouts. Limit earlier measurements
        // that haven't yet been trimmed to the visible window.
        if self.items.len() > 2 * self.hits.len().max(1) {
            self.items.clear();
        }
    }

    fn item(&mut self, index: usize) -> &VirtualItem {
        self.items
            .entry(index)
            .or_insert_with(|| (self.source)(index, self.width))
    }

    fn clamp_line(&mut self, pos: Position) -> Position {
        Position {
            line: pos.line.min(self.item(pos.index).height() - 1),
            ..pos
        }
    }

    fn forward(&mut self, mut pos: Position, mut rows: usize) -> Position {
        loop {
            let height = self.item(pos.index).height();
            let remaining = height - pos.line;
            if rows < remaining || pos.index == self.len - 1 {
                pos.line += rows.min(remaining - 1);
                return pos;
            }
            rows -= remaining;
            pos = Position::start(pos.index + 1);
        }
    }

    fn backward(&mut self, mut pos: Position, mut rows: usize, limit: Position) -> Position {
        while rows > pos.line && pos.index > limit.index {
            rows -= pos.line + 1;
            pos.index -= 1;
            pos.line = self.item(pos.index).height() - 1;
        }
        pos.line = pos.line.saturating_sub(rows);
        pos.max(limit)
    }

    fn offset(&mut self, pos: Position, delta: isize) -> Position {
        if delta < 0 {
            self.backward(pos, delta.unsigned_abs(), Position::default())
        } else {
            self.forward(pos, delta.unsigned_abs())
        }
    }

    fn scroll_anchor(&self) -> Position {
        if self.is_following_bottom() {
            Position {
                index: self.len - 1,
                line: usize::MAX,
            }
        } else {
            self.top.position
        }
    }

    fn window_at(&mut self, top: Position, height: usize) -> (Position, Position) {
        let top = self.clamp_line(top);
        let last = self.forward(top, height - 1);
        let top = if last.index == self.len - 1 {
            self.backward(last, height - 1, Position::default())
        } else {
            top
        };
        (top, last)
    }

    fn wheel(&mut self, down: bool, height: usize) -> Dispatch {
        let (top, last) = self.window_at(self.scroll_anchor(), height);
        let rows = 3;
        let next = if down {
            // Move the trailing row first so the last screen stays filled.
            let last = self.forward(last, rows);
            self.backward(last, height - 1, Position::default())
        } else {
            self.backward(top, rows, Position::default())
        };
        if next == top {
            return Dispatch::Ignored;
        }
        self.set_top(next);
        self.view = View::Anchor;
        Dispatch::Handled
    }

    fn layout(&mut self, height: usize) -> Position {
        let top = match self.view {
            View::Selection | View::Reveal => {
                self.view = View::Selection;
                let selected = self.clamp_line(self.selected.position);
                self.selected.position = selected;
                // Reveal the whole selection when it fits. Paging can also place
                // the cursor partway through an item taller than the viewport.
                let bottom = self.clamp_line(Position {
                    line: selected.line.saturating_add(height - 1),
                    ..selected
                });
                self.backward(bottom, height - 1, self.top.position.min(selected))
            }
            View::Anchor | View::Bottom => self.scroll_anchor(),
        };
        let (top, last) = self.window_at(top, height);
        self.set_top(top);
        self.items
            .retain(|&index, _| (top.index..=last.index).contains(&index));
        last
    }

    fn selection_event(&mut self, id: &str) -> Dispatch {
        Dispatch::Event(PanelEvent::Selected {
            id: id.into(),
            index: self.selected.position.index,
            item: self.selected_id().expect("selection exists").to_owned(),
        })
    }

    fn key(&mut self, code: KeyCode, cx: &ComponentContext<'_>) -> Dispatch {
        let previous = self.selected();
        let page = cx.area.height.max(1) as isize;
        let width = cx.area.width.max(1);
        match code {
            KeyCode::Enter => {
                return Dispatch::Event(PanelEvent::Submitted {
                    id: cx.id.into(),
                    value: self.selected_id().expect("selection exists").to_owned(),
                });
            }
            KeyCode::Up => self.move_selection(-1),
            KeyCode::Down => self.move_selection(1),
            KeyCode::Home => self.select(0),
            KeyCode::End => self.select_last(),
            KeyCode::PageUp => self.move_selection_rows(-page, width),
            KeyCode::PageDown => self.move_selection_rows(page, width),
            _ => return Dispatch::Ignored,
        }
        if self.selected() == previous {
            Dispatch::Handled
        } else {
            self.selection_event(cx.id)
        }
    }
}

impl Component for VirtualList {
    fn update(&mut self, next: Box<dyn Component>) {
        if let Ok(next) = (next as Box<dyn std::any::Any>).downcast::<Self>() {
            self.replace_source(*next);
        }
    }

    fn render(&mut self, frame: &mut Frame<'_>, cx: &ComponentContext<'_>) {
        let area = cx.area;
        for (offset, row) in self.visible_rows(area.width, area.height).enumerate() {
            let area = Rect::new(area.x, area.y + offset as u16, area.width, 1);
            let mut style = cx.style.patch(row.item.text.style);
            if row.selected {
                style = style.patch(cx.highlight);
            }
            frame.buffer_mut().set_style(area, style);
            if let Some(content) = row.item.text.lines.get(row.line) {
                frame.render_widget(content, area);
            }
        }
    }

    fn event(&mut self, event: &Event, cx: &ComponentContext<'_>) -> Dispatch {
        if self.is_empty() {
            return Dispatch::Ignored;
        }
        self.set_width(cx.area.width.max(1));
        self.trim_navigation_cache();
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release && key.modifiers.is_empty() => {
                self.key(key.code, cx)
            }
            Event::Mouse(mouse) if cx.area.contains((mouse.column, mouse.row).into()) => {
                match mouse.kind {
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => self.wheel(
                        mouse.kind == MouseEventKind::ScrollDown,
                        usize::from(cx.area.height),
                    ),
                    MouseEventKind::Down(MouseButton::Left) => {
                        if self.select_row(usize::from(mouse.row - cx.area.y)) {
                            self.selection_event(cx.id)
                        } else {
                            Dispatch::Handled
                        }
                    }
                    _ => Dispatch::Ignored,
                }
            }
            _ => Dispatch::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, RwLock};

    use crossterm::event::{KeyEvent, KeyModifiers, MouseEvent};
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::{Panel, Widget};

    fn list(panel: &mut Panel) -> &mut VirtualList {
        panel.component_mut::<VirtualList>("rows").unwrap()
    }

    // `paint` samples the first cell of each row, so items carry one-letter
    // labels: index 0 is "a", index 7 is "h".
    fn row(index: usize, _: u16) -> VirtualItem {
        let label = char::from(b'a' + (index % 26) as u8);
        VirtualItem::new(format!("item-{index}"), label.to_string())
    }

    fn by_id(len: usize) -> VirtualList {
        VirtualList::new(len, row).with_index(|id| id.strip_prefix("item-")?.parse().ok())
    }

    fn paint(panel: &mut Panel, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width + 2, height + 1)).unwrap();
        terminal
            .draw(|frame| panel.draw(frame, Rect::new(2, 1, width, height)))
            .unwrap();
        (1..=height)
            .map(|y| terminal.backend().buffer()[(2, y)].symbol())
            .collect()
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn mouse(kind: MouseEventKind, row: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind,
            column: 2,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    // Access to the middle is unavailable. Seeking must work even when fetching
    // a prefix to compute an absolute scroll offset would be impossible.
    #[test]
    fn seeks_only_need_items_at_the_destination() {
        let rows = VirtualList::from_text(usize::MAX, |index, _| match index {
            0 => Text::from("a\nb\nc"),
            i if i == usize::MAX - 2 => Text::from("x\ny"),
            i if i == usize::MAX - 1 => Text::from("z"),
            _ => panic!("unavailable item {index}"),
        })
        .with_index(|id| id.parse().ok());
        let mut panel = Panel::new(Widget::component("rows", rows));
        assert_eq!(paint(&mut panel, 8, 2), "ab");
        assert!(
            matches!(panel.route(&key(KeyCode::End)), Dispatch::Event(PanelEvent::Selected { index, .. }) if index == usize::MAX - 1)
        );
        assert_eq!(paint(&mut panel, 8, 2), "yz");
        list(&mut panel).select(0);
        assert_eq!(paint(&mut panel, 8, 2), "ab");
        let last_id = (usize::MAX - 1).to_string();
        assert!(list(&mut panel).select_id(&last_id));
        assert_eq!(paint(&mut panel, 8, 2), "yz");

        // The selected item and anchor move from the tail to the middle. Both
        // sources leave the intervening items unavailable.
        assert!(list(&mut panel).scroll_to_id(&last_id));
        let destination = 1_000_000;
        let replacement = VirtualList::new(usize::MAX, move |index, _| match index {
            0 => VirtualItem::new("0", "a"),
            i if i == destination => VirtualItem::new((usize::MAX - 1).to_string(), "z"),
            _ => panic!("unavailable replacement item {index}"),
        })
        .with_index(move |id| match id.parse().ok()? {
            0 => Some(0),
            i if i == usize::MAX - 1 => Some(destination),
            _ => None,
        });
        panel.replace(Widget::component("rows", replacement));
        assert_eq!(list(&mut panel).selected(), Some(destination));
        assert_eq!(paint(&mut panel, 8, 1), "z");
    }

    #[test]
    fn seeking_by_id_selects_and_reveals() {
        let mut panel = Panel::new(Widget::component("rows", by_id(100)));
        assert_eq!(paint(&mut panel, 4, 1), "a");
        assert!(list(&mut panel).select_id("item-7"));
        assert_eq!(list(&mut panel).selected(), Some(7));
        assert_eq!(paint(&mut panel, 4, 1), "h");
        assert_eq!(list(&mut panel).anchor(), Some((7, 0)));
    }

    #[test]
    fn scrolling_by_id_moves_only_the_anchor() {
        let mut panel = Panel::new(Widget::component("rows", by_id(100)));
        assert_eq!(paint(&mut panel, 4, 2), "ab");
        assert!(list(&mut panel).scroll_to_id("item-4"));
        assert_eq!(list(&mut panel).anchor(), Some((4, 0)));
        assert_eq!(list(&mut panel).selected(), Some(0));
        assert_eq!(paint(&mut panel, 4, 2), "ef");
        assert_eq!(list(&mut panel).selected(), Some(0));
    }

    #[test]
    fn unresolvable_ids_leave_the_state_alone() {
        let mut resolved = Panel::new(Widget::component("rows", by_id(3)));
        list(&mut resolved).scroll_to(1, 0);
        for id in ["item-9", "missing"] {
            assert!(!list(&mut resolved).select_id(id));
            assert!(!list(&mut resolved).scroll_to_id(id));
            assert_eq!(list(&mut resolved).selected(), Some(0));
            assert_eq!(list(&mut resolved).anchor(), Some((1, 0)));
        }
        assert_eq!(paint(&mut resolved, 4, 2), "bc");

        let mut plain = Panel::new(Widget::component("rows", VirtualList::new(3, row)));
        assert!(!list(&mut plain).select_id("item-1"));
        assert!(!list(&mut plain).scroll_to_id("item-1"));
        assert_eq!(list(&mut plain).selected(), Some(0));
        assert_eq!(list(&mut plain).anchor(), Some((0, 0)));
    }

    #[test]
    fn seeking_by_id_follows_the_current_length() {
        let mut panel = Panel::new(Widget::component("rows", by_id(2)));
        assert!(!list(&mut panel).select_id("item-3"));
        list(&mut panel).set_len(4);
        assert!(list(&mut panel).select_id("item-3"));
        assert_eq!(paint(&mut panel, 4, 2), "cd");
        list(&mut panel).set_len(2);
        assert!(!list(&mut panel).select_id("item-3"));
        assert_eq!(list(&mut panel).selected(), Some(1));
        assert_eq!(list(&mut panel).anchor(), Some((1, 0)));
    }

    // A wheel gesture can move the viewport before repainting. A click still
    // targets the item whose continuation line is painted under the pointer.
    #[test]
    fn page_and_mouse_share_the_painted_rows() {
        let rows = VirtualList::new(4, |index, _| {
            VirtualItem::new(
                format!("item-{index}"),
                ["a\nb", "c\nd\ne", "f\ng\nh", "i"][index],
            )
        });
        let mut panel = Panel::new(Widget::component("rows", rows));
        assert_eq!(paint(&mut panel, 6, 4), "abcd");
        assert_eq!(
            panel.route(&key(KeyCode::PageDown)),
            Dispatch::Event(PanelEvent::Selected {
                id: "rows".into(),
                index: 1,
                item: "item-1".into()
            })
        );
        assert_eq!(paint(&mut panel, 6, 4), "bcde");
        assert_eq!(
            panel.route(&mouse(MouseEventKind::ScrollDown, 1)),
            Dispatch::Handled
        );
        assert_eq!(list(&mut panel).selected(), Some(1));
        let click = mouse(MouseEventKind::Down(MouseButton::Left), 3);
        assert!(matches!(
            panel.route(&click),
            Dispatch::Event(PanelEvent::Selected { index: 1, .. })
        ));
        assert_eq!(paint(&mut panel, 6, 4), "efgh");
        assert!(matches!(
            panel.route(&click),
            Dispatch::Event(PanelEvent::Selected { index: 2, .. })
        ));
        assert_eq!(
            panel.route(&key(KeyCode::Enter)),
            Dispatch::Event(PanelEvent::Submitted {
                id: "rows".into(),
                value: "item-2".into()
            })
        );
    }

    #[test]
    fn a_wheel_that_cannot_move_the_rows_scrolls_the_parent() {
        for (len, anchor, wheel, after_inner_scroll, marker) in [
            (2, None, MouseEventKind::ScrollDown, None, 'X'),
            (6, Some(0), MouseEventKind::ScrollUp, None, 'x'),
            (6, Some(1), MouseEventKind::ScrollDown, Some("cdef"), 'X'),
        ] {
            let mut rows = VirtualList::new(len, row);
            if let Some(index) = anchor {
                rows.scroll_to(index, 0);
            } else {
                rows.follow_bottom();
            }
            let mut panel = Panel::new(Widget::scroll(
                "page",
                Widget::column(vec![
                    Widget::text("w\nx\ny\nz"),
                    Widget::component("rows", rows).length(4),
                    Widget::text("W\nX\nY\nZ"),
                ]),
            ));
            paint(&mut panel, 4, 4);
            assert_eq!(panel.route(&key(KeyCode::PageDown)), Dispatch::Handled);
            paint(&mut panel, 4, 4);

            if let Some(expected) = after_inner_scroll {
                // The list can use one row of this three-row wheel step.
                assert_eq!(panel.route(&mouse(wheel, 1)), Dispatch::Handled);
                assert_eq!(paint(&mut panel, 4, 4), expected);
            }
            assert_eq!(panel.route(&mouse(wheel, 1)), Dispatch::Handled);
            let painted = paint(&mut panel, 4, 4);
            assert!(
                painted.contains(marker),
                "{wheel:?} from {anchor:?} with {len} items should expose {marker}, painted {painted:?}"
            );
        }
    }

    #[test]
    fn the_wheel_unpins_the_list_only_when_it_moves_away_from_the_tail() {
        let mut rows = VirtualList::new(3, row);
        rows.follow_bottom();
        let mut panel = Panel::new(Widget::component("rows", rows));
        assert_eq!(paint(&mut panel, 4, 2), "bc");

        let at_tail = panel.route(&mouse(MouseEventKind::ScrollDown, 1));
        list(&mut panel).set_len(5);
        assert_eq!(paint(&mut panel, 4, 2), "de");
        assert_eq!(at_tail, Dispatch::Ignored);

        assert_eq!(
            panel.route(&mouse(MouseEventKind::ScrollUp, 1)),
            Dispatch::Handled
        );
        list(&mut panel).set_len(6);
        assert_eq!(paint(&mut panel, 4, 2), "ab");
    }

    #[test]
    fn replacing_rows_retains_the_selection_and_the_painted_anchor() {
        fn rows(data: &'static [(&str, &str)]) -> VirtualList {
            VirtualList::new(data.len(), move |index, _| {
                let (id, text) = data[index];
                VirtualItem::new(id, text)
            })
            .with_index(move |id| data.iter().position(|(key, _)| *key == id))
        }

        let original = rows(&[
            ("anchor", "a\nb\nc"),
            ("selection", "s"),
            ("other", "t"),
            ("end", "z"),
        ]);
        let mut panel = Panel::new(Widget::component("rows", original));
        list(&mut panel).select(1);
        assert_eq!(paint(&mut panel, 6, 3), "bcs");

        let replacement = rows(&[
            ("selection", "s"),
            ("other", "t"),
            ("anchor", "a\nb\nc"),
            ("end", "z"),
        ]);
        panel.replace(Widget::component("rows", replacement));
        assert_eq!(list(&mut panel).selected(), Some(0));
        assert_eq!(paint(&mut panel, 6, 3), "bcz");
        assert_eq!(list(&mut panel).anchor(), Some((2, 1)));
        assert!(matches!(
            panel.route(&key(KeyCode::Enter)),
            Dispatch::Event(PanelEvent::Submitted { value, .. }) if value == "selection"
        ));
    }

    #[test]
    fn mutating_rows_retains_pending_ids_and_uses_nearby_items_after_deletion() {
        let data = Arc::new(RwLock::new(
            [
                ("a", "a"),
                ("b", "b"),
                ("c", "c"),
                ("d", "d\ne"),
                ("f", "f"),
            ]
            .to_vec(),
        ));
        let source = data.clone();
        let index = data.clone();
        let rows = VirtualList::new(5, move |index, _| {
            let (id, text) = source.read().unwrap()[index];
            VirtualItem::new(id, text)
        })
        .with_index(move |id| index.read().unwrap().iter().position(|(key, _)| *key == id));
        let mut panel = Panel::new(Widget::component("rows", rows));
        assert!(list(&mut panel).select_id("b"));
        list(&mut panel).scroll_to(3, 1);

        // Reorder the mutable source before either position has been drawn.
        data.write().unwrap().rotate_left(2);
        list(&mut panel).invalidate();
        assert_eq!(list(&mut panel).selected(), Some(4));
        assert_eq!(list(&mut panel).anchor(), Some((1, 1)));
        assert_eq!(paint(&mut panel, 6, 2), "ef");

        data.write()
            .unwrap()
            .retain(|(id, _)| !matches!(*id, "b" | "d"));
        list(&mut panel).set_len(3);
        assert_eq!(list(&mut panel).selected(), Some(2));
        assert_eq!(list(&mut panel).anchor(), Some((1, 0)));

        // The fallback becomes the new identity even before it is drawn.
        data.write().unwrap().rotate_right(1);
        list(&mut panel).invalidate();
        assert_eq!(list(&mut panel).selected(), Some(0));
        assert_eq!(list(&mut panel).anchor(), Some((2, 0)));
        assert_eq!(paint(&mut panel, 6, 2), "cf");

        data.write().unwrap().clear();
        list(&mut panel).set_len(0);
        assert_eq!(list(&mut panel).selected(), None);
        assert_eq!(list(&mut panel).anchor(), None);
    }

    #[test]
    fn host_viewport_follows_new_rows_until_scrolled_away() {
        fn visible(list: &mut VirtualList) -> String {
            list.visible_rows(4, 2)
                .map(|row| row.item.text.lines[row.line].to_string())
                .collect()
        }

        let mut rows =
            VirtualList::from_text(2, |index, _| Text::from(["a", "b\nc", "d", "e"][index]));
        rows.follow_bottom();
        assert_eq!(visible(&mut rows), "bc");
        rows.set_len(3);
        assert_eq!(visible(&mut rows), "cd");
        rows.scroll_rows(-1, 4, 2);
        rows.set_len(4);
        assert!(!rows.is_following_bottom());
        assert_eq!(visible(&mut rows), "bc");
        assert_eq!(rows.selected(), Some(0));
    }

    #[test]
    fn changing_data_and_width_preserves_the_browsing_anchor() {
        let body = Arc::new(RwLock::new("a\nb\nc"));
        let data = body.clone();
        let rows = VirtualList::from_text(2, move |index, width| match index {
            0 => Text::from("x"),
            1 if width < 4 => Text::from("n"),
            1 => Text::from(*data.read().unwrap()),
            _ => Text::from("y\nz"),
        });
        let mut panel = Panel::new(Widget::component("rows", rows));
        list(&mut panel).scroll_to(1, 1);
        assert_eq!(paint(&mut panel, 4, 2), "bc");
        list(&mut panel).set_len(3);
        assert_eq!(paint(&mut panel, 4, 2), "bc");
        *body.write().unwrap() = "a\nd";
        list(&mut panel).invalidate_item(1);
        assert_eq!(paint(&mut panel, 4, 2), "dy");
        assert_eq!(paint(&mut panel, 3, 2), "ny");
        let replacement = VirtualList::from_text(4, |index, _| Text::from(index.to_string()));
        panel.replace(Widget::component("rows", replacement));
        assert_eq!(paint(&mut panel, 3, 2), "12");
        list(&mut panel).set_len(0);
        assert_eq!(paint(&mut panel, 3, 2), "  ");
        assert_eq!(list(&mut panel).selected(), None);
    }
}

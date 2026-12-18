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

// Resolving an id to its index keeps seeking independent of list size: the
// list never reads the items in between.
type IndexResolver = Box<dyn Fn(&str) -> Option<usize> + Send + Sync>;

/// A list backed by an indexed application data source.
///
/// Each text line occupies one row. Empty items occupy one blank row. The
/// callback can wrap or abbreviate text for the supplied width. Longer lines
/// are clipped. Keep ids stable across width changes. The list retains visible
/// items between frames and can request them again after scrolling or resizing.
///
/// Arrows move by item, Page Up/Down by screen rows, and Home/End jump directly
/// to either end. Enter submits the selected id. The wheel scrolls independently
/// of selection. A click on any visible line selects its item.
///
/// Selection and the top line are anchored by index. That makes a seek cheap
/// for any destination, even one whose index is larger than the number of
/// rows: no prefix is measured to place it. Install [`Self::with_index`] when
/// the source can map an id back to its index, then [`Self::select_id`] and
/// [`Self::scroll_to_id`] find an item without reading the items in between.
///
/// After changing the source, use [`Self::set_len`] for tail changes and
/// [`Self::invalidate_item`] or [`Self::invalidate`] for edited or reordered
/// items. Replacing the component under the same panel id adopts the new
/// length, source, and id resolver while retaining the mounted list's
/// selection and scroll anchor.
pub struct VirtualList {
    len: usize,
    source: Box<dyn FnMut(usize, u16) -> VirtualItem + Send + Sync>,
    index: Option<IndexResolver>,
    width: u16,
    items: HashMap<usize, VirtualItem>,
    top: Position,
    selected: Position,
    follow_selection: bool,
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
            width: 0,
            items: HashMap::new(),
            top: Position::default(),
            selected: Position::default(),
            follow_selection: true,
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

    /// Installs an id resolver so [`Self::select_id`] and [`Self::scroll_to_id`]
    /// can seek without reading the items in between. The closure receives an
    /// id and returns the current index of that item, or `None` while the id is
    /// unknown. An index past the list bounds is treated as unknown.
    pub fn with_index(
        mut self,
        index: impl Fn(&str) -> Option<usize> + Send + Sync + 'static,
    ) -> Self {
        self.index = Some(Box::new(index));
        self
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Appends or truncates the tail without invalidating the unchanged prefix.
    /// Appending keeps the current view. Select the last index to follow new data.
    pub fn set_len(&mut self, len: usize) {
        if len < self.len {
            self.items.retain(|&index, _| index < len);
            self.hits.retain(|pos| pos.index < len);
            if self.selected.index >= len {
                self.selected = Position::start(len.saturating_sub(1));
            }
            if self.top.index >= len {
                self.top = Position::start(len.saturating_sub(1));
            }
        }
        self.len = len;
    }

    /// Drops all cached text and heights while retaining the scroll anchor.
    pub fn invalidate(&mut self) {
        self.items.clear();
        self.hits.clear();
    }

    /// Requests fresh text for this index when it is next needed.
    pub fn invalidate_item(&mut self, index: usize) {
        if self.items.remove(&index).is_some() {
            self.hits.clear();
        }
    }

    pub fn selected(&self) -> Option<usize> {
        (!self.is_empty()).then_some(self.selected.index)
    }

    /// Selects and reveals an item on the next draw, clamping to the list bounds.
    pub fn select(&mut self, index: usize) {
        self.selected = Position::start(index.min(self.len.saturating_sub(1)));
        self.follow_selection = true;
    }

    /// Selects and reveals the item with this id on the next draw.
    ///
    /// Returns `false` and leaves the selection and anchor untouched when no
    /// resolver is installed, the id is unknown, or the resolved index is past
    /// the current length.
    pub fn select_id(&mut self, id: &str) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        self.select(index);
        true
    }

    /// Places an item and a zero-based line within it at the top on the next
    /// draw. The view shifts back if necessary to fill the last screen.
    pub fn scroll_to(&mut self, index: usize, line: usize) {
        self.top = Position {
            index: index.min(self.len.saturating_sub(1)),
            line,
        };
        self.follow_selection = false;
    }

    /// Moves the scroll anchor to the first line of the item with this id on
    /// the next draw, leaving the selection where it is.
    ///
    /// Returns `false` and leaves the selection and anchor untouched when no
    /// resolver is installed, the id is unknown, or the resolved index is past
    /// the current length.
    pub fn scroll_to_id(&mut self, id: &str) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        self.scroll_to(index, 0);
        true
    }

    fn index_of(&self, id: &str) -> Option<usize> {
        let index = self.index.as_ref().and_then(|resolve| resolve(id))?;
        (index < self.len).then_some(index)
    }

    /// Returns the top item and line. Pending moves are resolved during drawing.
    pub fn anchor(&self) -> Option<(usize, usize)> {
        (!self.is_empty()).then_some((self.top.index, self.top.line))
    }

    fn set_width(&mut self, width: u16) {
        if self.width != width {
            self.invalidate();
            self.width = width;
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

    fn layout(&mut self, height: usize) {
        if self.follow_selection {
            self.selected = self.clamp_line(self.selected);
            // Reveal the whole selection when it fits. Paging can also place the
            // cursor partway through an item taller than the available height.
            let mut bottom = self.selected;
            bottom.line = bottom.line.saturating_add(height - 1);
            let bottom = self.clamp_line(bottom);
            self.top = self.backward(bottom, height - 1, self.top.min(self.selected));
        }
        self.top = self.clamp_line(self.top);
        let last = self.forward(self.top, height - 1);
        if last.index == self.len - 1 {
            self.top = self.backward(last, height - 1, Position::default());
        }
        self.items
            .retain(|&index, _| (self.top.index..=last.index).contains(&index));
    }

    fn selection_event(&mut self, id: &str) -> Dispatch {
        let index = self.selected.index;
        Dispatch::Event(PanelEvent::Selected {
            id: id.into(),
            index,
            item: self.item(index).id.clone(),
        })
    }

    fn key(&mut self, code: KeyCode, cx: &ComponentContext<'_>) -> Dispatch {
        let previous = self.selected.index;
        let page = usize::from(cx.area.height.max(1));
        match code {
            KeyCode::Enter => {
                return Dispatch::Event(PanelEvent::Submitted {
                    id: cx.id.into(),
                    value: self.item(previous).id.clone(),
                });
            }
            KeyCode::Up => self.select(previous.saturating_sub(1)),
            KeyCode::Down => self.select(previous + 1),
            KeyCode::Home => self.select(0),
            KeyCode::End => {
                self.selected = Position {
                    index: self.len - 1,
                    line: usize::MAX,
                }
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                let start = self.clamp_line(self.selected);
                self.selected = if code == KeyCode::PageUp {
                    self.backward(start, page, Position::default())
                } else {
                    self.forward(start, page)
                };
            }
            _ => return Dispatch::Ignored,
        }
        self.follow_selection = true;
        if self.selected.index == previous {
            Dispatch::Handled
        } else {
            self.selection_event(cx.id)
        }
    }
}

impl Component for VirtualList {
    fn update(&mut self, next: Box<dyn Component>) {
        if let Ok(next) = (next as Box<dyn std::any::Any>).downcast::<Self>() {
            self.index = next.index;
            self.source = next.source;
            self.invalidate();
            self.set_len(next.len);
        }
    }

    fn render(&mut self, frame: &mut Frame<'_>, cx: &ComponentContext<'_>) {
        let area = cx.area;
        self.hits.clear();
        if area.is_empty() || self.is_empty() {
            return;
        }
        self.set_width(area.width);
        self.layout(area.height.into());
        let mut y = area.y;
        for index in self.top.index..self.len {
            let item = self.items.get_mut(&index).expect("measured visible item");
            let start = if index == self.top.index {
                self.top.line
            } else {
                0
            };
            let mut style = cx.style.patch(item.text.style);
            if index == self.selected.index {
                style = style.patch(cx.highlight);
            }
            for line in start..item.height() {
                let row = Rect::new(area.x, y, area.width, 1);
                frame.buffer_mut().set_style(row, style);
                if let Some(content) = item.text.lines.get_mut(line) {
                    content.alignment = content.alignment.or(item.text.alignment);
                    frame.render_widget(&*content, row);
                }
                self.hits.push(Position { index, line });
                y += 1;
                if y == area.bottom() {
                    return;
                }
            }
        }
    }

    fn event(&mut self, event: &Event, cx: &ComponentContext<'_>) -> Dispatch {
        if self.is_empty() {
            return Dispatch::Ignored;
        }
        self.set_width(cx.area.width.max(1));
        // A host can deliver many inputs between draws. Limit the temporary
        // measurements from paging even when no frame trims the cache.
        if self.items.len() > 2 * usize::from(cx.area.height.max(1)) {
            self.items.clear();
        }
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release && key.modifiers.is_empty() => {
                self.key(key.code, cx)
            }
            Event::Mouse(mouse) if cx.area.contains((mouse.column, mouse.row).into()) => {
                match mouse.kind {
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                        let top = self.clamp_line(self.top);
                        self.top = if mouse.kind == MouseEventKind::ScrollUp {
                            self.backward(top, 3, Position::default())
                        } else {
                            self.forward(top, 3)
                        };
                        self.follow_selection = false;
                        Dispatch::Handled
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        let row = usize::from(mouse.row - cx.area.y);
                        let Some(&pos) = self.hits.get(row) else {
                            return Dispatch::Handled;
                        };
                        self.selected = pos;
                        self.follow_selection = false;
                        self.selection_event(cx.id)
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
        assert!(list(&mut panel).select_id(&(usize::MAX - 1).to_string()));
        assert_eq!(paint(&mut panel, 8, 2), "yz");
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

    // The click lands on the continuation line of the first visible item,
    // after paging by terminal rows and scrolling independently of selection.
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
        assert_eq!(paint(&mut panel, 6, 4), "efgh");
        assert_eq!(list(&mut panel).selected(), Some(1));
        assert!(matches!(
            panel.route(&mouse(MouseEventKind::Down(MouseButton::Left), 3)),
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

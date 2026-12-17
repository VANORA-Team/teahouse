//! Composable widgets with geometry shared by painting and input dispatch.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use crossterm::event::{
    Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Clear},
};
use unicode_segmentation::UnicodeSegmentation;

use crate::text::grapheme_width;

mod signal;
use signal::Invalidation;
pub use signal::Signal;

/// Bounds and keyboard navigation shared by lists and application-owned list renderers.
#[derive(Clone, Copy, Debug)]
pub struct ListSelection {
    selected: usize,
    len: usize,
}

impl ListSelection {
    pub fn new(selected: usize, len: usize) -> Self {
        Self {
            selected: selected.min(len.saturating_sub(1)),
            len,
        }
    }

    pub fn selected(self) -> Option<usize> {
        self.at(self.selected)
    }

    pub fn at(self, index: usize) -> Option<usize> {
        (index < self.len).then_some(index)
    }

    pub fn is_selected(self, index: usize) -> bool {
        self.selected() == Some(index)
    }

    pub fn rows(self) -> impl Iterator<Item = (usize, bool)> {
        (0..self.len).map(move |index| (index, self.is_selected(index)))
    }

    pub fn moved(self, key: KeyCode, page_size: usize) -> Option<usize> {
        let selected = self.selected()?;
        let last = self.len - 1;
        Some(match key {
            KeyCode::Up => selected.saturating_sub(1),
            KeyCode::Down => selected.saturating_add(1).min(last),
            KeyCode::PageUp => selected.saturating_sub(page_size.max(1)),
            KeyCode::PageDown => selected.saturating_add(page_size.max(1)).min(last),
            KeyCode::Home => 0,
            KeyCode::End => last,
            _ => return None,
        })
    }
}

/// A label and stable value for a list row.
#[derive(Clone, Debug)]
pub struct ListItem {
    pub id: String,
    pub label: Line<'static>,
}

impl ListItem {
    pub fn new(id: impl Into<String>, label: impl Into<Line<'static>>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
        }
    }
}

/// A widget specification. Interactive ids must be unique within a panel.
pub struct Widget {
    kind: Kind,
    size: Size,
    style: Style,
    highlight: Style,
}

#[derive(Clone, Copy)]
enum Size {
    Auto,
    Fixed(u16),
    Grow(u16),
}

enum Allocation {
    Cells(usize),
    Share(u16),
}

enum Kind {
    Text(Text<'static>),
    Bound {
        refresh: signal::Refresh,
        body: Box<Widget>,
    },
    Surface(String),
    Container {
        direction: Direction,
        children: Vec<Widget>,
    },
    Input {
        id: String,
        value: String,
        placeholder: String,
    },
    List {
        id: String,
        items: Vec<ListItem>,
        selected: usize,
    },
    Scroll {
        id: String,
        content: Box<Widget>,
    },
    Popup {
        title: Line<'static>,
        width: u16,
        height: u16,
        body: Box<Widget>,
    },
}

#[derive(Clone, Copy)]
enum Direction {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Interactive {
    Input,
    List,
    Scroll,
}

impl Widget {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            size: Size::Auto,
            style: Style::default(),
            highlight: Style::default().add_modifier(Modifier::REVERSED),
        }
    }

    /// Styled text with one screen row per line, clipped to the available columns.
    pub fn text(text: impl Into<Text<'static>>) -> Self {
        Self::new(Kind::Text(text.into()))
    }

    /// Reserve a region for application-owned Ratatui drawing in [`Panel::draw_with`].
    /// A surface has no focus stop and leaves its events to the application.
    pub fn surface(name: impl Into<String>) -> Self {
        Self::new(Kind::Surface(name.into()))
    }

    pub fn column(children: Vec<Self>) -> Self {
        Self::new(Kind::Container {
            direction: Direction::Vertical,
            children,
        })
    }

    pub fn row(children: Vec<Self>) -> Self {
        Self::new(Kind::Container {
            direction: Direction::Horizontal,
            children,
        })
    }

    pub fn input(id: impl Into<String>, value: impl Into<String>) -> Self {
        Self::new(Kind::Input {
            id: id.into(),
            value: single_line(&value.into()),
            placeholder: String::new(),
        })
    }

    pub fn list(id: impl Into<String>, items: Vec<ListItem>, selected: usize) -> Self {
        Self::new(Kind::List {
            id: id.into(),
            selected: ListSelection::new(selected, items.len())
                .selected()
                .unwrap_or_default(),
            items,
        })
    }

    pub fn scroll(id: impl Into<String>, content: Self) -> Self {
        Self::new(Kind::Scroll {
            id: id.into(),
            content: Box::new(content),
        })
    }

    /// A centered window. Dimensions include the border and are clamped to the parent.
    pub fn popup(title: impl Into<Line<'static>>, width: u16, height: u16, body: Self) -> Self {
        Self::new(Kind::Popup {
            title: title.into(),
            width,
            height,
            body: Box::new(body),
        })
    }

    /// Assign a fixed size along the parent container's axis.
    pub fn length(mut self, cells: u16) -> Self {
        self.size = Size::Fixed(cells);
        self
    }

    /// Share the remaining cells along the parent axis in proportion to this
    /// weight. The smallest weight is one. This overrides a previous `length`.
    pub fn grow(mut self, weight: u16) -> Self {
        self.size = Size::Grow(weight.max(1));
        self
    }

    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    pub fn highlight_style(mut self, style: Style) -> Self {
        self.highlight = style;
        self
    }

    pub fn placeholder(mut self, text: impl Into<String>) -> Self {
        if let Kind::Input { placeholder, .. } = &mut self.kind {
            *placeholder = single_line(&text.into());
        }
        self
    }

    fn interactive(&self) -> Option<(&str, Interactive)> {
        match &self.kind {
            Kind::Input { id, .. } => Some((id, Interactive::Input)),
            Kind::List { id, .. } => Some((id, Interactive::List)),
            Kind::Scroll { id, .. } => Some((id, Interactive::Scroll)),
            _ => None,
        }
    }

    fn children(&self) -> &[Self] {
        match &self.kind {
            Kind::Container { children, .. } => children,
            Kind::Scroll { content, .. } => std::slice::from_ref(content),
            Kind::Popup { body, .. } | Kind::Bound { body, .. } => std::slice::from_ref(body),
            _ => &[],
        }
    }

    fn children_mut(&mut self) -> &mut [Self] {
        match &mut self.kind {
            Kind::Container { children, .. } => children,
            Kind::Scroll { content, .. } => std::slice::from_mut(content),
            Kind::Popup { body, .. } | Kind::Bound { body, .. } => std::slice::from_mut(body),
            _ => &mut [],
        }
    }

    fn find(&self, path: &[usize]) -> &Self {
        path.iter()
            .fold(self, |widget, &index| &widget.children()[index])
    }

    fn find_mut(&mut self, path: &[usize]) -> &mut Self {
        path.iter()
            .fold(self, |widget, &index| &mut widget.children_mut()[index])
    }

    fn natural_height(&self) -> usize {
        match &self.kind {
            Kind::Text(text) => text.height(),
            Kind::Input { .. } | Kind::Surface(_) => 1,
            Kind::Bound { body, .. } => body.natural_height(),
            Kind::Container {
                direction: Direction::Vertical,
                children,
            } => children
                .iter()
                .map(Self::intrinsic_height)
                .fold(0, usize::saturating_add),
            Kind::Container { children, .. } => {
                children.iter().map(Self::natural_height).max().unwrap_or(0)
            }
            Kind::List { items, .. } => items.len().max(1),
            Kind::Scroll { content, .. } => content.natural_height(),
            Kind::Popup { height, .. } => (*height).into(),
        }
    }

    fn intrinsic_height(&self) -> usize {
        match self.size {
            Size::Fixed(cells) => usize::from(cells),
            Size::Auto => match &self.kind {
                Kind::Bound { body, .. } => body.intrinsic_height(),
                _ => self.natural_height(),
            },
            _ => self.natural_height(),
        }
    }

    fn axis_size(&self, direction: Direction, intrinsic: bool) -> Allocation {
        // A scrolling column has no finite amount of extra height to divide.
        if intrinsic && matches!(direction, Direction::Vertical) {
            return Allocation::Cells(self.intrinsic_height());
        }
        match self.size {
            Size::Fixed(cells) => Allocation::Cells(cells.into()),
            Size::Grow(weight) => Allocation::Share(weight),
            Size::Auto => match (&self.kind, direction) {
                (Kind::Bound { body, .. }, _) => body.axis_size(direction, intrinsic),
                (Kind::Text(text), Direction::Vertical) => Allocation::Cells(text.height()),
                (Kind::Input { .. }, Direction::Vertical) => Allocation::Cells(1),
                _ => Allocation::Share(1),
            },
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PanelEvent {
    Changed {
        id: String,
        value: String,
    },
    Selected {
        id: String,
        index: usize,
        item: String,
    },
    Submitted {
        id: String,
        value: String,
    },
    Cancel,
}

/// The result of routing one event. Only `Ignored` may be offered to another handler.
#[derive(Clone, Debug, Eq, PartialEq)]
#[must_use]
pub enum Dispatch {
    Ignored,
    /// The control consumed the event locally, for example to move the caret.
    Handled,
    /// The panel consumed the event and produced an application action.
    Event(PanelEvent),
}

static NEXT_MOUNT: AtomicU64 = AtomicU64::new(1);

/// Address of one mount of a widget, used to route an asynchronous result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComponentAddress {
    id: String,
    mount: u64,
}

impl ComponentAddress {
    pub fn id(&self) -> &str {
        &self.id
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComponentResult<T> {
    pub address: ComponentAddress,
    pub value: T,
}

struct ComponentState {
    kind: Interactive,
    mount: u64,
    offset: usize,
    cursor: Option<usize>,
    follow_selection: bool,
    visible: bool,
    path: Vec<usize>,
}

impl ComponentState {
    fn new(kind: Interactive) -> Self {
        Self {
            kind,
            mount: NEXT_MOUNT.fetch_add(1, Ordering::Relaxed),
            offset: 0,
            cursor: None,
            follow_selection: true,
            // Hosts may drive a selection model without ever painting this panel.
            visible: true,
            path: Vec::new(),
        }
    }
}

#[derive(Clone, Copy)]
struct Bounds {
    x: u16,
    y: i64,
    width: u16,
    height: usize,
    intrinsic: bool,
}

impl Bounds {
    fn from_rect(rect: Rect) -> Self {
        Self {
            x: rect.x,
            y: rect.y.into(),
            width: rect.width,
            height: rect.height.into(),
            intrinsic: false,
        }
    }

    fn clip(self, clip: Rect) -> Rect {
        let x = self.x.max(clip.x);
        let right = self.x.saturating_add(self.width).min(clip.right());
        let y = self.y.max(clip.y.into()).min(clip.bottom().into());
        let height = (self
            .y
            .saturating_add(as_offset(self.height))
            .min(clip.bottom().into())
            - y)
            .max(0);
        Rect::new(x, y as u16, right.saturating_sub(x), height as u16)
    }

    fn rows_hidden_above(self, clip: Rect) -> usize {
        usize::try_from(i64::from(clip.y).saturating_sub(self.y)).unwrap_or_default()
    }
}

fn as_offset(rows: usize) -> i64 {
    i64::try_from(rows).unwrap_or(i64::MAX)
}

// Each visible interactive widget records the same rectangle and content offset
// that its painter used. In particular a clipped list never hits invisible rows.
struct Hit {
    id: String,
    kind: Interactive,
    rect: Rect,
    content_start: usize,
    viewport: usize,
    content_length: usize,
    inherited_scroll: bool,
}

impl Hit {
    fn contains(&self, mouse: MouseEvent) -> bool {
        (self.rect.x..self.rect.right()).contains(&mouse.column)
            && (self.rect.y..self.rect.bottom()).contains(&mouse.row)
    }

    fn scroll_limit(&self) -> usize {
        self.content_length.saturating_sub(self.viewport)
    }
}

/// Owns a widget tree's focus and local interaction state. The application handles
/// semantic events and can replace the tree while keeping mounted component ids.
pub struct Panel {
    root: Widget,
    invalidation: Arc<Invalidation>,
    mount_id: u64,
    components: HashMap<String, ComponentState>,
    focus_order: Vec<String>,
    focus: Option<String>,
    hits: Vec<Hit>,
}

impl Panel {
    pub fn new(root: Widget) -> Self {
        let mut panel = Self {
            root,
            invalidation: Arc::default(),
            mount_id: NEXT_MOUNT.fetch_add(1, Ordering::Relaxed),
            components: HashMap::new(),
            focus_order: Vec::new(),
            focus: None,
            hits: Vec::new(),
        };
        panel.mount(true);
        panel
    }

    pub fn replace(&mut self, root: Widget) {
        self.root = root;
        self.hits.clear();
        self.invalidation.take_dirty();
        self.mount(true);
    }

    /// Wait for a bound signal to invalidate this panel. Draw once before waiting
    /// again. Multiple writes may coalesce into a single frame.
    pub async fn changed(&self) {
        self.invalidation.changed().await;
    }

    fn mount(&mut self, replaced: bool) {
        fn visit(
            widget: &mut Widget,
            invalidation: &Arc<Invalidation>,
            mut replaced: bool,
            order: &mut Vec<String>,
            states: &mut HashMap<String, ComponentState>,
            visited: &mut HashSet<String>,
            path: &mut Vec<usize>,
        ) {
            if let Kind::Bound { refresh, body } = &mut widget.kind
                && let Some(next) = refresh(invalidation)
            {
                **body = next;
                replaced = true;
            }
            if let Some((id, kind)) = widget.interactive() {
                assert!(!id.is_empty(), "panel component id must be non-empty");
                assert!(
                    visited.insert(id.to_owned()),
                    "duplicate panel component id: {id}"
                );
                order.push(id.to_owned());
                let state = states
                    .entry(id.to_owned())
                    .or_insert_with(|| ComponentState::new(kind));
                if state.kind != kind {
                    *state = ComponentState::new(kind);
                }
                state.path.clone_from(path);
                if replaced && kind == Interactive::List {
                    state.follow_selection = true;
                }
            }
            for (index, child) in widget.children_mut().iter_mut().enumerate() {
                path.push(index);
                visit(child, invalidation, replaced, order, states, visited, path);
                path.pop();
            }
        }

        self.focus_order.clear();
        let mut visited = HashSet::new();
        visit(
            &mut self.root,
            &self.invalidation,
            replaced,
            &mut self.focus_order,
            &mut self.components,
            &mut visited,
            &mut Vec::new(),
        );
        self.components.retain(|id, _| visited.contains(id));
        if self.focus.as_ref().is_none_or(|id| !visited.contains(id)) {
            self.focus.clone_from(&self.focus_order.first().cloned());
        }
    }

    pub fn focus(&mut self, id: &str) -> bool {
        if !self.components.contains_key(id) {
            return false;
        }
        self.focus = Some(id.to_owned());
        true
    }

    pub fn focused(&self) -> Option<&str> {
        self.focus
            .as_deref()
            .filter(|id| self.components[*id].visible)
    }

    /// Reads the mounted input at focus so hosts can route a clipboard action.
    pub fn focused_input(&self) -> Option<(ComponentAddress, &str)> {
        let id = self.focused()?;
        let state = self.components.get(id)?;
        let Kind::Input { value, .. } = &self.root.find(&state.path).kind else {
            return None;
        };
        Some((self.address(id)?, value))
    }

    /// Read the selection model when a mounted list is drawn by an application adapter.
    pub fn list_selection(&self, id: &str) -> Option<ListSelection> {
        let state = self.components.get(id)?;
        match &self.root.find(&state.path).kind {
            Kind::List {
                selected, items, ..
            } => Some(ListSelection::new(*selected, items.len())),
            _ => None,
        }
    }

    /// Apply a hit from an application adapter's painted list rows.
    pub fn select_list(&mut self, id: &str, index: usize) -> bool {
        let Some(state) = self.components.get_mut(id) else {
            return false;
        };
        let Kind::List {
            selected, items, ..
        } = &mut self.root.find_mut(&state.path).kind
        else {
            return false;
        };
        if index >= items.len() {
            return false;
        }
        *selected = index;
        state.follow_selection = true;
        true
    }

    /// Address of the panel for work associated with the whole view.
    pub fn root_address(&self) -> ComponentAddress {
        ComponentAddress {
            id: String::new(),
            mount: self.mount_id,
        }
    }

    pub fn address(&self, id: &str) -> Option<ComponentAddress> {
        let state = self.components.get(id)?;
        Some(ComponentAddress {
            id: id.to_owned(),
            mount: state.mount,
        })
    }

    pub fn accepts(&self, address: &ComponentAddress) -> bool {
        if address.id().is_empty() {
            return address.mount == self.mount_id;
        }
        self.components
            .get(address.id())
            .is_some_and(|state| state.mount == address.mount)
    }

    pub fn deliver<T>(&self, address: ComponentAddress, value: T) -> Option<ComponentResult<T>> {
        self.accepts(&address)
            .then_some(ComponentResult { address, value })
    }

    pub fn draw(&mut self, frame: &mut Frame<'_>, area: Rect) {
        self.draw_with(frame, area, |_, _, _| {});
    }

    /// Draw the tree, lending each visible surface's clipped rectangle to the
    /// application in paint order. The callback must draw inside that rectangle.
    pub fn draw_with(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        mut surface: impl FnMut(&str, Rect, &mut Frame<'_>),
    ) {
        if self.invalidation.take_dirty() {
            self.mount(false);
        }
        let area = area.intersection(frame.area());
        self.hits.clear();
        for state in self.components.values_mut() {
            state.visible = false;
        }
        let mut painter = Painter {
            frame,
            surface: &mut surface,
            focus: self.focus.as_deref(),
            components: &mut self.components,
            hits: &mut self.hits,
        };
        painter.paint(&self.root, Bounds::from_rect(area), area, Style::default());
    }

    /// Consumes input for this panel. Focus and scroll can change without a semantic event.
    pub fn dispatch(&mut self, event: &Event) -> Option<PanelEvent> {
        match self.route(event) {
            Dispatch::Event(action) => Some(action),
            Dispatch::Ignored | Dispatch::Handled => None,
        }
    }

    /// Route input to a component once. Hosts can forward ignored events to
    /// application shortcuts or a surface, subject to their own modal policy.
    pub fn route(&mut self, event: &Event) -> Dispatch {
        let key = match event {
            Event::Mouse(mouse) => return self.mouse(*mouse),
            Event::Key(key) if key.kind != KeyEventKind::Release => Some(*key),
            Event::Paste(_) => None,
            _ => return Dispatch::Ignored,
        };
        if let Some(key) = key {
            // Reserve modified commands for the host. Shift is part of ordinary
            // text entry and reverse tabbing on both legacy and enhanced terminals.
            if !key.modifiers.is_empty()
                && !(key.modifiers == KeyModifiers::SHIFT
                    && matches!(key.code, KeyCode::Char(_) | KeyCode::Tab | KeyCode::BackTab))
            {
                return Dispatch::Ignored;
            }
            match key.code {
                KeyCode::Esc => return Dispatch::Event(PanelEvent::Cancel),
                KeyCode::Tab | KeyCode::BackTab => {
                    let backward =
                        key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT);
                    return if self.step_focus(backward) {
                        Dispatch::Handled
                    } else {
                        Dispatch::Ignored
                    };
                }
                _ => {}
            }
        }
        let Some(id) = self.focus.as_ref() else {
            return Dispatch::Ignored;
        };
        let target = self.hits.iter().find(|hit| &hit.id == id);
        let state = self.components.get_mut(id).expect("mounted focus");
        if !state.visible {
            return Dispatch::Ignored;
        }
        let widget = self.root.find_mut(&state.path);
        match &mut widget.kind {
            Kind::Input { value, .. } => {
                if key.is_some_and(|key| key.code == KeyCode::Enter) {
                    return Dispatch::Event(PanelEvent::Submitted {
                        id: id.clone(),
                        value: value.clone(),
                    });
                }
                match edit_input(value, &mut state.cursor, event) {
                    Edit::Changed => Dispatch::Event(PanelEvent::Changed {
                        id: id.clone(),
                        value: value.clone(),
                    }),
                    Edit::Consumed => Dispatch::Handled,
                    Edit::Ignored => Dispatch::Ignored,
                }
            }
            Kind::List {
                selected, items, ..
            } => {
                let Some(key) = key else {
                    return Dispatch::Ignored;
                };
                let selection = ListSelection::new(*selected, items.len());
                if key.code == KeyCode::Enter {
                    let Some(item) = items.get(*selected) else {
                        return Dispatch::Handled;
                    };
                    return Dispatch::Event(PanelEvent::Submitted {
                        id: id.clone(),
                        value: item.id.clone(),
                    });
                }
                let Some(next) = selection.moved(key.code, target.map_or(1, |hit| hit.viewport))
                else {
                    return Dispatch::Ignored;
                };
                state.follow_selection = true;
                if next == *selected {
                    return Dispatch::Handled;
                }
                *selected = next;
                let event = PanelEvent::Selected {
                    id: id.clone(),
                    index: next,
                    item: items[next].id.clone(),
                };
                let list_path = state.path.clone();
                if let Some(target) = target.filter(|hit| hit.inherited_scroll)
                    && let Some(scroll) = self.hits.iter().rev().find(|hit| {
                        hit.kind == Interactive::Scroll
                            && target.rect.intersection(hit.rect) == target.rect
                            && list_path.starts_with(&self.components[&hit.id].path)
                    })
                {
                    let scroll_state = self.components.get_mut(&scroll.id).expect("mounted scroll");
                    let row = i64::from(target.rect.y) + as_offset(next)
                        - as_offset(target.content_start);
                    let delta = if row < i64::from(scroll.rect.y) {
                        row - i64::from(scroll.rect.y)
                    } else {
                        (row - i64::from(scroll.rect.bottom()) + 1).max(0)
                    };
                    let delta = isize::try_from(delta).unwrap_or(if delta < 0 {
                        isize::MIN
                    } else {
                        isize::MAX
                    });
                    scroll_state.offset = scroll_state
                        .offset
                        .saturating_add_signed(delta)
                        .min(scroll.scroll_limit());
                }
                Dispatch::Event(event)
            }
            Kind::Scroll { .. } => {
                let (Some(target), Some(key)) = (target, key) else {
                    return Dispatch::Ignored;
                };
                let limit = target.scroll_limit();
                let selection = ListSelection::new(state.offset, limit.saturating_add(1));
                let Some(next) = selection.moved(key.code, target.viewport) else {
                    return Dispatch::Ignored;
                };
                state.offset = next;
                Dispatch::Handled
            }
            _ => Dispatch::Ignored,
        }
    }

    fn step_focus(&mut self, backward: bool) -> bool {
        let order = &self.focus_order;
        let current = order.iter().position(|id| self.focus.as_ref() == Some(id));
        let mut index = current.unwrap_or(if backward {
            0
        } else {
            order.len().saturating_sub(1)
        });
        for _ in order {
            index = if backward {
                index.checked_sub(1).unwrap_or(order.len() - 1)
            } else {
                (index + 1) % order.len()
            };
            let id = &order[index];
            if self.components[id].visible {
                self.focus = Some(id.clone());
                return true;
            }
        }
        false
    }

    fn mouse(&mut self, mouse: MouseEvent) -> Dispatch {
        let target = match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                self.hits.iter().rev().find(|hit| {
                    hit.contains(mouse) && hit.kind != Interactive::Input && hit.scroll_limit() > 0
                })
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.hits.iter().rev().find(|hit| hit.contains(mouse))
            }
            _ => None,
        };
        let Some(target) = target else {
            return Dispatch::Ignored;
        };
        let state = self.components.get_mut(&target.id).expect("mounted hit");
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                state.offset = state.offset.saturating_sub(3);
                state.follow_selection = false;
                return Dispatch::Handled;
            }
            MouseEventKind::ScrollDown => {
                state.offset = state.offset.saturating_add(3).min(target.scroll_limit());
                state.follow_selection = false;
                return Dispatch::Handled;
            }
            _ => {}
        }
        self.focus = Some(target.id.clone());
        match &mut self.root.find_mut(&state.path).kind {
            Kind::List {
                selected, items, ..
            } => {
                let index = target.content_start + usize::from(mouse.row - target.rect.y);
                let Some(item) = items.get(index) else {
                    return Dispatch::Handled;
                };
                *selected = index;
                state.follow_selection = true;
                Dispatch::Event(PanelEvent::Selected {
                    id: target.id.clone(),
                    index,
                    item: item.id.clone(),
                })
            }
            Kind::Input { value, .. } => {
                let mut column = usize::from(mouse.column - target.rect.x);
                let mut cursor = input_cursor(value, Some(target.content_start));
                for grapheme in value[cursor..].graphemes(true) {
                    let width = grapheme_width(grapheme);
                    if column < width {
                        break;
                    }
                    column -= width;
                    cursor += grapheme.len();
                }
                state.cursor = Some(cursor);
                Dispatch::Handled
            }
            _ => Dispatch::Handled,
        }
    }
}

struct Painter<'a, 'frame> {
    frame: &'a mut Frame<'frame>,
    surface: &'a mut dyn FnMut(&str, Rect, &mut Frame<'_>),
    focus: Option<&'a str>,
    components: &'a mut HashMap<String, ComponentState>,
    hits: &'a mut Vec<Hit>,
}

impl Painter<'_, '_> {
    fn paint(&mut self, widget: &Widget, bounds: Bounds, clip: Rect, inherited: Style) {
        let rect = bounds.clip(clip);
        if rect.is_empty() {
            return;
        }
        let style = inherited.patch(widget.style);
        if !matches!(widget.kind, Kind::Popup { .. }) {
            self.frame.buffer_mut().set_style(rect, style);
        }
        match &widget.kind {
            Kind::Surface(name) => (self.surface)(name, rect, self.frame),
            Kind::Bound { body, .. } => self.paint(body, bounds, rect, style),
            Kind::Text(text) => {
                let start = bounds.rows_hidden_above(rect);
                for (row, line) in (rect.y..rect.bottom()).zip(text.lines.iter().skip(start)) {
                    self.line(rect, row, line, style.patch(text.style));
                }
            }
            Kind::Container {
                direction,
                children,
            } => {
                self.container(*direction, children, bounds, rect, style);
            }
            Kind::Input {
                id,
                value,
                placeholder,
            } => {
                let state = self.components.get_mut(id).expect("mounted input");
                state.visible = true;
                let cursor = input_cursor(value, state.cursor);
                let focused = self.focus == Some(id);
                let start = if focused {
                    visible_start(value, cursor, rect.width.into())
                } else {
                    0
                };
                // A foreground-only highlight renders a space cursor invisibly at end-of-line or
                // in an empty input; force reverse video unless an explicit background is present.
                let cursor_style = if matches!(widget.highlight.bg, None | Some(Color::Reset))
                    && !widget.highlight.add_modifier.contains(Modifier::REVERSED)
                {
                    widget.highlight.add_modifier(Modifier::REVERSED)
                } else {
                    widget.highlight
                };
                let line = if focused && value.is_empty() {
                    Line::from(vec![
                        Span::styled(" ", cursor_style),
                        Span::styled(placeholder, Style::default().add_modifier(Modifier::DIM)),
                    ])
                } else if focused {
                    let next = next_grapheme(value, cursor);
                    let symbol = &value[cursor..next];
                    Line::from(vec![
                        Span::raw(&value[start..cursor]),
                        Span::styled(if symbol.is_empty() { " " } else { symbol }, cursor_style),
                        Span::raw(&value[next..]),
                    ])
                } else if value.is_empty() {
                    Line::styled(placeholder, Style::default().add_modifier(Modifier::DIM))
                } else {
                    Line::raw(value)
                };
                self.hits.push(Hit {
                    id: id.clone(),
                    kind: Interactive::Input,
                    rect,
                    content_start: start,
                    viewport: 1,
                    content_length: 1,
                    inherited_scroll: false,
                });
                self.line(rect, rect.y, &line, style);
            }
            Kind::List {
                id,
                items,
                selected,
            } => {
                let state = self.components.get_mut(id).expect("mounted list");
                state.visible = true;
                let viewport = usize::from(rect.height);
                let own_viewport = bounds.height.min(items.len()).max(viewport);
                let limit = items.len().saturating_sub(own_viewport);
                if state.follow_selection {
                    if *selected < state.offset {
                        state.offset = *selected;
                    } else if *selected >= state.offset.saturating_add(own_viewport) {
                        state.offset = selected.saturating_add(1).saturating_sub(own_viewport);
                    }
                }
                state.offset = state.offset.min(limit);
                let start = state.offset.saturating_add(bounds.rows_hidden_above(rect));
                self.hits.push(Hit {
                    id: id.clone(),
                    kind: Interactive::List,
                    rect,
                    content_start: start,
                    viewport,
                    content_length: limit.saturating_add(viewport),
                    inherited_scroll: bounds.intrinsic && limit == 0,
                });
                let selection = ListSelection::new(*selected, items.len());
                for (index, (row, item)) in (rect.y..rect.bottom())
                    .zip(items.iter().skip(start))
                    .enumerate()
                {
                    let selected = selection.is_selected(start + index);
                    let row_style = if selected {
                        style.patch(widget.highlight)
                    } else {
                        style
                    };
                    self.line(rect, row, &item.label, row_style);
                }
            }
            Kind::Scroll { id, content } => {
                let state = self.components.get_mut(id).expect("mounted scroll");
                state.visible = true;
                let viewport = usize::from(rect.height);
                let content_height = content.natural_height().max(usize::from(rect.height));
                state.offset = state.offset.min(content_height.saturating_sub(viewport));
                let offset = state.offset;
                self.hits.push(Hit {
                    id: id.clone(),
                    kind: Interactive::Scroll,
                    rect,
                    content_start: offset,
                    viewport,
                    content_length: content_height,
                    inherited_scroll: false,
                });
                let content_bounds = Bounds {
                    y: i64::from(rect.y) - as_offset(offset),
                    height: content_height,
                    intrinsic: true,
                    ..Bounds::from_rect(rect)
                };
                self.paint(content, content_bounds, rect, style);
            }
            Kind::Popup {
                title,
                width,
                height,
                body,
            } => {
                let width = (*width).min(rect.width);
                let height = (*height).min(rect.height);
                let popup = Rect::new(
                    rect.x + (rect.width - width) / 2,
                    rect.y + (rect.height - height) / 2,
                    width,
                    height,
                );
                // Keep popup border styling on the frame and title without bleeding its
                // foreground color into child input/list content.
                let body_style = Style {
                    fg: inherited.fg,
                    ..style
                };
                let block = Block::bordered()
                    .title(title.clone())
                    .style(body_style)
                    .border_style(style)
                    .title_style(style);
                let inside = block.inner(popup);
                self.frame.render_widget(Clear, popup);
                self.frame.render_widget(block, popup);
                self.paint(body, Bounds::from_rect(inside), inside, body_style);
            }
        }
    }

    fn line(&mut self, rect: Rect, row: u16, line: &Line<'_>, style: Style) {
        let area = Rect::new(rect.x, row, rect.width, 1);
        self.frame.buffer_mut().set_style(area, style);
        self.frame.render_widget(line, area);
    }

    fn container(
        &mut self,
        direction: Direction,
        children: &[Widget],
        bounds: Bounds,
        clip: Rect,
        style: Style,
    ) {
        let capacity = match direction {
            Direction::Horizontal => usize::from(bounds.width),
            Direction::Vertical => bounds.height,
        };
        let mut free = capacity;
        let mut weight = 0u64;
        for child in children {
            match child.axis_size(direction, bounds.intrinsic) {
                Allocation::Cells(length) => free = free.saturating_sub(length),
                Allocation::Share(share) => weight += u64::from(share),
            }
        }
        let mut used = 0;
        for child in children {
            let length = match child.axis_size(direction, bounds.intrinsic) {
                Allocation::Cells(length) => length,
                Allocation::Share(share) => {
                    // Divide the remaining cells, carrying rounding into the later slots.
                    let share = u64::from(share);
                    let length = (free as u64 * share / weight) as usize;
                    free -= length;
                    weight -= share;
                    length
                }
            }
            .min(capacity - used);
            let child_bounds = match direction {
                Direction::Horizontal => Bounds {
                    x: bounds.x.saturating_add(used as u16),
                    width: length as u16,
                    ..bounds
                },
                Direction::Vertical => Bounds {
                    y: bounds.y.saturating_add(as_offset(used)),
                    height: length,
                    ..bounds
                },
            };
            self.paint(child, child_bounds, clip, style);
            used += length;
        }
    }
}

fn single_line(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch == '\n' || ch == '\r' || ch == '\t' {
                ' '
            } else {
                ch
            }
        })
        .filter(|ch| !ch.is_control())
        .collect()
}

fn input_cursor(value: &str, cursor: Option<usize>) -> usize {
    let cursor = cursor.unwrap_or(value.len()).min(value.len());
    if cursor == value.len() {
        return cursor;
    }
    value
        .grapheme_indices(true)
        .take_while(|(index, _)| *index <= cursor)
        .last()
        .map_or(0, |(index, _)| index)
}

fn previous_grapheme(value: &str, cursor: usize) -> usize {
    value[..cursor]
        .grapheme_indices(true)
        .next_back()
        .map_or(0, |(index, _)| index)
}

fn next_grapheme(value: &str, cursor: usize) -> usize {
    cursor + value[cursor..].graphemes(true).next().map_or(0, str::len)
}

fn visible_start(value: &str, cursor: usize, width: usize) -> usize {
    let available = width.saturating_sub(
        value[cursor..]
            .graphemes(true)
            .next()
            .map_or(1, grapheme_width)
            .max(1),
    );
    let mut remaining = available;
    let mut start = cursor;
    for (index, grapheme) in value[..cursor].grapheme_indices(true).rev() {
        let Some(left) = remaining.checked_sub(grapheme_width(grapheme)) else {
            break;
        };
        start = index;
        remaining = left;
    }
    start
}

enum Edit {
    Changed,
    Consumed,
    Ignored,
}

fn edit_input(value: &mut String, location: &mut Option<usize>, event: &Event) -> Edit {
    let mut cursor = input_cursor(value, *location);
    let changed = match event {
        Event::Paste(text) => {
            let insert = single_line(text);
            value.insert_str(cursor, &insert);
            cursor += insert.len();
            !insert.is_empty()
        }
        Event::Key(key) => match key.code {
            KeyCode::Left => {
                cursor = previous_grapheme(value, cursor);
                false
            }
            KeyCode::Right => {
                cursor = next_grapheme(value, cursor);
                false
            }
            KeyCode::Home => {
                cursor = 0;
                false
            }
            KeyCode::End => {
                cursor = value.len();
                false
            }
            KeyCode::Backspace if cursor > 0 => {
                let start = previous_grapheme(value, cursor);
                value.replace_range(start..cursor, "");
                cursor = start;
                true
            }
            KeyCode::Delete if cursor < value.len() => {
                value.replace_range(cursor..next_grapheme(value, cursor), "");
                true
            }
            KeyCode::Char(ch) if !ch.is_control() => {
                value.insert(cursor, ch);
                cursor += ch.len_utf8();
                true
            }
            KeyCode::Backspace | KeyCode::Delete => false,
            _ => return Edit::Ignored,
        },
        _ => return Edit::Ignored,
    };
    *location = Some(cursor);
    if changed {
        Edit::Changed
    } else {
        Edit::Consumed
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cursor_and_popup_tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    fn render_panel(panel: &mut Panel, width: u16, height: u16) -> Terminal<TestBackend> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| panel.draw(frame, frame.area()))
            .unwrap();
        terminal
    }

    #[test]
    fn input_cursor_uses_reversed_modifier_when_highlight_has_no_background() {
        let mut empty =
            Panel::new(Widget::input("field", "").highlight_style(Style::new().fg(Color::Cyan)));
        let screen = render_panel(&mut empty, 12, 1);
        let cell = &screen.backend().buffer()[(0, 0)];
        assert_eq!(cell.symbol(), " ");
        assert_eq!(cell.fg, Color::Cyan);
        assert!(cell.modifier.contains(Modifier::REVERSED));

        let mut at_end =
            Panel::new(Widget::input("field", "hi").highlight_style(Style::new().fg(Color::Cyan)));
        let screen = render_panel(&mut at_end, 12, 1);
        let end_cell = &screen.backend().buffer()[(2, 0)];
        assert_eq!(end_cell.symbol(), " ");
        assert!(end_cell.modifier.contains(Modifier::REVERSED));

        let mut explicit_bg = Panel::new(
            Widget::input("field", "")
                .highlight_style(Style::new().fg(Color::Black).bg(Color::Yellow)),
        );
        let screen = render_panel(&mut explicit_bg, 12, 1);
        let cell = &screen.backend().buffer()[(0, 0)];
        assert_eq!(cell.fg, Color::Black);
        assert_eq!(cell.bg, Color::Yellow);
        assert!(!cell.modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn popup_border_foreground_does_not_bleed_into_inner_controls() {
        let mut panel = Panel::new(
            Widget::popup(
                "Title",
                16,
                5,
                Widget::column(vec![
                    Widget::input("query", "abc"),
                    Widget::list("items", vec![ListItem::new("a", "first")], 0),
                ]),
            )
            .style(Style::new().fg(Color::Blue)),
        );
        let screen = render_panel(&mut panel, 16, 5);
        let buffer = screen.backend().buffer();
        assert_eq!(buffer[(0, 0)].fg, Color::Blue, "border keeps popup fg");
        assert_ne!(
            buffer[(1, 1)].fg,
            Color::Blue,
            "input content must not inherit popup border fg"
        );
        assert_ne!(
            buffer[(1, 2)].fg,
            Color::Blue,
            "list content must not inherit popup border fg"
        );
    }
}

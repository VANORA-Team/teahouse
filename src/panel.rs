//! Composable widgets with geometry shared by painting and input dispatch.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Clear},
};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    Role, Theme,
    text::{grapheme_width, wrap_line},
};

mod component;
use component::Mounted;
pub use component::{Component, ComponentContext, ComponentWake};

mod layout;
mod signal;
use layout::{CustomLayout, Limits, Spacing};
pub use layout::{LayoutContext, LayoutRect};
use signal::Invalidation;
pub use signal::{Memo, Signal};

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

/// A stable app-assigned key for an interactive widget in a panel.
///
/// The final segment is the widget's local id. Earlier segments are the
/// enclosing [`Widget::key_scope`] values, in outer-to-inner order. A plain
/// panel id is a single segment. Every segment is compared as-is.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct WidgetKey(Arc<[String]>);

impl WidgetKey {
    /// Build a key from its scope segments and local id.
    ///
    /// # Panics
    ///
    /// Panics if there are no segments.
    pub fn from_segments(segments: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let segments: Arc<[_]> = segments.into_iter().map(Into::into).collect();
        assert!(!segments.is_empty(), "a widget key needs a local id");
        Self(segments)
    }

    pub fn segments(&self) -> &[String] {
        &self.0
    }

    pub fn local_id(&self) -> &str {
        self.0.last().expect("a widget key has a local id")
    }

    fn resolve_scope(&mut self, scope: &[String]) {
        if self.0[..self.0.len() - 1] != *scope {
            *self = Self::from_segments(scope.iter().map(String::as_str).chain([self.local_id()]));
        }
    }
}

/// A widget specification. Interactive ids must be non-empty and unique
/// within their explicit key scope in a panel.
pub struct Widget {
    kind: Kind,
    size: Size,
    width: Limits,
    height: Limits,
    style: Style,
    highlight: Option<Style>,
    role: Role,
    /// The rows this widget last reported for a width; zero until it is measured.
    reported_rows: AtomicUsize,
    wrap: bool,
    shrink: u16,
    key_scope: Vec<String>,
    focus_group: Option<String>,
    rows_for: Option<Arc<dyn Fn(u16) -> u16 + Send + Sync>>,
}

#[derive(Clone, Copy)]
enum Size {
    Auto,
    Fixed(u16),
    Grow(u16),
}

enum Kind {
    Text(Text<'static>),
    Bound {
        refresh: signal::Refresh,
        body: Box<Widget>,
    },
    Surface(String),
    Custom {
        key: WidgetKey,
        kind: Interactive,
        pending: Option<Box<dyn Component>>,
    },
    Container {
        direction: Direction,
        children: Vec<Widget>,
        spacing: Spacing,
    },
    Layout {
        children: Vec<Widget>,
        layout: CustomLayout,
    },
    Input {
        key: WidgetKey,
        value: String,
        placeholder: String,
    },
    List {
        key: WidgetKey,
        items: Vec<ListItem>,
        selected: usize,
    },
    Scroll {
        key: WidgetKey,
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

/// Cross-axis placement of a container's children.
///
/// A row places its children vertically: [`Align::Stretch`] keeps the default
/// full height, and the other values shrink each child to the rows it needs
/// and place it at the top, middle or bottom. A column keeps stretching its
/// children until widths can be measured from content.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Stretch,
    Start,
    Center,
    End,
}

/// Main-axis distribution of the space a container's children leave unused.
///
/// Children that grow share the row first, so this only moves what fixed
/// children leave over. [`Justify::SpaceBetween`] and [`Justify::SpaceAround`]
/// add space between children and keep the outermost ones at the edges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Justify {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
    SpaceAround,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Interactive {
    Input,
    List,
    Scroll,
    Custom(std::any::TypeId),
}

impl Widget {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            size: Size::Auto,
            width: Limits::default(),
            height: Limits::default(),
            style: Style::default(),
            highlight: None,
            role: Role::Inherit,
            reported_rows: AtomicUsize::new(0),
            wrap: false,
            shrink: 0,
            key_scope: Vec::new(),
            focus_group: None,
            rows_for: None,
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
            spacing: Spacing::default(),
        })
    }

    pub fn row(children: Vec<Self>) -> Self {
        Self::new(Kind::Container {
            direction: Direction::Horizontal,
            children,
            spacing: Spacing::default(),
        })
    }

    pub fn input(id: impl Into<String>, value: impl Into<String>) -> Self {
        Self::new(Kind::Input {
            key: WidgetKey::from_segments([id]),
            value: single_line(&value.into()),
            placeholder: String::new(),
        })
    }

    pub fn list(id: impl Into<String>, items: Vec<ListItem>, selected: usize) -> Self {
        Self::new(Kind::List {
            key: WidgetKey::from_segments([id]),
            selected: ListSelection::new(selected, items.len())
                .selected()
                .unwrap_or_default(),
            items,
        })
    }

    pub fn scroll(id: impl Into<String>, content: Self) -> Self {
        Self::new(Kind::Scroll {
            key: WidgetKey::from_segments([id]),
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

    /// Add one stable identity segment to this widget and its descendants.
    ///
    /// Rebuilding or moving the subtree keeps its interactive widgets mounted
    /// when their full key and type stay the same. Build the matching key with
    /// [`WidgetKey::from_segments`] for addressed access from the application.
    /// Multiple calls on a widget append segments in call order.
    pub fn key_scope(mut self, segment: impl Into<String>) -> Self {
        self.key_scope.push(segment.into());
        self
    }

    /// Limit Tab navigation to this subtree while the panel selects the group.
    ///
    /// A dialog that stays mounted under a modal page can take the keys this
    /// way: `Panel::set_focus_group` cycles only through the named subtrees and
    /// leaves the rest reachable by [`Panel::focus`]. Groups nest by the
    /// nearest ancestor, since the first one a control meets is its own.
    pub fn focus_group(mut self, group: impl Into<String>) -> Self {
        self.focus_group = Some(group.into());
        self
    }

    /// Share a container's shortfall in proportion to this child's length.
    ///
    /// A row or column that cannot fit its fixed children cuts the ones with a
    /// shrink weight, keeping each at its minimum. Children without a weight
    /// are clipped in order as before, so the default leaves layouts alone.
    pub fn shrink(mut self, weight: u16) -> Self {
        self.shrink = weight;
        self
    }

    /// Break text at spaces to fit the width it is painted at.
    ///
    /// A word longer than the available columns is broken between graphemes,
    /// so wide characters never straddle the edge. A scrolling viewport
    /// measures the wrapped rows before laying the content out; elsewhere set
    /// `min_height` or `length` for the rows the text needs.
    pub fn wrap(mut self) -> Self {
        self.wrap = true;
        self
    }

    /// Report the rows this widget needs at the width it is given.
    ///
    /// Layouts that use natural heights, including scroll regions, measure
    /// content before placing it. The callback receives the allocated width
    /// and must stay cheap and free of side effects.
    pub fn rows_for(mut self, rows: impl Fn(u16) -> u16 + Send + Sync + 'static) -> Self {
        self.rows_for = Some(Arc::new(rows));
        self
    }

    /// Inherit semantic styles from the active panel theme.
    pub fn role(mut self, role: Role) -> Self {
        self.role = role;
        self
    }

    /// Set explicit style properties for this widget and its subtree.
    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    /// Set a local selection and cursor style inherited by the subtree.
    /// Descendants can patch it by setting their own highlight style.
    pub fn highlight_style(mut self, style: Style) -> Self {
        self.highlight = Some(style);
        self
    }

    pub fn placeholder(mut self, text: impl Into<String>) -> Self {
        if let Kind::Input { placeholder, .. } = &mut self.kind {
            *placeholder = single_line(&text.into());
        }
        self
    }

    fn key(&self) -> Option<&WidgetKey> {
        match &self.kind {
            Kind::Custom { key, .. }
            | Kind::Input { key, .. }
            | Kind::List { key, .. }
            | Kind::Scroll { key, .. } => Some(key),
            _ => None,
        }
    }

    fn scoped_interactive(&mut self, scope: &[String]) -> Option<(&WidgetKey, Interactive)> {
        let (key, kind) = match &mut self.kind {
            Kind::Custom { key, kind, .. } => (key, *kind),
            Kind::Input { key, .. } => (key, Interactive::Input),
            Kind::List { key, .. } => (key, Interactive::List),
            Kind::Scroll { key, .. } => (key, Interactive::Scroll),
            _ => return None,
        };
        key.resolve_scope(scope);
        Some((key, kind))
    }

    /// Recompute the rows this subtree needs at its allocated `width`.
    fn measure_rows(
        &self,
        width: u16,
        components: &mut HashMap<WidgetKey, ComponentState>,
        epoch: u64,
    ) {
        let width = width.min(self.width.ceiling().min(u16::MAX as usize) as u16);
        let mut reported = self
            .rows_for
            .as_ref()
            .map(|rows| usize::from(rows(width)).max(1));
        match &self.kind {
            Kind::Text(text) if self.wrap && reported.is_none() => {
                let rows: usize = text
                    .lines
                    .iter()
                    .map(|line| wrap_line(line, usize::from(width.max(1))).len())
                    .sum();
                reported = Some(rows.max(1));
            }
            Kind::Custom { key, .. } => {
                if let Some(rows) = components
                    .get_mut(key)
                    .and_then(|state| state.custom.as_mut())
                    .and_then(|mounted| mounted.measure(width))
                {
                    reported = Some(usize::from(rows).max(1));
                }
            }
            Kind::Container {
                direction,
                children,
                spacing,
            } => {
                spacing.measure_children(*direction, children, width, components, epoch);
            }
            Kind::Layout { children, layout } => {
                let rects = layout.arrange(children, width, None, epoch, components);
                reported.get_or_insert_with(|| CustomLayout::natural_height(&rects));
            }
            Kind::Scroll { content, .. } => content.measure_rows(width, components, epoch),
            Kind::Popup {
                body, width: cap, ..
            } => {
                body.measure_rows(width.min(*cap).saturating_sub(2), components, epoch);
            }
            Kind::Bound { body, .. } => body.measure_rows(width, components, epoch),
            _ => {}
        }
        self.reported_rows
            .store(reported.unwrap_or_default(), Ordering::Release);
    }

    fn children(&self) -> &[Self] {
        match &self.kind {
            Kind::Container { children, .. } | Kind::Layout { children, .. } => children,
            Kind::Scroll { content, .. } => std::slice::from_ref(content),
            Kind::Popup { body, .. } | Kind::Bound { body, .. } => std::slice::from_ref(body),
            _ => &[],
        }
    }

    fn children_mut(&mut self) -> &mut [Self] {
        match &mut self.kind {
            Kind::Container { children, .. } | Kind::Layout { children, .. } => children,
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
}

/// Actions from a widget in the panel. The `id` is the widget's local id.
/// Use [`Panel::route_with_key`] when handling actions from multiple scopes.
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
    key: Option<WidgetKey>,
    mount: u64,
}

impl ComponentAddress {
    /// The local id, or an empty string for the panel itself.
    pub fn id(&self) -> &str {
        self.key.as_ref().map_or("", WidgetKey::local_id)
    }

    /// The full key of the mounted widget. The panel itself has no key.
    pub fn key(&self) -> Option<&WidgetKey> {
        self.key.as_ref()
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
    custom: Option<Box<Mounted>>,
    /// The nearest focus group the control sits in, when it is mounted under one.
    group: Option<String>,
    /// The measurement epoch and width a scroll region laid its content out at.
    measured_at: Option<(u64, u16)>,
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
            custom: None,
            group: None,
            measured_at: None,
        }
    }
}

#[derive(Clone, Copy)]
struct Bounds {
    x: u16,
    // A logical row can exceed i64::MAX and scroll upward before clipping.
    y: i128,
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
        usize::try_from(i128::from(clip.y).saturating_sub(self.y)).unwrap_or_default()
    }
}

fn reveal_row(offset: usize, row: usize, viewport: usize) -> usize {
    offset
        .min(row)
        .max(row.saturating_add(1).saturating_sub(viewport))
}

fn as_offset(rows: usize) -> i128 {
    rows as i128
}

// Each visible interactive widget records the same rectangle and content offset
// that its painter used. In particular a clipped list never hits invisible rows.
struct Hit {
    key: WidgetKey,
    kind: Interactive,
    rect: Rect,
    content_start: usize,
    viewport: usize,
    content_length: usize,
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
    components: HashMap<WidgetKey, ComponentState>,
    focus_order: Vec<WidgetKey>,
    focus: Option<WidgetKey>,
    focus_group: Option<String>,
    hits: Vec<Hit>,
    theme: Theme,
    capture: Option<ComponentAddress>,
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
            focus_group: None,
            hits: Vec::new(),
            theme: Theme::default(),
            capture: None,
        };
        panel.mount(true);
        panel
    }

    /// Repaint with the new palette without replacing any mounted controls.
    pub fn set_theme(&mut self, theme: Theme) {
        if self.theme != theme {
            self.theme = theme;
            self.invalidation.invalidate();
        }
    }

    pub fn replace(&mut self, root: Widget) {
        self.root = root;
        self.hits.clear();
        self.invalidation.begin_frame();
        self.mount(true);
    }

    /// Wait for a binding, theme or mounted control to request a frame.
    /// Draw once before waiting again. Multiple writes may coalesce.
    pub async fn changed(&self) {
        self.invalidation.changed().await;
    }

    fn mount(&mut self, replaced: bool) -> bool {
        let changed = self.mount_tree(replaced);
        if changed {
            self.invalidation.bump_measure();
        }
        changed
    }

    fn mount_tree(&mut self, replaced: bool) -> bool {
        // What a walk carries between widgets: the invalidation it refreshes
        // bindings against and the per-panel state it fills.
        struct Walk<'a> {
            invalidation: &'a Arc<Invalidation>,
            order: &'a mut Vec<WidgetKey>,
            states: &'a mut HashMap<WidgetKey, ComponentState>,
            visited: &'a mut HashSet<WidgetKey>,
        }

        fn visit(
            widget: &mut Widget,
            mut replaced: bool,
            walk: &mut Walk<'_>,
            path: &mut Vec<usize>,
            scope: &mut Vec<String>,
            group: Option<&str>,
        ) -> bool {
            let group = widget
                .focus_group
                .clone()
                .or_else(|| group.map(str::to_owned));
            if let Kind::Bound { refresh, body } = &mut widget.kind
                && let Some(next) = refresh(walk.invalidation)
            {
                **body = next;
                replaced = true;
            }
            let outer_scope = scope.len();
            scope.extend_from_slice(&widget.key_scope);
            if let Some((key, kind)) = widget.scoped_interactive(scope) {
                assert!(
                    !key.local_id().is_empty(),
                    "panel component id must be non-empty"
                );
                assert!(
                    walk.visited.insert(key.clone()),
                    "duplicate panel component key: {:?}",
                    key.segments(),
                );
                walk.order.push(key.clone());
                let state = walk
                    .states
                    .entry(key.clone())
                    .or_insert_with(|| ComponentState::new(kind));
                if state.kind != kind {
                    *state = ComponentState::new(kind);
                }
                state.path.clone_from(path);
                state.group.clone_from(&group);
                if replaced && kind == Interactive::List {
                    state.follow_selection = true;
                }
            }
            if let Kind::Custom { key, pending, .. } = &mut widget.kind
                && let Some(control) = pending.take()
            {
                let slot = &mut walk.states.get_mut(key).expect("mounted control").custom;
                if let Some(mounted) = slot {
                    mounted.update(control);
                } else {
                    *slot = Some(Box::new(Mounted::new(control, walk.invalidation)));
                }
            }
            let mut changed = replaced;
            for (index, child) in widget.children_mut().iter_mut().enumerate() {
                path.push(index);
                changed |= visit(child, replaced, walk, path, scope, group.as_deref());
                path.pop();
            }
            scope.truncate(outer_scope);
            if changed && let Kind::Container { spacing, .. } = &mut widget.kind {
                spacing.invalidate();
            }
            changed
        }

        self.focus_order.clear();
        let mut visited = HashSet::new();
        let mut walk = Walk {
            invalidation: &self.invalidation,
            order: &mut self.focus_order,
            states: &mut self.components,
            visited: &mut visited,
        };
        let changed = visit(
            &mut self.root,
            replaced,
            &mut walk,
            &mut Vec::new(),
            &mut Vec::new(),
            None,
        );
        self.components.retain(|id, _| visited.contains(id));
        if self.focus.as_ref().is_none_or(|id| !visited.contains(id)) {
            self.focus.clone_from(&self.focus_order.first().cloned());
        }
        changed
    }

    /// Focus a widget whose id has no enclosing key scope.
    pub fn focus(&mut self, id: &str) -> bool {
        self.focus_key(&WidgetKey::from_segments([id]))
    }

    /// Focus the widget with this full key, including any scopes.
    pub fn focus_key(&mut self, key: &WidgetKey) -> bool {
        if !self.components.contains_key(key) {
            return false;
        }
        self.focus = Some(key.clone());
        self.follow_focus();
        true
    }

    // A wheel gesture detaches the viewport until the user moves focus or
    // navigates the list. Only enclosing scroll regions should follow it.
    fn follow_focus(&mut self) {
        let Some(id) = &self.focus else { return };
        let path = self.components[id].path.clone();
        let mut widget = &self.root;
        for index in path {
            if let Kind::Scroll { key, .. } = &widget.kind {
                self.components
                    .get_mut(key)
                    .expect("mounted scroll")
                    .follow_selection = true;
            }
            widget = &widget.children()[index];
        }
    }

    /// The local id of the visible focused widget. Use [`Panel::focused_key`]
    /// to distinguish widgets with the same id in different scopes.
    pub fn focused(&self) -> Option<&str> {
        self.focused_key().map(WidgetKey::local_id)
    }

    /// The full key of the visible focused widget.
    pub fn focused_key(&self) -> Option<&WidgetKey> {
        self.focus
            .as_ref()
            .filter(|key| self.components[*key].visible)
    }

    /// Reads the mounted input at focus so hosts can route a clipboard action.
    pub fn focused_input(&self) -> Option<(ComponentAddress, &str)> {
        let key = self.focused_key()?;
        let state = self.components.get(key)?;
        let Kind::Input { value, .. } = &self.root.find(&state.path).kind else {
            return None;
        };
        Some((self.address_key(key)?, value))
    }

    /// Read the selection model when a mounted list is drawn by an application adapter.
    pub fn list_selection(&self, id: &str) -> Option<ListSelection> {
        self.list_selection_key(&WidgetKey::from_segments([id]))
    }

    /// Read the selection model by full widget key.
    pub fn list_selection_key(&self, key: &WidgetKey) -> Option<ListSelection> {
        let state = self.components.get(key)?;
        match &self.root.find(&state.path).kind {
            Kind::List {
                selected, items, ..
            } => Some(ListSelection::new(*selected, items.len())),
            _ => None,
        }
    }

    /// Apply a hit from an application adapter's painted list rows.
    pub fn select_list(&mut self, id: &str, index: usize) -> bool {
        self.select_list_key(&WidgetKey::from_segments([id]), index)
    }

    /// Apply a hit from an application adapter by full widget key.
    pub fn select_list_key(&mut self, key: &WidgetKey, index: usize) -> bool {
        let Some(state) = self.components.get_mut(key) else {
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
        if self.focus.as_ref() == Some(key) {
            self.follow_focus();
        }
        true
    }

    /// Address of the panel for work associated with the whole view.
    pub fn root_address(&self) -> ComponentAddress {
        ComponentAddress {
            key: None,
            mount: self.mount_id,
        }
    }

    pub fn address(&self, id: &str) -> Option<ComponentAddress> {
        self.address_key(&WidgetKey::from_segments([id]))
    }

    /// Address the mount identified by a full widget key.
    pub fn address_key(&self, key: &WidgetKey) -> Option<ComponentAddress> {
        let state = self.components.get(key)?;
        Some(ComponentAddress {
            key: Some(key.clone()),
            mount: state.mount,
        })
    }

    pub fn accepts(&self, address: &ComponentAddress) -> bool {
        let Some(key) = address.key() else {
            return address.mount == self.mount_id;
        };
        self.components
            .get(key)
            .is_some_and(|state| state.mount == address.mount)
    }

    pub fn deliver<T>(&self, address: ComponentAddress, value: T) -> Option<ComponentResult<T>> {
        self.accepts(&address)
            .then_some(ComponentResult { address, value })
    }

    pub fn draw(&mut self, frame: &mut Frame<'_>, area: Rect) {
        self.draw_active(frame, area, true);
    }

    /// Inactive panels retain their current focus but do not paint a caret.
    pub fn draw_active(&mut self, frame: &mut Frame<'_>, area: Rect, active: bool) {
        self.draw_active_with(frame, area, active, |_, _, _| {});
    }

    /// Draw the tree, lending each visible surface's clipped rectangle to the
    /// application in paint order. The callback must draw inside that rectangle.
    pub fn draw_with(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        surface: impl FnMut(&str, Rect, &mut Frame<'_>),
    ) {
        self.draw_active_with(frame, area, true, surface);
    }

    pub fn draw_active_with(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        active: bool,
        mut surface: impl FnMut(&str, Rect, &mut Frame<'_>),
    ) {
        if self.invalidation.begin_frame() {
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
            focus: self.focus.as_ref().filter(|_| active),
            theme: &self.theme,
            components: &mut self.components,
            hits: &mut self.hits,
            measure_epoch: self.invalidation.measure_epoch(),
        };
        painter.paint(
            &self.root,
            Bounds::from_rect(area),
            area,
            PaintStyle {
                text: self.theme.style(Role::Text),
                highlight: None,
            },
        );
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
        self.route_with_key(event).0
    }

    /// Route input once and report the full widget key alongside any change,
    /// selection or submission event. A custom control's action is attributed
    /// to the control that returned it, including on an unfocused mouse hit.
    pub fn route_with_key(&mut self, event: &Event) -> (Dispatch, Option<WidgetKey>) {
        let (dispatch, source) = match event {
            Event::Mouse(mouse) => self.mouse(*mouse),
            _ => {
                let source = self.focus.clone();
                (self.keyboard(event), source)
            }
        };
        let source = match dispatch {
            Dispatch::Event(
                PanelEvent::Changed { .. }
                | PanelEvent::Selected { .. }
                | PanelEvent::Submitted { .. },
            ) => source,
            _ => None,
        };
        (dispatch, source)
    }

    fn keyboard(&mut self, event: &Event) -> Dispatch {
        let key = match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => Some(*key),
            Event::Paste(_) => None,
            _ => return Dispatch::Ignored,
        };
        if let Some(key) = key
            && matches!(key.code, KeyCode::Tab | KeyCode::BackTab)
            && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT)
        {
            // A control that offers this key to its own list keeps it, so Tab
            // accepts a candidate instead of leaving the control.
            if self.focused_control_captures(&key) {
                return self.route_to_focused(event);
            }
            let backward =
                key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT);
            return if self.step_focus(backward) {
                Dispatch::Handled
            } else {
                Dispatch::Ignored
            };
        }
        let focused = self.route_to_focused(event);
        if focused != Dispatch::Ignored {
            return focused;
        }
        if let Some(key) = key {
            // Custom controls can bind modified keys. Built-in controls leave
            // them for the host except when entering shifted text.
            if !key.modifiers.is_empty()
                && !(key.modifiers == KeyModifiers::SHIFT && matches!(key.code, KeyCode::Char(_)))
            {
                return Dispatch::Ignored;
            }
            if key.code == KeyCode::Esc {
                return Dispatch::Event(PanelEvent::Cancel);
            }
        }
        let Some(source) = self.focus.as_ref() else {
            return Dispatch::Ignored;
        };
        let target = self.hits.iter().find(|hit| &hit.key == source);
        let state = self.components.get_mut(source).expect("mounted focus");
        if !state.visible {
            return Dispatch::Ignored;
        }
        let widget = self.root.find_mut(&state.path);
        match &mut widget.kind {
            Kind::Input { value, .. } => {
                if key.is_some_and(|key| key.code == KeyCode::Enter) {
                    return Dispatch::Event(PanelEvent::Submitted {
                        id: source.local_id().to_owned(),
                        value: value.clone(),
                    });
                }
                match edit_input(value, &mut state.cursor, event) {
                    Edit::Changed => Dispatch::Event(PanelEvent::Changed {
                        id: source.local_id().to_owned(),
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
                        id: source.local_id().to_owned(),
                        value: item.id.clone(),
                    });
                }
                let Some(next) = selection.moved(key.code, target.map_or(1, |hit| hit.viewport))
                else {
                    return Dispatch::Ignored;
                };
                state.follow_selection = true;
                if next == *selected {
                    self.follow_focus();
                    return Dispatch::Handled;
                }
                *selected = next;
                let event = PanelEvent::Selected {
                    id: source.local_id().to_owned(),
                    index: next,
                    item: items[next].id.clone(),
                };
                self.follow_focus();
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

    /// Whether the focused custom control asked to see `key` before the panel
    /// handles it. Built-in controls never do.
    fn focused_control_captures(&self, key: &KeyEvent) -> bool {
        let Some(source) = self.focus.as_ref() else {
            return false;
        };
        self.components
            .get(source)
            .filter(|state| state.visible)
            .and_then(|state| state.custom.as_ref())
            .is_some_and(|mounted| mounted.captures_key(key))
    }

    /// Route one event to the focused custom control, if it is visible.
    fn route_to_focused(&mut self, event: &Event) -> Dispatch {
        let Some(source) = self.focus.as_ref() else {
            return Dispatch::Ignored;
        };
        let Some(state) = self
            .components
            .get_mut(source)
            .filter(|state| state.visible)
        else {
            return Dispatch::Ignored;
        };
        let Some(mounted) = state.custom.as_mut() else {
            return Dispatch::Ignored;
        };
        mounted.event(source.local_id(), true, event)
    }

    /// Cycle Tab through the controls of `group` only.
    ///
    /// `None` restores the whole panel. A focus outside the group moves to its
    /// first visible control; a name no control belongs to leaves the focus
    /// alone and keeps Tab cycling the panel, so a stale name cannot trap the
    /// keys.
    pub fn set_focus_group(&mut self, group: Option<&str>) {
        self.focus_group = group.map(str::to_owned);
        let member = self
            .focus_order
            .iter()
            .find(|id| self.in_focus_group(id))
            .cloned();
        if let Some(member) = member
            && self
                .focus
                .as_ref()
                .is_none_or(|id| !self.in_focus_group(id))
        {
            self.focus = Some(member);
            self.follow_focus();
        }
    }

    fn in_focus_group(&self, key: &WidgetKey) -> bool {
        let Some(group) = self.focus_group.as_deref() else {
            return true;
        };
        self.components
            .get(key)
            .and_then(|state| state.group.as_deref())
            == Some(group)
    }

    fn step_focus(&mut self, backward: bool) -> bool {
        let in_group: Vec<WidgetKey> = self
            .focus_order
            .iter()
            .filter(|id| self.in_focus_group(id))
            .cloned()
            .collect();
        // A group with no visible member keeps the whole panel cycling.
        let order = if self.focus_group.is_some() && !in_group.is_empty() {
            in_group
        } else {
            self.focus_order.clone()
        };
        if order.is_empty() {
            return false;
        }
        let current = order.iter().position(|id| self.focus.as_ref() == Some(id));
        let mut index = current.unwrap_or(if backward { 0 } else { order.len() - 1 });
        for _ in 0..order.len() {
            index = if backward {
                index.checked_sub(1).unwrap_or(order.len() - 1)
            } else {
                (index + 1) % order.len()
            };
            let id = &order[index];
            if self.components[id].visible {
                self.focus = Some(id.clone());
                self.follow_focus();
                return true;
            }
        }
        false
    }

    fn mouse(&mut self, mouse: MouseEvent) -> (Dispatch, Option<WidgetKey>) {
        let down = matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left));
        let up = matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left));
        if down {
            self.capture = None;
        }
        let captured = self.capture.as_ref().and_then(|addr| {
            let key = addr.key()?;
            // A retained mount can be clipped or its hits cleared by replace.
            (self.accepts(addr)
                && (up || matches!(mouse.kind, MouseEventKind::Drag(MouseButton::Left)))
                && self.hits.iter().any(|hit| &hit.key == key))
            .then_some(key.clone())
        });
        let custom = captured.or_else(|| {
            self.hits
                .iter()
                .rev()
                .find(|h| h.contains(mouse))
                .filter(|h| matches!(h.kind, Interactive::Custom(_)))
                .map(|h| h.key.clone())
        });
        if up {
            self.capture = None;
        }
        if let Some(key) = custom {
            if down {
                self.focus_key(&key);
            }
            let state = self.components.get_mut(&key).expect("mounted control");
            let result = state.custom.as_mut().expect("custom mount").event(
                key.local_id(),
                self.focus.as_ref() == Some(&key),
                &Event::Mouse(mouse),
            );
            if down {
                if result == Dispatch::Ignored {
                    return (Dispatch::Handled, None);
                }
                self.capture = self.address_key(&key);
            }
            if result != Dispatch::Ignored {
                return (result, Some(key));
            }
        }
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
            return (Dispatch::Ignored, None);
        };
        let state = self.components.get_mut(&target.key).expect("mounted hit");
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                state.offset = state.offset.saturating_sub(3);
                state.follow_selection = false;
                return (Dispatch::Handled, None);
            }
            MouseEventKind::ScrollDown => {
                state.offset = state.offset.saturating_add(3).min(target.scroll_limit());
                state.follow_selection = false;
                return (Dispatch::Handled, None);
            }
            _ => {}
        }
        let key = target.key.clone();
        self.focus = Some(key.clone());
        let result = match &mut self.root.find_mut(&state.path).kind {
            Kind::List {
                selected, items, ..
            } => {
                let index = target.content_start + usize::from(mouse.row - target.rect.y);
                let Some(item) = items.get(index) else {
                    return (Dispatch::Handled, None);
                };
                *selected = index;
                state.follow_selection = true;
                Dispatch::Event(PanelEvent::Selected {
                    id: key.local_id().to_owned(),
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
        };
        self.follow_focus();
        (result, Some(key))
    }
}

#[derive(Clone, Copy)]
struct PaintStyle {
    text: Style,
    highlight: Option<Style>,
}

struct Painter<'a, 'frame> {
    frame: &'a mut Frame<'frame>,
    surface: &'a mut dyn FnMut(&str, Rect, &mut Frame<'_>),
    focus: Option<&'a WidgetKey>,
    theme: &'a Theme,
    components: &'a mut HashMap<WidgetKey, ComponentState>,
    hits: &'a mut Vec<Hit>,
    measure_epoch: u64,
}

impl Painter<'_, '_> {
    fn paint(&mut self, widget: &Widget, bounds: Bounds, clip: Rect, inherited: PaintStyle) {
        let bounds = widget.limit_bounds(bounds);
        let rect = bounds.clip(clip);
        if rect.is_empty() {
            return;
        }
        let mut style = inherited.text.patch(self.theme.style(widget.role));
        if widget.key().is_some_and(|key| self.focus == Some(key)) {
            style = style.patch(self.theme.style(Role::Focus));
        }
        let style = style.patch(widget.style);
        let child_style = PaintStyle {
            text: style,
            highlight: widget
                .highlight
                .map(|local| inherited.highlight.unwrap_or_default().patch(local))
                .or(inherited.highlight),
        };
        let highlight = child_style
            .highlight
            .unwrap_or_else(|| self.theme.style(Role::Selection));
        if !matches!(widget.kind, Kind::Popup { .. }) {
            self.frame.buffer_mut().set_style(rect, style);
        }
        match &widget.kind {
            Kind::Custom { key, kind, .. } => {
                let state = self.components.get_mut(key).expect("mounted control");
                state.visible = true;
                self.hits.push(Hit {
                    key: key.clone(),
                    kind: *kind,
                    rect,
                    content_start: 0,
                    viewport: rect.height.into(),
                    content_length: 0,
                });
                state.custom.as_mut().expect("custom mount").render(
                    self.frame,
                    ComponentContext {
                        id: key.local_id(),
                        area: rect,
                        content_offset: bounds.rows_hidden_above(rect),
                        style,
                        highlight,
                        focused: self.focus == Some(key),
                    },
                    bounds.height,
                );
            }
            Kind::Surface(name) => (self.surface)(name, rect, self.frame),
            Kind::Bound { body, .. } => self.paint(body, bounds, rect, child_style),
            Kind::Text(text) => {
                let start = bounds.rows_hidden_above(rect);
                let row_style = style.patch(text.style);
                if widget.wrap {
                    let width = usize::from(bounds.width.max(1));
                    let rows: Vec<Line<'static>> = text
                        .lines
                        .iter()
                        .flat_map(|line| wrap_line(line, width))
                        .collect();
                    for (row, line) in (rect.y..rect.bottom()).zip(rows.iter().skip(start)) {
                        self.line(rect, row, line, row_style);
                    }
                } else {
                    for (row, line) in (rect.y..rect.bottom()).zip(text.lines.iter().skip(start)) {
                        self.line(rect, row, line, row_style);
                    }
                }
            }
            Kind::Container {
                direction,
                children,
                spacing,
            } => {
                if !bounds.intrinsic && spacing.measures_cross_axis(*direction) {
                    spacing.measure_children(
                        *direction,
                        children,
                        bounds.width,
                        self.components,
                        self.measure_epoch,
                    );
                }
                for (child, region) in children
                    .iter()
                    .zip(spacing.layout(*direction, children, bounds))
                {
                    self.paint(child, region, rect, child_style);
                }
            }
            Kind::Layout { children, layout } => {
                let placements = layout.arrange(
                    children,
                    bounds.width,
                    (!bounds.intrinsic).then_some(bounds.height),
                    self.measure_epoch,
                    self.components,
                );
                for (child, placement) in children.iter().zip(placements.iter()) {
                    self.paint(child, placement.in_bounds(bounds), rect, child_style);
                }
            }
            Kind::Input {
                key,
                value,
                placeholder,
            } => {
                let state = self.components.get_mut(key).expect("mounted input");
                state.visible = true;
                let cursor = input_cursor(value, state.cursor);
                let focused = self.focus == Some(key);
                let start = if focused {
                    visible_start(value, cursor, rect.width.into())
                } else {
                    0
                };
                // A foreground-only highlight renders a space cursor invisibly at end-of-line or
                // in an empty input; force reverse video unless an explicit background is present.
                let cursor_style = if matches!(highlight.bg, None | Some(Color::Reset))
                    && !highlight.add_modifier.contains(Modifier::REVERSED)
                {
                    highlight.add_modifier(Modifier::REVERSED)
                } else {
                    highlight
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
                    key: key.clone(),
                    kind: Interactive::Input,
                    rect,
                    content_start: start,
                    viewport: 1,
                    content_length: 1,
                });
                self.line(rect, rect.y, &line, style);
            }
            Kind::List {
                key,
                items,
                selected,
            } => {
                let state = self.components.get_mut(key).expect("mounted list");
                state.visible = true;
                let viewport = usize::from(rect.height);
                let own_viewport = bounds.height.min(items.len()).max(viewport);
                let limit = items.len().saturating_sub(own_viewport);
                if state.follow_selection {
                    state.offset = reveal_row(state.offset, *selected, own_viewport);
                }
                state.offset = state.offset.min(limit);
                let start = state.offset.saturating_add(bounds.rows_hidden_above(rect));
                self.hits.push(Hit {
                    key: key.clone(),
                    kind: Interactive::List,
                    rect,
                    content_start: start,
                    viewport,
                    content_length: limit.saturating_add(viewport),
                });
                let selection = ListSelection::new(*selected, items.len());
                for (index, (row, item)) in (rect.y..rect.bottom())
                    .zip(items.iter().skip(start))
                    .enumerate()
                {
                    let selected = selection.is_selected(start + index);
                    let row_style = if selected {
                        style.patch(highlight)
                    } else {
                        style
                    };
                    self.line(rect, row, &item.label, row_style);
                }
            }
            Kind::Scroll { key, content } => {
                let viewport = usize::from(rect.height);
                // Measure before the scroll bounds and every intrinsic row
                // below them are computed, and only when the tree or the width
                // changed since the rows in the widgets were measured.
                let measured_at = self.components.get(key).and_then(|state| state.measured_at);
                if measured_at != Some((self.measure_epoch, rect.width)) {
                    content.measure_rows(rect.width, self.components, self.measure_epoch);
                    if let Some(state) = self.components.get_mut(key) {
                        state.measured_at = Some((self.measure_epoch, rect.width));
                    }
                }
                let content_height = content.natural_height().max(viewport);
                let mut content_bounds = Bounds {
                    y: 0,
                    height: content_height,
                    intrinsic: true,
                    ..Bounds::from_rect(rect)
                };
                let scroll = &self.components[key];
                let mut offset = scroll.offset.min(content_height - viewport);
                if scroll.follow_selection
                    && let Some(focus) = self.focus
                    && let Some((0, path)) = self.components[focus]
                        .path
                        .strip_prefix(scroll.path.as_slice())
                        .and_then(|path| path.split_first())
                    && let Some(row) =
                        content.focus_row(path, content_bounds, &self.components[focus])
                {
                    offset = reveal_row(offset, row, viewport);
                }
                let state = self.components.get_mut(key).expect("mounted scroll");
                state.visible = true;
                state.offset = offset;
                self.hits.push(Hit {
                    key: key.clone(),
                    kind: Interactive::Scroll,
                    rect,
                    content_start: offset,
                    viewport,
                    content_length: content_height,
                });
                content_bounds.y = i128::from(rect.y) - as_offset(offset);
                self.paint(content, content_bounds, rect, child_style);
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
                    fg: inherited.text.fg,
                    ..style
                };
                let border = inherited
                    .text
                    .patch(self.theme.style(Role::Border))
                    .patch(widget.style);
                let block = Block::bordered()
                    .title(title.clone())
                    .style(body_style)
                    .border_style(border)
                    .title_style(border);
                let inside = block.inner(popup);
                self.frame.render_widget(Clear, popup);
                self.frame.render_widget(block, popup);
                self.paint(
                    body,
                    Bounds::from_rect(inside),
                    inside,
                    PaintStyle {
                        text: body_style,
                        ..child_style
                    },
                );
            }
        }
    }

    fn line(&mut self, rect: Rect, row: u16, line: &Line<'_>, style: Style) {
        let area = Rect::new(rect.x, row, rect.width, 1);
        self.frame.buffer_mut().set_style(area, style);
        self.frame.render_widget(line, area);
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

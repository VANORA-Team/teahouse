//! Stateful controls hosted by a panel.

use crossterm::event::{Event, KeyEvent};
use ratatui::{Frame, layout::Rect, style::Style};
use std::{
    any::{Any, TypeId},
    sync::{Arc, Weak},
};

use super::{Dispatch, Interactive, Invalidation, Kind, Panel, Widget, WidgetKey};

/// The visible cells and resolved styles of a mounted control. Mouse events
/// use absolute coordinates in the same terminal as `area`.
#[derive(Clone, Copy)]
pub struct ComponentContext<'a> {
    /// The control's local id. The panel associates input actions with the full widget key.
    pub id: &'a str,
    /// The part of the control that is on screen. A control taller than a
    /// scrolling viewport is clipped to the rows it can paint.
    pub area: Rect,
    /// The row within the control that `area.y` shows, which is how many rows
    /// a scrolling viewport hid above it.
    pub content_offset: usize,
    pub focused: bool,
    pub style: Style,
    pub highlight: Style,
}

impl ComponentContext<'_> {
    /// The row of this control that `screen_row` points at.
    pub fn content_row(&self, screen_row: u16) -> usize {
        self.content_offset
            .saturating_add(usize::from(screen_row.saturating_sub(self.area.y)))
    }
}

/// A worker may keep this handle. Removing the control retires its handle.
#[derive(Clone)]
pub struct ComponentWake(Weak<MountToken>);

struct MountToken(Arc<Invalidation>);

impl ComponentWake {
    /// Request a frame, returning false if this mount has ended.
    pub fn invalidate(&self) -> bool {
        let Some(panel) = self.0.upgrade() else {
            return false;
        };
        panel.0.invalidate();
        true
    }

    /// Report that the rows this control needs changed, so the surrounding
    /// layout can measure it again on the next frame.
    pub fn remeasure(&self) -> bool {
        let Some(panel) = self.0.upgrade() else {
            return false;
        };
        panel.0.remeasure();
        true
    }
}

/// A retained control. Its identity is the combination of widget key and Rust
/// type. A parent rebuild preserves the instance and offers it the new spec.
pub trait Component: Any + Send + Sync {
    fn mounted(&mut self, _wake: ComponentWake) {}
    /// By default an existing control keeps its local state. Implement this to
    /// adopt new configuration from the replacement of the same concrete type.
    fn update(&mut self, _next: Box<dyn Component>) {}
    /// Report the rows this control needs at `width`, or `None` to keep the
    /// one-row default. Layouts that use measured heights ask before placing
    /// the control so it can reserve the rows it needs to paint at `width`.
    fn measure(&mut self, _width: u16) -> Option<u16> {
        None
    }

    /// Report a key this control takes before the panel's own Tab navigation.
    ///
    /// A control offering completions returns true for Tab while its list is
    /// open, so Tab accepts a candidate instead of leaving the control. The
    /// key then reaches [`Component::event`], which owns it: returning
    /// [`Dispatch::Ignored`] keeps focus where it is rather than resuming the
    /// panel's cycle. The default leaves every key to the panel.
    fn captures_key(&self, _key: &KeyEvent) -> bool {
        false
    }
    /// Receive the full height in rows before painting. A scrolling parent
    /// can clip the visible area while the control keeps its own viewport.
    fn set_allocated_height(&mut self, _height: usize) {}

    fn render(&mut self, frame: &mut Frame<'_>, cx: &ComponentContext<'_>);
    fn event(&mut self, _event: &Event, _cx: &ComponentContext<'_>) -> Dispatch {
        Dispatch::Ignored
    }
    fn unmounted(&mut self) {}
}

pub(super) struct Mounted {
    control: Box<dyn Component>,
    subscription: Option<Arc<MountToken>>,
    area: Rect,
    content_offset: usize,
    style: Style,
    highlight: Style,
}

impl Mounted {
    pub(super) fn new(mut control: Box<dyn Component>, panel: &Arc<Invalidation>) -> Self {
        let subscription = Arc::new(MountToken(panel.clone()));
        control.mounted(ComponentWake(Arc::downgrade(&subscription)));
        Self {
            control,
            subscription: Some(subscription),
            area: Rect::default(),
            content_offset: 0,
            style: Style::default(),
            highlight: Style::default(),
        }
    }

    pub(super) fn update(&mut self, next: Box<dyn Component>) {
        self.control.update(next);
    }

    pub(super) fn measure(&mut self, width: u16) -> Option<u16> {
        self.control.measure(width)
    }

    pub(super) fn captures_key(&self, key: &KeyEvent) -> bool {
        self.control.captures_key(key)
    }

    pub(super) fn render(
        &mut self,
        frame: &mut Frame<'_>,
        cx: ComponentContext<'_>,
        allocated_height: usize,
    ) {
        self.area = cx.area;
        self.content_offset = cx.content_offset;
        self.style = cx.style;
        self.highlight = cx.highlight;
        self.control.set_allocated_height(allocated_height);
        self.control.render(frame, &cx);
    }

    pub(super) fn event(&mut self, id: &str, focused: bool, event: &Event) -> Dispatch {
        self.control.event(
            event,
            &ComponentContext {
                id,
                focused,
                area: self.area,
                content_offset: self.content_offset,
                style: self.style,
                highlight: self.highlight,
            },
        )
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        self.subscription = None;
        self.control.unmounted();
    }
}

impl Widget {
    /// Mount a focusable custom control. Implement [`Component::measure`] or
    /// use [`Widget::rows_for`] to reserve rows based on the control's width.
    pub fn component<C: Component>(id: impl Into<String>, control: C) -> Self {
        Self::new(Kind::Custom {
            key: WidgetKey::from_segments([id]),
            kind: Interactive::Custom(TypeId::of::<C>()),
            pending: Some(Box::new(control)),
        })
    }
}

impl Panel {
    pub fn component<C: Component>(&self, id: &str) -> Option<&C> {
        self.component_key(&WidgetKey::from_segments([id]))
    }

    /// Access the retained instance by full widget key and type.
    pub fn component_key<C: Component>(&self, key: &WidgetKey) -> Option<&C> {
        let mounted = self.components.get(key)?.custom.as_ref()?;
        (mounted.control.as_ref() as &dyn Any).downcast_ref()
    }

    /// Request a repaint and access the current instance by id and type.
    pub fn component_mut<C: Component>(&mut self, id: &str) -> Option<&mut C> {
        self.component_mut_key(&WidgetKey::from_segments([id]))
    }

    /// Request a repaint and access the current instance by full key and type.
    pub fn component_mut_key<C: Component>(&mut self, key: &WidgetKey) -> Option<&mut C> {
        let mounted = self.components.get_mut(key)?.custom.as_mut()?;
        let control = (mounted.control.as_mut() as &mut dyn Any).downcast_mut()?;
        self.invalidation.invalidate();
        Some(control)
    }
}

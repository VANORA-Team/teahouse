//! Stateful controls hosted by a panel.

use crossterm::event::Event;
use ratatui::{Frame, layout::Rect, style::Style};
use std::{
    any::{Any, TypeId},
    sync::{Arc, Weak},
};

use super::{Dispatch, Interactive, Invalidation, Kind, Panel, Widget};

/// The visible cells and resolved styles of a mounted control. Mouse events
/// use absolute coordinates in the same terminal as `area`.
#[derive(Clone, Copy)]
pub struct ComponentContext<'a> {
    pub id: &'a str,
    pub area: Rect,
    pub focused: bool,
    pub style: Style,
    pub highlight: Style,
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
}

/// A retained control. Its identity is the combination of widget id and Rust
/// type. A parent rebuild preserves the instance and offers it the new spec.
pub trait Component: Any + Send + Sync {
    fn mounted(&mut self, _wake: ComponentWake) {}
    /// By default an existing control keeps its local state. Implement this to
    /// adopt new configuration from the replacement of the same concrete type.
    fn update(&mut self, _next: Box<dyn Component>) {}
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
            style: Style::default(),
            highlight: Style::default(),
        }
    }

    pub(super) fn update(&mut self, next: Box<dyn Component>) {
        self.control.update(next);
    }

    pub(super) fn render(&mut self, frame: &mut Frame<'_>, cx: ComponentContext<'_>) {
        self.area = cx.area;
        self.style = cx.style;
        self.highlight = cx.highlight;
        self.control.render(frame, &cx);
    }

    pub(super) fn event(&mut self, id: &str, focused: bool, event: &Event) -> Dispatch {
        self.control.event(
            event,
            &ComponentContext {
                id,
                focused,
                area: self.area,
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
    /// Mount a focusable custom control. In a scrolling document use `length`
    /// or `min_height` to reserve more than one row for its viewport.
    pub fn component<C: Component>(id: impl Into<String>, control: C) -> Self {
        Self::new(Kind::Custom {
            id: id.into(),
            kind: Interactive::Custom(TypeId::of::<C>()),
            pending: Some(Box::new(control)),
        })
    }
}

impl Panel {
    pub fn component<C: Component>(&self, id: &str) -> Option<&C> {
        let mounted = self.components.get(id)?.custom.as_ref()?;
        (mounted.control.as_ref() as &dyn Any).downcast_ref()
    }

    /// Request a repaint and access the current instance by id and type.
    pub fn component_mut<C: Component>(&mut self, id: &str) -> Option<&mut C> {
        let mounted = self.components.get_mut(id)?.custom.as_mut()?;
        let control = (mounted.control.as_mut() as &mut dyn Any).downcast_mut()?;
        self.invalidation.invalidate();
        Some(control)
    }
}

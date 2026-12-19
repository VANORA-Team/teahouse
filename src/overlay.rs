//! A stack of independently mounted panels sharing one terminal region.
//!
//! ```
//! use teahouse::{Panel, Widget, overlay::{Overlay, OverlayStack}};
//!
//! let mut stack = OverlayStack::new(Panel::new(Widget::input("draft", "")));
//! let dialog = Panel::new(Widget::input("name", ""));
//! stack.push(dialog, Overlay::Modal, 32, 3);
//! let saved = Panel::new(Widget::text("Saved"));
//! let toast = stack.push(saved, Overlay::Toast, 5, 1);
//! // Remove the notification on the application's own schedule.
//! stack.remove(toast);
//! ```
//!
//! Call [`OverlayStack::draw`] after structural changes, input and resizes.
//! Wait on [`OverlayStack::changed`] alongside terminal events when idle.

use std::{future::poll_fn, task::Poll};

use crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::{Frame, layout::Rect, widgets::Clear};

use crate::{Dispatch, Panel, PanelEvent};

/// Placement and input policy. Anchors use absolute terminal coordinates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Overlay {
    /// Center the panel and block all input to lower panels.
    Modal,
    /// Take keyboard focus. Mouse events outside the panel pass through.
    Popover(Rect),
    /// Show information near an anchor without taking keyboard or mouse input.
    Tooltip(Rect),
    /// Show a passive notification at the bottom right.
    Toast,
}

impl Overlay {
    fn interactive(self) -> bool {
        matches!(self, Self::Modal | Self::Popover(_))
    }

    fn place(self, area: Rect, width: u16, height: u16) -> Rect {
        let width = width.min(area.width);
        let height = height.min(area.height);
        let max_x = area.right() - width;
        let max_y = area.bottom() - height;
        let (x, y) = match self {
            Self::Modal => (
                area.x + (area.width - width) / 2,
                area.y + (area.height - height) / 2,
            ),
            Self::Toast => (max_x, max_y),
            Self::Popover(anchor) | Self::Tooltip(anchor) => {
                // Prefer below, flip above at the bottom edge, then clamp to the viewport.
                let y = if anchor.bottom() <= max_y {
                    anchor.bottom()
                } else {
                    anchor.y.saturating_sub(height)
                };
                (anchor.x.clamp(area.x, max_x), y.clamp(area.y, max_y))
            }
        };
        Rect::new(x, y, width, height)
    }
}

/// Identifies one push within its stack, even after other layers are removed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OverlayId(usize);

struct Layer {
    id: OverlayId,
    panel: Panel,
    overlay: Overlay,
    width: u16,
    height: u16,
    bounds: Option<Rect>,
}

/// The base and each overlay retain their own mounted controls, focus and caret.
/// Widget ids need only be unique within their panel.
pub struct OverlayStack {
    base: Panel,
    layers: Vec<Layer>,
    next_id: usize,
    capture: Option<OverlayId>,
}

impl OverlayStack {
    pub fn new(base: Panel) -> Self {
        Self {
            base,
            layers: Vec::new(),
            next_id: 1,
            capture: None,
        }
    }

    pub fn base(&self) -> &Panel {
        &self.base
    }

    pub fn base_mut(&mut self) -> &mut Panel {
        &mut self.base
    }

    fn active_index(&self) -> Option<usize> {
        self.layers
            .iter()
            .rposition(|layer| layer.overlay.interactive())
    }

    /// The top interactive panel, or the base if all overlays are passive.
    pub fn active(&self) -> &Panel {
        self.active_index()
            .map_or(&self.base, |i| &self.layers[i].panel)
    }

    pub fn active_mut(&mut self) -> &mut Panel {
        match self.active_index() {
            Some(i) => &mut self.layers[i].panel,
            None => &mut self.base,
        }
    }

    /// Push a panel with a preferred size in terminal cells. The requested size
    /// is retained when the viewport temporarily shrinks.
    pub fn push(&mut self, panel: Panel, overlay: Overlay, width: u16, height: u16) -> OverlayId {
        let id = OverlayId(self.next_id);
        self.next_id += 1;
        if overlay == Overlay::Modal {
            self.capture = None;
        }
        self.layers.push(Layer {
            id,
            panel,
            overlay,
            width,
            height,
            bounds: None,
        });
        id
    }

    /// Remove a particular layer without disturbing layers above it.
    pub fn remove(&mut self, id: OverlayId) -> Option<Panel> {
        let index = self.layers.iter().position(|layer| layer.id == id)?;
        if self.capture == Some(id) {
            self.capture = None;
        }
        Some(self.layers.remove(index).panel)
    }

    /// Pop the top layer, including a passive layer if present.
    pub fn pop(&mut self) -> Option<Panel> {
        self.remove(self.layers.last()?.id)
    }

    /// The clipped rectangle used for painting and mouse input. Returns `None`
    /// before the layer's first draw and after its removal.
    pub fn bounds(&self, id: OverlayId) -> Option<Rect> {
        self.layers.iter().find(|layer| layer.id == id)?.bounds
    }

    /// Draw back to front. Only the active panel paints focus and a caret.
    pub fn draw(&mut self, frame: &mut Frame<'_>, area: Rect) {
        self.draw_with(frame, area, |_, _, _, _| {});
    }

    /// Draw application-owned surfaces in paint order. The base has no layer id.
    pub fn draw_with(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        mut surface: impl FnMut(Option<OverlayId>, &str, Rect, &mut Frame<'_>),
    ) {
        let area = area.intersection(frame.area());
        let active = self.active_index();
        self.base
            .draw_active_with(frame, area, active.is_none(), |name, rect, f| {
                surface(None, name, rect, f)
            });
        for (index, layer) in self.layers.iter_mut().enumerate() {
            let bounds = layer.overlay.place(area, layer.width, layer.height);
            layer.bounds = Some(bounds);
            frame.render_widget(Clear, bounds);
            layer
                .panel
                .draw_active_with(frame, bounds, active == Some(index), |name, rect, f| {
                    surface(Some(layer.id), name, rect, f)
                });
        }
    }

    /// Route terminal input once. Plain Esc dismisses the top interactive layer
    /// and returns [`Dispatch::Handled`]. With only passive overlays the base
    /// handles Esc normally. A modal also consumes otherwise ignored input.
    /// A popover consumes pointer events routed to it, including over blank cells.
    pub fn route(&mut self, event: &Event) -> Dispatch {
        let result = match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if key.code == KeyCode::Esc
                    && key.modifiers.is_empty()
                    && let Some(index) = self.active_index()
                {
                    // A control that consumes Escape keeps its layer open. The
                    // panel's own cancel still dismisses it as before.
                    let handled = self.active_mut().route(event);
                    if handled != Dispatch::Ignored
                        && !matches!(handled, Dispatch::Event(PanelEvent::Cancel))
                    {
                        return handled;
                    }
                    self.remove(self.layers[index].id);
                    return Dispatch::Handled;
                }
                self.active_mut().route(event)
            }
            Event::Paste(_) => self.active_mut().route(event),
            Event::Mouse(mouse) => {
                // Let a panel finish a captured drag even across a popover edge.
                let captured = match mouse.kind {
                    MouseEventKind::Drag(MouseButton::Left) => self.capture,
                    MouseEventKind::Up(MouseButton::Left) => self.capture.take(),
                    _ => None,
                };
                let target = self.layers.iter_mut().rev().find(|layer| {
                    if let Some(id) = captured {
                        return layer.id == id;
                    }
                    layer.overlay == Overlay::Modal
                        || (layer.overlay.interactive()
                            && layer.bounds.is_some_and(|bounds| {
                                bounds.contains((mouse.column, mouse.row).into())
                            }))
                });
                let (id, panel) = match target {
                    Some(layer) => (Some(layer.id), &mut layer.panel),
                    None => (None, &mut self.base),
                };
                let result = match panel.route(event) {
                    Dispatch::Ignored if id.is_some() => Dispatch::Handled,
                    result => result,
                };
                if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                    self.capture =
                        (result != Dispatch::Ignored).then_some(id.unwrap_or(OverlayId(0)));
                }
                result
            }
            _ => return Dispatch::Ignored,
        };
        if result == Dispatch::Ignored
            && self
                .layers
                .iter()
                .any(|layer| layer.overlay == Overlay::Modal)
        {
            Dispatch::Handled
        } else {
            result
        }
    }

    /// Wait until any mounted panel needs a frame, including the inactive base
    /// and passive layers. Drawing refreshes all pending panels in one pass.
    pub async fn changed(&self) {
        let mut waits: Vec<_> = std::iter::once(&self.base)
            .chain(self.layers.iter().map(|layer| &layer.panel))
            .map(|panel| Box::pin(panel.changed()))
            .collect();
        poll_fn(|cx| {
            if waits
                .iter_mut()
                .any(|wait| wait.as_mut().poll(cx).is_ready())
            {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::{
        pin::pin,
        task::{Context, Waker},
    };

    use crossterm::event::{KeyEvent, KeyModifiers, MouseEvent};
    use ratatui::{Terminal, backend::TestBackend, style::Modifier};

    use super::*;
    use crate::{ListItem, PanelEvent, Signal, Widget};

    fn draw(stack: &mut OverlayStack, area: Rect) -> Terminal<TestBackend> {
        let mut screen = Terminal::new(TestBackend::new(20, 8)).unwrap();
        screen.draw(|frame| stack.draw(frame, area)).unwrap();
        screen
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn click(column: u16, row: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    #[test]
    fn escape_skips_notifications_and_restores_each_editor_at_its_caret() {
        let mut stack = OverlayStack::new(Panel::new(Widget::column(vec![
            Widget::input("first", ""),
            Widget::input("draft", "ab"),
        ])));
        let area = Rect::new(0, 0, 20, 8);
        assert_eq!(stack.route(&key(KeyCode::Tab)), Dispatch::Handled);
        assert_eq!(stack.route(&key(KeyCode::Left)), Dispatch::Handled);
        stack.push(
            Panel::new(Widget::input("name", "cd")),
            Overlay::Modal,
            8,
            2,
        );
        assert_eq!(stack.route(&key(KeyCode::Home)), Dispatch::Handled);
        stack.push(
            Panel::new(Widget::input("reply", "")),
            Overlay::Popover(Rect::new(0, 4, 1, 1)),
            5,
            1,
        );
        let toast = stack.push(
            Panel::new(Widget::input("passive", "")),
            Overlay::Toast,
            3,
            1,
        );
        let screen = draw(&mut stack, area);
        let buffer = screen.backend().buffer();
        for (cell, focused) in [
            ((1, 1), false),
            ((6, 3), false),
            ((0, 5), true),
            ((17, 7), false),
        ] {
            assert_eq!(buffer[cell].modifier.contains(Modifier::REVERSED), focused);
        }
        assert!(matches!(stack.route(&Event::Paste("x".into())),
            Dispatch::Event(PanelEvent::Changed {id, ..}) if id == "reply"));
        for (field, expected) in [("name", "!cd"), ("draft", "a!b")] {
            assert_eq!(stack.route(&key(KeyCode::Esc)), Dispatch::Handled);
            draw(&mut stack, area);
            assert_eq!(
                stack.route(&key(KeyCode::Char('!'))),
                Dispatch::Event(PanelEvent::Changed {
                    id: field.into(),
                    value: expected.into(),
                })
            );
        }
        assert!(stack.bounds(toast).is_some());
        assert_eq!(
            stack.route(&key(KeyCode::Esc)),
            Dispatch::Event(PanelEvent::Cancel)
        );
    }

    // A control that consumes Escape keeps its layer open. Once it lets go,
    // the layer closes exactly as an ordinary panel does.
    #[test]
    fn a_control_that_consumes_escape_keeps_its_layer() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        use crate::{Component, ComponentContext};

        struct Picker(Arc<AtomicBool>);

        impl Component for Picker {
            fn render(&mut self, _: &mut Frame<'_>, _: &ComponentContext<'_>) {}

            fn event(&mut self, event: &Event, _: &ComponentContext<'_>) -> Dispatch {
                match event {
                    Event::Key(key)
                        if key.code == KeyCode::Esc && self.0.load(Ordering::Acquire) =>
                    {
                        Dispatch::Handled
                    }
                    _ => Dispatch::Ignored,
                }
            }
        }

        let holds = Arc::new(AtomicBool::new(true));
        let mut stack = OverlayStack::new(Panel::new(Widget::input("draft", "")));
        let layer = stack.push(
            Panel::new(Widget::component("picker", Picker(Arc::clone(&holds)))),
            Overlay::Modal,
            10,
            3,
        );
        draw(&mut stack, Rect::new(0, 0, 20, 8));

        assert_eq!(stack.route(&key(KeyCode::Esc)), Dispatch::Handled);
        assert!(
            stack.bounds(layer).is_some(),
            "the control keeps its layer open"
        );

        holds.store(false, Ordering::Release);
        assert_eq!(stack.route(&key(KeyCode::Esc)), Dispatch::Handled);
        assert!(
            stack.bounds(layer).is_none(),
            "an unhandled Escape still closes the layer"
        );
    }

    #[test]
    fn mouse_uses_clipped_layers_in_paint_order_and_stops_at_a_modal() {
        let list = |id| {
            Panel::new(Widget::list(
                id,
                vec![ListItem::new("a", "A"), ListItem::new("b", "B")],
                0,
            ))
        };
        let mut stack = OverlayStack::new(list("base"));
        let modal = stack.push(Panel::new(Widget::text("message")), Overlay::Modal, 4, 1);
        let anchor = Rect::new(12, 6, 1, 1);
        let menu = stack.push(list("menu"), Overlay::Popover(anchor), 5, 2);
        stack.push(
            Panel::new(Widget::text("?")),
            Overlay::Tooltip(anchor),
            5,
            2,
        );
        let screen = draw(&mut stack, Rect::new(3, 1, 10, 6));
        assert_eq!(stack.bounds(menu), Some(Rect::new(8, 4, 5, 2)));
        assert_eq!(screen.backend().buffer()[(8, 4)].symbol(), "?");
        assert_eq!(screen.backend().buffer()[(8, 5)].symbol(), " ");
        assert!(
            matches!(stack.route(&click(8,5)), Dispatch::Event(PanelEvent::Selected {id,index:1,..}) if id == "menu")
        );
        assert_eq!(stack.route(&click(3, 2)), Dispatch::Handled);
        assert_eq!(
            stack.base().list_selection("base").unwrap().selected(),
            Some(0)
        );
        assert_eq!(stack.route(&key(KeyCode::F(1))), Dispatch::Handled);
        stack.remove(modal);
        let screen = draw(&mut stack, Rect::new(3, 1, 3, 2));
        assert_eq!(stack.bounds(menu), Some(Rect::new(3, 1, 3, 2)));
        assert_eq!(screen.backend().buffer()[(3, 1)].symbol(), "?");
        draw(&mut stack, Rect::new(3, 1, 10, 6));
        assert!(
            matches!(stack.route(&click(3,2)), Dispatch::Event(PanelEvent::Selected {id,index:1,..}) if id == "base")
        );

        stack.push(
            Panel::new(Widget::text("Details")),
            Overlay::Popover(anchor),
            5,
            2,
        );
        draw(&mut stack, Rect::new(3, 1, 10, 6));
        assert_eq!(stack.route(&click(8, 5)), Dispatch::Handled);
    }

    #[test]
    fn changed_tracks_covered_and_passive_panels_until_removal() {
        let base = Signal::new("a");
        let message = Signal::new("b");
        let mut stack = OverlayStack::new(Panel::new(base.bind(|v| Widget::text(*v))));
        stack.push(Panel::new(Widget::text("dialog")), Overlay::Modal, 6, 1);
        let toast = stack.push(
            Panel::new(message.bind(|v| Widget::text(*v))),
            Overlay::Toast,
            1,
            1,
        );
        let area = Rect::new(0, 0, 20, 8);
        draw(&mut stack, area);
        let mut cx = Context::from_waker(Waker::noop());
        for (signal, cell) in [(&base, (0, 0)), (&message, (19, 7))] {
            {
                let mut wake = pin!(stack.changed());
                assert!(wake.as_mut().poll(&mut cx).is_pending());
                signal.set("x");
                assert!(wake.as_mut().poll(&mut cx).is_ready());
            }
            let screen = draw(&mut stack, area);
            assert_eq!(screen.backend().buffer()[cell].symbol(), "x");
        }
        let _detached = stack.remove(toast);
        message.set("y");
        assert!(pin!(stack.changed()).poll(&mut cx).is_pending());
    }
}

//! A selectable list of candidates that submits the chosen one.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::{Frame, layout::Rect};

use crate::{Component, ComponentContext, Dispatch, ListItem, PanelEvent};

/// A list of candidates for an input. Mount it with
/// `Widget::component("completion", Completion::new(items))`.
///
/// Enter and Tab submit the selected candidate as a
/// [`PanelEvent::Submitted`]. The arrows, Home and End move the selection and
/// the page keys move it by the visible height, which the list keeps in view.
/// While it has candidates the list takes Tab before the panel's focus cycle,
/// so a host does not have to special-case the key; an empty list leaves every
/// key to the panel.
///
/// [`Completion::filter`] narrows the candidates as a query is typed: only the
/// labels that contain the query without case stay visible, and the candidate
/// the selection already rested on stays selected while it still matches.
pub struct Completion {
    /// Every candidate, in the order the host supplied them.
    all: Vec<ListItem>,
    /// Positions in `all` that pass the query, which is what the list shows.
    visible: Vec<usize>,
    query: String,
    selected: usize,
    top: usize,
}

impl Completion {
    pub fn new(items: Vec<ListItem>) -> Self {
        let visible = (0..items.len()).collect();
        Self {
            all: items,
            visible,
            query: String::new(),
            selected: 0,
            top: 0,
        }
    }

    /// The number of candidates the query lets through.
    pub fn len(&self) -> usize {
        self.visible.len()
    }

    pub fn is_empty(&self) -> bool {
        self.visible.is_empty()
    }

    /// Keep only the candidates whose label contains `query` without case.
    ///
    /// An empty query shows every candidate. The selection stays on the same
    /// candidate when it still matches, and moves to the first one otherwise.
    pub fn filter(&mut self, query: &str) {
        let chosen = self.visible.get(self.selected).copied();
        self.query = query.to_lowercase();
        self.visible = self
            .all
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                self.query.is_empty() || item.label.to_string().to_lowercase().contains(&self.query)
            })
            .map(|(index, _)| index)
            .collect();
        self.selected = chosen
            .and_then(|chosen| self.visible.iter().position(|visible| *visible == chosen))
            .unwrap_or(0);
        self.top = self.selected.min(self.top);
    }

    /// The selected index, or `None` while there is nothing to select.
    pub fn selected(&self) -> Option<usize> {
        (!self.visible.is_empty()).then_some(self.selected)
    }

    /// Select a visible index, clamped to the last candidate.
    pub fn select(&mut self, index: usize) {
        self.selected = index.min(self.visible.len().saturating_sub(1));
    }

    /// Replace the candidates and drop any query, keeping the selection when
    /// it still exists.
    pub fn set_items(&mut self, items: Vec<ListItem>) {
        self.all = items;
        self.query.clear();
        self.visible = (0..self.all.len()).collect();
        self.selected = self.selected.min(self.visible.len().saturating_sub(1));
        self.top = self.top.min(self.selected);
    }

    fn submit(&self, id: &str) -> Dispatch {
        let Some(item) = self
            .visible
            .get(self.selected)
            .and_then(|index| self.all.get(*index))
        else {
            return Dispatch::Ignored;
        };
        Dispatch::Event(PanelEvent::Submitted {
            id: id.to_owned(),
            value: item.id.clone(),
        })
    }

    /// Move the selection and keep it inside a viewport `height` rows tall.
    fn move_to(&mut self, index: usize, height: usize) {
        self.selected = index.min(self.visible.len().saturating_sub(1));
        if self.selected < self.top {
            self.top = self.selected;
        } else if height > 0 && self.selected >= self.top + height {
            self.top = self.selected + 1 - height;
        }
    }
}

impl Component for Completion {
    fn captures_key(&self, key: &KeyEvent) -> bool {
        matches!(key.code, KeyCode::Tab | KeyCode::BackTab) && !self.visible.is_empty()
    }

    fn render(&mut self, frame: &mut Frame<'_>, cx: &ComponentContext<'_>) {
        let height = usize::from(cx.area.height);
        if cx.area.is_empty() || height == 0 || self.visible.is_empty() {
            return;
        }
        self.move_to(self.selected, height);
        let shown: Vec<&ListItem> = self
            .visible
            .iter()
            .skip(self.top)
            .take(height)
            .filter_map(|index| self.all.get(*index))
            .collect();
        for (offset, item) in shown.into_iter().enumerate() {
            let index = self.top + offset;
            let row = Rect::new(
                cx.area.x,
                cx.area.y + u16::try_from(offset).unwrap_or_default(),
                cx.area.width,
                1,
            );
            let style = if index == self.selected {
                cx.style.patch(cx.highlight)
            } else {
                cx.style
            };
            frame.buffer_mut().set_style(row, style);
            frame.render_widget(&item.label, row);
        }
    }

    fn event(&mut self, event: &Event, cx: &ComponentContext<'_>) -> Dispatch {
        if self.visible.is_empty() {
            return Dispatch::Ignored;
        }
        let height = usize::from(cx.area.height.max(1));
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release && key.modifiers.is_empty() => {
                let index = match key.code {
                    KeyCode::Up => self.selected.saturating_sub(1),
                    KeyCode::Down => self.selected.saturating_add(1),
                    KeyCode::Home => 0,
                    KeyCode::End => self.visible.len() - 1,
                    KeyCode::PageUp => self.selected.saturating_sub(height),
                    KeyCode::PageDown => self.selected.saturating_add(height),
                    KeyCode::Enter | KeyCode::Tab => return self.submit(cx.id),
                    _ => return Dispatch::Ignored,
                };
                self.move_to(index, height);
                Dispatch::Handled
            }
            Event::Mouse(mouse) if cx.area.contains((mouse.column, mouse.row).into()) => {
                if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
                    return Dispatch::Ignored;
                }
                let row = self.top + usize::from(mouse.row - cx.area.y);
                if row < self.visible.len() {
                    self.move_to(row, height);
                }
                Dispatch::Handled
            }
            _ => Dispatch::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyModifiers, MouseEvent};
    use ratatui::{Terminal, backend::TestBackend, text::Line};

    use super::*;
    use crate::{Panel, Widget};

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

    fn items(count: usize) -> Vec<ListItem> {
        (0..count)
            .map(|index| ListItem::new(format!("i{index}"), format!("row {index}")))
            .collect()
    }

    fn paint(panel: &mut Panel, width: u16, height: u16) -> Terminal<TestBackend> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| panel.draw(frame, frame.area()))
            .unwrap();
        terminal
    }

    #[test]
    fn tab_submits_the_candidate_the_arrows_chose() {
        let mut panel = Panel::new(Widget::component("pick", Completion::new(items(3))));
        paint(&mut panel, 10, 3);
        assert_eq!(panel.dispatch(&key(KeyCode::Down)), None);
        assert!(matches!(
            panel.dispatch(&key(KeyCode::Tab)),
            Some(PanelEvent::Submitted { id, value }) if id == "pick" && value == "i1"
        ));
    }

    #[test]
    fn a_long_list_scrolls_to_keep_the_selection_visible() {
        let mut panel = Panel::new(Widget::component("pick", Completion::new(items(10))));
        paint(&mut panel, 10, 3);
        for _ in 0..5 {
            panel.dispatch(&key(KeyCode::Down));
        }
        let screen = paint(&mut panel, 10, 3);
        let buffer = screen.backend().buffer();
        assert_eq!(buffer[(0, 0)].symbol(), "r");
        assert_eq!(buffer[(4, 0)].symbol(), "3");
        assert_eq!(buffer[(4, 2)].symbol(), "5");
    }

    #[test]
    fn a_click_selects_the_row_under_the_pointer() {
        let mut panel = Panel::new(Widget::component("pick", Completion::new(items(10))));
        paint(&mut panel, 10, 3);
        assert_eq!(panel.dispatch(&click(0, 2)), None);
        assert!(matches!(
            panel.dispatch(&key(KeyCode::Enter)),
            Some(PanelEvent::Submitted { value, .. }) if value == "i2"
        ));
    }

    fn line(text: &str) -> Line<'static> {
        Line::raw(text.to_owned())
    }

    fn labelled(entries: &[(&str, &str)]) -> Vec<ListItem> {
        entries
            .iter()
            .map(|(id, label)| ListItem::new(*id, line(label)))
            .collect()
    }

    fn submitted(panel: &mut Panel) -> Option<String> {
        match panel.dispatch(&key(KeyCode::Tab)) {
            Some(PanelEvent::Submitted { value, .. }) => Some(value),
            _ => None,
        }
    }

    #[test]
    fn a_query_keeps_only_the_candidates_it_matches() {
        let mut completion =
            Completion::new(labelled(&[("a", "alpha"), ("b", "beta"), ("g", "gamma")]));
        completion.filter("MM");
        assert_eq!(completion.len(), 1);
        completion.filter("");
        assert_eq!(completion.len(), 3, "an empty query shows everything");
        completion.filter("nothing");
        assert!(completion.is_empty());
    }

    #[test]
    fn a_query_that_matches_the_selection_keeps_it_and_otherwise_moves_to_the_first_match() {
        // The selection starts on the last candidate, which is not the first
        // match for either query. A submission carries the candidate id.
        let filters = [("a", Some("b")), ("p", Some("p")), ("zzz", None)];
        for (query, expected) in filters {
            let mut completion =
                Completion::new(labelled(&[("p", "plain"), ("a", "alpha"), ("b", "beta")]));
            completion.select(2);
            completion.filter(query);
            let mut panel = Panel::new(Widget::component("pick", completion));
            assert_eq!(submitted(&mut panel).as_deref(), expected, "query {query}");
        }
    }
}

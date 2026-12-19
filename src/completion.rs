//! A selectable list of candidates that submits the chosen one.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::{Frame, layout::Rect};

use crate::{Component, ComponentContext, Dispatch, ListItem, PanelEvent};

/// A list of candidates for an input. Mount it with
/// `Widget::component("completion", Completion::new(items))`.
///
/// Enter and Tab submit the selected candidate as a
/// [`PanelEvent::Submitted`]. The arrows, Home and End move the selection and
/// the page keys move it by the visible height. The list keeps the selection
/// within its own viewport, which a scrolling parent can clip.
/// While it has candidates the list takes plain Tab before the panel's focus
/// cycle. Shift+Tab still cycles focus backward. An empty list leaves every key
/// to the panel.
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
    allocated_height: usize,
    // Keyboard navigation can advance the viewport before that movement is painted.
    painted_top: Option<usize>,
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
            allocated_height: 0,
            painted_top: None,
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
        let visible = self
            .all
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                self.query.is_empty() || item.label.to_string().to_lowercase().contains(&self.query)
            })
            .map(|(index, _)| index)
            .collect();
        if self.visible != visible {
            self.painted_top = None;
        }
        self.visible = visible;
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

    /// Replace the candidates and drop any query. Keep the selected id if it
    /// survives, otherwise keep the old visible index clamped to the new list.
    pub fn set_items(&mut self, items: Vec<ListItem>) {
        let selected = self
            .selected_item()
            .and_then(|chosen| items.iter().position(|item| item.id == chosen.id));
        self.painted_top = None;
        self.all = items;
        self.query.clear();
        self.visible = (0..self.all.len()).collect();
        self.select(selected.unwrap_or(self.selected));
        self.top = self.top.min(self.selected);
    }

    fn selected_item(&self) -> Option<&ListItem> {
        self.visible
            .get(self.selected)
            .and_then(|&index| self.all.get(index))
    }

    fn submit(&self, id: &str) -> Dispatch {
        let Some(item) = self.selected_item() else {
            return Dispatch::Ignored;
        };
        Dispatch::Event(PanelEvent::Submitted {
            id: id.to_owned(),
            value: item.id.clone(),
        })
    }

    fn move_to(&mut self, index: usize, cx: &ComponentContext<'_>) {
        self.select(index);
        // Keep the list's own viewport stable when its parent clips either end.
        // Without a reported allocation, the visible bottom is a lower bound.
        let height = self
            .allocated_height
            .max(cx.content_row(cx.area.bottom()))
            .max(1);
        self.top = self.top.min(self.len().saturating_sub(height));
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected - self.top >= height {
            self.top = self.selected + 1 - height;
        }
    }
}

impl Component for Completion {
    fn set_allocated_height(&mut self, height: usize) {
        self.allocated_height = height;
    }

    fn captures_key(&self, key: &KeyEvent) -> bool {
        key.code == KeyCode::Tab
            && key.kind != KeyEventKind::Release
            && key.modifiers.is_empty()
            && self.selected_item().is_some()
    }

    fn render(&mut self, frame: &mut Frame<'_>, cx: &ComponentContext<'_>) {
        self.painted_top = None;
        if cx.area.is_empty() || self.visible.is_empty() {
            return;
        }
        self.move_to(self.selected, cx);
        self.painted_top = Some(self.top);
        let start = self.top.saturating_add(cx.content_offset);
        for (index, y) in (start..self.len()).zip(cx.area.y..cx.area.bottom()) {
            let item = &self.all[self.visible[index]];
            let row = Rect::new(cx.area.x, y, cx.area.width, 1);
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
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release && key.modifiers.is_empty() => {
                let page = usize::from(cx.area.height.max(1));
                let index = match key.code {
                    KeyCode::Up => self.selected.saturating_sub(1),
                    KeyCode::Down => self.selected.saturating_add(1),
                    KeyCode::Home => 0,
                    KeyCode::End => self.visible.len() - 1,
                    KeyCode::PageUp => self.selected.saturating_sub(page),
                    KeyCode::PageDown => self.selected.saturating_add(page),
                    KeyCode::Enter | KeyCode::Tab => return self.submit(cx.id),
                    _ => return Dispatch::Ignored,
                };
                self.move_to(index, cx);
                Dispatch::Handled
            }
            Event::Mouse(mouse) if cx.area.contains((mouse.column, mouse.row).into()) => {
                if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
                    return Dispatch::Ignored;
                }
                if let Some(top) = self.painted_top {
                    let row = top.saturating_add(cx.content_row(mouse.row));
                    if row < self.visible.len() {
                        self.selected = row;
                    }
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
    fn back_tab_cycles_from_completion_to_the_input() {
        let mut panel = Panel::new(Widget::column(vec![
            Widget::input("input", ""),
            Widget::component("pick", Completion::new(items(3))),
            Widget::input("after", ""),
        ]));
        paint(&mut panel, 10, 4);
        for (code, modifiers) in [
            (KeyCode::BackTab, KeyModifiers::NONE),
            (KeyCode::Tab, KeyModifiers::SHIFT),
        ] {
            panel.dispatch(&key(KeyCode::Tab));
            assert_eq!(panel.focused(), Some("pick"));
            panel.dispatch(&Event::Key(KeyEvent::new(code, modifiers)));
            assert_eq!(panel.focused(), Some("input"), "{code:?} {modifiers:?}");
        }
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
        panel.dispatch(&key(KeyCode::End));
        // The key moves the list, but the pointer still covers the painted row.
        assert_eq!(panel.dispatch(&click(0, 2)), None);
        assert_eq!(
            panel.dispatch(&key(KeyCode::Enter)),
            Some(PanelEvent::Submitted {
                id: "pick".into(),
                value: "i2".into(),
            }),
        );
    }

    #[test]
    fn parent_scroll_clips_the_painted_candidates_and_their_hits_together() {
        fn painted(panel: &mut Panel) -> String {
            let screen = paint(panel, 10, 4);
            (0..4)
                .map(|row| screen.backend().buffer()[(0, row)].symbol())
                .collect()
        }

        let view = |completion, height| {
            Widget::scroll(
                "page",
                Widget::component("pick", completion).rows_for(move |_| height),
            )
        };
        // The last candidate fits the eight-row allocation, even if a shorter
        // previous allocation made the list scroll internally.
        for (selected, initial_height) in [(7, 8), (0, 8), (7, 3)] {
            let items = (1..=8)
                .map(|n| ListItem::new(n.to_string(), n.to_string()))
                .collect();
            let mut completion = Completion::new(items);
            completion.select(selected);
            let mut panel = Panel::new(view(completion, initial_height));
            if initial_height < 8 {
                painted(&mut panel);
                panel.replace(view(Completion::new(Vec::new()), 8));
            }
            let first = painted(&mut panel);
            assert_eq!(panel.route(&key(KeyCode::PageDown)), Dispatch::Handled);
            let second = painted(&mut panel);
            // The clicks belong to this frame. The next paint can reveal focus again.
            let chosen: String = (0..4)
                .map(|row| {
                    panel.dispatch(&click(0, row));
                    submitted(&mut panel).expect("clicked a candidate")
                })
                .collect();
            assert_eq!(
                (first.as_str(), second.as_str(), chosen.as_str()),
                ("1234", "5678", "5678"),
                "initial selection {selected}, initial height {initial_height}"
            );
        }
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
    fn refreshing_items_clears_the_query_and_keeps_the_selected_id() {
        let mut completion = Completion::new(labelled(&[("a", "apple"), ("b", "banana")]));
        completion.filter("banana");
        let mut panel = Panel::new(Widget::component("pick", completion));

        let completion = panel.component_mut::<Completion>("pick").unwrap();
        completion.set_items(labelled(&[("a", "apple"), ("b", "ripe fruit")]));
        assert_eq!(completion.len(), 2);
        assert_eq!(submitted(&mut panel).as_deref(), Some("b"));

        for (entries, expected) in [
            (&[("a", "apple"), ("c", "cherry")][..], "c"),
            (&[("a", "apple")][..], "a"),
        ] {
            panel
                .component_mut::<Completion>("pick")
                .unwrap()
                .set_items(labelled(entries));
            assert_eq!(submitted(&mut panel).as_deref(), Some(expected));
        }
    }

    #[test]
    fn changing_the_candidates_retires_mouse_targets_until_the_next_paint() {
        let updates: [fn(&mut Completion); 2] = [
            |completion| completion.filter("be"),
            |completion| completion.set_items(labelled(&[("b", "beta"), ("c", "berry")])),
        ];
        for update in updates {
            let mut completion =
                Completion::new(labelled(&[("a", "apple"), ("b", "beta"), ("c", "berry")]));
            completion.select(2);
            let mut panel = Panel::new(Widget::component("pick", completion));
            paint(&mut panel, 10, 3);
            update(panel.component_mut::<Completion>("pick").unwrap());

            // The old first row showed "apple", which is no longer a candidate.
            panel.dispatch(&click(0, 0));
            assert_eq!(submitted(&mut panel).as_deref(), Some("c"));

            paint(&mut panel, 10, 3);
            panel.dispatch(&click(0, 0));
            assert_eq!(submitted(&mut panel).as_deref(), Some("b"));
        }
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

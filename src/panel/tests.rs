use crossterm::event::{KeyEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};

use super::*;

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

fn paint(panel: &mut Panel, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| panel.draw(frame, frame.area()))
        .unwrap();
    terminal
}

fn list(count: usize) -> Vec<ListItem> {
    (0..count)
        .map(|index| ListItem::new(format!("item-{index}"), format!("row {index}")))
        .collect()
}

#[test]
fn clipboard_reads_the_focused_input_and_its_mount() {
    let mut panel = Panel::new(Widget::column(vec![
        Widget::input("query", "before"),
        Widget::list("logs", list(2), 0),
    ]));
    let (address, value) = panel.focused_input().unwrap();
    assert_eq!(value, "before");
    assert!(matches!(
        panel.dispatch(&Event::Paste(" after".to_owned())),
        Some(PanelEvent::Changed { id, value }) if id == "query" && value == "before after"
    ));
    assert_eq!(
        panel.focused_input(),
        Some((address.clone(), "before after"))
    );
    panel.focus("logs");
    assert_eq!(panel.focused_input(), None);
}

#[test]
fn resize_and_mouse_share_list_geometry_and_offset() {
    let mut panel = Panel::new(Widget::popup(
        "Entries",
        20,
        6,
        Widget::list("logs", list(20), 0),
    ));
    let mut screen = paint(&mut panel, 30, 12);
    let coordinates = (6, 4);
    assert_eq!(screen.backend().buffer()[coordinates].symbol(), "r");
    assert!(
        panel
            .dispatch(&mouse(MouseEventKind::Down(MouseButton::Left), 1, 4))
            .is_none()
    );

    panel.dispatch(&mouse(
        MouseEventKind::ScrollDown,
        coordinates.0,
        coordinates.1,
    ));
    screen
        .draw(|frame| panel.draw(frame, frame.area()))
        .unwrap();
    assert_eq!(screen.backend().buffer()[(10, 4)].symbol(), "3");
    // Resizing while browsing must not pull the viewport back to item zero.
    let browsing = paint(&mut panel, 12, 4);
    assert_eq!(browsing.backend().buffer()[(5, 1)].symbol(), "3");
    paint(&mut panel, 30, 12);
    let click = mouse(
        MouseEventKind::Down(MouseButton::Left),
        coordinates.0,
        coordinates.1,
    );
    assert!(matches!(
        panel.dispatch(&click),
        Some(PanelEvent::Selected { index: 3, item, .. }) if item == "item-3"
    ));

    assert!(matches!(
        panel.dispatch(&key(KeyCode::End)),
        Some(PanelEvent::Selected { index: 19, .. })
    ));
    // End has already been painted when the terminal shrinks.
    paint(&mut panel, 30, 12);
    let smaller = paint(&mut panel, 12, 4);
    assert_eq!(smaller.backend().buffer()[(5, 1)].symbol(), "1");
    assert_eq!(smaller.backend().buffer()[(6, 1)].symbol(), "8");
    assert!(matches!(
        panel.dispatch(&mouse(MouseEventKind::Down(MouseButton::Left), 1, 2)),
        Some(PanelEvent::Selected { index: 19, .. })
    ));
}

// A resize can clip a mounted editor without changing its address or draft.
#[test]
fn clipped_focus_pauses_editing_until_visible_again() {
    let mut panel = Panel::new(Widget::column(vec![
        Widget::input("first", ""),
        Widget::input("second", "two"),
    ]));
    paint(&mut panel, 12, 2);
    panel.dispatch(&key(KeyCode::Tab));
    panel.dispatch(&key(KeyCode::Left));
    paint(&mut panel, 12, 1);
    assert_eq!(panel.route(&Event::Paste("x".into())), Dispatch::Ignored);
    assert_eq!(panel.route(&key(KeyCode::Enter)), Dispatch::Ignored);
    assert!(panel.focused_input().is_none());
    paint(&mut panel, 12, 2);
    assert!(matches!(panel.dispatch(&key(KeyCode::Char('!'))),
        Some(PanelEvent::Changed {id, value}) if id == "second" && value == "tw!o"));
    paint(&mut panel, 12, 1);
    panel.dispatch(&key(KeyCode::Tab));
    assert_eq!(panel.focused(), Some("first"));
    paint(&mut panel, 0, 0);
    assert_eq!(panel.route(&key(KeyCode::Tab)), Dispatch::Ignored);
    assert_eq!(panel.route(&key(KeyCode::Char('x'))), Dispatch::Ignored);
}

// A dialog that stays mounted takes Tab while the panel selects its group,
// and an unknown group leaves the whole panel cycling.
#[test]
fn a_focus_group_confines_tab_to_its_controls() {
    let mut panel = Panel::new(Widget::column(vec![
        Widget::input("outside", ""),
        Widget::column(vec![
            Widget::input("first", ""),
            Widget::input("second", ""),
        ])
        .focus_group("dialog"),
        Widget::input("after", ""),
    ]));
    paint(&mut panel, 10, 4);
    assert_eq!(panel.focused(), Some("outside"));

    panel.set_focus_group(Some("dialog"));
    assert_eq!(panel.focused(), Some("first"), "focus enters the group");
    assert_eq!(panel.dispatch(&key(KeyCode::Tab)), None);
    assert_eq!(panel.focused(), Some("second"));
    assert_eq!(panel.dispatch(&key(KeyCode::Tab)), None);
    assert_eq!(panel.focused(), Some("first"), "and wraps inside it");

    // A name no control carries cannot trap the keys.
    panel.set_focus_group(Some("missing"));
    panel.dispatch(&key(KeyCode::Tab));
    assert_eq!(panel.focused(), Some("second"));

    panel.set_focus_group(None);
    panel.dispatch(&key(KeyCode::Tab));
    assert_eq!(
        panel.focused(),
        Some("after"),
        "clearing restores the panel"
    );
}

// A control that offers Tab to its own list keeps focus while the list is
// open, and leaves the panel's cycle to every other key.
#[test]
fn a_control_that_captures_tab_keeps_focus_until_it_lets_go() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    struct Completion {
        open: Arc<AtomicBool>,
        keys: Arc<AtomicUsize>,
    }

    impl Component for Completion {
        fn captures_key(&self, key: &KeyEvent) -> bool {
            key.code == KeyCode::Tab && self.open.load(Ordering::Acquire)
        }

        fn render(&mut self, _: &mut Frame<'_>, _: &ComponentContext<'_>) {}

        fn event(&mut self, _: &Event, _: &ComponentContext<'_>) -> Dispatch {
            self.keys.fetch_add(1, Ordering::AcqRel);
            Dispatch::Handled
        }
    }

    let open = Arc::new(AtomicBool::new(true));
    let keys = Arc::new(AtomicUsize::new(0));
    let completion = || Completion {
        open: Arc::clone(&open),
        keys: Arc::clone(&keys),
    };
    let mut panel = Panel::new(Widget::column(vec![
        Widget::component("draft", completion()),
        Widget::input("next", ""),
    ]));
    paint(&mut panel, 10, 2);
    assert_eq!(panel.focused(), Some("draft"));

    assert_eq!(panel.route(&key(KeyCode::Tab)), Dispatch::Handled);
    assert_eq!(panel.focused(), Some("draft"), "the list owns Tab");
    assert_eq!(keys.load(Ordering::Acquire), 1, "the control saw the key");

    open.store(false, Ordering::Release);
    assert_eq!(panel.route(&key(KeyCode::Tab)), Dispatch::Handled);
    assert_eq!(panel.focused(), Some("next"), "Tab cycles once it lets go");
    assert_eq!(keys.load(Ordering::Acquire), 1, "and stops receiving Tab");
}

// Hosts sharing a panel with application shortcuts need an unambiguous handoff.
#[test]
fn modified_shortcuts_bubble_without_moving_focus_or_submitting() {
    let mut panel = Panel::new(Widget::column(vec![
        Widget::input("draft", ""),
        Widget::list("results", list(3), 0),
    ]));
    let modified = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
    for (code, modifiers) in [
        (KeyCode::Tab, KeyModifiers::CONTROL),
        (KeyCode::Enter, KeyModifiers::SHIFT),
        (KeyCode::Left, KeyModifiers::ALT),
        (KeyCode::Esc, KeyModifiers::CONTROL),
        // A key no control binds reaches the host untouched.
        (KeyCode::F(1), KeyModifiers::NONE),
    ] {
        assert_eq!(panel.route(&modified(code, modifiers)), Dispatch::Ignored);
    }
    assert!(
        matches!(panel.dispatch(&modified(KeyCode::Char('A'), KeyModifiers::SHIFT)),
        Some(PanelEvent::Changed {value, ..}) if value == "A")
    );
    panel.dispatch(&modified(KeyCode::Tab, KeyModifiers::SHIFT));
    assert_eq!(panel.focused(), Some("results"));
    assert_eq!(
        panel.route(&modified(KeyCode::Enter, KeyModifiers::CONTROL)),
        Dispatch::Ignored
    );
}

#[test]
fn scroll_clips_a_nested_list_and_handles_large_documents() {
    let mut panel = Panel::new(Widget::scroll(
        "viewport",
        Widget::column(vec![
            Widget::text("Header"),
            Widget::list("logs", list(70_000), 0),
        ]),
    ));
    paint(&mut panel, 20, 6);
    panel.dispatch(&key(KeyCode::End));
    let screen = paint(&mut panel, 20, 6);
    assert_eq!(screen.backend().buffer()[(8, 5)].symbol(), "9");

    let click = mouse(MouseEventKind::Down(MouseButton::Left), 2, 5);
    assert!(matches!(
        panel.dispatch(&click),
        Some(PanelEvent::Selected { index: 69_999, .. })
    ));
    let smaller = paint(&mut panel, 20, 2);
    assert!(
        smaller.backend().buffer()[(0, 1)]
            .modifier
            .contains(Modifier::REVERSED)
    );
    assert!(matches!(
        panel.dispatch(&key(KeyCode::Home)),
        Some(PanelEvent::Selected { index: 0, .. })
    ));
    let screen = paint(&mut panel, 20, 6);
    assert_eq!(screen.backend().buffer()[(0, 0)].symbol(), "r");
    assert_eq!(screen.backend().buffer()[(4, 0)].symbol(), "0");
}

#[test]
fn focus_and_grapheme_editing_work_across_tree_replacement() {
    let view = |value| {
        Widget::column(vec![
            Widget::input("filter", value),
            Widget::list("results", list(2), 0),
        ])
    };
    let mut panel = Panel::new(view("a界"));
    assert_eq!(panel.focused(), Some("filter"));
    panel.dispatch(&key(KeyCode::Left));
    let changed = panel.dispatch(&Event::Paste("🧑‍💻\nb".into()));
    assert!(matches!(
        changed,
        Some(PanelEvent::Changed { value, .. }) if value == "a🧑‍💻 b界"
    ));
    panel.replace(view("a🧑‍💻 b界"));
    assert!(matches!(
        panel.dispatch(&key(KeyCode::Backspace)),
        Some(PanelEvent::Changed { value, .. }) if value == "a🧑‍💻 界"
    ));
    panel.dispatch(&key(KeyCode::Tab));
    assert_eq!(panel.focused(), Some("results"));
    assert!(matches!(
        panel.dispatch(&key(KeyCode::Enter)),
        Some(PanelEvent::Submitted { id, value }) if id == "results" && value == "item-0"
    ));
    panel.dispatch(&key(KeyCode::BackTab));
    assert_eq!(panel.focused(), Some("filter"));
}

#[test]
fn async_addresses_survive_updates_but_expire_after_unmount_and_reopen() {
    let mut panel = Panel::new(Widget::input("field", ""));
    let address = panel.address("field").unwrap();
    let root = panel.root_address();
    panel.replace(Widget::input("field", "fresh"));
    assert_eq!(
        panel
            .deliver(address.clone(), 41)
            .map(|delivery| delivery.value),
        Some(41)
    );
    panel.replace(Widget::text("Closed field"));
    assert!(panel.deliver(address.clone(), 42).is_none());
    assert!(panel.deliver(root.clone(), 43).is_some());
    panel.replace(Widget::input("field", "reopened"));
    assert!(panel.deliver(address, 44).is_none());
    let new_panel = Panel::new(Widget::input("field", ""));
    assert!(new_panel.deliver(root, 45).is_none());
}

// Stable segments keep duplicate local names and slash-containing keys
// independent, even when a retained editor moves to a different position.
#[test]
fn scoped_editor_keys_keep_mounts_and_drafts_across_reordering() {
    use crate::Editor;

    let first = || Widget::component("draft", Editor::new("")).key_scope("work/inbox");
    let nested = || {
        Widget::column(vec![
            Widget::component("draft", Editor::new("nested")).key_scope("inbox"),
        ])
        .key_scope("work")
    };
    let flat = || Widget::component("work/inbox/draft", Editor::new("flat"));
    let first_key = WidgetKey::from_segments(["work/inbox", "draft"]);
    let nested_key = WidgetKey::from_segments(["work", "inbox", "draft"]);
    let mut panel = Panel::new(Widget::column(vec![nested(), first(), flat()]));
    let address = panel.address_key(&first_key).unwrap();
    let nested_address = panel.address_key(&nested_key).unwrap();
    let flat_address = panel.address("work/inbox/draft").unwrap();
    assert!(panel.focus_key(&first_key));
    paint(&mut panel, 24, 6);
    let (dispatch, source) = panel.route_with_key(&Event::Paste("draft to keep".into()));
    assert!(
        matches!(dispatch, Dispatch::Event(PanelEvent::Changed { id, value })
        if id == "draft" && value == "draft to keep")
    );
    assert_eq!(source.as_ref(), Some(&first_key));

    panel.replace(Widget::row(vec![first(), flat(), nested()]));
    paint(&mut panel, 24, 6);
    assert_eq!(panel.focused_key(), Some(&first_key));
    assert_eq!(address.key(), Some(&first_key));
    assert_eq!(panel.address_key(&first_key), Some(address.clone()));
    assert_eq!(
        panel.component_key::<Editor>(&first_key).unwrap().text(),
        "draft to keep"
    );
    assert_eq!(
        panel.component_key::<Editor>(&nested_key).unwrap().text(),
        "nested"
    );
    assert_eq!(
        panel
            .component::<Editor>("work/inbox/draft")
            .unwrap()
            .text(),
        "flat"
    );

    panel.replace(Widget::row(vec![flat(), nested()]));
    assert!(!panel.accepts(&address));
    assert!(panel.accepts(&nested_address));
    assert!(panel.accepts(&flat_address));
}

// A worker can replace a sibling while an editor owns an unsubmitted draft.
#[tokio::test]
async fn bound_views_keep_local_edits_and_retire_removed_controls() {
    let visible = Signal::new(true);
    let mut panel = Panel::new(Widget::column(vec![
        Widget::input("draft", "ab"),
        visible.bind(|show| {
            if *show {
                Widget::list("items", list(2), 0)
            } else {
                Widget::text("empty")
            }
        }),
    ]));
    let address = panel.address("items").unwrap();
    paint(&mut panel, 12, 3);
    assert_eq!(panel.route(&key(KeyCode::Left)), Dispatch::Handled);
    assert_eq!(panel.route(&key(KeyCode::PageUp)), Dispatch::Ignored);
    let writer = visible.clone();
    tokio::spawn(async move {
        writer.set(false);
    })
    .await
    .unwrap();
    panel.changed().await;
    let screen = paint(&mut panel, 12, 3);
    assert_eq!(screen.backend().buffer()[(0, 1)].symbol(), "e");
    assert!(panel.deliver(address, 42).is_none());
    assert!(matches!(panel.route(&key(KeyCode::Char('界'))),
        Dispatch::Event(PanelEvent::Changed {value, ..}) if value == "a界b"));
}

// A custom view and an interactive sibling share a non-zero viewport, including
// the rounding cell and any height taken by content above the row.
#[test]
fn surfaces_and_list_hits_follow_weighted_layout_and_signal_updates() {
    let title = Signal::new("one");
    let mut panel = Panel::new(Widget::column(vec![
        title.bind(|value| Widget::text(*value)),
        Widget::row(vec![
            Widget::surface("body").grow(2),
            Widget::text("|").length(1),
            Widget::list("items", list(3), 0),
        ]),
    ]));
    let mut transcript = crate::Transcript::new();
    transcript.push_entry("abcde");
    let mut terminal = Terminal::new(TestBackend::new(15, 7)).unwrap();
    let render = |panel: &mut Panel,
                  terminal: &mut Terminal<TestBackend>,
                  transcript: &mut crate::Transcript| {
        terminal
            .draw(|frame| {
                panel.draw_with(frame, Rect::new(2, 1, 9, 5), |name, area, frame| {
                    if name == "body" {
                        transcript.paint(area, frame.buffer_mut());
                    }
                });
            })
            .unwrap();
    };
    render(&mut panel, &mut terminal, &mut transcript);
    let press = mouse(MouseEventKind::Down(MouseButton::Left), 8, 3);
    title.set("one\ntwo");
    // Until draw, the second row is still what the user sees at this location.
    assert!(matches!(
        panel.dispatch(&press),
        Some(PanelEvent::Selected { index: 1, .. })
    ));
    render(&mut panel, &mut terminal, &mut transcript);
    let buf = terminal.backend().buffer();
    assert_eq!(buf[(6, 3)].symbol(), "e");
    assert_eq!(buf[(7, 3)].symbol(), "|");
    assert!(matches!(
        panel.dispatch(&press),
        Some(PanelEvent::Selected { index: 0, .. })
    ));
}

// A capped pane returns its unused share to the document. At narrow widths
// gaps collapse before either pane loses its requested minimum.
#[test]
fn constrained_panes_share_available_space_and_leave_gaps_unclickable() {
    let mut panel = Panel::new(
        Widget::row(vec![
            Widget::surface("body").min_width(3),
            Widget::list("results", list(4), 0)
                .min_width(4)
                .max_width(5),
        ])
        .padding(ratatui::widgets::Padding::horizontal(1))
        .gap(2),
    );
    for (width, document_width, list_start) in [(20, 11, 14), (9, 3, 4)] {
        let mut screen = Terminal::new(TestBackend::new(width, 3)).unwrap();
        let mut document = None;
        screen
            .draw(|frame| panel.draw_with(frame, frame.area(), |_, rect, _| document = Some(rect)))
            .unwrap();
        assert_eq!(document, Some(Rect::new(1, 0, document_width, 3)));
        let click = |x| mouse(MouseEventKind::Down(MouseButton::Left), x, 1);
        assert_eq!(panel.route(&click(list_start - 1)), Dispatch::Ignored);
        assert!(matches!(
            panel.dispatch(&click(list_start)),
            Some(PanelEvent::Selected { index: 1, .. })
        ));
    }
}

// Scrolling must measure the same vertical insets and constraints that are painted.
#[test]
fn scrolled_form_reveals_the_editor_after_a_bound_header_grows() {
    let title = Signal::new("Title");
    let mut panel = Panel::new(Widget::scroll(
        "scroll",
        Widget::column(vec![
            title.bind(|text| Widget::text(*text).min_height(2).max_height(3)),
            Widget::input("search", "abcd"),
        ])
        .gap(1)
        .padding(ratatui::widgets::Padding::vertical(1)),
    ));
    let screen = paint(&mut panel, 10, 5);
    assert_eq!(screen.backend().buffer()[(0, 4)].symbol(), "a");
    panel.dispatch(&key(KeyCode::Tab));
    title.set("one\ntwo\nthree\nfour");
    let screen = paint(&mut panel, 10, 5);
    assert_eq!(screen.backend().buffer()[(0, 0)].symbol(), "o");
    assert_eq!(screen.backend().buffer()[(0, 4)].symbol(), "a");
    panel.dispatch(&mouse(MouseEventKind::Down(MouseButton::Left), 1, 4));
    assert!(
        matches!(panel.dispatch(&key(KeyCode::Char('!'))), Some(PanelEvent::Changed {value, ..}) if value == "a!bcd")
    );
}

// A widget that wraps its own text reserves the rows it paints, so whatever
// follows it is drawn and hit where it appears.
#[test]
fn rows_reported_for_a_width_reserve_scroll_content_and_keep_hits_aligned() {
    use std::sync::{
        Arc,
        atomic::{AtomicU16, Ordering},
    };

    struct Note(Arc<AtomicU16>);

    impl Component for Note {
        fn render(&mut self, _: &mut Frame<'_>, cx: &ComponentContext<'_>) {
            self.0.store(cx.area.height, Ordering::Release);
        }
    }

    let painted = Arc::new(AtomicU16::new(0));
    // The note wraps to two rows in the narrow pane and stays on one row wide.
    let rows = |width: u16| if width >= 10 { 1 } else { 2 };
    let mut panel = Panel::new(Widget::scroll(
        "scroll",
        Widget::column(vec![
            Widget::component("note", Note(Arc::clone(&painted))).rows_for(rows),
            Widget::input("after", "X"),
        ]),
    ));

    let wide = paint(&mut panel, 20, 4);
    assert_eq!(wide.backend().buffer()[(0, 1)].symbol(), "X");
    assert_eq!(
        painted.load(Ordering::Acquire),
        1,
        "the note painted one row"
    );

    let narrow = paint(&mut panel, 6, 4);
    assert_eq!(
        narrow.backend().buffer()[(0, 2)].symbol(),
        "X",
        "the note reserved the rows it wraps to"
    );
    assert_eq!(painted.load(Ordering::Acquire), 2);

    // A press on the row the input was drawn on reaches it, not the note.
    assert!(
        panel
            .dispatch(&mouse(MouseEventKind::Down(MouseButton::Left), 0, 2))
            .is_none()
    );
    assert_eq!(panel.focused(), Some("after"));
    assert!(matches!(
        panel.dispatch(&key(KeyCode::Char('!'))),
        Some(PanelEvent::Changed { id, value }) if id == "after" && value == "!X"
    ));
}

// A control can report its own height, so wrapping stays inside the control
// and the widget after it is placed from the rows it reports.
#[test]
fn a_control_reports_the_rows_it_needs_for_its_width() {
    use std::sync::{
        Arc,
        atomic::{AtomicU16, Ordering},
    };

    struct Wrap(Arc<AtomicU16>);

    impl Component for Wrap {
        fn measure(&mut self, width: u16) -> Option<u16> {
            self.0.store(width, Ordering::Release);
            Some(if width >= 10 { 1 } else { 3 })
        }

        fn render(&mut self, _: &mut Frame<'_>, _: &ComponentContext<'_>) {}
    }

    let measured = Arc::new(AtomicU16::new(0));
    let mut panel = Panel::new(Widget::scroll(
        "scroll",
        Widget::column(vec![
            Widget::component("wrap", Wrap(Arc::clone(&measured))),
            Widget::input("after", "X"),
        ]),
    ));

    let narrow = paint(&mut panel, 6, 6);
    assert_eq!(
        measured.load(Ordering::Acquire),
        6,
        "the control measured the content width"
    );
    assert_eq!(narrow.backend().buffer()[(0, 3)].symbol(), "X");

    let wide = paint(&mut panel, 20, 6);
    assert_eq!(measured.load(Ordering::Acquire), 20);
    assert_eq!(wide.backend().buffer()[(0, 1)].symbol(), "X");
}

#[test]
fn horizontal_wrap_measures_children_at_their_allocated_widths() {
    let mut panel = Panel::new(Widget::scroll(
        "scroll",
        Widget::row(vec![
            Widget::text("aaaa bbbb").wrap(),
            Widget::text("cccc dddd").wrap(),
        ]),
    ));
    paint(&mut panel, 10, 1);
    panel.dispatch(&key(KeyCode::PageDown));
    let screen = paint(&mut panel, 10, 1);
    assert_eq!(screen.backend().buffer()[(0, 0)].symbol(), "b");
    assert_eq!(screen.backend().buffer()[(5, 0)].symbol(), "d");

    // A fixed-width child wraps into the space its preceding sibling leaves.
    let mut clipped = Panel::new(Widget::scroll(
        "scroll",
        Widget::row(vec![
            Widget::text("123").length(3),
            Widget::text("ab cd").length(5).wrap(),
        ]),
    ));
    let first = paint(&mut clipped, 5, 1);
    assert_eq!(first.backend().buffer()[(3, 0)].symbol(), "a");
    assert_eq!(first.backend().buffer()[(4, 0)].symbol(), "b");
    clipped.dispatch(&key(KeyCode::PageDown));
    let next = paint(&mut clipped, 5, 1);
    assert_eq!(next.backend().buffer()[(3, 0)].symbol(), "c");
    assert_eq!(next.backend().buffer()[(4, 0)].symbol(), "d");

    paint(&mut clipped, 3, 1);
    clipped.dispatch(&key(KeyCode::PageDown));
    let screen = paint(&mut clipped, 3, 1);
    assert_eq!(
        screen.backend().buffer()[(0, 0)].symbol(),
        "1",
        "a fully clipped child adds no scroll rows"
    );
}

#[test]
fn a_measurement_returning_none_restores_the_default_height() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    struct Measurement {
        enabled: Arc<AtomicBool>,
        wake: Option<ComponentWake>,
    }

    impl Component for Measurement {
        fn mounted(&mut self, wake: ComponentWake) {
            self.wake = Some(wake);
        }

        fn measure(&mut self, _: u16) -> Option<u16> {
            self.enabled.load(Ordering::Acquire).then_some(3)
        }

        fn render(&mut self, _: &mut Frame<'_>, _: &ComponentContext<'_>) {}
    }

    let enabled = Arc::new(AtomicBool::new(true));
    let view = |enabled: Arc<AtomicBool>| {
        Widget::scroll(
            "scroll",
            Widget::column(vec![
                Widget::component(
                    "measure",
                    Measurement {
                        enabled,
                        wake: None,
                    },
                ),
                Widget::text("after"),
            ]),
        )
    };
    let mut panel = Panel::new(view(Arc::clone(&enabled)));
    paint(&mut panel, 10, 2);
    let wake = panel
        .component_mut::<Measurement>("measure")
        .unwrap()
        .wake
        .clone()
        .unwrap();
    enabled.store(false, Ordering::Release);
    assert!(wake.remeasure());
    let screen = paint(&mut panel, 10, 2);
    assert_eq!(screen.backend().buffer()[(0, 1)].symbol(), "a");
}

// A control taller than its scrolling viewport maps a press to the row of its
// own content that the pointer covers.
#[test]
fn a_scrolled_control_maps_screen_rows_to_its_content() {
    use std::sync::{Arc, Mutex};

    struct Rows(Arc<Mutex<Vec<usize>>>);

    impl Component for Rows {
        fn render(&mut self, _: &mut Frame<'_>, _: &ComponentContext<'_>) {}

        fn event(&mut self, event: &Event, cx: &ComponentContext<'_>) -> Dispatch {
            if let Event::Mouse(mouse) = event
                && matches!(
                    mouse.kind,
                    MouseEventKind::Down(MouseButton::Left)
                        | MouseEventKind::Drag(MouseButton::Left)
                )
            {
                self.0.lock().unwrap().push(cx.content_row(mouse.row));
                return Dispatch::Handled;
            }
            Dispatch::Ignored
        }
    }

    let seen = Arc::new(Mutex::new(Vec::new()));
    let view = || {
        Widget::scroll(
            "scroll",
            Widget::column(vec![
                Widget::component("rows", Rows(Arc::clone(&seen))).rows_for(|_| 8),
                Widget::text("tail"),
            ]),
        )
    };
    let mut panel = Panel::new(view());
    paint(&mut panel, 10, 4);
    // The scroll region holds the keys; a page down hides four of the eight rows.
    assert_eq!(panel.dispatch(&key(KeyCode::PageDown)), None);
    paint(&mut panel, 10, 4);

    panel.dispatch(&mouse(MouseEventKind::Down(MouseButton::Left), 0, 0));
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        [4],
        "the first visible row is the control's fifth row"
    );

    // Replacing a retained control's geometry retires its old hit region.
    panel.replace(view());
    assert_eq!(
        panel.route(&mouse(MouseEventKind::Drag(MouseButton::Left), 0, 0)),
        Dispatch::Ignored,
    );
}

// A custom layout clips placements to its own region. Paint order and
// pointer targeting agree on which overlapping child is on top.
#[test]
fn custom_layout_clips_painted_and_interactive_regions() {
    let mut panel = Panel::new(Widget::custom_layout(
        vec![
            Widget::list("results", vec![ListItem::new("b", "Back")], 0).key_scope("back"),
            Widget::list("results", vec![ListItem::new("f", "Front")], 0).key_scope("front"),
            Widget::input("hidden", "hidden"),
        ],
        |cx| {
            let bottom = cx.height.unwrap() - 1;
            vec![
                LayoutRect::new(1, bottom - 1, cx.width, 3),
                LayoutRect::new(cx.width - 2, bottom, 6, 2),
                LayoutRect::new(0, bottom + 1, cx.width, 1),
            ]
        },
    ));
    let mut screen = Terminal::new(TestBackend::new(10, 6)).unwrap();
    screen
        .draw(|frame| panel.draw(frame, Rect::new(2, 1, 6, 3)))
        .unwrap();
    let buffer = screen.backend().buffer();
    assert_eq!(buffer[(3, 2)].symbol(), "B");
    assert_eq!(buffer[(6, 3)].symbol(), "F");
    assert_eq!(buffer[(8, 3)].symbol(), " ");
    assert_eq!(buffer[(2, 4)].symbol(), " ");

    let click = |x, y| mouse(MouseEventKind::Down(MouseButton::Left), x, y);
    let (dispatch, source) = panel.route_with_key(&click(7, 3));
    assert!(
        matches!(dispatch, Dispatch::Event(PanelEvent::Selected { id, item, .. })
        if id == "results" && item == "f")
    );
    assert_eq!(source, Some(WidgetKey::from_segments(["front", "results"])));
    assert_eq!(panel.route(&click(8, 3)), Dispatch::Ignored);
    assert_eq!(panel.route(&click(2, 4)), Dispatch::Ignored);
    assert!(panel.focus("hidden"));
    assert_eq!(panel.route(&key(KeyCode::Enter)), Dispatch::Ignored);
}

// A nested scroll reveals a custom placement at its logical row, even when
// that row exceeds the terminal range. A width change remeasures the child.
#[test]
fn custom_layout_measures_and_reveals_nested_scroll_content() {
    struct Note;

    impl Component for Note {
        fn measure(&mut self, width: u16) -> Option<u16> {
            Some(16_u16.div_ceil(width.max(1)))
        }

        fn render(&mut self, frame: &mut Frame<'_>, cx: &ComponentContext<'_>) {
            for row in cx.area.y..cx.area.bottom() {
                frame.render_widget(
                    Line::from(cx.content_row(row).to_string()),
                    Rect::new(cx.area.x, row, cx.area.width, 1),
                );
            }
        }

        fn event(&mut self, event: &Event, cx: &ComponentContext<'_>) -> Dispatch {
            if let Event::Mouse(mouse) = event {
                return Dispatch::Event(PanelEvent::Submitted {
                    id: cx.id.to_owned(),
                    value: cx.content_row(mouse.row).to_string(),
                });
            }
            Dispatch::Ignored
        }
    }

    let content = Widget::custom_layout(
        vec![Widget::component("note", Note), Widget::input("after", "X")],
        |cx| {
            let width = cx.width / 2;
            let rows = cx.rows_for(0, width).unwrap();
            let start = usize::MAX - 16;
            vec![
                LayoutRect::new(1, start, width, rows),
                LayoutRect::new(1, start + rows, width, 1),
            ]
        },
    );
    let mut panel = Panel::new(Widget::scroll(
        "outer",
        Widget::column(vec![
            Widget::text("header").length(4),
            Widget::scroll("inner", content).length(3),
        ]),
    ));
    assert!(panel.focus("after"));
    let short = paint(&mut panel, 16, 3);
    assert_eq!(short.backend().buffer()[(1, 2)].symbol(), "X");

    let wide = paint(&mut panel, 16, 7);
    assert_eq!(wide.backend().buffer()[(1, 4)].symbol(), "0");
    assert_eq!(wide.backend().buffer()[(1, 6)].symbol(), "X");

    let narrow = paint(&mut panel, 8, 7);
    assert_eq!(narrow.backend().buffer()[(1, 4)].symbol(), "2");
    assert_eq!(narrow.backend().buffer()[(1, 6)].symbol(), "X");
    assert!(
        matches!(panel.route(&mouse(MouseEventKind::Down(MouseButton::Left), 1, 4)),
        Dispatch::Event(PanelEvent::Submitted { id, value }) if id == "note" && value == "2")
    );
}

// A container that cannot fit its fixed children cuts the ones that shrink,
// and leaves the others clipped in order as before.
#[test]
fn shrunk_children_share_the_shortfall_and_keep_their_minimum() {
    // Each child specifies its preferred length, minimum and shrink weight.
    for (width, sizes, expected) in [
        (10, [(6, 0, 0), (6, 0, 0), (6, 0, 0)], "aaaaaabbbb"),
        (10, [(6, 0, 1), (6, 0, 1), (6, 0, 1)], "aaaabbbccc"),
        // The fixed third child must keep its two cells when a minimum binds.
        (10, [(6, 6, 1), (6, 0, 1), (2, 0, 0)], "aaaaaabbcc"),
        (10, [(6, 5, 1), (6, 0, 1), (2, 0, 0)], "aaaaabbbcc"),
        // If the shrinkable panes run out of room, the rest is clipped in order.
        (10, [(6, 6, 1), (6, 3, 1), (2, 0, 0)], "aaaaaabbbc"),
        // Meeting a minimum exactly must preserve the existing rounding.
        (2, [(1, 1, 1), (1, 0, 1), (2, 0, 1)], "ac"),
    ] {
        let children = ["aaaaaa", "bbbbbb", "cccccc"]
            .into_iter()
            .zip(sizes)
            .map(|(text, (length, minimum, shrink))| {
                Widget::text(text)
                    .length(length)
                    .min_width(minimum)
                    .shrink(shrink)
            })
            .collect();
        let mut panel = Panel::new(Widget::row(children));
        let screen = paint(&mut panel, width, 1);
        let row: String = (0..width)
            .map(|column| screen.backend().buffer()[(column, 0)].symbol())
            .collect();
        assert_eq!(row, expected, "width {width}, sizes {sizes:?}");
    }
}

// Fixed children leave space over, and justify decides where it goes.
#[test]
fn justify_distributes_the_space_fixed_children_leave() {
    for (justify, columns) in [
        (Justify::Start, [0, 1, 2]),
        (Justify::Center, [3, 4, 5]),
        (Justify::End, [7, 8, 9]),
        (Justify::SpaceBetween, [0, 4, 8]),
        (Justify::SpaceAround, [1, 4, 7]),
    ] {
        let mut panel = Panel::new(
            Widget::row(vec![
                Widget::text("a").length(1),
                Widget::text("b").length(1),
                Widget::text("c").length(1),
            ])
            .justify(justify),
        );
        let screen = paint(&mut panel, 10, 1);
        let buffer = screen.backend().buffer();
        for (symbol, column) in ["a", "b", "c"].into_iter().zip(columns) {
            assert_eq!(buffer[(column, 0)].symbol(), symbol, "{justify:?}");
        }
    }
}

// Wrapped text reserves the rows it breaks into, so the widget after it keeps
// its place, and a wide word is broken where the columns end.
#[test]
fn wrapped_text_reserves_its_rows_and_breaks_wide_words() {
    let mut panel = Panel::new(Widget::scroll(
        "scroll",
        Widget::column(vec![
            Widget::text("one two three").wrap(),
            Widget::input("after", "X"),
        ]),
    ));
    // Three words over ten columns take two rows.
    let narrow = paint(&mut panel, 10, 6);
    assert_eq!(narrow.backend().buffer()[(0, 0)].symbol(), "o");
    assert_eq!(narrow.backend().buffer()[(0, 1)].symbol(), "t");
    assert_eq!(narrow.backend().buffer()[(0, 2)].symbol(), "X");

    // One row holds the whole sentence once there is room for it.
    let wide = paint(&mut panel, 20, 6);
    assert_eq!(wide.backend().buffer()[(0, 0)].symbol(), "o");
    assert_eq!(wide.backend().buffer()[(0, 1)].symbol(), "X");

    // A finite custom placement also measures its column before allocating
    // children. Its reserved rows must follow width changes at the same height.
    let mut placed = Panel::new(Widget::custom_layout(
        vec![Widget::column(vec![
            Widget::text("one two").wrap(),
            Widget::input("after", "K"),
        ])],
        |cx| vec![LayoutRect::new(0, 0, cx.width, cx.height.unwrap())],
    ));
    let wide = paint(&mut placed, 8, 4);
    assert_eq!(wide.backend().buffer()[(0, 1)].symbol(), "K");
    let narrow = paint(&mut placed, 4, 4);
    let buffer = narrow.backend().buffer();
    for (column, symbol) in ["t", "w", "o"].into_iter().enumerate() {
        assert_eq!(buffer[(column as u16, 1)].symbol(), symbol);
    }
    assert_eq!(buffer[(0, 2)].symbol(), "K");
    let wide = paint(&mut placed, 8, 4);
    assert_eq!(wide.backend().buffer()[(0, 1)].symbol(), "K");

    // Wide characters keep their two columns and never straddle the edge.
    let mut wide_table = Panel::new(Widget::scroll(
        "scroll",
        Widget::column(vec![
            Widget::text("界界界").wrap(),
            Widget::input("after", "X"),
        ]),
    ));
    let cells = paint(&mut wide_table, 5, 6);
    let buffer = cells.backend().buffer();
    assert_eq!(buffer[(0, 0)].symbol(), "界");
    assert_eq!(buffer[(2, 0)].symbol(), "界");
    assert_eq!(buffer[(0, 1)].symbol(), "界");
    assert_eq!(buffer[(0, 2)].symbol(), "X");

    // Without wrapping the same text stays on its single row.
    let mut clipped = Panel::new(Widget::scroll(
        "scroll",
        Widget::column(vec![
            Widget::text("one two three"),
            Widget::input("after", "X"),
        ]),
    ));
    let plain = paint(&mut clipped, 10, 6);
    assert_eq!(plain.backend().buffer()[(0, 1)].symbol(), "X");
}

// A viewport keeps the rows it measured while its tree and width are unchanged,
// and a control that grows asks for the new rows through its wake handle.
#[tokio::test]
async fn measured_rows_are_reused_until_the_tree_or_a_control_changes() {
    use std::sync::mpsc;
    use std::sync::{
        Arc,
        atomic::{AtomicU16, AtomicUsize, Ordering},
    };

    struct Growing {
        rows: Arc<AtomicU16>,
        measures: Arc<AtomicUsize>,
        wake: mpsc::Sender<ComponentWake>,
    }

    impl Component for Growing {
        fn measure(&mut self, _: u16) -> Option<u16> {
            self.measures.fetch_add(1, Ordering::AcqRel);
            Some(self.rows.load(Ordering::Acquire))
        }

        fn mounted(&mut self, wake: ComponentWake) {
            self.wake.send(wake).unwrap();
        }

        fn render(&mut self, _: &mut Frame<'_>, _: &ComponentContext<'_>) {}
    }

    let rows = Arc::new(AtomicU16::new(2));
    let measures = Arc::new(AtomicUsize::new(0));
    let (start, wake) = mpsc::channel();
    let mut panel = Panel::new(Widget::scroll(
        "scroll",
        Widget::column(vec![
            Widget::component(
                "grow",
                Growing {
                    rows: Arc::clone(&rows),
                    measures: Arc::clone(&measures),
                    wake: start,
                },
            ),
            Widget::input("after", "X"),
        ]),
    ));
    let wake = wake.try_recv().unwrap();

    let first = paint(&mut panel, 10, 6);
    assert_eq!(first.backend().buffer()[(0, 2)].symbol(), "X");
    assert_eq!(measures.load(Ordering::Acquire), 1);

    // A repaint without a tree change reuses the rows it already reserved.
    rows.store(4, Ordering::Release);
    let reuse = paint(&mut panel, 10, 6);
    assert_eq!(reuse.backend().buffer()[(0, 2)].symbol(), "X");
    assert_eq!(measures.load(Ordering::Acquire), 1, "no second measurement");

    // The control reports the new rows through its wake handle.
    assert!(wake.remeasure());
    let measured = paint(&mut panel, 10, 6);
    assert_eq!(measured.backend().buffer()[(0, 4)].symbol(), "X");
    assert_eq!(measures.load(Ordering::Acquire), 2);

    // A width change measures again as well.
    paint(&mut panel, 20, 6);
    assert_eq!(measures.load(Ordering::Acquire), 3);
}

// A row places each child in the rows that child needs; stretching is the
// default and keeps the height the row was given.
#[test]
fn a_row_places_its_children_on_the_cross_axis() {
    for (align, row) in [
        (Align::Start, 0),
        (Align::Center, 1),
        (Align::End, 2),
        (Align::Stretch, 0),
    ] {
        let mut panel = Panel::new(
            Widget::row(vec![Widget::text("a").length(3), Widget::text("b")]).align(align),
        );
        let screen = paint(&mut panel, 4, 3);
        let buffer = screen.backend().buffer();
        assert_eq!(buffer[(0, row)].symbol(), "a", "{align:?}");
        assert_eq!(buffer[(3, row)].symbol(), "b", "{align:?}");
        for other in (0..3).filter(|other| *other != row) {
            assert_eq!(
                buffer[(0, other)].symbol(),
                " ",
                "{align:?} left row {other} empty"
            );
        }
    }
}

// A cap in the middle must not give the last pane all of the excess.
#[test]
fn a_capped_middle_pane_preserves_equal_outer_weights() {
    let mut panel = Panel::new(Widget::row(vec![
        Widget::surface("left"),
        Widget::surface("center").max_width(2),
        Widget::surface("right"),
    ]));
    let mut screen = Terminal::new(TestBackend::new(30, 1)).unwrap();
    let mut widths = Vec::new();
    screen
        .draw(|frame| panel.draw_with(frame, frame.area(), |_, rect, _| widths.push(rect.width)))
        .unwrap();
    assert_eq!(widths, [14, 2, 14]);
}

// A client that owns a worker must be able to cancel it and retire its wake
// handle even if a different control immediately reuses the same id.
#[tokio::test]
async fn retained_components_keep_edits_and_retire_their_workers() {
    use std::sync::mpsc;
    struct Worker {
        start: mpsc::Sender<ComponentWake>,
        stop: mpsc::Sender<()>,
    }
    impl Component for Worker {
        fn mounted(&mut self, wake: ComponentWake) {
            self.start.send(wake).unwrap();
        }
        fn unmounted(&mut self) {
            self.stop.send(()).unwrap();
        }
        fn render(&mut self, _: &mut Frame<'_>, _: &ComponentContext<'_>) {}
    }
    let (start, handle) = mpsc::channel();
    let (stop, closed) = mpsc::channel();
    let mut panel = Panel::new(Widget::component("view", Worker { start, stop }));
    let wake = handle.try_recv().unwrap();
    assert!(wake.invalidate());
    panel.changed().await;
    let address = panel.address("view").unwrap();
    let editor = || Widget::component("view", crate::Editor::new(""));
    panel.replace(editor());
    assert!(closed.try_recv().is_ok());
    assert!(!wake.invalidate());
    assert!(!panel.accepts(&address));
    panel.dispatch(&Event::Paste("草稿".into()));
    panel.replace(Widget::row(vec![Widget::text("label"), editor()]));
    assert_eq!(
        panel.component::<crate::Editor>("view").unwrap().text(),
        "草稿"
    );
}

// A selection style follows the subtree, and child overrides can change its
// foreground without replacing the inherited background.
#[test]
fn highlight_styles_inherit_and_compose_in_their_subtree() {
    let mut panel = Panel::new(Widget::column(vec![
        Widget::column(vec![
            Widget::list("local", list(1), 0).length(1),
            Widget::list("override", list(1), 0)
                .highlight_style(Style::new().fg(Color::Magenta))
                .length(1),
        ])
        .highlight_style(Style::new().fg(Color::Yellow).bg(Color::Blue))
        .length(2),
        Widget::list("outside", list(1), 0),
    ]));
    panel.set_theme(Theme::default().with(Role::Selection, Style::new().bg(Color::Red)));
    let screen = paint(&mut panel, 10, 3);
    let buffer = screen.backend().buffer();
    assert_eq!(buffer[(0, 0)].fg, Color::Yellow);
    assert_eq!(buffer[(0, 0)].bg, Color::Blue);
    assert_eq!(buffer[(0, 1)].fg, Color::Magenta);
    assert_eq!(buffer[(0, 1)].bg, Color::Blue);
    assert_eq!(buffer[(0, 2)].bg, Color::Red);
}

// A theme swap must take effect on retained widgets and keep local overrides.
#[test]
fn semantic_palette_follows_depth_and_preserves_explicit_child_styles() {
    use crate::ColorDepth;
    let mut panel = Panel::new(
        Widget::column(vec![
            Widget::text("a"),
            Widget::text("b").style(Style::new().fg(Color::Green)),
            Widget::list("rows", list(1), 0),
        ])
        .role(Role::Accent),
    );
    let theme = Theme::default()
        .with(Role::Accent, Style::new().fg(Color::Rgb(255, 0, 0)))
        .with(Role::Selection, Style::new().bg(Color::Blue));
    for (depth, expected) in [
        (ColorDepth::Ansi256, Color::Indexed(196)),
        (ColorDepth::Ansi16, Color::LightRed),
        (ColorDepth::Monochrome, Color::Reset),
    ] {
        panel.set_theme(theme.clone().adapted(depth));
        let t = paint(&mut panel, 10, 3);
        let buf = t.backend().buffer();
        assert_eq!(buf[(0, 0)].fg, expected);
        assert_eq!(buf[(0, 1)].fg, Color::Green);
        if depth == ColorDepth::Monochrome {
            assert!(buf[(0, 2)].modifier.contains(Modifier::REVERSED));
        } else {
            assert_eq!(buf[(0, 2)].bg, Color::Blue);
        }
    }
}

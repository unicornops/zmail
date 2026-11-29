//! The reading pane below the message list (#223): the list above the
//! reader beside the sidebar, a draggable list height that is saved, the
//! narrow layouts, and keyboard navigation between the two panes.

use std::time::Duration;

use gpui::{
    AppContext as _, Bounds, Modifiers, Pixels, TestAppContext, VisualTestContext, point, px,
};
use zmail_core::preferences::{PaneWidths, ReadingPanePosition};

use super::{
    Harness, Setup, click, focused_pane, keys, open_workspace_with, resize, selected_thread,
};
use crate::layout::{LayoutMode, SinglePane};
use crate::pane::Pane;
use crate::styles::{
    DETAIL_MIN_HEIGHT, MESSAGE_LIST_HEIGHT, MESSAGE_LIST_MIN_HEIGHT, SIDEBAR_WIDTH,
};
use crate::{InitialView, WorkspaceView};

/// The horizontal divider between the list and the reader.
const HANDLE: &str = "split-handle-list-height-split";

/// Opens the inbox with the reading pane saved below the list, and
/// `widths` saved as the pane sizes.
fn open_below(
    cx: &mut TestAppContext,
    widths: PaneWidths,
) -> (gpui::Entity<WorkspaceView>, &mut VisualTestContext, Harness) {
    open_workspace_with(
        cx,
        Setup::Mail,
        |_| InitialView::Inbox,
        |store| {
            store
                .update_ui_preferences(|preferences| {
                    preferences.reading_pane = ReadingPanePosition::Bottom;
                    preferences.pane_widths = widths;
                })
                .expect("the preferences save");
        },
    )
}

fn bounds(selector: &'static str, cx: &mut VisualTestContext) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

/// The list height the layout gives, when the reader is below the list.
fn list_height(view: &gpui::Entity<WorkspaceView>, cx: &mut VisualTestContext) -> Option<f32> {
    cx.read_entity(view, |view, _| {
        view.pane_layout().reader_below.map(|split| split.height)
    })
}

/// Drags the divider `dy` pixels down from its centre.
fn drag_handle(dy: f32, cx: &mut VisualTestContext) {
    let start = bounds(HANDLE, cx).center();
    let button = Some(gpui::MouseButton::Left);
    cx.simulate_event(gpui::MouseDownEvent {
        position: start,
        button: gpui::MouseButton::Left,
        modifiers: Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    });
    for step in [dy / 4., dy] {
        cx.simulate_event(gpui::MouseMoveEvent {
            position: point(start.x, start.y + px(step)),
            pressed_button: button,
            modifiers: Modifiers::none(),
        });
    }
    cx.simulate_event(gpui::MouseUpEvent {
        position: point(start.x, start.y + px(dy)),
        button: gpui::MouseButton::Left,
        modifiers: Modifiers::none(),
        click_count: 1,
    });
    cx.run_until_parked();
}

/// Asserts the list sits above the divider and the reader below it, both
/// starting at `left`.
fn assert_reader_below_list(left: f32, cx: &mut VisualTestContext) {
    let row = bounds("thread-row-0", cx);
    let handle = bounds(HANDLE, cx);
    let reader = bounds("reader-more", cx);
    assert!(row.bottom() <= handle.top() + px(1.), "{row:?} {handle:?}");
    assert!(
        reader.top() >= handle.bottom() - px(1.),
        "{reader:?} {handle:?}"
    );
    assert!(
        (f32::from(row.left()) - left).abs() < 2.,
        "the list starts at {left}: {row:?}"
    );
    assert!(
        (f32::from(handle.left()) - left).abs() < 4.,
        "the divider spans the column: {handle:?}"
    );
    assert!(
        cx.debug_bounds("split-handle-list-split").is_none(),
        "no divider beside the list"
    );
}

#[gpui::test]
fn the_reader_is_drawn_below_the_list(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open_below(cx, PaneWidths::default());

    // Wide: the sidebar, then the list over the reader.
    resize(1440., cx);
    assert_eq!(list_height(&view, cx), Some(MESSAGE_LIST_HEIGHT));
    assert!(cx.debug_bounds("sidebar-drafts").is_some());
    assert_reader_below_list(SIDEBAR_WIDTH, cx);
    let handle = bounds(HANDLE, cx);
    assert!(
        f32::from(handle.size.width) >= 1440. - SIDEBAR_WIDTH - 8.,
        "{handle:?}"
    );

    // 760-1099px: the sidebar becomes an overlay and the split takes the
    // whole width.
    resize(900., cx);
    assert!(cx.debug_bounds("sidebar-drafts").is_none());
    assert!(list_height(&view, cx).is_some());
    assert_reader_below_list(0., cx);

    // Below 760px: one pane at a time, as with the reader beside the list.
    resize(720., cx);
    assert_eq!(
        cx.read_entity(&view, |view, _| view.pane_layout().mode),
        LayoutMode::Single
    );
    assert!(cx.debug_bounds("reader-more").is_none());
    assert!(cx.debug_bounds(HANDLE).is_none());
    keys("enter", cx);
    assert!(cx.debug_bounds("reader-more").is_some());
    assert!(cx.debug_bounds("single-pane-back").is_some());
    click("single-pane-back", cx);
    assert_eq!(
        cx.read_entity(&view, |view, _| view.single_pane),
        SinglePane::List
    );

    // Wide again: the split returns.
    resize(1440., cx);
    assert_reader_below_list(SIDEBAR_WIDTH, cx);
}

#[gpui::test]
fn the_dragged_list_height_is_saved_and_clamped(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_below(cx, PaneWidths::default());
    resize(1440., cx);

    // Drag the divider 40px down.
    let start = bounds(HANDLE, cx).center();
    drag_handle(40., cx);
    assert_eq!(list_height(&view, cx), Some(MESSAGE_LIST_HEIGHT + 40.));
    let divider = bounds(HANDLE, cx).center().y;
    assert!(
        (f32::from(divider - start.y) - 40.).abs() < 1.,
        "the divider follows the pointer"
    );

    // Saved once the drag settles.
    let saved = |harness: &Harness| {
        harness
            .store
            .ui_preferences()
            .expect("the preferences load")
            .pane_widths
    };
    assert_eq!(saved(&harness).message_list_height, None);
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(
        saved(&harness).message_list_height,
        Some(MESSAGE_LIST_HEIGHT + 40.)
    );

    // Dragged far down, the list stops where the reader keeps its
    // minimum height.
    let max = cx
        .read_entity(&view, |view, _| view.pane_layout().reader_below)
        .expect("the reader is below the list")
        .max;
    drag_handle(2000., cx);
    assert_eq!(list_height(&view, cx), Some(max));

    // A shorter window clamps the list so the reader keeps its minimum;
    // the saved height is kept for when the window grows again.
    cx.simulate_resize(gpui::size(px(1440.), px(480.)));
    cx.run_until_parked();
    let short = cx
        .read_entity(&view, |view, _| view.pane_layout().reader_below)
        .expect("the reader is below the list");
    assert!(short.height <= short.max && short.height >= MESSAGE_LIST_MIN_HEIGHT);
    let handle = bounds(HANDLE, cx);
    assert!(
        480. - f32::from(handle.bottom()) >= DETAIL_MIN_HEIGHT - 4.,
        "the reader keeps {DETAIL_MIN_HEIGHT}px: {handle:?}"
    );
    assert!(cx.debug_bounds("reader-more").is_some());
    resize(1440., cx);
    assert_eq!(list_height(&view, cx), Some(max));
}

#[gpui::test]
fn the_saved_list_height_applies_at_startup(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open_below(
        cx,
        PaneWidths {
            message_list_height: Some(300.),
            ..PaneWidths::default()
        },
    );
    resize(1440., cx);
    assert_eq!(list_height(&view, cx), Some(300.));
}

#[gpui::test]
fn the_keyboard_moves_between_the_list_and_the_reader_below_it(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_below(cx, PaneWidths::default());
    resize(1440., cx);
    assert_eq!(focused_pane(&view, cx), Some(Pane::MessageList));

    // The arrows move through the list and the reader below follows.
    keys("down", cx);
    assert_eq!(selected_thread(&view, cx), Some(harness.threads[1]));
    assert!(cx.debug_bounds("reader-more").is_some());

    // F6 goes from the list to the reader, on to the sidebar and back.
    keys("f6", cx);
    assert_eq!(focused_pane(&view, cx), Some(Pane::Detail));
    keys("up down", cx);
    assert_eq!(selected_thread(&view, cx), Some(harness.threads[1]));
    keys("f6", cx);
    assert_eq!(focused_pane(&view, cx), Some(Pane::Sidebar));
    keys("f6", cx);
    assert_eq!(focused_pane(&view, cx), Some(Pane::MessageList));
    keys("shift-f6", cx);
    assert_eq!(focused_pane(&view, cx), Some(Pane::Sidebar));
    keys("shift-f6", cx);
    assert_eq!(focused_pane(&view, cx), Some(Pane::Detail));

    // Clicking a row shows it in the reader below.
    click("thread-row-2", cx);
    assert_eq!(selected_thread(&view, cx), Some(harness.threads[2]));
    assert_eq!(focused_pane(&view, cx), Some(Pane::MessageList));
    assert_reader_below_list(SIDEBAR_WIDTH, cx);
}

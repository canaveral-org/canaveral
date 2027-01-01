//! What the tests of the window share: a fake API, a session file of their
//! own and a way to wait for the SDK's runtime. The fake API uses no network
//! or session file in the home folder.

#![allow(dead_code, reason = "each test program and example uses a part of it")]

use std::{
    thread,
    time::{Duration, Instant},
};

#[cfg(feature = "daemon-integration")]
pub(crate) mod daemon;
mod fixture;
pub(crate) mod shop;
pub(crate) mod walk;

pub(crate) use canaveral_console::window_options;
use canaveral_console::{
    api::Connection, bridge, init, kit::Field, screens::connection::ConnectionScreen, shell::Shell,
};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, Modifiers, Role, TestAppContext, VisualTestContext,
    test::{TestQueryExt as _, TestWindowExt as _},
};

pub(crate) use fixture::*;

/// Opens the window on this connection. It stays on the Connection screen, so
/// that a test decides which screen reads from the fake API.
pub(crate) async fn open(
    cx: &mut TestAppContext,
    connection: Connection,
) -> (AnyWindowHandle, Entity<Shell>) {
    // The SDK's runtime has threads of its own, which wake GPUI's tasks. This
    // is how GPUI lets a test do that.
    cx.executor().allow_parking();
    cx.update(|cx| {
        init(connection, cx).unwrap();
        gpui_kit::open_window(window_options(), cx, Shell::build_on_connection)
    })
    .await
    .unwrap()
}

/// Waits until every request on the SDK's runtime has handed back its result
/// and the window has taken it in. A list that was read a moment ago waits for
/// its turn on the clock of the test, which stands still by itself. So when no
/// answer comes for a while that clock moves, by two seconds at most.
pub(crate) fn settle(cx: &mut TestAppContext) {
    let mut turns = 0;
    let mut waiting = Instant::now();
    for _ in 0..5_000 {
        cx.run_until_parked();
        if cx.update(|cx| bridge::pending(cx)) == 0 {
            cx.run_until_parked();
            if cx.update(|cx| bridge::pending(cx)) == 0 {
                return;
            }
        }
        if turns < 8 && waiting.elapsed() >= Duration::from_millis(300) {
            cx.executor().advance_clock(Duration::from_millis(250));
            turns += 1;
            waiting = Instant::now();
        }
        thread::sleep(Duration::from_millis(1));
    }
    panic!("the SDK's runtime did not settle");
}

/// The session's state.
pub(crate) fn state(cx: &mut TestAppContext) -> canaveral_console::model::session::Session {
    cx.update(|cx| {
        canaveral_console::api::Session::global(cx)
            .read(cx)
            .state()
            .clone()
    })
}

/// The text a screen reader gets for the whole window.
pub(crate) fn spoken(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    gpui_kit::VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.debug_a11y_tree_json().unwrap()
    })
    .unwrap()
}

/// The texts of the regions that are read out when they change.
pub(crate) fn said_aloud(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    let nodes = walk::Tree::read(cx, window).nodes.into_iter();
    nodes
        .filter(|node| node.role == "Status")
        .map(|node| node.name)
        .collect()
}

/// The title that the bar at the top of the window shows.
pub(crate) fn screen_title(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    spoken(cx, window);
    cx.update_window(window, |_, window, _| {
        let title = window.find("screen-title");
        title.label().expect("the screen has a title").to_owned()
    })
    .unwrap()
}

/// A field of the Connection screen, chosen by `pick`.
pub(crate) fn field(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
    pick: impl FnOnce(&ConnectionScreen) -> Field,
) -> Field {
    cx.update(|cx| pick(shell.read(cx).connection().read(cx)))
}

/// Types `text` into a field, as a person would after clicking it.
pub(crate) fn type_into(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    field: &Field,
    text: &str,
) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        field.focus(window, cx);
        window.render_frame(cx);
        window.input(text, cx);
    })
    .unwrap();
}

/// Clicks the control with this id, then waits for the SDK.
pub(crate) fn click(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: impl Into<gpui_kit::ElementId>,
) {
    let id = id.into();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(id, cx);
    })
    .unwrap();
    settle(cx);
}

pub(crate) fn row_action(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    row: &str,
    action: &str,
) {
    open_row_menu(cx, window, row);
    click(
        cx,
        window,
        gpui_kit::ElementId::Name(action.to_owned().into()),
    );
}

pub(crate) fn choose_menu_item(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    let menu = walk::Tree::read(cx, window);
    let items = menu
        .nodes
        .iter()
        .filter(|node| node.role == "MenuItem")
        .count();
    for _ in 0..=items {
        if walk::Tree::read(cx, window)
            .nodes
            .iter()
            .any(|node| node.role == "MenuItem" && node.name == name && node.selected)
        {
            press(cx, window, &["enter"]);
            return;
        }
        press(cx, window, &["down"]);
    }
    panic!("menu did not offer {name}");
}

pub(crate) fn open_row_menu(cx: &mut TestAppContext, window: AnyWindowHandle, row: &str) {
    click(cx, window, format!("actions-{row}"));
}

/// Empties a field, then types `text` into it.
pub(crate) fn retype(cx: &mut TestAppContext, window: AnyWindowHandle, field: &Field, text: &str) {
    cx.update_window(window, |_, window, cx| field.clear(window, cx))
        .unwrap();
    type_into(cx, window, field, text);
}

/// The value of a field.
pub(crate) fn value(cx: &mut TestAppContext, field: &Field) -> String {
    cx.update(|cx| field.value(cx))
}

/// The profiles that the Connection screen lists.
pub(crate) fn profiles(
    cx: &mut TestAppContext,
) -> Vec<canaveral_console::model::session::ProfileRow> {
    cx.update(|cx| {
        canaveral_console::api::Session::global(cx)
            .read(cx)
            .profiles()
            .to_vec()
    })
}

/// The operations the fake installation was asked for, in order.
pub(crate) fn operations(fixture: &Fixture) -> Vec<String> {
    fixture
        .api
        .requests()
        .into_iter()
        .filter(|request| request.operation != "watchResources")
        .map(|request| request.operation)
        .collect()
}

/// Chooses `option` in the picker or the menu `id`, as a person does: open it,
/// then click the option.
pub(crate) fn choose(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: impl Into<gpui_kit::ElementId>,
    option: &str,
) {
    click(cx, window, id);
    let mut context = VisualTestContext::from_window(window, cx);
    let centre = context.update(|window, cx| {
        window.render_frame(cx);
        window
            .find_all_by_role(Role::MenuItem)
            .into_iter()
            .find(|item| item.label() == Some(option))
            .unwrap_or_else(|| panic!("no option {option}"))
            .bounds()
            .center()
    });
    context.simulate_click(centre, Modifiers::none());
    settle(cx);
}

/// Goes to a screen, draws it and waits for what it reads.
pub(crate) fn visit(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    shell: &Entity<Shell>,
    route: canaveral_console::model::route::Route,
) {
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(route, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    settle(cx);
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
}

/// The organisations that the screens share.
pub(crate) fn organisations_state(
    cx: &mut TestAppContext,
) -> canaveral_console::model::live::LiveState<Vec<canaveral_sdk::types::OrganisationListItem>> {
    cx.update(|cx| {
        canaveral_console::api::live::organisations(cx)
            .read(cx)
            .state()
            .clone()
    })
}

/// Presses keys in the window, then waits for the SDK.
pub(crate) fn press(cx: &mut TestAppContext, window: AnyWindowHandle, keys: &[&str]) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        for key in keys {
            window.press(key, cx);
        }
        window.render_frame(cx);
    })
    .unwrap();
    settle(cx);
}

/// Clicks the control `id` inside the element `scope`, then waits for the SDK.
pub(crate) fn click_within(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    scope: impl Into<gpui_kit::ElementId>,
    id: impl Into<gpui_kit::ElementId>,
) {
    let (scope, id) = (scope.into(), id.into());
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.within(scope).click(id, cx);
    })
    .unwrap();
    settle(cx);
}

/// What the bar above the screen says about the session, if anything.
pub(crate) fn notice(cx: &mut TestAppContext, window: AnyWindowHandle) -> Option<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let id = gpui_kit::ElementId::from("session");
        let elements = window.elements();
        let notice = elements
            .iter()
            .find(|element| element.path().last() == Some(&id));
        notice.map(|notice| notice.label().expect("it has words").to_owned())
    })
    .unwrap()
}

/// Whether a dialog is open, after its frames are drawn.
pub(crate) fn dialog_open(cx: &mut TestAppContext, window: AnyWindowHandle) -> bool {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        canaveral_console::kit::has_dialog(window, cx)
    })
    .unwrap()
}

/// The name of what has the focus, or its role when it has no name.
pub(crate) fn focused(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let element = window
            .elements()
            .into_iter()
            .filter(|element| element.focused() == Some(true))
            .max_by_key(|element| element.path().len());
        match element {
            None => String::new(),
            Some(element) => element
                .label()
                .map_or_else(|| format!("{:?}", element.role()), str::to_owned),
        }
    })
    .unwrap()
}

/// Scrolls to the control with this id, clicks it and waits for the SDK, for a
/// control below the fold.
pub(crate) fn click_far(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: impl Into<gpui_kit::ElementId>,
) {
    press_far(cx, window, id);
    settle(cx);
}

/// Clicks a control below the fold, without waiting for what follows.
pub(crate) fn press_far(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: impl Into<gpui_kit::ElementId>,
) {
    let id = id.into();
    bring_into_view(cx, window, &id, over_the_screen);
    cx.update_window(window, |_, window, cx| window.click(id, cx))
        .unwrap();
}

/// Scrolls the screen to its end. Where the control with this id is above that,
/// turns the wheel from the top until it is in view. How far that is differs
/// with the platform.
fn bring_into_view(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: &gpui_kit::ElementId,
    left: fn(gpui_kit::Pixels) -> gpui_kit::Pixels,
) {
    let shows = |cx: &mut TestAppContext, room: f32| {
        cx.update_window(window, |_, window, _| {
            let end = window.viewport_size().height - gpui_kit::px(room);
            window
                .try_find(id.clone())
                .is_some_and(|it| it.visible() && it.bounds().bottom() <= end)
        })
        .unwrap()
    };
    scroll_at(cx, window, -100_000., left);
    if shows(cx, 0.) {
        return;
    }
    scroll_at(cx, window, 100_000., left);
    for _ in 0..80 {
        // Below the frame around the screen nothing can be clicked.
        if shows(cx, 40.) {
            return;
        }
        scroll_at(cx, window, -60., left);
    }
}

/// Like `click_far`, in the panel at the right edge of the window.
pub(crate) fn click_far_in_panel(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: impl Into<gpui_kit::ElementId>,
) {
    let id = id.into();
    bring_into_view(cx, window, &id, over_the_panel);
    click(cx, window, id);
}

/// Scrolls the screen to its end.
pub(crate) fn scroll_to_end(cx: &mut TestAppContext, window: AnyWindowHandle) {
    scroll_at(cx, window, -100_000., over_the_screen);
}

/// Finds the first complete line and its offset within the visible list.
pub(crate) fn first_visible_log_line(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    list: &'static str,
) -> (String, gpui_kit::Pixels) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let viewport = window.find(list).bounds();
        let elements = window.elements();
        let row = elements
            .iter()
            .filter(|item| {
                item.role() == Some(Role::ListItem)
                    && item.visible()
                    && item.bounds().top() >= viewport.top()
                    && item.bounds().bottom() <= viewport.bottom()
            })
            .min_by_key(|item| item.bounds().top())
            .expect("one complete log line is visible");
        (
            row.label().unwrap().to_owned(),
            row.bounds().top() - viewport.top(),
        )
    })
    .unwrap()
}

/// A wrapped notice stays inside the same column as the output.
pub(crate) fn assert_log_notice_fits(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    list: &'static str,
    prefix: &str,
) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let viewport = window.find(list).bounds();
        let notice = window
            .elements()
            .into_iter()
            .find(|item| {
                item.role() == Some(Role::ListItem)
                    && item.label().is_some_and(|label| label.starts_with(prefix))
            })
            .expect("the test notice was drawn");
        let bounds = notice.bounds();
        assert!(
            bounds.left() >= viewport.left() && bounds.right() <= viewport.right(),
            "{bounds:?} inside {viewport:?}"
        );
        assert!(
            bounds.size.height >= gpui_kit::px(58.),
            "the notice wraps onto a second line: {bounds:?}"
        );
        let rule_id = gpui_kit::ElementId::from("log-notice-rule");
        let rule = window
            .elements()
            .into_iter()
            .find(|item| {
                item.path().starts_with(notice.path()) && item.path().last() == Some(&rule_id)
            })
            .expect("the divider ends the same notice");
        assert!(
            (viewport.right() - rule.bounds().right()) <= gpui_kit::px(36.),
            "the rule reaches the far edge of the log: {:?} inside {viewport:?}",
            rule.bounds()
        );
    })
    .unwrap();
}

/// Reads earlier lines with phased trackpad gestures that begin over the log list.
pub(crate) fn swipe_back_in_logs(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    list: &'static str,
) {
    use gpui_kit::{Bounds, InputEvent as _, ScrollDelta, ScrollEvent, TouchPhase, point, px};

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let viewport = window
            .find(list)
            .bounds()
            .intersect(&Bounds::new(point(px(0.), px(0.)), window.viewport_size()));
        assert!(
            viewport.size.height > px(24.),
            "Log viewport is too small: {viewport:?}"
        );
        for _ in 0..12 {
            for (delta, touch_phase) in [
                (0., TouchPhase::Started),
                (40., TouchPhase::Moved),
                (40., TouchPhase::Moved),
                (0., TouchPhase::Ended),
            ] {
                let event = ScrollEvent {
                    position: viewport.center(),
                    delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
                    touch_phase,
                    ..Default::default()
                };
                window.dispatch_event(event.to_platform_input(), cx);
                window.render_frame(cx);
            }
        }
    })
    .unwrap();
}

/// Scrolls the panel beside the canvas to its end.
pub(crate) fn scroll_panel_to_end(cx: &mut TestAppContext, window: AnyWindowHandle) {
    scroll_at(cx, window, -100_000., over_the_panel);
}

/// The middle of the screen, right of the navigation, also in a small window.
fn over_the_screen(width: gpui_kit::Pixels) -> gpui_kit::Pixels {
    gpui_kit::px(800.).min(width - gpui_kit::px(100.))
}

/// The panel at the right edge of the window.
fn over_the_panel(width: gpui_kit::Pixels) -> gpui_kit::Pixels {
    width - gpui_kit::px(100.)
}

/// Turns the wheel by this much, this far from the left of a window with this
/// width.
fn scroll_at(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    by: f32,
    left: impl FnOnce(gpui_kit::Pixels) -> gpui_kit::Pixels,
) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let left = left(window.viewport_size().width);
        let event = gpui_kit::ScrollEvent {
            position: gpui_kit::point(left, gpui_kit::px(400.)),
            delta: gpui_kit::ScrollDelta::Pixels(gpui_kit::point(
                gpui_kit::px(0.),
                gpui_kit::px(by),
            )),
            ..Default::default()
        };
        window.dispatch_event(gpui_kit::InputEvent::to_platform_input(event), cx);
        window.render_frame(cx);
    })
    .unwrap();
}

/// Audits every disabled button, including controls below the fold.
pub(crate) fn panel_disabled_reasons(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    reasons: &[&str],
) -> usize {
    use canaveral_console::service_panel::model::text::SETTING_NAMES;
    use gpui_kit::{ElementId, Role};
    let tabs = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window
                .within("service-panel")
                .find_all_by_role(Role::Tab)
                .into_iter()
                .map(|tab| tab.label().unwrap().to_owned())
                .collect::<Vec<_>>()
        })
        .unwrap();
    assert_eq!(tabs.len(), 5);
    let mut count = 0;
    for tab in tabs {
        click(cx, window, tab.clone());
        if tab == "Settings" {
            let technical = SETTING_NAMES
                .iter()
                .position(|name| *name == "Technical details")
                .unwrap();
            click(
                cx,
                window,
                ElementId::named_usize("setting-link", technical),
            );
            click_within(cx, window, "technical", "toggle");
        }
        count += disabled_panel_tab(cx, window, &tab, reasons);
    }
    count
}

pub(crate) fn disabled_panel_tab(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    tab: &str,
    reasons: &[&str],
) -> usize {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let panel = window.within("service-panel");
        assert_eq!(panel.find(tab.to_owned()).selected(), Some(true));
        let disabled = panel
            .find_all_by_role(gpui_kit::Role::Button)
            .into_iter()
            .filter(|button| button.disabled() == Some(true))
            .collect::<Vec<_>>();
        for button in &disabled {
            let name = button.label().unwrap_or_default().to_lowercase();
            assert!(
                reasons
                    .iter()
                    .any(|reason| name.contains(&reason.to_lowercase())),
                "{tab}: disabled button {name:?} has no reason ({:?})",
                button.path()
            );
        }
        disabled.len()
    })
    .unwrap()
}

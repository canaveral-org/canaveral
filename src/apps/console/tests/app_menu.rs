//! The application's menus in its window, where the desktop shows none.

mod common;

use canaveral_console::{
    model::{
        route::{Route, AREAS},
        text,
    },
    shell::Shell,
};
use common::{
    open, press, settle, visit,
    walk::{self, Tree},
    Fixture, LAB, PROJECT,
};
use gpui_kit::{
    test::{TestQueryExt as _, TestWindowExt as _},
    AnyWindowHandle, AppContext as _, Decorations, Entity, PlatformTarget, TestAppContext, Tiling,
    VisualTestContext,
};

/// The window as GNOME shows it on Wayland, where the application draws the
/// title bar on every platform.
async fn undecorated(cx: &mut TestAppContext) -> (Fixture, AnyWindowHandle, Entity<Shell>) {
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(20);
    fixture.api.reply_by("getVm", |_| {
        canaveral_sdk::testing::FakeResponse::new(200, common::builder())
    });
    let (window, shell) = open(cx, fixture.connection()).await;
    let tiling = Tiling::default();
    cx.simulate_window_decorations_change(window, Decorations::Client { tiling });
    settle(cx);
    (fixture, window, shell)
}

fn focused(cx: &mut TestAppContext, window: AnyWindowHandle) -> Option<String> {
    let tree = Tree::read(cx, window);
    tree.focused().map(|node| node.name.clone())
}

/// The name of a button of the window, from its id.
fn capital(id: &str) -> String {
    id[..1].to_uppercase() + &id[1..]
}

/// The entries of the open menu, and whether each can be chosen.
fn entries(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<(String, bool)> {
    let tree = Tree::read(cx, window);
    let entries = tree.nodes.iter().filter(|node| node.role == "MenuItem");
    entries
        .map(|node| (node.name.clone(), node.is_enabled()))
        .collect()
}

/// Opens the Go menu with the keyboard and chooses an entry.
fn go(cx: &mut TestAppContext, window: AnyWindowHandle, entry: &str) {
    press(cx, window, &["f10", "enter", "right"]);
    let enabled = entries(cx, window)
        .into_iter()
        .filter(|(_, enabled)| *enabled);
    let names: Vec<_> = enabled.map(|(name, _)| name).collect();
    let at = names.iter().position(|name| name == entry);
    let at = at.unwrap_or_else(|| panic!("no {entry} in {names:?}"));
    for _ in 0..=at {
        press(cx, window, &["down"]);
    }
    press(cx, window, &["enter"]);
    settle(cx);
}

#[gpui_kit::test]
async fn the_menus_lead_to_every_place_with_only_a_keyboard(cx: &mut TestAppContext) {
    let (_fixture, window, shell) = undecorated(cx).await;
    let route = |cx: &mut TestAppContext| cx.update(|cx| shell.read(cx).route());
    let start = route(cx);
    for place in Route::all().filter(|place| *place != start) {
        // The main screen of an area goes by the name of the area.
        let main = AREAS.iter().find(|area| area.main() == place);
        go(cx, window, main.map_or(place.title(), |area| area.title));
        assert_eq!(route(cx), place);
        assert!(focused(cx, window).is_some(), "{place:?} has no focus");
        assert!(Tree::read(cx, window).menu().is_none());
        // The keys of the window still work, without a click.
        press(cx, window, &["secondary-["]);
        assert_ne!(route(cx), place);
    }
}

/// The bar grows with the text, and what is below it gives way.
#[gpui_kit::test]
async fn the_menus_fit_in_the_bar_at_every_text_size(cx: &mut TestAppContext) {
    let (_fixture, window, _shell) = undecorated(cx).await;
    for (width, height) in [(1280., 800.), (720., 480.)] {
        VisualTestContext::from_window(window, cx)
            .simulate_resize(gpui_kit::size(gpui_kit::px(width), gpui_kit::px(height)));
        for percent in [100, 150, 200] {
            cx.update(|cx| canaveral_console::kit::text_size::set(percent, cx));
            settle(cx);
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let bar = window.find("menus").bounds();
                // The line below the bar is a part of it.
                let line = gpui_kit::px(1.);
                let elements = window.elements();
                for name in [text::APP_NAME, "Go", "View"] {
                    let menu = elements.iter().find(|it| it.label() == Some(name));
                    let menu = menu.unwrap_or_else(|| panic!("no {name}")).bounds();
                    assert!(
                        menu.top() >= bar.top() - line && menu.bottom() <= bar.bottom() + line,
                        "{name} {menu:?} is not in {bar:?} at {percent} % and {height}"
                    );
                }
                let find = elements
                    .iter()
                    .find(|it| it.label() == Some(text::frame::FIND));
                let below = find.expect("the bar has Find or do").bounds();
                assert!(below.top() >= bar.bottom(), "{below:?} is under {bar:?}");
            })
            .unwrap();
        }
    }
}

#[gpui_kit::test]
async fn escape_leads_back_from_the_menus(cx: &mut TestAppContext) {
    let (_fixture, window, _shell) = undecorated(cx).await;
    // Only the window in use tells where the focus goes.
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    press(cx, window, &["tab", "tab", "tab"]);
    let before = focused(cx, window);
    assert!(before.is_some());

    press(cx, window, &["f10"]);
    assert_eq!(focused(cx, window).as_deref(), Some(text::APP_NAME));
    press(cx, window, &["escape"]);
    assert_eq!(focused(cx, window), before);

    // With a menu open, the first Escape closes only the menu.
    press(cx, window, &["f10", "enter", "right", "escape"]);
    assert!(Tree::read(cx, window).menu().is_none());
    assert_eq!(focused(cx, window).as_deref(), Some(text::APP_NAME));
    press(cx, window, &["escape"]);
    assert_eq!(focused(cx, window), before);

    // Another window is used for a while.
    press(cx, window, &["f10"]);
    VisualTestContext::from_window(window, cx).deactivate_window();
    settle(cx);
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    settle(cx);
    press(cx, window, &["escape"]);
    assert_eq!(focused(cx, window), before);

    // Whoever left the menus with Tab is not taken back by a later Escape.
    press(cx, window, &["f10"]);
    press(cx, window, &["shift-tab"]);
    let left = focused(cx, window);
    assert_ne!(left.as_deref(), Some(text::APP_NAME));
    press(cx, window, &["tab"]);
    assert_eq!(focused(cx, window).as_deref(), Some(text::APP_NAME));
    press(cx, window, &["escape"]);
    assert_eq!(focused(cx, window).as_deref(), Some(text::APP_NAME));
}

#[gpui_kit::test]
async fn back_and_forward_are_offered_only_where_they_lead_somewhere(cx: &mut TestAppContext) {
    let (_fixture, window, shell) = undecorated(cx).await;
    let offered = |cx: &mut TestAppContext| {
        press(cx, window, &["f10", "enter", "right"]);
        let entries = entries(cx, window);
        press(cx, window, &["escape"]);
        [text::BACK, text::FORWARD].map(|name| entries.iter().any(|it| it == &(name.into(), true)))
    };
    assert_eq!(offered(cx), [false, false]);
    visit(cx, window, &shell, Route::Nodes);
    assert_eq!(offered(cx), [true, false]);
    go(cx, window, text::BACK);
    assert_eq!(offered(cx), [false, true]);
    go(cx, window, text::FORWARD);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Nodes);
}

#[gpui_kit::test]
async fn a_screen_below_the_menus_works_with_only_a_keyboard(cx: &mut TestAppContext) {
    let (_fixture, window, shell) = undecorated(cx).await;
    let project = Route::Project(LAB.parse().unwrap(), PROJECT.parse().unwrap());
    visit(cx, window, &shell, project);
    let mut problems = walk::problems(cx, window);
    // As in other applications, the desktop's own keys do what these do.
    let of_the_window = ["minimize", "maximize", "close"].map(|id| {
        format!(
            "Tab does not reach Button \"{}\" (Name(\"{id}\"))",
            capital(id)
        )
    });
    problems.retain(|problem| !of_the_window.contains(problem));
    let tree = Tree::read(cx, window);
    for name in [text::APP_NAME, text::GO_MENU, text::VIEW_MENU] {
        let button = tree
            .nodes
            .iter()
            .find(|it| it.role == "Button" && it.name == name);
        let button = button.unwrap();
        assert!(walk::go_to(cx, window, button), "Tab does not reach {name}");
        press(cx, window, &["enter"]);
        let found = walk::menu_problems(cx, window, button, "enter");
        problems.extend(found.iter().map(|it| format!("{name}: {it}")));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[gpui_kit::test]
async fn a_browser_keeps_its_own_keys(cx: &mut TestAppContext) {
    let mut platform = cx.update(|cx| cx.platform_info());
    platform.target = PlatformTarget::Web;
    cx.set_platform_info(platform);
    let (_fixture, window, shell) = undecorated(cx).await;
    let route = |cx: &mut TestAppContext| cx.update(|cx| shell.read(cx).route());
    visit(cx, window, &shell, Route::Nodes);
    // Its tabs, and Back, which moves by a word in a field on a Mac.
    press(cx, window, &["secondary-1", "secondary-4", "alt-left"]);
    assert_eq!(route(cx), Route::Nodes);
    press(cx, window, &["secondary-["]);
    assert_ne!(route(cx), Route::Nodes);
}

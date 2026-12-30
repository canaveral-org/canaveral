//! The application's window and its shell, on GPUI's headless test platform.
//! Nobody is signed in here: `tests/session.rs` covers the session.

mod common;

use canaveral_console::{
    api::Session,
    kit,
    model::{
        palette::{Appearance, Contrast},
        route::{Area, Route, AREAS},
        text,
    },
    shell::Shell,
    window_options,
};
use common::{settle, Fixture};
use gpui_kit::{
    test::{ElementSnapshot, TestQueryExt as _, TestWindowExt as _},
    AnyWindowHandle, App, AppContext as _, Decorations, Entity, Modifiers, Role, TestAppContext,
    Tiling, VisualTestContext, Window,
};

/// The menus at the top of the window, which come first for Tab. macOS shows
/// them at the top of the screen instead.
const MENUS: &[&str] = if cfg!(target_os = "linux") {
    &[text::APP_NAME, text::GO_MENU, text::VIEW_MENU]
} else {
    &[]
};

/// Opens the window, signed out, once the session has been read.
async fn open(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Shell>) {
    let fixture = Fixture::signed_out();
    let opened = common::open(cx, fixture.connection()).await;
    settle(cx);
    opened
}

/// Opens the window and runs a test against its shell.
async fn in_shell(
    cx: &mut TestAppContext,
    test: impl FnOnce(&Entity<Shell>, &mut Window, &mut App),
) {
    let (window, shell) = open(cx).await;
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        test(&shell, window, cx);
    })
    .unwrap();
}

/// A place in the side bar.
fn place(window: &Window, area: &Area) -> ElementSnapshot {
    named_tab(window, area.title)
}

/// A tab above a screen.
fn tab(window: &Window, route: Route) -> ElementSnapshot {
    named_tab(window, route.tab())
}

fn named_tab(window: &Window, name: &str) -> ElementSnapshot {
    window
        .find_all_by_role(Role::Tab)
        .into_iter()
        .find(|tab| tab.label() == Some(name))
        .unwrap()
}

/// What has the focus: the name of a button, or a region.
fn focus(window: &Window) -> String {
    // A region also reports the focus of what is inside it.
    let element = window
        .elements()
        .into_iter()
        .filter(|element| element.focused() == Some(true))
        .max_by_key(|element| element.path().len())
        .expect("something always has the focus");
    match element.role().unwrap() {
        Role::ScrollView => "content".into(),
        _ => element.label().unwrap().to_string(),
    }
}

fn press(window: &mut Window, cx: &mut App, keys: &[&str]) {
    for key in keys {
        window.press(key, cx);
    }
}

#[gpui_kit::test]
async fn opens_one_named_window(cx: &mut TestAppContext) {
    let (window, _) = open(cx).await;
    assert_eq!(cx.windows(), [window]);
    let title = window_options()
        .titlebar
        .and_then(|titlebar| titlebar.title);
    assert_eq!(title.as_deref(), Some(text::APP_NAME));
}

#[gpui_kit::test]
async fn draws_a_title_bar_only_where_the_desktop_draws_none(cx: &mut TestAppContext) {
    let (window, _) = open(cx).await;
    let has_bar = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            window.refresh();
            window.render_frame(cx);
            let bar = "title-bar".into();
            let mut elements = window.elements().into_iter();
            elements.any(|element| element.path().last() == Some(&bar))
        })
        .unwrap()
    };
    assert!(!has_bar(cx));
    let tiling = Tiling::default();
    cx.simulate_window_decorations_change(window, Decorations::Client { tiling });
    assert!(has_bar(cx));
}

#[gpui_kit::test]
async fn opens_signed_out(cx: &mut TestAppContext) {
    in_shell(cx, |shell, window, cx| {
        assert_eq!(shell.read(cx).route(), Route::Connection);
        assert_eq!(tab(window, Route::Connection).selected(), Some(true));
        for button in [text::BACK, text::FORWARD] {
            assert_eq!(window.find_by_label(button).disabled(), Some(true));
        }
    })
    .await;
}

#[gpui_kit::test]
async fn a_click_goes_to_every_screen(cx: &mut TestAppContext) {
    let (window, shell) = open(cx).await;
    let mut cx = VisualTestContext::from_window(window, cx);
    let mut click = |find: &dyn Fn(&Window) -> ElementSnapshot| {
        let centre = cx.update(|window, cx| {
            window.render_frame(cx);
            find(window).bounds().center()
        });
        cx.simulate_click(centre, Modifiers::none());
        cx.update(|window, cx| {
            window.render_frame(cx);
            for other in AREAS {
                let current = other == shell.read(cx).route().area();
                assert_eq!(place(window, other).selected(), Some(current));
            }
            shell.read(cx).route()
        })
    };
    for area in AREAS {
        assert_eq!(click(&|window| place(window, area)), area.main());
        // A place with one screen has nothing to choose from.
        for &route in area.routes.iter().filter(|_| area.routes.len() > 1) {
            assert_eq!(click(&|window| tab(window, route)), route);
        }
    }
}

#[gpui_kit::test]
async fn the_side_bar_works_from_the_keyboard(cx: &mut TestAppContext) {
    in_shell(cx, |shell, window, cx| {
        // The tabs are right before the screen, and the side bar before them:
        // Back and Forward are disabled.
        press(window, cx, &["shift-tab", "shift-tab"]);
        assert_eq!(focus(window), "Account", "it starts at the current place");
        press(window, cx, &["up", "up", "up"]);
        assert_eq!(focus(window), "Cluster");
        assert_eq!(
            shell.read(cx).route(),
            Route::Connection,
            "the arrow keys only move"
        );
        press(window, cx, &["enter"]);
        assert_eq!(shell.read(cx).route(), Route::Nodes);
        press(window, cx, &["down", "space"]);
        assert_eq!(shell.read(cx).route(), Route::Databases);
        press(window, cx, &["home", "up", "enter"]);
        assert_eq!(shell.read(cx).route(), Route::Home);
        assert_eq!(focus(window), "Home", "the focus stays in place");
        press(window, cx, &["end"]);
        assert_eq!(focus(window), "Account");
    })
    .await;
}

#[gpui_kit::test]
async fn the_tabs_work_from_the_keyboard(cx: &mut TestAppContext) {
    in_shell(cx, |shell, window, cx| {
        press(window, cx, &["shift-tab"]);
        assert_eq!(focus(window), "Connection", "it starts at the current tab");
        press(window, cx, &["right", "right"]);
        assert_eq!(focus(window), Route::Appearance.tab());
        assert_eq!(shell.read(cx).route(), Route::Connection);
        press(window, cx, &["enter"]);
        assert_eq!(shell.read(cx).route(), Route::Appearance);
        press(window, cx, &["home", "space"]);
        assert_eq!(shell.read(cx).route(), Route::Account);
        assert_eq!(focus(window), "Overview");
    })
    .await;
}

#[gpui_kit::test]
async fn back_and_forward_retrace_the_screens(cx: &mut TestAppContext) {
    in_shell(cx, |shell, window, cx| {
        press(window, cx, &["secondary-3", "secondary-4"]);
        assert_eq!(shell.read(cx).route(), Route::Databases);

        window.click("back", cx);
        assert_eq!(shell.read(cx).route(), Route::Nodes);
        press(window, cx, &["secondary-["]);
        assert_eq!(shell.read(cx).route(), Route::Connection);
        press(window, cx, &["secondary-["]);
        assert_eq!(
            shell.read(cx).route(),
            Route::Connection,
            "nothing is behind"
        );

        window.click("forward", cx);
        press(window, cx, &["secondary-]"]);
        assert_eq!(shell.read(cx).route(), Route::Databases);
        assert_eq!(window.find("forward").disabled(), Some(true));
    })
    .await;
}

#[gpui_kit::test]
async fn tab_follows_the_reading_order(cx: &mut TestAppContext) {
    in_shell(cx, |_, window, cx| {
        assert_eq!(focus(window), "content", "keys work as the window opens");
        // The next stop after the screen is on it, and Back and Forward are
        // disabled. The form comes first, in reading order.
        let screen = [
            text::ACCOUNT_ID,
            text::PASSWORD,
            text::SIGN_IN,
            text::SETUP_SECTION,
            text::start::CREATE,
            text::start::CONNECT,
            text::ADD_PROFILE,
        ];
        for expected in
            screen
                .iter()
                .chain(MENUS)
                .chain(&["Account", "Connection", text::ACCOUNT_ID])
        {
            press(window, cx, &["tab"]);
            assert_eq!(focus(window), *expected);
        }
        press(window, cx, &["shift-tab", "shift-tab"]);
        assert_eq!(focus(window), "Account");

        // Something behind and something ahead enables both.
        press(window, cx, &["secondary-4", "secondary-3", "secondary-["]);
        let bar = [text::BACK, text::FORWARD, text::GO_TO_SIGN_IN];
        for expected in bar.iter().chain(MENUS).chain(&["Storage"]) {
            press(window, cx, &["tab"]);
            assert_eq!(focus(window), *expected);
        }
        for expected in MENUS
            .iter()
            .rev()
            .chain(bar.iter().rev())
            .chain(&["Storage"])
        {
            press(window, cx, &["shift-tab"]);
            assert_eq!(focus(window), *expected);
        }
    })
    .await;
}

#[gpui_kit::test]
async fn the_focus_survives_the_ends_of_the_history(cx: &mut TestAppContext) {
    in_shell(cx, |shell, window, cx| {
        press(window, cx, &["secondary-4", "shift-tab"]);
        assert_eq!(focus(window), text::BACK);
        press(window, cx, &["enter"]);
        assert_eq!(shell.read(cx).route(), Route::Connection);
        assert_eq!(focus(window), text::FORWARD);
        press(window, cx, &["enter"]);
        assert_eq!(shell.read(cx).route(), Route::Databases);
        assert_eq!(focus(window), text::BACK);
    })
    .await;
}

/// Without the focus on anything, no key would reach the window.
#[gpui_kit::test]
async fn keys_still_work_when_what_had_the_focus_is_gone(cx: &mut TestAppContext) {
    in_shell(cx, |shell, window, cx| {
        // A tab, on the way to a place without tabs.
        press(window, cx, &["shift-tab", "right", "right", "enter"]);
        assert_eq!(focus(window), Route::Appearance.tab());
        press(window, cx, &["secondary-4"]);
        assert_eq!(shell.read(cx).route(), Route::Databases);
        assert_eq!(focus(window), "content");

        // A tab, on the way to a place with other tabs.
        press(window, cx, &["secondary-3", "shift-tab"]);
        assert_eq!(focus(window), Route::Nodes.tab());
        press(window, cx, &["secondary-["]);
        assert_eq!(shell.read(cx).route(), Route::Databases);
        assert_eq!(focus(window), "content");

        // A field on the screen itself.
        press(window, cx, &["secondary-[", "secondary-[", "tab"]);
        assert_eq!(shell.read(cx).route(), Route::Connection);
        assert_eq!(focus(window), text::ACCOUNT_ID);
        press(window, cx, &["secondary-3"]);
        assert_eq!(shell.read(cx).route(), Route::Nodes);
        assert_eq!(focus(window), "content");
        press(window, cx, &["secondary-6"]);
        assert_eq!(shell.read(cx).route(), Route::Account);
    })
    .await;
}

#[gpui_kit::test]
async fn the_focus_moves_on_when_its_control_goes_away(cx: &mut TestAppContext) {
    in_shell(cx, |shell, window, cx| {
        window.click("add-profile", cx);
        window.render_frame(cx);
        assert_eq!(focus(window), text::PROFILE_NAME);
        // Cancel takes the form away, with itself.
        press(window, cx, &["tab", "tab", "tab", "tab"]);
        assert_eq!(focus(window), text::CANCEL);
        press(window, cx, &["enter"]);
        window.render_frame(cx);
        assert_eq!(focus(window), "content", "the nearest place left");
        press(window, cx, &["secondary-3"]);
        assert_ne!(shell.read(cx).route(), Route::Connection, "keys still work");
    })
    .await;
}

#[gpui_kit::test]
async fn changing_the_appearance_keeps_the_place(cx: &mut TestAppContext) {
    in_shell(cx, |shell, window, cx| {
        press(window, cx, &["shift-tab", "shift-tab", "up", "up", "enter"]);
        for appearance in [Appearance::Dark, Appearance::Light] {
            kit::theme::apply(appearance, cx);
            window.render_frame(cx);
            assert_eq!(shell.read(cx).route(), Route::Databases);
            assert_eq!(focus(window), "Storage");
        }
    })
    .await;
}

#[gpui_kit::test]
async fn asking_for_more_contrast_keeps_the_place(cx: &mut TestAppContext) {
    in_shell(cx, |shell, window, cx| {
        press(window, cx, &["shift-tab", "shift-tab", "up", "up", "enter"]);
        let usual = kit::colors(cx).quiet;
        for contrast in [Contrast::More, Contrast::Usual] {
            kit::system::set_contrast(contrast, cx);
            window.render_frame(cx);
            assert_eq!(kit::colors(cx).quiet == usual, contrast == Contrast::Usual);
            assert_eq!(shell.read(cx).route(), Route::Databases);
            assert_eq!(focus(window), "Storage");
        }
    })
    .await;
}

/// The tree a screen reader gets. A debug build panics on a duplicate id,
/// which would silently drop an element from it.
#[gpui_kit::test]
async fn a_screen_reader_gets_every_screen(cx: &mut TestAppContext) {
    let (window, shell) = open(cx).await;
    let mut cx = VisualTestContext::from_window(window, cx);
    cx.simulate_accessibility_activation();
    for route in Route::all() {
        cx.update(|window, cx| {
            shell.update(cx, |shell, cx| shell.go_to(route, window, cx));
            window.render_frame(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            let session = Session::global(cx);
            let session = session.read(cx);
            let state = session.state();
            let mut expected = match route {
                Route::Connection => text::connection(state, session.title(), session.profile()),
                Route::Account => text::account_unavailable(state),
                Route::Appearance => vec![text::appearance::LIGHT_AND_DARK.into()],
                // Every other screen reads from the API, so it says how to
                // sign in.
                _ => text::unavailable(state),
            };
            expected.extend([
                r#""role": "Navigation""#.into(),
                r#""role": "Main""#.into(),
                r#""role": "Heading""#.into(),
                r#""role": "Status""#.into(),
                text::session_status(state, session.profile()),
            ]);
            for text in expected {
                assert!(tree.contains(&text), "{route:?} lacks {text}: {tree}");
            }
            // The content and the announcement name the screen, and the
            // heading its place.
            let name = format!(r#""label": "{}""#, route.title());
            assert!(tree.matches(&name).count() >= 2, "{route:?}: {tree}");
            // The side bar says it too, so the notice is looked at by itself.
            let notice = window.find("session");
            let status = text::session_status(state, session.profile());
            assert_eq!(notice.label(), Some(status.as_str()));
            let heading = window.find("screen-title");
            assert_eq!(heading.role(), Some(Role::Heading));
            assert_eq!(heading.label(), Some(route.area().title));
        });
    }
}

#[gpui_kit::test]
async fn the_profile_and_setup_forms_work_from_the_keyboard(cx: &mut TestAppContext) {
    in_shell(cx, |_, window, cx| {
        // Opening a form puts the focus in its first field; Tab follows the
        // reading order through it.
        window.click("add-profile", cx);
        window.render_frame(cx);
        assert_eq!(focus(window), text::PROFILE_NAME);
        let form = [
            text::ADDRESS,
            text::CA_CERTIFICATE_FILE,
            text::SAVE_PROFILE,
            text::CANCEL,
        ];
        for expected in form.iter().chain(MENUS).chain(&["Account"]) {
            press(window, cx, &["tab"]);
            assert_eq!(focus(window), *expected);
        }
        window.click("open-setup", cx);
        window.render_frame(cx);
        assert_eq!(focus(window), text::SETUP_CREDENTIAL);
        for expected in [
            text::DISPLAY_NAME,
            text::NEW_PASSWORD,
            text::REPEAT_PASSWORD,
            text::SET_UP,
            text::CANCEL,
            text::start::CREATE,
        ] {
            press(window, cx, &["tab"]);
            assert_eq!(focus(window), expected);
        }
    })
    .await;
}

#[gpui_kit::test]
async fn a_screen_reader_gets_every_control_of_the_connection_screen(cx: &mut TestAppContext) {
    let (window, _) = open(cx).await;
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("add-profile", cx);
    })
    .unwrap();
    let signing_in = common::spoken(cx, window);
    common::click(cx, window, "open-setup");
    let tree = signing_in.clone() + &common::spoken(cx, window);
    for name in [
        text::ACCOUNT_ID,
        text::PASSWORD,
        text::SIGN_IN,
        text::PROFILE_NAME,
        text::ADDRESS,
        text::CA_CERTIFICATE_FILE,
        text::SAVE_PROFILE,
        text::SETUP_CREDENTIAL,
        text::DISPLAY_NAME,
        text::NEW_PASSWORD,
        text::REPEAT_PASSWORD,
        text::SET_UP,
        text::PROFILES_SECTION,
    ] {
        assert!(
            tree.contains(&format!(r#""label": "{name}""#)),
            "lacks {name}: {tree}"
        );
    }
    // The secrets are password fields, whose value is not read out.
    assert_eq!(
        tree.matches(r#""role": "PasswordInput""#).count(),
        4,
        "{tree}"
    );
}

#[gpui_kit::test]
async fn a_signed_out_screen_leads_to_the_sign_in(cx: &mut TestAppContext) {
    let (window, shell) = open(cx).await;
    common::visit(cx, window, &shell, Route::Projects);
    common::click(cx, window, "try-again");
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Connection);
}

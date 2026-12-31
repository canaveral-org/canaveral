//! The application's window and its shell, on GPUI's headless test platform.
//! Nobody is signed in here: `tests/session.rs` covers the session.

mod common;

use canaveral_console::{
    api::Session,
    kit,
    model::{
        palette::{Appearance, Contrast},
        route::{AREAS, Area, Route},
        text,
    },
    shell::Shell,
    window_options,
};
use common::{Fixture, settle};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Decorations, Entity, Modifiers, Role, TestAppContext,
    Tiling, VisualTestContext, Window, px,
    test::{ElementSnapshot, TestQueryExt as _, TestWindowExt as _},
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
            let route = shell.read(cx).route();
            for other in AREAS.iter().filter(|area| area.main() != Route::Account) {
                let current = other == route.area() && !route.is_personal();
                assert_eq!(place(window, other).selected(), Some(current), "{route:?}");
            }
            assert_eq!(
                window.find("person-menu").selected(),
                Some(route.is_personal())
            );
            route
        })
    };
    for area in AREAS {
        if area.main() == Route::Account {
            click(&|window| window.find("person-menu"));
            click(&|window| {
                window
                    .find_all_by_role(Role::MenuItem)
                    .into_iter()
                    .find(|item| item.label() == Some(text::frame::ACCOUNT))
                    .unwrap()
            });
        } else {
            assert_eq!(click(&|window| place(window, area)), area.main());
        }
        // A place with one screen has nothing to choose from.
        for &route in area.routes.iter().filter(|_| area.routes.len() > 1) {
            assert_eq!(click(&|window| tab(window, route)), route);
        }
    }
}

#[gpui_kit::test]
async fn the_side_bar_works_from_the_keyboard(cx: &mut TestAppContext) {
    in_shell(cx, |shell, window, cx| {
        // From the screen, walk past its tabs and the person menu to the rail.
        press(window, cx, &["shift-tab", "shift-tab", "shift-tab"]);
        assert_eq!(focus(window), "Settings");
        press(window, cx, &["home", "down", "down"]);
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
        assert_eq!(shell.read(cx).route(), Route::Projects);
        assert_eq!(focus(window), "Projects", "the focus stays in place");
        press(window, cx, &["end"]);
        assert_eq!(focus(window), "Settings");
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
        assert_eq!(shell.read(cx).route(), Route::Settings);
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
        let cluster = window.find("cluster-menu").label().unwrap().to_owned();
        for expected in screen.iter().chain(MENUS).chain(&[
            text::frame::ALL_PROJECTS,
            text::frame::FIND,
            &cluster,
            "Settings",
            "Account",
            "Connection",
            text::ACCOUNT_ID,
        ]) {
            press(window, cx, &["tab"]);
            assert_eq!(focus(window), *expected);
        }
        press(window, cx, &["shift-tab", "shift-tab"]);
        assert_eq!(focus(window), "Account");

        // Something behind and something ahead enables both.
        press(window, cx, &["secondary-4", "secondary-3", "secondary-["]);
        let bar = [text::GO_TO_SIGN_IN];
        for expected in bar.iter().chain(MENUS).chain(&[
            text::frame::ALL_PROJECTS,
            text::BACK,
            text::FORWARD,
            text::frame::FIND,
            &cluster,
            "Storage",
            "Account",
        ]) {
            press(window, cx, &["tab"]);
            assert_eq!(focus(window), *expected);
        }
        for expected in [
            "Storage",
            &cluster,
            text::frame::FIND,
            text::FORWARD,
            text::BACK,
            text::frame::ALL_PROJECTS,
        ]
        .into_iter()
        .chain(MENUS.iter().rev().copied())
        {
            press(window, cx, &["shift-tab"]);
            assert_eq!(focus(window), expected);
        }
    })
    .await;
}

#[gpui_kit::test]
async fn the_focus_survives_the_ends_of_the_history(cx: &mut TestAppContext) {
    in_shell(cx, |shell, window, cx| {
        press(
            window,
            cx,
            &[
                "secondary-4",
                "shift-tab",
                "shift-tab",
                "shift-tab",
                "shift-tab",
                "shift-tab",
            ],
        );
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
        assert_eq!(shell.read(cx).route(), Route::Settings);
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
        window.click("Storage", cx);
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
        window.click("Storage", cx);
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
            let cluster = window.find("cluster-menu");
            assert!(cluster.label().unwrap().contains(text::frame::SIGNED_OUT));
            let heading = window.find("screen-title");
            assert_eq!(heading.role(), Some(Role::Heading));
            assert_eq!(heading.label(), Some(route.title()));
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
        for expected in form.iter().chain(MENUS).chain(&[text::frame::ALL_PROJECTS]) {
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

#[gpui_kit::test]
async fn the_frame_shares_its_grid_in_a_window_at_both_text_sizes(cx: &mut TestAppContext) {
    use gpui_kit::{Bounds, Pixels, px, size};

    let fixture = Fixture::signed_in();
    fixture.answer_every_read(36);
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    let project = Route::ProjectCanvas(
        common::LAB.parse().unwrap(),
        common::PROJECT.parse().unwrap(),
    );
    for (percent, device_scale) in [(100, 1.), (100, 1.5), (150, 1.5), (200, 2.)] {
        let scale = f32::from(percent) / 100.;
        cx.update(|cx| kit::text_size::set(percent, cx));
        let visual = VisualTestContext::from_window(window, cx);
        visual.simulate_scale_factor_change(device_scale);
        visual.simulate_resize(size(px(1056. * scale), px(688. * scale)));
        for route in [Route::Projects, project] {
            common::visit(cx, window, &shell, route);
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let elements = window.elements();
                let bounds = |id: &str| -> Bounds<Pixels> {
                    elements
                        .iter()
                        .find(|element| {
                            element.path().last()
                                == Some(&gpui_kit::ElementId::Name(id.to_owned().into()))
                        })
                        .unwrap_or_else(|| panic!("no element {id}"))
                        .bounds()
                };
                let close = |actual: Pixels, expected: Pixels, description: &str| {
                    assert!(
                        f32::from(actual - expected).abs() <= 0.1,
                        "{description} at {percent}% and {device_scale}x on {route:?}: {actual:?} != {expected:?}",
                    );
                };
                let top = bounds("top-bar");
                let rocket = bounds("rocket-icon");
                let search = bounds("find-or-do");
                let frame = bounds("work-frame");
                let initials = bounds("initials");
                let centre = top.left() + px(24. * scale);
                close(rocket.center().x, centre, "rocket centre line");
                close(initials.center().x, centre, "initials centre line");
                let icons: Vec<_> = window
                    .elements()
                    .into_iter()
                    .filter(|element| {
                        element.path().last()
                            == Some(&gpui_kit::ElementId::Name("navigation-icon".into()))
                    })
                    .collect();
                assert_eq!(icons.len(), if route == project { 4 } else { 7 });
                for icon in icons {
                    close(icon.bounds().center().x, centre, "rail icon centre line");
                    close(icon.bounds().size.width, px(16. * scale), "rail icon width");
                }
                close(
                    rocket.center().y,
                    top.top() + px(24. * scale),
                    "top bar centre line",
                );
                close(search.center().y, rocket.center().y, "search centre line");
                close(search.right(), frame.right(), "right edge");
                let forward = bounds("forward");
                close(
                    search.left() - forward.right(),
                    px(8. * scale),
                    "history and Find gap",
                );
                for id in ["back", "forward"] {
                    let button = bounds(id);
                    let icon = window.within(id).find("history-icon").bounds();
                    close(button.size.width, px(32. * scale), "history target width");
                    close(icon.size.width, px(16. * scale), "history icon width");
                    close(icon.center().x, button.center().x, "history icon centre");
                }
                close(
                    initials.center().y,
                    frame.bottom() - px(16. * scale),
                    "initials bottom line",
                );
                close(
                    frame.top(),
                    top.bottom(),
                    "the frame sits just below the top bar",
                );
                if route == project {
                    let canvas_button = bounds(text::frame::CANVAS);
                    let charts_button = bounds(text::frame::CHARTS);
                    close(
                        frame.left(),
                        bounds("project-divider").left(),
                        "divider and frame",
                    );
                    close(
                        frame.left(),
                        top.left() + px(48. * scale),
                        "narrow frame edge",
                    );
                    close(
                        bounds("project-name").left(),
                        top.left() + px(64. * scale),
                        "project name left",
                    );
                    close(
                        bounds("project-menu").left(),
                        bounds("project-name").left() - px(8. * scale),
                        "surface around the project name",
                    );
                    close(
                        canvas_button.top(),
                        frame.top() + px(16. * scale),
                        "first rail button top",
                    );
                    close(
                        bounds("canvas").top(),
                        frame.top(),
                        "canvas and work frame top",
                    );
                    close(
                        bounds("canvas").bottom(),
                        frame.bottom(),
                        "canvas and work frame bottom",
                    );
                    close(
                        bounds("canvas-actions").top(),
                        canvas_button.top(),
                        "rail and canvas actions top",
                    );
                    close(
                        canvas_button.size.width,
                        px(32. * scale),
                        "rail button width",
                    );
                    close(
                        charts_button.top() - canvas_button.bottom(),
                        px(8. * scale),
                        "rail button gap",
                    );
                } else {
                    close(
                        frame.left(),
                        top.left() + px(208. * scale),
                        "wide frame edge",
                    );
                    close(
                        bounds("cluster-mark").center().x,
                        centre,
                        "cluster mark centre line",
                    );
                    close(
                        bounds("cluster-menu").size.height,
                        px(40. * scale),
                        "surface around the two lines of the cluster",
                    );
                    let arrow = window.within("cluster-menu").find("frame-icon").bounds();
                    let dots = window.within("person-menu").find("frame-icon").bounds();
                    close(
                        arrow.center().x,
                        dots.center().x,
                        "cluster and person menu indicators",
                    );
                    let labels: Vec<_> = window
                        .elements()
                        .into_iter()
                        .filter(|element| element.path().last() == Some(&"navigation-label".into()))
                        .collect();
                    assert_eq!(labels.len(), 7);
                    for label in labels {
                        close(
                            label.bounds().left(),
                            top.left() + px(48. * scale),
                            "wide label edge",
                        );
                    }
                }
            })
            .unwrap();
        }
    }
}

#[gpui_kit::test]
async fn find_works_from_the_keyboard_and_restores_focus(cx: &mut TestAppContext) {
    let (window, shell) = open(cx).await;
    common::press(cx, window, &["secondary-k"]);
    settle(cx);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.input("pear", cx);
    })
    .unwrap();
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(300));
    settle(cx);
    assert!(
        common::said_aloud(cx, window)
            .iter()
            .any(|said| said == "One result")
    );
    common::press(cx, window, &["enter"]);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Appearance);
    common::click(cx, window, "find-or-do");
    common::press(cx, window, &["escape"]);
    assert_eq!(common::focused(cx, window), text::frame::FIND);
}

#[gpui_kit::test]
async fn find_opens_storage_by_its_side_bar_name_or_its_contents(cx: &mut TestAppContext) {
    use canaveral_sdk::testing::FakeResponse;
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(12);
    fixture
        .api
        .reply_by("listVolumes", |_| FakeResponse::new(200, common::volumes()));
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);

    for query in ["Storage", "volumes", "storage volumes"] {
        common::press(cx, window, &["secondary-k"]);
        settle(cx);
        type_find(cx, window, query);
        let results = labels(cx, window, Role::ListBoxOption);
        assert!(
            results.iter().any(|label| label.starts_with("Databases, ")),
            "{query}: {results:?}"
        );
        common::press(cx, window, &["enter"]);
        assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Databases);
        common::visit(cx, window, &shell, Route::Projects);
    }
}

#[gpui_kit::test]
async fn the_settings_tabs_turn_into_one_menu_in_a_short_narrow_window(cx: &mut TestAppContext) {
    use gpui_kit::{px, size};

    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture.answer_every_read(12);
    let (window, shell) = common::open(cx, fixture.connection()).await;
    cx.update(|cx| kit::text_size::set(200, cx));
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    common::visit(cx, window, &shell, Route::Settings);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("screen-views").is_some());
    })
    .unwrap();
    assert!(!labels(cx, window, Role::Tab).contains(&Route::Appearance.tab().to_owned()));
    assert!(common::spoken(cx, window).contains(&format!("Settings, {}", Route::Settings.tab())));
    common::choose(cx, window, "screen-views", Route::Appearance.tab());
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Appearance);

    cx.update(|cx| kit::text_size::set(100, cx));
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(1280.), px(800.)));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("screen-views").is_none());
    })
    .unwrap();
    assert!(labels(cx, window, Role::Tab).contains(&Route::Appearance.tab().to_owned()));

    let lab = common::LAB.parse().unwrap();
    let project = common::PROJECT.parse().unwrap();
    common::visit(cx, window, &shell, Route::Project(lab, project));
    cx.update(|cx| kit::text_size::set(200, cx));
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    common::choose(cx, window, "settings-index", "People");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let access = window.find("grant-access");
        assert!(access.visible());
        assert!(access.bounds().top() <= window.viewport_size().height);
    })
    .unwrap();
}

#[gpui_kit::test]
async fn the_cluster_menu_switches_and_opens_the_existing_connection_form(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    fixture.save_profile("workshop", "https://workshop.example");
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    let row = common::profiles(cx)
        .into_iter()
        .find(|row| row.name == "workshop")
        .unwrap();
    let label = format!("{}, {}", row.title(), text::frame::SIGNED_OUT);
    common::choose(cx, window, "cluster-menu", &label);
    assert_eq!(
        cx.update(|cx| Session::global(cx).read(cx).profile().unwrap().to_owned()),
        "workshop"
    );
    common::choose(cx, window, "cluster-menu", text::frame::CONNECT_ANOTHER);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Connection);
    assert_eq!(common::focused(cx, window), text::start::LINK);
}

#[gpui_kit::test]
async fn connecting_to_another_cluster_shows_the_focused_field_at_large_text(
    cx: &mut TestAppContext,
) {
    use gpui_kit::{px, size};

    let fixture = Fixture::signed_in();
    fixture.answer_every_read(12);
    let (window, shell) = common::open(cx, fixture.connection()).await;
    cx.update(|cx| kit::text_size::set(200, cx));
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    common::visit(cx, window, &shell, Route::Projects);
    common::choose(cx, window, "cluster-menu", text::frame::CONNECT_ANOTHER);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Connection);
    assert_eq!(common::focused(cx, window), text::start::LINK);
    settle(cx);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let field = window.find_by_label(text::start::LINK);
        assert!(field.visible());
        assert!(field.bounds().bottom() <= window.viewport_size().height);
    })
    .unwrap();
}

#[gpui_kit::test]
async fn the_project_name_opens_another_project_or_all_projects(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(12);
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    let organisation = common::LAB.parse().unwrap();
    let website = common::PROJECT.parse().unwrap();
    let docs = "9b000000-0000-4000-8000-000000000002".parse().unwrap();
    common::visit(
        cx,
        window,
        &shell,
        Route::ProjectCanvas(organisation, website),
    );
    common::choose(cx, window, "project-menu", "Example Docs");
    assert_eq!(
        cx.update(|cx| shell.read(cx).route()),
        Route::ProjectCanvas(organisation, docs)
    );
    common::choose(cx, window, "project-menu", text::frame::ALL_PROJECTS);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Projects);
}

#[gpui_kit::test]
async fn find_uses_the_signed_in_projects_and_takes_a_refusal_as_an_answer(
    cx: &mut TestAppContext,
) {
    use canaveral_sdk::testing::FakeResponse;
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("listDatabases", FakeResponse::problem(403, "forbidden"));
    fixture.answer_every_read(12);
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    common::press(cx, window, &["secondary-k"]);
    settle(cx);
    // Someone who may not see the databases gets everything that is theirs.
    assert!(common::operations(&fixture).contains(&"listDatabases".to_owned()));
    assert!(!common::spoken(cx, window).contains(text::frame::INCOMPLETE));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("retry-find").is_none());
        window.input("éxample do", cx);
    })
    .unwrap();
    settle(cx);
    assert!(common::spoken(cx, window).contains("Example Docs"));
    common::press(cx, window, &["enter"]);
    let route = cx.update(|cx| shell.read(cx).route());
    assert!(
        matches!(route, Route::ProjectCanvas(_, project) if project.to_string() == "9b000000-0000-4000-8000-000000000002")
    );
}

#[gpui_kit::test]
async fn find_for_a_member_offers_their_apps_without_technical_reads(cx: &mut TestAppContext) {
    use canaveral_sdk::testing::FakeResponse;
    let fixture = Fixture::signed_in();
    fixture.answer_member([common::shown_apps(false), common::no_apps(&[])]);
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, common::member_organisations()),
    );
    fixture.answer_projects();
    fixture.api.reply_by("listShownApps", |request| {
        let apps = if request.path.contains(common::PROJECT) {
            common::shown_apps(false)
        } else {
            common::no_apps(&[])
        };
        FakeResponse::new(200, apps)
    });
    let (window, _) = common::open(cx, fixture.connection()).await;
    settle(cx);
    common::press(cx, window, &["secondary-k"]);
    settle(cx);
    let results = labels(cx, window, Role::ListBoxOption);
    assert!(
        results
            .iter()
            .any(|label| label == "Lunch list, Example Website, App"),
        "{results:?}"
    );
    for name in ["Cluster", "New service", "Virtual machines"] {
        assert!(
            !results
                .iter()
                .any(|label| label == name || label.starts_with(&format!("{name}, "))),
            "{results:?}"
        );
    }
    let sent = common::operations(&fixture);
    assert!(
        sent.iter().all(|operation| {
            [
                "getMe",
                "listOrganisations",
                "listProjects",
                "listShownApps",
                "watchResources",
            ]
            .contains(&operation.as_str())
        }),
        "{sent:?}"
    );
}

#[gpui_kit::test]
async fn find_says_when_the_connection_is_lost_and_can_still_open_appearance(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    fixture.api.disconnect("getMe");
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    common::press(cx, window, &["secondary-k"]);
    let tree = common::spoken(cx, window);
    assert!(tree.contains(text::frame::INCOMPLETE), "{tree}");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.input("appearance", cx);
    })
    .unwrap();
    common::press(cx, window, &["enter"]);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Appearance);
}

#[gpui_kit::test]
async fn the_person_menu_signs_out_through_the_existing_session(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.api.reply(
        "signOut",
        canaveral_sdk::testing::FakeResponse::new(204, serde_json::Value::Null),
    );
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    common::choose(cx, window, "person-menu", text::SIGN_OUT);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Connection);
    assert!(matches!(
        common::state(cx),
        canaveral_console::model::session::Session::SignedOut(_)
    ));
    assert!(fixture.store.load(fixture.api.client().origin()).is_err());
}

fn labels(cx: &mut TestAppContext, window: AnyWindowHandle, role: Role) -> Vec<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window
            .find_all_by_role(role)
            .into_iter()
            .filter_map(|row| row.label().map(str::to_owned))
            .collect()
    })
    .unwrap()
}

fn run_until(cx: &mut TestAppContext, fixture: &Fixture, operation: &str, count: usize) {
    for _ in 0..5_000 {
        cx.run_until_parked();
        if common::operations(fixture)
            .iter()
            .filter(|name| *name == operation)
            .count()
            >= count
        {
            cx.run_until_parked();
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    panic!("{operation} was not sent {count} times");
}

fn click_without_waiting(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(gpui_kit::ElementId::Name(id.to_owned().into()), cx);
        window.render_frame(cx);
    })
    .unwrap();
}

fn type_find(cx: &mut TestAppContext, window: AnyWindowHandle, query: &str) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.input(query, cx);
        window.render_frame(cx);
    })
    .unwrap();
}

#[gpui_kit::test]
async fn the_frame_menus_anchor_to_the_button_and_escape_restores_focus(cx: &mut TestAppContext) {
    use gpui_kit::px;
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(12);
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("person-menu").selected(), Some(false));
    })
    .unwrap();

    for (id, above) in [
        ("cluster-menu", false),
        ("person-menu", true),
        ("project-menu", false),
    ] {
        if id == "project-menu" {
            common::visit(
                cx,
                window,
                &shell,
                Route::ProjectCanvas(
                    common::LAB.parse().unwrap(),
                    common::PROJECT.parse().unwrap(),
                ),
            );
        }
        common::click(cx, window, id);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let button = window.find(gpui_kit::ElementId::Name(id.into())).bounds();
            let popup = window.find("popup-menu").bounds();
            assert_eq!(popup.left(), button.left(), "{id}");
            if above {
                assert_eq!(popup.bottom(), button.top() - px(4.), "{id}");
            } else {
                assert_eq!(popup.top(), button.bottom() + px(4.), "{id}");
            }
            window.press("escape", cx);
            window.render_frame(cx);
            assert!(window.find_all_by_role(Role::Menu).is_empty(), "{id}");
            assert_eq!(
                window.find(gpui_kit::ElementId::Name(id.into())).focused(),
                Some(true),
                "{id}"
            );
            window.press("enter", cx);
            window.render_frame(cx);
            assert_eq!(
                window.find("popup-menu").bounds(),
                popup,
                "{id} opened by keyboard"
            );
            window.press("escape", cx);
        })
        .unwrap();
    }
}

#[gpui_kit::test]
async fn the_project_menu_scrolls_at_720_by_480_with_a_fixed_footer(cx: &mut TestAppContext) {
    use canaveral_sdk::testing::FakeResponse;
    use gpui_kit::{px, size};
    use serde_json::json;
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    let mut projects = vec![common::project()];
    for index in 1..20 {
        let project_id = format!("9b000000-0000-4000-8000-{:012x}", 100 + index);
        let mut project = common::project();
        project["id"] = json!(project_id);
        project["project"]["projectId"] = json!(project_id);
        project["name"] = json!(format!("Project {index:02}"));
        projects.push(project);
    }
    fixture.api.reply(
        "listProjects",
        FakeResponse::new(
            200,
            json!({
                "items": projects, "nextCursor": null
            }),
        ),
    );
    fixture.answer_every_read(8);
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    common::visit(
        cx,
        window,
        &shell,
        Route::ProjectCanvas(
            common::LAB.parse().unwrap(),
            common::PROJECT.parse().unwrap(),
        ),
    );
    common::click(cx, window, "project-menu");
    cx.update_window(window, |_, window, cx| {
        let footer = |window: &Window| {
            window
                .find_all_by_role(Role::MenuItem)
                .into_iter()
                .find(|row| row.label() == Some(text::frame::ALL_PROJECTS))
                .unwrap()
                .bounds()
        };
        let menu = window.find("popup-menu").bounds();
        let list = window.find("frame-menu-list").bounds();
        let pinned = footer(window);
        for (index, row) in window.find_all_by_role(Role::MenuItem).iter().enumerate() {
            let bounds = row.bounds();
            assert_eq!(bounds.left(), pinned.left());
            assert_eq!(bounds.right(), pinned.right());
            assert_eq!(bounds.left() - menu.left(), menu.right() - bounds.right());
            if bounds.top() >= list.top() && bounds.bottom() <= list.bottom() {
                let content = window.find(("frame-menu-row-text", index)).bounds();
                assert!(list.right() - content.right() >= px(16.));
            }
        }
        let initial = footer(window);
        assert!(initial.bottom() <= px(480.));
        assert_eq!(window.find_all_by_role(Role::MenuItem).len(), 20);
        for (index, key) in (1..=19)
            .map(|k| (k, "down"))
            .chain((1..19).rev().map(|k| (k, "up")))
        {
            window.press(key, cx);
            window.render_frame(cx);
            let label = format!("Project {index:02}");
            let row = window
                .find_all_by_role(Role::MenuItem)
                .into_iter()
                .find(|row| row.label() == Some(&label))
                .unwrap()
                .bounds();
            let viewport = window.find("frame-menu-list").bounds();
            assert!(
                row.top() >= viewport.top() && row.bottom() <= viewport.bottom(),
                "{label} {row:?} {viewport:?}"
            );
            assert_eq!(footer(window), initial);
        }
        for (key, label) in [("end", text::frame::ALL_PROJECTS), ("home", "Project 01")] {
            window.press(key, cx);
            window.render_frame(cx);
            let row = window
                .find_all_by_role(Role::MenuItem)
                .into_iter()
                .find(|row| row.label() == Some(label))
                .unwrap();
            assert_eq!(row.selected(), Some(true));
            assert!(row.visible());
            assert_eq!(footer(window), initial);
        }
    })
    .unwrap();
}

#[gpui_kit::test]
async fn a_late_project_list_cannot_reopen_a_closed_menu(cx: &mut TestAppContext) {
    use canaveral_sdk::testing::FakeResponse;
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    let late = fixture.api.reply_later("listProjects");
    fixture.answer_every_read(8);
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.go_to(
                Route::ProjectCanvas(
                    common::LAB.parse().unwrap(),
                    common::PROJECT.parse().unwrap(),
                ),
                window,
                cx,
            )
        });
        window.render_frame(cx);
    })
    .unwrap();
    click_without_waiting(cx, window, "project-menu");
    run_until(cx, &fixture, "listProjects", 1);
    assert!(labels(cx, window, Role::MenuItem).contains(&text::frame::PROJECTS_LOADING.into()));
    cx.update_window(window, |_, window, cx| {
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.find_all_by_role(Role::Menu).is_empty());
    })
    .unwrap();
    late.send(FakeResponse::new(200, common::projects()));
    settle(cx);
    assert!(labels(cx, window, Role::Menu).is_empty());
    assert_eq!(common::focused(cx, window), "Example Website, project menu");
    common::click(cx, window, "project-menu");
    assert!(labels(cx, window, Role::MenuItem).contains(&"Example Docs".into()));
}

#[gpui_kit::test]
async fn the_rail_tooltip_starts_clear_of_the_icon_and_focus_ring(cx: &mut TestAppContext) {
    use gpui_kit::{px, size};
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(18);
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    common::visit(
        cx,
        window,
        &shell,
        Route::ProjectCanvas(
            common::LAB.parse().unwrap(),
            common::PROJECT.parse().unwrap(),
        ),
    );
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        for _ in 0..30 {
            window.press("tab", cx);
            window.render_frame(cx);
            if window.find("rocket").focused() == Some(true) {
                let rocket = window.find("rocket");
                assert_eq!(rocket.label(), Some(text::frame::ALL_PROJECTS));
                let button = rocket.bounds();
                let tip = window.find("rail-tip").bounds();
                assert_eq!(tip.left(), px(44.));
                assert_eq!(tip.left() - button.right(), px(4.));
                return;
            }
        }
        panic!("no keyboard stop on the rocket");
    })
    .unwrap();
    let pointer = cx
        .update_window(window, |_, window, cx| {
            window.press("tab", cx);
            window.render_frame(cx);
            assert_eq!(window.find("rocket").focused(), Some(false));
            let centre = window.find("rocket").bounds().center();
            window.simulate_mouse_move(centre, cx);
            window.render_frame(cx);
            centre
        })
        .unwrap();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    settle(cx);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("rail-tip").bounds().left(), px(44.));
    })
    .unwrap();
    VisualTestContext::from_window(window, cx).simulate_click(pointer, Modifiers::none());
    settle(cx);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Projects);
}

#[gpui_kit::test]
async fn the_fifth_shortcut_opens_apps(cx: &mut TestAppContext) {
    let (window, shell) = open(cx).await;
    common::press(cx, window, &["secondary-5"]);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Dashboard);
}

#[gpui_kit::test]
async fn the_settings_use_and_people_shortcuts_follow_the_sidebar(cx: &mut TestAppContext) {
    for operator in [true, false] {
        let fixture = Fixture::signed_in();
        if !operator {
            fixture.answer_me();
        }
        fixture.answer_every_read(12);
        let (window, shell) = common::open(cx, fixture.connection()).await;
        settle(cx);
        let settings = if operator {
            Route::Settings
        } else {
            Route::Account
        };
        let usage = if operator {
            Route::Placement
        } else {
            Route::Limits
        };
        for (key, route) in [
            ("secondary-6", settings),
            ("secondary-7", usage),
            ("secondary-8", Route::Organisations),
        ] {
            common::press(cx, window, &[key]);
            assert_eq!(cx.update(|cx| shell.read(cx).route()), route);
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                assert_eq!(place(window, route.area()).selected(), Some(true));
            })
            .unwrap();
        }
    }
}

#[gpui_kit::test]
async fn the_cluster_menu_shows_the_current_state_once_and_marks_lost_projects(
    cx: &mut TestAppContext,
) {
    use canaveral_sdk::testing::FakeResponse;
    for (state, response) in [
        (text::frame::CONNECTED, 200),
        (text::frame::SIGNED_OUT, 0),
        (text::frame::CONNECTION_LOST, 503),
        (text::frame::SESSION_ENDED, 401),
    ] {
        let fixture = if response == 0 {
            Fixture::signed_out()
        } else {
            Fixture::signed_in()
        };
        fixture.save_profile("default", &fixture.api.client().origin().to_string());
        let reply = (response != 0).then(|| fixture.api.reply_later("getMe"));
        let (window, shell) = common::open(cx, fixture.connection()).await;
        if let Some(reply) = reply {
            run_until(cx, &fixture, "getMe", 1);
            click_without_waiting(cx, window, "cluster-menu");
            assert!(
                labels(cx, window, Role::MenuItem)
                    .iter()
                    .any(|title| title.contains(text::CONNECTING)),
                "connecting row"
            );
            match response {
                200 => reply.send(FakeResponse::new(200, common::operator())),
                _ => reply.send(FakeResponse::problem(
                    response,
                    if response == 401 {
                        "unauthenticated"
                    } else {
                        "unavailable"
                    },
                )),
            }
        }
        settle(cx);
        if response == 0 {
            common::click(cx, window, "cluster-menu");
        }
        let rows = labels(cx, window, Role::MenuItem);
        let current = rows
            .iter()
            .find(|row| row.contains(state))
            .unwrap_or_else(|| panic!("{state}: {rows:?}"));
        assert_eq!(current.matches(state).count(), 1);
        assert!(current.starts_with(text::frame::LOCAL), "{current}");
        if state != text::frame::CONNECTED {
            assert!(
                rows.iter().all(|row| !row.contains(text::frame::CONNECTED)),
                "{rows:?}"
            );
        }
        common::press(cx, window, &["escape"]);
        if matches!(
            state,
            text::frame::CONNECTION_LOST | text::frame::SESSION_ENDED
        ) {
            common::visit(
                cx,
                window,
                &shell,
                Route::ProjectCanvas(
                    common::LAB.parse().unwrap(),
                    common::PROJECT.parse().unwrap(),
                ),
            );
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                assert_eq!(window.find("rocket-status").label(), Some(state));
            })
            .unwrap();
        }
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
    }
}

#[gpui_kit::test]
async fn the_cluster_menu_keeps_each_clusters_place(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let workshop = fixture.save_profile("workshop", "https://workshop.example");
    fixture.sign_in_profile("workshop", &workshop);
    fixture.save_profile("default", &fixture.api.client().origin().to_string());
    fixture.answer_every_read(20);
    fixture.api.reply_by("getVm", |_| {
        canaveral_sdk::testing::FakeResponse::new(200, common::builder())
    });
    cx.executor().allow_parking();
    let connection = fixture.connection();
    let (window, shell) = cx
        .update(|cx| {
            canaveral_console::init(connection, cx).unwrap();
            gpui_kit::open_window(window_options(), cx, Shell::build)
        })
        .await
        .unwrap();
    settle(cx);
    let default = common::profiles(cx)
        .into_iter()
        .find(|row| row.name == "default")
        .unwrap();
    let title = if default.this_computer {
        text::frame::LOCAL
    } else {
        default.title()
    };
    let default_label = if default.this_computer && title != default.title() {
        format!(
            "{title}, {}, {}",
            text::frame::SAVED_SIGN_IN,
            default.title()
        )
    } else {
        format!("{title}, {}", text::frame::SAVED_SIGN_IN)
    };
    let workshop_label = format!("workshop, {}", text::frame::SAVED_SIGN_IN);
    common::visit(cx, window, &shell, Route::Placement);
    common::choose(cx, window, "cluster-menu", &workshop_label);
    common::visit(cx, window, &shell, Route::Settings);
    common::choose(cx, window, "cluster-menu", &default_label);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Placement);
    common::choose(cx, window, "cluster-menu", &workshop_label);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Settings);
}

#[gpui_kit::test]
async fn a_cluster_cannot_be_chosen_while_an_attempt_is_sending(cx: &mut TestAppContext) {
    use canaveral_sdk::testing::FakeResponse;
    let fixture = Fixture::signed_in();
    fixture.save_profile("workshop", "https://workshop.example");
    fixture.answer_every_read(8);
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    common::visit(cx, window, &shell, Route::Projects);
    let pending = fixture.api.reply_later("signOut");
    cx.update(|cx| Session::global(cx).update(cx, |session, cx| session.sign_out(cx)));
    run_until(cx, &fixture, "signOut", 1);
    click_without_waiting(cx, window, "cluster-menu");
    let row = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let row = window
                .find_all_by_role(Role::MenuItem)
                .into_iter()
                .find(|row| {
                    row.label()
                        .is_some_and(|label| label.starts_with("workshop,"))
                })
                .unwrap();
            assert_eq!(row.disabled(), Some(true));
            row.bounds().center()
        })
        .unwrap();
    VisualTestContext::from_window(window, cx).simulate_click(row, Modifiers::none());
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Projects);
    assert_eq!(
        cx.update(|cx| Session::global(cx).read(cx).profile().unwrap().to_owned()),
        "default"
    );
    pending.send(FakeResponse::new(204, serde_json::Value::Null));
    settle(cx);
}

#[gpui_kit::test]
async fn a_late_find_answer_from_an_old_profile_is_ignored(cx: &mut TestAppContext) {
    use canaveral_sdk::testing::FakeResponse;
    use serde_json::json;
    let fixture = Fixture::signed_in();
    let workshop = fixture.save_profile("workshop", "https://workshop.example");
    fixture.sign_in_profile("workshop", &workshop);
    fixture.answer_operator();
    fixture.answer_operator();
    fixture.answer_organisations();
    let old = fixture.api.reply_later("listProjects");
    fixture.api.reply_by("listProjects", |_| {
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null }))
    });
    fixture.api.reply_by("listNodes", |_| {
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null }))
    });
    for operation in ["listServices", "listDatabases", "listVms", "listVolumes"] {
        fixture.api.reply_by(operation, |_| {
            FakeResponse::new(200, json!({ "items": [], "nextCursor": null }))
        });
    }
    fixture.api.reply_by("listShownApps", |_| {
        FakeResponse::new(200, common::no_apps(&[]))
    });
    let (window, _) = common::open(cx, fixture.connection()).await;
    settle(cx);
    cx.update_window(window, |_, window, cx| {
        window.press("secondary-k", cx);
        window.render_frame(cx);
    })
    .unwrap();
    run_until(cx, &fixture, "listProjects", 1);
    let slow = std::time::Duration::from_millis(6_000);
    cx.executor().advance_clock(slow);
    cx.update(|cx| {
        Session::global(cx).update(cx, |session, cx| session.choose_profile("workshop", cx))
    });
    run_until(cx, &fixture, "getMe", 2);
    old.send(FakeResponse::new(200, common::projects()));
    settle(cx);
    let read = times(&fixture, "listProjects");
    type_find(cx, window, "example website");
    pause(cx, 300);
    assert!(labels(cx, window, Role::ListBoxOption).is_empty());
    assert!(common::spoken(cx, window).contains(&text::frame::no_results("example website")));
    let now = times(&fixture, "listProjects");
    assert_eq!(now, read, "the lists of this profile are new");
    common::click(cx, window, "clear-find");
    assert_eq!(common::focused(cx, window), text::frame::FIND);
    assert!(!labels(cx, window, Role::ListBoxOption).is_empty());
}

#[gpui_kit::test]
async fn find_uses_the_best_result_and_keeps_an_arrow_choice_when_more_arrives(
    cx: &mut TestAppContext,
) {
    use canaveral_sdk::testing::FakeResponse;
    use serde_json::json;
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture
        .api
        .reply("listProjects", FakeResponse::new(200, common::projects()));
    let answer = fixture.api.reply_later("listServices");
    fixture.answer_every_read(4);
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    cx.update_window(window, |_, window, cx| {
        window.press("secondary-k", cx);
        window.render_frame(cx);
    })
    .unwrap();
    run_until(cx, &fixture, "listServices", 1);
    type_find(cx, window, "example");
    cx.update_window(window, |_, window, cx| {
        window.press("down", cx);
        window.render_frame(cx);
    })
    .unwrap();
    let spoken = common::said_aloud(cx, window);
    let selected = common::walk::Tree::read(cx, window)
        .nodes
        .into_iter()
        .find(|row| row.role == "ListBoxOption" && row.selected)
        .unwrap()
        .name;
    assert!(spoken.contains(&selected), "{selected}: {spoken:?}");
    let service = common::running_service(common::SERVICE, "example-aaa", 1, vec![], None);
    answer.send(FakeResponse::new(
        200,
        json!({ "items": [service], "nextCursor": null }),
    ));
    settle(cx);
    let tree = common::walk::Tree::read(cx, window);
    assert!(
        tree.nodes
            .iter()
            .any(|row| row.role == "ListBoxOption" && row.name == selected && row.selected)
    );
    common::press(cx, window, &["escape", "secondary-k"]);
    type_find(cx, window, "example-aaa");
    common::press(cx, window, &["enter"]);
    assert!(matches!(
        cx.update(|cx| shell.read(cx).route()),
        Route::Service(..)
    ));
}

#[gpui_kit::test]
async fn find_pauses_cached_reads_when_closed_and_refreshes_when_old(cx: &mut TestAppContext) {
    use std::time::Duration;
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(25);
    let (window, _) = common::open(cx, fixture.connection()).await;
    settle(cx);
    common::press(cx, window, &["secondary-k"]);
    let count = || {
        common::operations(&fixture)
            .iter()
            .filter(|op| *op == "listServices")
            .count()
    };
    let first = count();
    assert!(first > 0);
    common::press(cx, window, &["escape"]);
    cx.executor().advance_clock(Duration::from_secs(3));
    settle(cx);
    assert_eq!(count(), first);
    cx.update_window(window, |_, window, cx| {
        window.press("secondary-k", cx);
        window.render_frame(cx);
        assert!(
            window
                .find_all_by_role(Role::ListBoxOption)
                .iter()
                .any(|row| row
                    .label()
                    .is_some_and(|label| label.contains("Example Website")))
        );
    })
    .unwrap();
    common::press(cx, window, &["escape"]);
    assert_eq!(count(), first);
    cx.executor().advance_clock(Duration::from_secs(20));
    settle(cx);
    assert_eq!(count(), first);
    common::press(cx, window, &["secondary-k"]);
    assert!(count() > first);
}

/// A cluster whose second service exists from the moment that `made` says so.
fn cluster_with_a_new_service(made: &std::sync::Arc<std::sync::atomic::AtomicBool>) -> Fixture {
    use canaveral_sdk::testing::FakeResponse;
    use serde_json::json;
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture.answer_organisations();
    fixture.api.reply_by("listProjects", |_| {
        FakeResponse::new(200, common::projects())
    });
    let made = made.clone();
    fixture.api.reply_by("listServices", move |request| {
        let mut items = vec![common::api_service()];
        if made.load(std::sync::atomic::Ordering::SeqCst) {
            let mut service = common::api_service();
            service["id"] = json!("2c000000-0000-4000-8000-000000000099");
            service["spec"]["name"] = json!("just-made");
            items.push(service);
        }
        items.retain(|_| request.path.contains(common::PROJECT));
        FakeResponse::new(200, json!({ "items": items, "nextCursor": null }))
    });
    for list in ["listDatabases", "listVolumes", "listVms", "listNodes"] {
        fixture.api.reply_by(list, |_| {
            FakeResponse::new(200, json!({ "items": [], "nextCursor": null }))
        });
    }
    fixture.api.reply_by("listShownApps", |_| {
        FakeResponse::new(200, common::no_apps(&[]))
    });
    fixture
}

fn times(fixture: &Fixture, operation: &str) -> usize {
    let operations = common::operations(fixture);
    operations.iter().filter(|it| *it == operation).count()
}

fn pause(cx: &mut TestAppContext, milliseconds: u64) {
    let time = std::time::Duration::from_millis(milliseconds);
    cx.executor().advance_clock(time);
    settle(cx);
}

#[gpui_kit::test]
async fn find_reads_again_before_it_says_that_nothing_is_there(cx: &mut TestAppContext) {
    let made = std::sync::Arc::default();
    let fixture = cluster_with_a_new_service(&made);
    let (window, _) = common::open(cx, fixture.connection()).await;
    settle(cx);
    let count = || times(&fixture, "listServices");
    common::press(cx, window, &["secondary-k", "escape"]);
    let first = count();

    // Another person, or this one, makes a service a moment later.
    made.store(true, std::sync::atomic::Ordering::SeqCst);
    pause(cx, 4_000);
    common::press(cx, window, &["secondary-k"]);
    pause(cx, 300);
    assert_eq!(count(), first, "opening it reads nothing twice");
    pause(cx, 2_000);
    type_find(cx, window, "just-made");
    let tree = common::spoken(cx, window);
    assert!(tree.contains(text::frame::READING), "{tree}");
    assert!(
        !tree.contains(&text::frame::no_results("just-made")),
        "{tree}"
    );
    pause(cx, 300);
    let again = count();
    assert!(again > first, "it looks again");
    assert!(common::spoken(cx, window).contains("just-made, Example Website, Service"));

    // The lists are new now, so other words are answered from them.
    common::press(cx, window, &["secondary-a"]);
    type_find(cx, window, "no-such-thing");
    pause(cx, 300);
    assert!(common::spoken(cx, window).contains(&text::frame::no_results("no-such-thing")));
    assert_eq!(count(), again);
    // What was said stays said, also when the lists grow old.
    pause(cx, 6_000);
    let tree = common::spoken(cx, window);
    assert!(
        tree.contains(&text::frame::no_results("no-such-thing")),
        "{tree}"
    );
    assert!(!tree.contains(text::frame::READING), "{tree}");
}

#[gpui_kit::test]
async fn find_keeps_every_result_when_the_same_account_loses_connection(cx: &mut TestAppContext) {
    use canaveral_console::api::Session;

    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture.api.disconnect("getMe");
    fixture.answer_every_read(25);
    let (window, _) = common::open(cx, fixture.connection()).await;
    common::press(cx, window, &["secondary-k"]);
    let results = |cx: &mut TestAppContext| {
        let mut rows = labels(cx, window, Role::ListBoxOption);
        rows.sort();
        rows
    };
    let before = results(cx);
    assert!(before.len() > 25);
    cx.update(|cx| Session::global(cx).update(cx, |session, cx| session.refresh_me(cx)));
    settle(cx);
    assert_eq!(results(cx), before);
    assert!(common::spoken(cx, window).contains(text::frame::EARLIER_RESULTS));
}

#[gpui_kit::test]
async fn find_uses_at_most_eight_watches_for_many_organisations(cx: &mut TestAppContext) {
    use canaveral_sdk::{Uuid, testing::FakeResponse};
    use serde_json::json;
    use std::collections::BTreeSet;

    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply_by("getMe", |_| FakeResponse::new(200, common::operator()));
    let organisations: Vec<_> = (1..=12)
        .map(|id| {
            let mut organisation = common::organisations()["items"][0].clone();
            organisation["id"] = json!(Uuid::from_u128(id));
            organisation
        })
        .collect();
    fixture.api.reply_by("listOrganisations", move |_| {
        FakeResponse::new(
            200,
            json!({ "items": organisations, "watchCursor": "root" }),
        )
    });
    for operation in ["listProjects", "listNodes"] {
        fixture.api.reply_by(operation, |_| {
            FakeResponse::new(200, json!({ "items": [], "watchCursor": "root" }))
        });
    }
    let _streams: Vec<_> = (0..13)
        .map(|index| {
            let stream = fixture.api.accept("watchResources");
            stream.send(json!({ "version": 1, "type": "checkpoint", "cursor": index.to_string() }));
            stream
        })
        .collect();
    let (window, _) = common::open(cx, fixture.connection()).await;
    common::press(cx, window, &["secondary-k"]);
    pause(cx, 1_000);
    let watches: Vec<_> = fixture
        .api
        .requests()
        .into_iter()
        .filter(|request| request.operation == "watchResources")
        .collect();
    assert_eq!(watches.len(), 8);
    let scopes: BTreeSet<_> = watches.iter().map(|request| &request.query).collect();
    assert_eq!(scopes.len(), 8);
    assert_eq!(times(&fixture, "listProjects"), 12);
}

/// One list answers late. By then the others can miss something, although they
/// were new when the words were typed.
#[gpui_kit::test]
async fn find_looks_again_after_a_late_answer_and_asks_for_nothing_twice(cx: &mut TestAppContext) {
    use canaveral_sdk::testing::FakeResponse;
    let made = std::sync::Arc::default();
    let fixture = cluster_with_a_new_service(&made);
    let (window, _) = common::open(cx, fixture.connection()).await;
    settle(cx);
    let nodes = times(&fixture, "listNodes");
    let late = fixture.api.reply_later("listNodes");
    // The client doesn't come to rest while it waits for an answer.
    let wait = |cx: &mut TestAppContext, milliseconds| {
        let time = std::time::Duration::from_millis(milliseconds);
        cx.executor().advance_clock(time);
        for _ in 0..50 {
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    };
    cx.update_window(window, |_, window, cx| {
        window.press("secondary-k", cx);
        window.render_frame(cx);
    })
    .unwrap();
    wait(cx, 300);
    let first = times(&fixture, "listServices");
    type_find(cx, window, "just-made");
    made.store(true, std::sync::atomic::Ordering::SeqCst);
    wait(cx, 6_000);
    let tree = common::spoken(cx, window);
    assert!(tree.contains(text::frame::READING), "{tree}");
    assert!(
        !tree.contains(&text::frame::no_results("just-made")),
        "{tree}"
    );
    let asked = times(&fixture, "listNodes");
    assert_eq!(asked, nodes + 1, "its answer is on its way");
    assert_eq!(times(&fixture, "listServices"), first);

    late.send(FakeResponse::new(
        200,
        serde_json::json!({ "items": [], "nextCursor": null }),
    ));
    settle(cx);
    pause(cx, 300);
    pause(cx, 300);
    assert!(times(&fixture, "listServices") > first, "it looks again");
    assert!(common::spoken(cx, window).contains("just-made, Example Website, Service"));
}

#[gpui_kit::test]
async fn find_refreshes_reported_results_and_forgets_refused_ones(cx: &mut TestAppContext) {
    use canaveral_sdk::testing::FakeResponse;
    use serde_json::json;
    use std::{
        sync::{
            Arc,
            atomic::{AtomicU8, Ordering},
        },
        time::Duration,
    };

    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture.api.reply_by("listOrganisations", |_| {
        FakeResponse::new(200, common::organisations())
    });
    fixture.api.reply_by("listProjects", |_| {
        FakeResponse::new(200, common::projects())
    });
    let change = Arc::new(AtomicU8::new(0));
    let current = change.clone();
    fixture.api.reply_by("listServices", move |request| {
        let items = if request.path.contains(common::LAB) && request.path.contains(common::PROJECT)
        {
            match current.load(Ordering::SeqCst) {
                1 => {
                    let mut service = common::api_service();
                    service["spec"]["name"] = json!("reported-service");
                    vec![service]
                }
                2 => return FakeResponse::problem(403, "forbidden"),
                _ => Vec::new(),
            }
        } else {
            Vec::new()
        };
        FakeResponse::new(200, json!({ "items": items, "nextCursor": null }))
    });
    for list in [
        "listRoutes",
        "listDatabases",
        "listVolumes",
        "listVms",
        "listNodes",
    ] {
        fixture.api.reply_by(list, |_| {
            FakeResponse::new(200, json!({ "items": [], "nextCursor": null }))
        });
    }
    fixture.api.reply_by("listShownApps", |_| {
        FakeResponse::new(200, common::no_apps(&[]))
    });
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    common::visit(cx, window, &shell, Route::Connection);

    let requests = fixture.api.requests().len();
    let streams: Vec<_> = (0..3)
        .map(|_| fixture.api.accept("watchResources"))
        .collect();
    common::press(cx, window, &["secondary-k"]);
    type_find(cx, window, "reported-service");
    let organisation_watch = fixture
        .api
        .requests()
        .into_iter()
        .skip(requests)
        .filter(|request| request.operation == "watchResources")
        .position(|request| {
            request
                .query
                .contains(&("organisationId".into(), common::LAB.into()))
        });
    let stream =
        &streams[organisation_watch.expect("Find follows the organisation that owns its results")];
    let read_count = || {
        fixture
            .api
            .requests()
            .iter()
            .filter(|request| {
                request.operation == "listServices"
                    && request.path.contains(common::LAB)
                    && request.path.contains(common::PROJECT)
            })
            .count()
    };
    let checked_after = |cx: &mut TestAppContext, before, reason| {
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(5));
            cx.executor().advance_clock(Duration::from_millis(100));
            settle(cx);
            if read_count() > before {
                return;
            }
        }
        panic!("Find did not read the project services after {reason}");
    };
    let before = read_count();
    stream.send(json!({ "version": 1, "type": "checkpoint", "cursor": "before" }));
    pause(cx, 300);
    assert_eq!(
        read_count(),
        before,
        "the saved cursor starts the watch without another read"
    );
    assert!(common::spoken(cx, window).contains(&text::frame::no_results("reported-service")));

    let report = |version| {
        stream.send(json!({
            "version": 1, "type": "upsert", "cursor": format!("report-{version}"),
            "resourceVersion": version, "resource": {},
            "subject": {
                "kind": "service", "id": common::SERVICE,
                "organisationId": common::LAB, "projectId": common::PROJECT,
            },
        }));
    };
    let count = read_count();
    change.store(1, Ordering::SeqCst);
    report(1);
    checked_after(cx, count, "the service report");
    settle(cx);
    assert_eq!(read_count(), count + 1);
    assert!(common::spoken(cx, window).contains("reported-service, Example Website, Service"));

    let count = read_count();
    cx.executor().advance_clock(Duration::from_secs(5));
    change.store(2, Ordering::SeqCst);
    report(2);
    checked_after(cx, count, "the report after losing access");
    settle(cx);
    // A refusal is an answer: nothing is missing, and nothing of it is left.
    assert!(!common::spoken(cx, window).contains(text::frame::INCOMPLETE));
    assert!(labels(cx, window, Role::ListBoxOption).is_empty());
}

#[gpui_kit::test]
async fn a_service_keeps_its_heading_in_place_on_every_tab_and_at_both_heights(
    cx: &mut TestAppContext,
) {
    use canaveral_sdk::testing::FakeResponse;
    use gpui_kit::{px, size};
    let fixture = Fixture::signed_in();
    let service = common::healthy_service();
    let name = service["spec"]["name"].as_str().unwrap().to_owned();
    fixture
        .api
        .reply("getService", FakeResponse::new(200, service));
    fixture.answer_every_read(8);
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    common::visit(
        cx,
        window,
        &shell,
        Route::Service(
            common::LAB.parse().unwrap(),
            common::PROJECT.parse().unwrap(),
            common::SERVICE.parse().unwrap(),
        ),
    );
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("project-menu").label(),
            Some("Example Website, project menu")
        );
    })
    .unwrap();
    // The heading keeps its place in the frame on every tab: a mark at the
    // left line of the tabs, and the name after it.
    let mut places = Vec::new();
    for tab in ["Variables", "Metrics", "Settings", "Deployments", "Logs"] {
        common::click(cx, window, tab);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let panel = window.find("service-panel").bounds();
            let mark = window.find("panel-kind").bounds();
            assert_eq!(panel.left(), window.find("main").bounds().left(), "{tab}");
            assert_eq!(panel.right(), window.find("main").bounds().right(), "{tab}");
            assert_eq!(mark.left(), panel.left() + px(24.), "{tab}");
            assert_eq!(
                mark.left(),
                window.find("Deployments").bounds().left(),
                "{tab}"
            );
            places.push(window.find("screen-title").bounds());
        })
        .unwrap();
    }
    assert!(places.iter().all(|place| *place == places[0]), "{places:?}");
    for height in [688., 280.] {
        VisualTestContext::from_window(window, cx).simulate_resize(size(px(1056.), px(height)));
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let heading = window.find("screen-title");
            assert_eq!(heading.label(), Some(name.as_str()));
            assert_eq!(heading.role(), Some(Role::Heading));
            // The mark stays on the line of the tabs, also where it is smaller.
            let mark = window.find("panel-kind").bounds();
            let main = window.find("main").bounds();
            assert_eq!(mark.left(), main.left() + px(24.), "{height}");
            assert_eq!(mark.left(), window.find("Deployments").bounds().left());
            assert!(heading.bounds().left() > mark.right(), "{height}");
            if height == 280. {
                assert!(heading.bounds().size.height <= px(24.));
            }
        })
        .unwrap();
    }
}

#[gpui_kit::test]
async fn creating_resources_refreshes_open_lists_after_using_find(cx: &mut TestAppContext) {
    use canaveral_console::{
        api::{self, live},
        model::{
            service_create::ServiceEntry,
            specs::{self, VmForm},
        },
    };
    use canaveral_sdk::{
        testing::FakeResponse,
        types::{Id, RegistryImageRef},
    };
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture.answer_organisations();
    let o: Id = common::LAB.parse().unwrap();
    let p: Id = common::PROJECT.parse().unwrap();
    let mut created = Vec::new();
    for (create, list, reply, name) in [
        (
            "createProject",
            "listProjects",
            common::project(),
            "Another Project",
        ),
        (
            "createService",
            "listServices",
            common::api_service(),
            "another-service",
        ),
        (
            "createVolume",
            "listVolumes",
            common::volumes()["items"][0].clone(),
            "another-volume",
        ),
        ("createVm", "listVms", common::builder(), "another-vm"),
    ] {
        let written = Arc::new(AtomicBool::new(false));
        let flag = written.clone();
        let mut item = reply.clone();
        if list == "listProjects" {
            item["name"] = json!(name);
            item["id"] = json!("9b000000-0000-4000-8000-000000000003");
            item["project"]["projectId"] = item["id"].clone();
        } else {
            item["spec"]["name"] = json!(name);
        }
        let response = item.clone();
        fixture.api.reply_by(create, move |_| {
            flag.store(true, Ordering::SeqCst);
            FakeResponse::new(201, response.clone())
        });
        let place = if list == "listProjects" {
            common::LAB
        } else {
            common::PROJECT
        };
        fixture.api.reply_by(list, move |request| {
            let items = if !request.path.contains(place) {
                Vec::new()
            } else if written.load(Ordering::SeqCst) {
                vec![reply.clone(), item.clone()]
            } else if list == "listProjects" {
                common::projects()["items"].as_array().unwrap().clone()
            } else {
                vec![reply.clone()]
            };
            FakeResponse::new(200, json!({ "items": items, "nextCursor": null }))
        });
        created.push(name);
    }
    fixture.api.reply_by("listDatabases", |_| {
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null }))
    });
    fixture.api.reply_by("listShownApps", |_| {
        FakeResponse::new(200, common::no_apps(&[]))
    });
    fixture.api.reply_by("listNodes", |_| {
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null }))
    });
    let (window, _) = common::open(cx, fixture.connection()).await;
    settle(cx);
    let (projects, services, volumes, vms) = cx.update(|cx| {
        (
            live::projects(o, cx),
            live::services(o, p, cx),
            live::volumes(o, p, cx),
            live::vms(o, p, cx),
        )
    });
    settle(cx);
    common::press(cx, window, &["secondary-k", "escape"]);
    // The chooser must have traversed more than the project those lists show.
    assert!(
        fixture
            .api
            .requests()
            .iter()
            .any(|request| request.operation == "listServices"
                && !request.path.contains(common::PROJECT))
    );

    cx.update(|cx| {
        api::create_project(o, created[0], move |cx| live::reload_projects(o, cx), cx).unwrap();
        let service = ServiceEntry {
            name: created[1].into(),
            image: RegistryImageRef {
                digest: format!("sha256:{}", "a".repeat(64)),
                registry: "docker.io".into(),
                repository: "library/nginx".into(),
                tag: Some("latest".into()),
            },
            architecture: "x86_64".into(),
            copies: 1,
            cpu_millicores: 1000,
            memory_bytes: 256 << 20,
            ports: Vec::new(),
            check: None,
            internet: false,
            command: None,
            variables: Vec::new(),
        };
        api::create_service(
            (o, p),
            api::new_id(),
            &service,
            move |cx| live::reload_services(o, p, cx),
            cx,
        )
        .unwrap();
        api::create_volume(
            (o, p),
            Some(created[2].into()),
            1 << 30,
            common::NODE_ONE.parse().unwrap(),
            move |cx| live::reload_volumes(o, p, cx),
            cx,
        )
        .unwrap();
        let vm = specs::vm(&VmForm {
            name: created[3],
            architecture: Some(0),
            platform: Some(0),
            image: common::BUILDER,
            resources: ["1", "2 GB", "20 GB", "0"],
            secrets: "",
            volumes: "",
        })
        .unwrap();
        api::create_vm(o, p, &vm, move |cx| live::reload_vms(o, p, cx), cx).unwrap();
    });
    settle(cx);
    cx.update(|cx| {
        assert!(
            projects
                .read(cx)
                .state()
                .items()
                .unwrap()
                .iter()
                .any(|item| item.name == created[0])
        );
        assert!(
            services
                .read(cx)
                .state()
                .items()
                .unwrap()
                .iter()
                .any(|item| item.name == created[1])
        );
        assert!(
            volumes
                .read(cx)
                .state()
                .items()
                .unwrap()
                .iter()
                .any(|item| item.spec.name == created[2])
        );
        assert!(
            vms.read(cx)
                .state()
                .items()
                .unwrap()
                .iter()
                .any(|item| item.spec.name == created[3])
        );
    });
}

#[gpui_kit::test]
async fn find_holds_at_most_eight_reads_in_flight(cx: &mut TestAppContext) {
    use canaveral_sdk::testing::FakeResponse;
    use serde_json::json;
    use std::time::Duration;
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture.answer_organisations();
    fixture.api.reply_by("listProjects", |_| {
        FakeResponse::new(200, common::projects())
    });
    let operations = [
        "listServices",
        "listDatabases",
        "listVolumes",
        "listVms",
        "listShownApps",
    ];
    let mut replies = Vec::new();
    for operation in operations {
        for _ in 0..4 {
            replies.push((operation, fixture.api.reply_later(operation)));
        }
    }
    fixture.api.reply_by("listNodes", |_| {
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null }))
    });
    let (window, _) = common::open(cx, fixture.connection()).await;
    settle(cx);
    cx.update_window(window, |_, window, cx| {
        window.press("secondary-k", cx);
        window.render_frame(cx);
    })
    .unwrap();
    let count = || {
        common::operations(&fixture)
            .iter()
            .filter(|op| operations.contains(&op.as_str()))
            .count()
    };
    for _ in 0..5_000 {
        cx.run_until_parked();
        if count() >= 8 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    // Leave the responses held while every runnable SDK task has a chance to start.
    for _ in 0..30 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(count(), 8);
    for (operation, reply) in replies {
        let page = if operation == "listShownApps" {
            common::no_apps(&[])
        } else {
            json!({ "items": [], "nextCursor": null })
        };
        reply.send(FakeResponse::new(200, page));
    }
    settle(cx);
    assert_eq!(count(), 20);
}

fn frame_project() -> Route {
    Route::ProjectCanvas(
        common::LAB.parse().unwrap(),
        common::PROJECT.parse().unwrap(),
    )
}

fn frame_member() -> Fixture {
    use canaveral_sdk::testing::FakeResponse;
    let fixture = Fixture::signed_in();
    fixture.answer_member([common::shown_apps(false), common::no_apps(&[])]);
    fixture.api.reply_by("listOrganisations", |_| {
        FakeResponse::new(200, common::member_organisations())
    });
    fixture.answer_every_read(12);
    fixture
}

#[gpui_kit::test]
async fn the_members_project_rocket_opens_apps(cx: &mut TestAppContext) {
    let fixture = frame_member();
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    common::visit(cx, window, &shell, frame_project());
    assert_eq!(cx.update(|cx| shell.read(cx).route()), frame_project());
    common::click(cx, window, "project-menu");
    let items = labels(cx, window, Role::MenuItem);
    assert!(!items.is_empty());
    assert!(!items.iter().any(|label| label == text::frame::ALL_PROJECTS));
    common::press(cx, window, &["escape"]);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("rocket").label(),
            Some(Route::Dashboard.title())
        );
    })
    .unwrap();
    common::click(cx, window, "rocket");
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Dashboard);
}

#[gpui_kit::test]
async fn a_heading_has_room_to_wrap_at_the_largest_text_size(cx: &mut TestAppContext) {
    use gpui_kit::{px, size};
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(12);
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    cx.update(|cx| kit::text_size::set(200, cx));
    for (width, height) in [(720., 480.), (800., 600.)] {
        VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(height)));
        common::visit(cx, window, &shell, Route::Projects);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let heading = window.find("screen-title").bounds();
            assert!(
                heading.size.width >= px(150.),
                "{width} × {height}: {heading:?}"
            );
        })
        .unwrap();
    }
}

#[gpui_kit::test]
async fn find_reserves_the_scrollbar_strip_beside_results(cx: &mut TestAppContext) {
    use gpui_kit::{Bounds, Pixels, px, size};
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(12);
    let (window, _) = common::open(cx, fixture.connection()).await;
    settle(cx);
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    common::press(cx, window, &["secondary-k", "down", "down", "down"]);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let list: Bounds<Pixels> = window.find("find-results").bounds();
        let results = window.find_all_by_role(Role::ListBoxOption);
        let visible: Vec<_> = results
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row.bounds().top() >= list.top() && row.bounds().bottom() <= list.bottom()
            })
            .collect();
        assert!(!visible.is_empty() && visible.len() < results.len());
        for (index, row) in visible {
            assert_eq!(row.bounds().left(), list.left());
            assert_eq!(row.bounds().right(), list.right());
            let kind = window.find(("find-kind", index)).bounds();
            assert!(list.right() - kind.right() >= px(16.));
        }
    })
    .unwrap();
}

#[gpui_kit::test]
async fn a_canvas_message_aligns_with_the_project_name(cx: &mut TestAppContext) {
    use gpui_kit::px;
    let fixture = frame_member();
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    for percent in [100, 200] {
        cx.update(|cx| kit::text_size::set(percent, cx));
        common::visit(cx, window, &shell, frame_project());
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let project = window.find("project-name").bounds();
            let action = window.find("go-to-apps").bounds();
            assert_eq!(project.left(), px(64. * f32::from(percent) / 100.));
            assert_eq!(action.left(), project.left());
        })
        .unwrap();
    }
}

#[gpui_kit::test]
async fn an_expired_find_cache_does_not_read_in_the_background(cx: &mut TestAppContext) {
    use std::time::Duration;
    let fixture = Fixture::signed_in();
    let work = fixture.save_profile("workshop", "https://workshop.example");
    fixture.sign_in_profile("workshop", &work);
    fixture.answer_every_read(24);
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    common::visit(cx, window, &shell, Route::Account);
    common::press(cx, window, &["secondary-k"]);
    common::press(cx, window, &["escape"]);
    cx.executor().advance_clock(Duration::from_secs(300));
    settle(cx);
    let before = common::operations(&fixture)
        .iter()
        .filter(|op| *op == "listServices")
        .count();
    cx.update(|cx| {
        Session::global(cx).update(cx, |session, cx| session.choose_profile("workshop", cx))
    });
    settle(cx);
    let after = common::operations(&fixture)
        .iter()
        .filter(|op| *op == "listServices")
        .count();
    assert!(before > 0);
    assert_eq!(after, before);
}

#[gpui_kit::test]
async fn reopening_find_retries_a_failed_directory(cx: &mut TestAppContext) {
    use canaveral_sdk::testing::FakeResponse;
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("listServices", FakeResponse::problem(503, "unavailable"));
    fixture.answer_every_read(20);
    let (window, _) = common::open(cx, fixture.connection()).await;
    settle(cx);
    common::press(cx, window, &["secondary-k"]);
    assert!(common::spoken(cx, window).contains(text::frame::INCOMPLETE));
    common::press(cx, window, &["escape", "secondary-k"]);
    assert!(!common::spoken(cx, window).contains(text::frame::INCOMPLETE));
}

#[gpui_kit::test]
async fn clicking_a_frame_menu_button_twice_closes_it(cx: &mut TestAppContext) {
    let (window, shell) = open(cx).await;
    for id in ["cluster-menu", "person-menu", "project-menu"] {
        if id == "project-menu" {
            common::visit(cx, window, &shell, frame_project());
        }
        common::click(cx, window, id);
        assert_eq!(labels(cx, window, Role::Menu).len(), 1);
        common::click(cx, window, id);
        assert!(labels(cx, window, Role::Menu).is_empty(), "{id}");
    }
}

fn selected_label(cx: &mut TestAppContext, window: AnyWindowHandle, role: Role) -> String {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window
            .find_all_by_role(role)
            .into_iter()
            .find(|row| row.selected() == Some(true))
            .and_then(|row| row.label().map(str::to_owned))
            .unwrap()
    })
    .unwrap()
}

#[gpui_kit::test]
async fn cluster_menu_arrows_skip_unavailable_rows_and_keep_the_choice_on_refresh(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    fixture.save_profile("default", &fixture.api.client().origin().to_string());
    fixture.save_profile("workshop", "https://workshop.example");
    fixture.answer_every_read(12);
    let (window, _) = common::open(cx, fixture.connection()).await;
    settle(cx);
    common::click(cx, window, "cluster-menu");
    common::press(cx, window, &["home"]);
    let selected = selected_label(cx, window, Role::MenuItem);
    assert_eq!(selected, format!("workshop, {}", text::frame::SIGNED_OUT));
    cx.update(|cx| Session::global(cx).update(cx, |_, cx| cx.notify()));
    assert_eq!(selected_label(cx, window, Role::MenuItem), selected);
    common::press(cx, window, &["up"]);
    assert_eq!(selected_label(cx, window, Role::MenuItem), selected);
    common::press(cx, window, &["down"]);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let action = window.find_by_label(text::frame::CONNECT_ANOTHER);
        let divider = window.find(("frame-menu-divider", 2_usize)).bounds();
        assert_eq!(action.selected(), Some(true));
        assert_eq!(action.bounds().top() - divider.bottom(), gpui_kit::px(4.));
        let previous = window.find_by_label(&selected).bounds();
        assert_eq!(divider.top() - previous.bottom(), gpui_kit::px(4.));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn typing_in_find_replaces_an_explicit_choice_with_the_best_match(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(12);
    let (window, _) = common::open(cx, fixture.connection()).await;
    settle(cx);
    common::press(cx, window, &["secondary-k"]);
    type_find(cx, window, "example");
    let best = selected_label(cx, window, Role::ListBoxOption);
    // The sample returns the same project names for two organisations.
    common::press(cx, window, &["down", "down"]);
    assert_ne!(selected_label(cx, window, Role::ListBoxOption), best);
    type_find(cx, window, " ");
    assert_eq!(selected_label(cx, window, Role::ListBoxOption), best);
}

#[gpui_kit::test]
async fn highlights_in_a_short_menu_have_equal_insets(cx: &mut TestAppContext) {
    let (window, _) = open(cx).await;
    common::click(cx, window, "person-menu");
    common::press(cx, window, &["home"]);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let menu = window.find("popup-menu").bounds();
        let rows = window.find_all_by_role(Role::MenuItem);
        assert!(rows.iter().any(|row| row.selected() == Some(true)));
        for row in rows {
            let row = row.bounds();
            assert_eq!(row.left() - menu.left(), menu.right() - row.right());
        }
    })
    .unwrap();
}

#[gpui_kit::test]
async fn releasing_outside_a_pressed_menu_button_keeps_menu_focus(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, MouseButton, point, px};
    let (window, shell) = open(cx).await;
    for id in ["cluster-menu", "person-menu", "project-menu"] {
        if id == "project-menu" {
            common::visit(cx, window, &shell, frame_project());
        }
        common::click(cx, window, id);
        let at = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.find(id).bounds().center()
            })
            .unwrap();
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        visual.simulate_mouse_up(
            point(px(700.), px(300.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        settle(cx);
        common::press(cx, window, &["down"]);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find("popup-menu").focused(), Some(true), "{id}");
            assert!(
                window
                    .find_all_by_role(Role::MenuItem)
                    .iter()
                    .any(|item| item.selected() == Some(true)),
                "{id}"
            );
        })
        .unwrap();
        common::press(cx, window, &["escape"]);
    }
}

#[gpui_kit::test]
async fn tab_leaves_a_frame_menu_in_the_trigger_buttons_reading_order(cx: &mut TestAppContext) {
    let (window, shell) = open(cx).await;
    for id in ["cluster-menu", "person-menu", "project-menu"] {
        if id == "project-menu" {
            common::visit(cx, window, &shell, frame_project());
        }
        for key in ["tab", "shift-tab"] {
            common::click(cx, window, id);
            common::press(cx, window, &["escape", key]);
            let expected = common::focused(cx, window);
            common::click(cx, window, id);
            common::press(cx, window, &[key]);
            assert!(labels(cx, window, Role::Menu).is_empty(), "{id} {key}");
            assert_eq!(common::focused(cx, window), expected, "{id} {key}");
        }
    }
}

#[gpui_kit::test]
async fn resizing_closes_an_open_frame_menu(cx: &mut TestAppContext) {
    use gpui_kit::{px, size};
    let (window, _) = open(cx).await;
    let id = "person-menu";
    common::click(cx, window, id);
    let visual = VisualTestContext::from_window(window, cx);
    visual.simulate_resize(size(px(720.), px(480.)));
    assert!(labels(cx, window, Role::Menu).is_empty());
    common::click(cx, window, id);
    assert_eq!(labels(cx, window, Role::Menu).len(), 1);
    common::click(cx, window, id);
    assert!(labels(cx, window, Role::Menu).is_empty());
}

#[gpui_kit::test]
async fn reopening_find_retries_a_refused_project_read(cx: &mut TestAppContext) {
    use canaveral_sdk::testing::FakeResponse;
    use serde_json::json;
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture.api.reply_by("listOrganisations", |_| {
        FakeResponse::new(200, common::organisations())
    });
    let lab = format!("/organisations/{}/", common::LAB);
    fixture.api.reply_by("listProjects", move |request| {
        let projects = if request.path.contains(&lab) {
            common::projects()
        } else {
            json!({"items": [], "nextCursor": null})
        };
        FakeResponse::new(200, projects)
    });
    let allowed = format!("/projects/{}/", common::PROJECT);
    fixture.api.reply_by("listServices", move |request| {
        if request.path.contains(&allowed) {
            FakeResponse::new(200, json!({"items": [], "nextCursor": null}))
        } else {
            FakeResponse::problem(403, "forbidden")
        }
    });
    for operation in ["listNodes", "listDatabases", "listVms", "listVolumes"] {
        fixture.api.reply_by(operation, |_| {
            FakeResponse::new(200, json!({"items": [], "nextCursor": null}))
        });
    }
    fixture.api.reply_by("listShownApps", |_| {
        FakeResponse::new(200, common::no_apps(&[]))
    });
    let (window, _) = common::open(cx, fixture.connection()).await;
    settle(cx);
    let reads = || {
        common::operations(&fixture)
            .iter()
            .filter(|op| *op == "listServices")
            .count()
    };
    common::press(cx, window, &["secondary-k"]);
    assert!(!common::spoken(cx, window).contains(text::frame::INCOMPLETE));
    let first = reads();
    assert!(first >= 2);
    common::press(cx, window, &["escape"]);
    let restored = fixture.api.reply_later("listServices");
    cx.update_window(window, |_, window, cx| {
        window.press("secondary-k", cx);
        window.render_frame(cx);
    })
    .unwrap();
    for _ in 0..5_000 {
        cx.run_until_parked();
        if reads() > first {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(reads(), first + 1);
    assert!(!common::spoken(cx, window).contains(text::frame::INCOMPLETE));
    restored.send(FakeResponse::new(
        200,
        json!({"items": [], "nextCursor": null}),
    ));
    settle(cx);
    assert!(!common::spoken(cx, window).contains(text::frame::INCOMPLETE));
}

#[gpui_kit::test]
async fn a_heading_action_stays_on_the_right_when_controls_wrap(cx: &mut TestAppContext) {
    use gpui_kit::{px, size};
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(20);
    let (window, shell) = common::open(cx, fixture.connection()).await;
    settle(cx);
    cx.update(|cx| kit::text_size::set(200, cx));
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(1058.), px(690.)));
    common::visit(cx, window, &shell, Route::Services);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let action = window.find("new-service").bounds();
        let main = window.find("main").bounds();
        let title = window.find("screen-title").bounds();
        assert!(action.top() >= title.bottom());
        assert_eq!(action.right(), main.right() - px(48.));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn resource_lists_share_their_columns_and_the_title_at_both_text_sizes(
    cx: &mut TestAppContext,
) {
    use gpui_kit::{px, size};

    let fixture = Fixture::signed_in();
    fixture.answer_every_read(20);
    let (window, shell) = common::open(cx, fixture.connection()).await;
    for percent in [100, 200] {
        let scale = f32::from(percent) / 100.;
        cx.update(|cx| kit::text_size::set(percent, cx));
        VisualTestContext::from_window(window, cx)
            .simulate_resize(size(px(1058. * scale), px(690. * scale)));
        for (route, list, action) in [
            (Route::Projects, "concerns", Some("new-project")),
            (Route::Services, "services", Some("new-service")),
            (Route::VirtualMachines, "vms", Some("new-vm")),
            (Route::Routes, "routes", Some("new-route")),
            (Route::Databases, "databases", Some("new-database")),
            (Route::Queue, "requests", None),
            (
                Route::Organisations,
                "organisations",
                Some("new-organisation"),
            ),
        ] {
            common::visit(cx, window, &shell, route);
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let left = window.find("screen-title").bounds().left();
                let bounds = window.find(list).bounds();
                assert_eq!(bounds.left(), left, "{route:?} at {percent}%");
                let scope = gpui_kit::ElementId::from(list);
                let elements = window.elements();
                let column_bounds = |column| {
                    let column = gpui_kit::ElementId::from(column);
                    elements
                        .iter()
                        .filter(|element| {
                            element.path().last() == Some(&column)
                                && element.path().contains(&scope)
                        })
                        .map(|element| element.bounds())
                        .collect::<Vec<_>>()
                };
                let icons = column_bounds("row-icon");
                assert!(!icons.is_empty(), "{route:?} at {percent}%");
                assert!(
                    icons.iter().all(|icon| icon.left() == left),
                    "{route:?} at {percent}%"
                );
                for column in ["row-state-column", "row-actions-column"] {
                    let rows = column_bounds(column);
                    assert!(!rows.is_empty(), "{route:?} at {percent}%");
                    assert!(
                        rows.windows(2)
                            .all(|pair| pair[0].right() == pair[1].right()),
                        "{route:?} at {percent}%: {rows:?}"
                    );
                }
                assert!(
                    column_bounds("row-actions-column")
                        .iter()
                        .all(|row| row.right() == bounds.right()),
                    "{route:?} at {percent}%"
                );
                if let Some(action) = action {
                    assert_eq!(
                        window.find(action).bounds().right(),
                        bounds.right(),
                        "{route:?} at {percent}%"
                    );
                }
            })
            .unwrap();
        }
    }
}

#[gpui_kit::test]
async fn page_titles_and_primary_actions_fit_at_the_largest_text(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(12);
    let (window, shell) = common::open(cx, fixture.connection()).await;
    cx.update(|cx| kit::text_size::set(200, cx));
    let smallest = window_options().window_min_size.unwrap();
    VisualTestContext::from_window(window, cx).simulate_resize(smallest);
    for (route, action) in [
        (Route::Projects, "new-project"),
        (Route::VirtualMachines, "new-vm"),
        (Route::Routes, "new-route"),
        (Route::Databases, "new-database"),
        (Route::Organisations, "new-organisation"),
    ] {
        common::visit(cx, window, &shell, route);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let heading = window.find("screen-title");
            let title = heading.bounds();
            let row = window.find("page-heading").bounds();
            let control = window.find(action).bounds();
            assert!(heading.label().is_some_and(|label| !label.is_empty()));
            assert!(title.size.width > title.size.height, "{route:?}: {title:?}");
            assert!(control.right() <= smallest.width, "{route:?}: {control:?}");
            assert!(
                control.bottom() <= smallest.height,
                "{route:?}: {control:?}"
            );
            assert!((control.right() - row.right()).abs() <= px(1.), "{route:?}");
            if control.top() >= title.bottom() {
                assert!((control.left() - row.left()).abs() <= px(1.), "{route:?}");
            } else {
                assert!(control.left() > title.left(), "{route:?}");
            }
        })
        .unwrap();
    }
}

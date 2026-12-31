//! The size of the text: how a person changes it, and that it stays.

mod common;

use std::{fs, os::unix::fs::PermissionsExt as _};

use canaveral_console::{
    api::{Connection, Settings},
    kit::text_size::{STEPS, percent},
    model::{route::Route, text},
};
use common::{Fixture, LAB, PROJECT, open, press, private_folder, settle, visit, walk, walk::Tree};
use gpui_kit::{AppContext as _, OwnedMenuItem, TestAppContext, px};

fn size(cx: &mut TestAppContext) -> u16 {
    cx.update(|cx| percent(cx))
}

#[gpui_kit::test]
async fn the_keys_and_the_menu_change_the_size(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, _) = open(cx, fixture.connection()).await;
    settle(cx);
    for larger in &STEPS[1..] {
        press(cx, window, &["secondary-="]);
        assert_eq!(size(cx), *larger);
        let tree = Tree::read(cx, window);
        let said = text::text_size(*larger);
        assert!(tree.nodes.iter().any(|node| node.name == said), "{said}");
    }
    let shown = cx.update_window(window, |_, window, _| window.rem_size());
    assert_eq!(shown.unwrap(), px(32.));
    // There is nothing larger, and nothing smaller than the usual size.
    press(cx, window, &["secondary-+"]);
    assert_eq!(size(cx), 200);
    press(cx, window, &["secondary--"]);
    assert_eq!(size(cx), 175);
    press(cx, window, &["secondary-0", "secondary--"]);
    assert_eq!(size(cx), 100);

    let menus = cx.update(|cx| cx.get_menus()).unwrap();
    let mut items = menus.into_iter().flat_map(|menu| menu.items);
    let larger = items.find_map(|item| match item {
        OwnedMenuItem::Action { name, action, .. } if name == text::LARGER_TEXT => Some(action),
        _ => None,
    });
    let larger = larger.expect("the menu offers larger text");
    cx.update_window(window, |_, window, cx| window.dispatch_action(larger, cx))
        .unwrap();
    settle(cx);
    assert_eq!(size(cx), 110);
}

/// They look closer at the blocks, and leave the rest of the window alone.
#[gpui_kit::test]
async fn the_canvas_keeps_its_own_keys(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(20);
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    let (lab, project) = (LAB.parse().unwrap(), PROJECT.parse().unwrap());
    visit(cx, window, &shell, Route::ProjectCanvas(lab, project));
    let tree = Tree::read(cx, window);
    let canvas = tree
        .nodes
        .iter()
        .find(|node| node.element.contains("canvas") && node.role == "Group");
    let canvas = canvas.expect("a canvas").clone();
    assert!(walk::go_to(cx, window, &canvas), "Tab does not reach it");
    press(cx, window, &["secondary-="]);
    assert_eq!(size(cx), 100);
}

#[gpui_kit::test]
async fn the_choice_is_kept_for_the_next_start(cx: &mut TestAppContext) {
    let around = private_folder();
    let state = around.path().join("state");
    let connection = || {
        Connection::from_settings(Settings {
            api: Some("http://127.0.0.1:1".into()),
            profiles_root: Some(state.join("profiles")),
            ..Settings::default()
        })
    };
    let file = connection().text_size_file().unwrap();
    let (window, _) = open(cx, connection()).await;
    settle(cx);
    press(cx, window, &["secondary-=", "secondary-="]);
    settle(cx);
    assert_eq!(fs::read_to_string(&file).unwrap(), "125");
    // The profiles get their place in it, which nobody else may change.
    let mode = fs::metadata(&state).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);

    for (kept, used) in [("150", 150), ("7", 100), ("large", 100)] {
        fs::write(&file, kept).unwrap();
        cx.update(|cx| {
            canaveral_console::kit::text_size::set(100, cx);
            canaveral_console::kit::text_size::kept_in(None, cx);
        });
        settle(cx);
        fs::write(&file, kept).unwrap();
        cx.update(|cx| canaveral_console::kit::text_size::kept_in(Some(file.clone()), cx));
        assert_eq!(size(cx), used, "{kept}");
    }
}

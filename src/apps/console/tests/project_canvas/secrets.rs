//! The passwords and keys of a project on its canvas.

use std::rc::Rc;

use canaveral_console::{
    kit,
    model::{errors, text::secrets as words},
    screens,
};
use canaveral_sdk::testing::FakeRequest;
use gpui_kit::{point, px};

use super::{adding::right_click, *};

fn password() -> Thing {
    Thing::Secret(parsed(common::DATABASE_PASSWORD))
}

fn mail_key() -> Thing {
    Thing::Secret(parsed(common::MAIL_KEY))
}

fn sent(fixture: &Fixture, operation: &str) -> Vec<FakeRequest> {
    let mut requests = fixture.api.requests();
    requests.retain(|request| request.operation == operation);
    requests
}

/// The part of the screen that a person reads beside the canvas.
fn expect(tree: &str, texts: &[&str]) {
    for text in texts {
        assert!(tree.contains(text), "lacks {text}: {tree}");
    }
}

#[gpui_kit::test]
async fn a_secret_says_who_uses_it_and_gets_a_new_value(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(5).with_secrets();
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    assert_eq!(positions(cx, &screen).len(), 7);
    let tree = choose(cx, window, &screen, password());
    let file = "/run/secrets/database-password";
    expect(&tree, &["In use", "Show web", "Show api", file]);
    // It goes only once no service uses it, which is said.
    expect(&tree, &[words::DELETE_LATER]);
    assert!(!tree.contains("Delete: database-password"), "{tree}");

    click(cx, window, "replace");
    expect(
        &spoken(cx, window),
        &["Used by api and web", words::NOT_SHOWN],
    );
    cx.update_window(window, |_, window, cx| window.input("made up value", cx))
        .unwrap();
    assert!(!spoken(cx, window).contains("made up value"));
    shop.secrets[0]["version"] = json!(4);
    let replaced = FakeResponse::new(200, shop.secrets[0].clone());
    fixture.api.reply("replaceSecret", replaced);
    shop.answer(&fixture);
    click(cx, window, "submit");
    settle(cx);
    let first = &sent(&fixture, "replaceSecret")[0];
    assert_eq!(first.expected_version, Some(3));
    assert_eq!(first.body, json!({ "valueBase64": "bWFkZSB1cCB2YWx1ZQ==" }));

    // The next one is made from what the first left.
    click(cx, window, "replace");
    spoken(cx, window);
    cx.update_window(window, |_, window, cx| window.input("another", cx))
        .unwrap();
    let refused = FakeResponse::problem(403, "forbidden");
    fixture.api.reply("replaceSecret", refused);
    click(cx, window, "submit");
    expect(&spoken(cx, window), &[&errors::SECRETS_FOR_ADMINS.what]);
    let second = &sent(&fixture, "replaceSecret")[1];
    assert_eq!(second.expected_version, Some(4));
}

#[gpui_kit::test]
async fn a_new_value_from_a_service_is_known_on_the_canvas_at_once(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(5).with_secrets();
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    shop.answer_panel(&fixture, 0);
    choose(cx, window, &screen, web());
    fixture.answer_databases();
    click(cx, window, "Variables");
    let mut give = |cx: &mut TestAppContext, version: u64| {
        spoken(cx, window);
        cx.update_window(window, |_, window, cx| window.input("made up value", cx))
            .unwrap();
        shop.secrets[0]["version"] = json!(version);
        let replaced = FakeResponse::new(200, shop.secrets[0].clone());
        fixture.api.reply("replaceSecret", replaced);
        // The panel has a list of its own, and the canvas reads another.
        let page = json!({ "items": shop.secrets, "nextCursor": null, "watchCursor": "c1" });
        let page = FakeResponse::new(200, page);
        fixture.api.reply("listSecrets", page);
        shop.answer(&fixture);
        click(cx, window, "submit");
        settle(cx);
    };
    common::scroll_panel_to_end(cx, window);
    click_within(
        cx,
        window,
        ElementId::named_usize("secret", 0),
        ("secret-menu", 0usize),
    );
    let name = "New value: database-password";
    let mut chosen = false;
    for _ in 0..4 {
        if common::walk::Tree::read(cx, window)
            .nodes
            .iter()
            .any(|node| node.role == "MenuItem" && node.name == name && node.selected)
        {
            press(cx, window, &["enter"]);
            chosen = true;
            break;
        }
        press(cx, window, &["down"]);
    }
    assert!(chosen, "the secret menu did not offer {name}");
    give(cx, 4);
    choose(cx, window, &screen, password());
    click(cx, window, "replace");
    give(cx, 5);
    let versions = sent(&fixture, "replaceSecret").into_iter();
    let versions: Vec<_> = versions.map(|request| request.expected_version).collect();
    assert_eq!(versions, [Some(3), Some(4)]);
}

#[gpui_kit::test]
async fn only_a_secret_that_no_service_uses_is_deleted(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(5).with_secrets();
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let tree = choose(cx, window, &screen, mail_key());
    expect(&tree, &["Not used by a service", "Delete: mail-key"]);
    assert!(!tree.contains(words::DELETE_LATER), "{tree}");

    // It takes something away for good, and its button says so.
    cx.update_window(window, |_, window, cx| {
        let place = (parsed(LAB), parsed(PROJECT), parsed(common::MAIL_KEY));
        let name = "mail-key".to_owned();
        let dialog = screens::secrets::delete(place, 1, name, Rc::new(|_| ()), window, cx);
        assert!(dialog.read(cx).is_destructive());
        kit::close_dialog(window, cx);
    })
    .unwrap();

    // Someone gave it to a service meanwhile.
    click(cx, window, "delete");
    expect(&spoken(cx, window), &["mail-key", words::DELETE_INTRO]);
    click(cx, window, "submit");
    expect(
        &spoken(cx, window),
        &[errors::REMOVAL_NAME_DIFFERS.what.as_ref()],
    );
    assert!(sent(&fixture, "deleteSecret").is_empty());
    type_name_to_remove(cx, window, "mail-key");
    let used = FakeResponse::problem(409, "secret_in_use");
    fixture.api.reply("deleteSecret", used);
    click(cx, window, "submit");
    assert!(!common::dialog_open(cx, window));
    assert!(sent(&fixture, "deleteSecret").is_empty());
    deploy(cx, window);
    expect(
        &spoken(cx, window),
        &["A service still uses this secret.", "mail-key"],
    );

    fixture
        .api
        .reply("deleteSecret", FakeResponse::new(204, Value::Null));
    shop.secrets.pop();
    shop.answer(&fixture);
    deploy(cx, window);
    settle(cx);
    let deletes = sent(&fixture, "deleteSecret");
    assert_eq!(deletes.len(), 2);
    assert_eq!(deletes[1].expected_version, Some(1));
    assert!(deletes[1].path.ends_with(common::MAIL_KEY));
    let tree = spoken(cx, window);
    assert!(!tree.contains("mail-key"), "{tree}");
    assert_eq!(positions(cx, &screen).len(), 6);
}

#[gpui_kit::test]
async fn a_moved_secret_saves_its_place(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(5).with_secrets();
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let before = positions(cx, &screen);
    choose(cx, window, &screen, mail_key());
    cx.update_window(window, |_, window, cx| {
        let view = screen.read(cx).view().unwrap().clone();
        window.focus(&view.focus_handle(cx), cx);
    })
    .unwrap();
    press(cx, window, &["alt-shift-up"]);
    answer_places(&fixture, &json!([]));
    fixture
        .api
        .reply("placeCanvasBlocks", FakeResponse::new(204, Value::Null));
    answer_places(&fixture, &json!([]));
    stop_moving(cx);
    assert_ne!(positions(cx, &screen), before);
    let saved = &saves(&fixture)[0]["places"];
    let kinds: Vec<_> = saved.as_array().unwrap().iter().collect();
    assert_eq!(kinds.len(), 4, "{saved}");
    assert!(
        kinds
            .iter()
            .any(|place| place["id"] == json!(common::MAIL_KEY) && place["kind"] == "secret"),
        "{saved}"
    );
}

#[gpui_kit::test]
async fn a_new_service_does_not_push_a_secret_away(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(5).with_secrets();
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    spoken(cx, window);
    let before = positions(cx, &screen);
    // An empty spot so close above the unused secret that a block would cover it.
    let at = cx.update(|cx| {
        let view = screen.read(cx).view().unwrap().read(cx);
        let bounds = view.block_bounds(BlockId(6)).unwrap();
        point(bounds.left() + px(4.), bounds.top() - px(6.))
    });
    right_click(cx, window, at);
    expect(&spoken(cx, window), &["New service"]);
    press(cx, window, &["down", "enter"]);
    expect(
        &spoken(cx, window),
        &["New service, Service, New, Not created yet"],
    );
    let after = positions(cx, &screen);
    assert_eq!(after.len(), 8);
    assert_eq!(after[..7], before, "nothing else moves");
}

#[gpui_kit::test]
async fn the_canvas_works_where_secrets_are_not_shown(cx: &mut TestAppContext) {
    for (status, code) in [(403, "forbidden"), (404, "not_found")] {
        let fixture = Fixture::signed_in();
        let refused = FakeResponse::problem(status, code);
        fixture.api.reply("listSecrets", refused);
        let shop = Shop::new(5).with_secrets();
        let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
        assert_eq!(positions(cx, &screen).len(), 5);
        let tree = spoken(cx, window);
        assert!(!tree.contains("This is how the project was on"), "{tree}");
    }
}

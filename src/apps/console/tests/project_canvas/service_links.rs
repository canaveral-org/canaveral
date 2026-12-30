use canaveral_console::canvas::ConnectionState;

use super::*;

#[gpui_kit::test]
async fn a_service_line_deploys_a_named_address_setting_and_keeps_other_variables(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(0);
    shop.service("web", 1);
    shop.service("api", 1);
    let sibling = json!({ "name": "REGION", "value": "west" });
    shop.services[0]["spec"]["workload"]["config"]["containers"][0]["environment"] =
        json!([sibling]);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    shop.answer_panel(&fixture, 0);
    let source = Thing::Service(parsed(shop.services[0]["id"].as_str().unwrap()));
    choose(cx, window, &screen, source);
    let focus_canvas = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            let view = screen.read(cx).view().unwrap();
            window.focus(&view.focus_handle(cx), cx);
        })
        .unwrap();
    };
    focus_canvas(cx);
    let mut chose_source = false;
    for _ in 0..6 {
        press(cx, window, &["c"]);
        if spoken(cx, window).contains("Drawing a line from calls.") {
            chose_source = true;
            break;
        }
    }
    assert!(chose_source);
    press(cx, window, &["right"]);
    let target = spoken(cx, window);
    assert!(target.contains("api, called by"), "{target}");
    press(cx, window, &["enter"]);
    let dialog = spoken(cx, window);
    assert!(dialog.contains("api.cvl"), "{dialog}");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.input("API_HOST", cx);
    })
    .unwrap();
    click(cx, window, "submit");

    let lines = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let view = screen.read(cx).view().unwrap().read(cx);
            view.canvas()
                .visible_connections()
                .map(|(_, line)| line.state.clone())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(lines(cx), [ConnectionState::Draft]);
    assert!(volume_changes(&fixture, "editService").is_empty());
    click(cx, window, "review");
    let review = spoken(cx, window);
    assert!(
        review.contains("API_HOST") && review.contains("api.cvl"),
        "{review}"
    );
    assert!(review.contains("It restarts, so it is away for a moment."));
    click(cx, window, "not-yet");

    let linked = json!([sibling, { "name": "API_HOST", "value": "api.cvl" }]);
    shop.services[0]["version"] = json!(2);
    shop.services[0]["spec"]["workload"]["config"]["containers"][0]["environment"] = linked.clone();
    fixture.api.reply(
        "editService",
        FakeResponse::new(200, shop.services[0].clone()),
    );
    shop.answer(&fixture);
    shop.answer_panel(&fixture, 0);
    deploy(cx, window);
    let writes = volume_changes(&fixture, "editService");
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].expected_version, Some(1));
    let environment = |request: &canaveral_sdk::testing::FakeRequest| {
        request.body["spec"]["workload"]["config"]["containers"][0]["environment"].clone()
    };
    assert_eq!(environment(&writes[0]), linked);
    assert_eq!(lines(cx), [ConnectionState::Real]);

    focus_canvas(cx);
    press(cx, window, &["l", "backspace"]);
    assert_eq!(volume_changes(&fixture, "editService").len(), 1);
    click(cx, window, "review");
    let review = spoken(cx, window);
    assert!(review.contains("API_HOST"), "{review}");
    click(cx, window, "not-yet");
    shop.services[0]["version"] = json!(3);
    shop.services[0]["spec"]["workload"]["config"]["containers"][0]["environment"] =
        json!([sibling]);
    fixture.api.reply(
        "editService",
        FakeResponse::new(200, shop.services[0].clone()),
    );
    shop.answer(&fixture);
    shop.answer_panel(&fixture, 0);
    deploy(cx, window);
    let writes = volume_changes(&fixture, "editService");
    assert_eq!(writes.len(), 2);
    assert_eq!(environment(&writes[1]), json!([sibling]));
    assert!(lines(cx).is_empty());
}

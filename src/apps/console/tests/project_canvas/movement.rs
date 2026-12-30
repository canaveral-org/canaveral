//! A move saves and announces the place the project actually draws.

use canaveral_console::{canvas::DisplayNode, kit};
use gpui_kit::{
    point, px, InputEvent as _, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
};

use super::*;

enum Move {
    Key(&'static str),
    Drop { x: f32, y: f32 },
}

async fn move_into_another_block(
    cx: &mut TestAppContext,
    start: BlockPosition,
    action: Move,
    expected: BlockPosition,
) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::default();
    shop.service("web", 1);
    shop.service("api", 1);
    let saved = BlockPosition { x: 480., y: 480. };
    for (service, place) in shop.services.iter().zip([saved, start]) {
        shop.places.push(json!({
            "id": service["id"], "kind": "service",
            "x": place.x as i64, "y": place.y as i64,
        }));
    }
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let resource = shop.services[1]["id"].as_str().unwrap();
    shop.answer_panel(&fixture, 1);
    choose(cx, window, &screen, Thing::Service(parsed(resource)));
    let (view, api, web) = cx
        .update_window(window, |_, window, cx| {
            let view = screen.read(cx).view().unwrap().clone();
            window.focus(&view.focus_handle(cx), cx);
            window.render_frame(cx);
            let canvas = view.read(cx);
            let api = canvas.selection().next().unwrap();
            let web = canvas
                .canvas()
                .display_nodes(Zoom::Normal)
                .find_map(|block| match block {
                    DisplayNode::Block {
                        id,
                        view: BlockView::Known(visual),
                        ..
                    } if visual.label == "web" => Some(id),
                    _ => None,
                })
                .unwrap();
            assert_eq!(canvas.canvas().block_position(api), Some(start));
            (view, api, web)
        })
        .unwrap();
    match action {
        Move::Key(key) => press(cx, window, &[key]),
        Move::Drop { x, y } => {
            cx.update_window(window, |_, window, cx| {
                let area = view.read(cx).block_bounds(api).unwrap();
                let scale = f32::from(area.size.width) / kit::measure::CANVAS_BLOCK;
                let from = area.center();
                let to = from + point(px(x * scale), px(y * scale));
                for event in [
                    MouseDownEvent {
                        button: MouseButton::Left,
                        position: from,
                        click_count: 1,
                        ..Default::default()
                    }
                    .to_platform_input(),
                    MouseMoveEvent {
                        position: to,
                        pressed_button: Some(MouseButton::Left),
                        ..Default::default()
                    }
                    .to_platform_input(),
                    MouseUpEvent {
                        button: MouseButton::Left,
                        position: to,
                        click_count: 1,
                        ..Default::default()
                    }
                    .to_platform_input(),
                ] {
                    window.dispatch_event(event, cx);
                }
            })
            .unwrap();
            settle(cx);
        }
    }
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let view = view.read(cx);
        let canvas = view.canvas();
        assert_eq!(canvas.block_position(web), Some(saved));
        assert_eq!(canvas.block_position(api), Some(expected));
        let fixed = view.block_bounds(web).unwrap();
        let moved = view.block_bounds(api).unwrap();
        let scale = f32::from(fixed.size.width) / kit::measure::CANVAS_BLOCK;
        assert!(
            ((moved.left() - fixed.left()) - px((expected.x - saved.x) * scale)).abs() <= px(0.5)
        );
        assert!(
            ((moved.top() - fixed.top()) - px((expected.y - saved.y) * scale)).abs() <= px(0.5)
        );
    })
    .unwrap();
    let announced = format!("Moved to {} across, {} down.", expected.x, expected.y);
    assert!(common::said_aloud(cx, window).contains(&announced));
    fixture
        .api
        .reply("placeCanvasBlocks", FakeResponse::new(204, Value::Null));
    shop.places[1]["x"] = json!(expected.x as i64);
    shop.places[1]["y"] = json!(expected.y as i64);
    answer_places(&fixture, &json!(shop.places));
    stop_moving(cx);
    assert_eq!(saves(&fixture), [json!({"places": [shop.places[1]]})]);
    cx.update(|cx| {
        let canvas = view.read(cx).canvas();
        assert_eq!(canvas.block_position(api), Some(expected));
        assert_eq!(canvas.block_position(web), Some(saved));
    });
}

#[gpui_kit::test]
async fn a_large_upward_step_announces_and_saves_the_drawn_place(cx: &mut TestAppContext) {
    move_into_another_block(
        cx,
        BlockPosition { x: 480., y: 640. },
        Move::Key("alt-shift-up"),
        BlockPosition { x: 480., y: 592. },
    )
    .await;
}

#[gpui_kit::test]
async fn a_sideways_step_announces_and_saves_the_drawn_place(cx: &mut TestAppContext) {
    move_into_another_block(
        cx,
        BlockPosition { x: 272., y: 496. },
        Move::Key("alt-right"),
        BlockPosition { x: 288., y: 592. },
    )
    .await;
}

#[gpui_kit::test]
async fn dropping_a_block_on_another_announces_and_saves_the_drawn_place(cx: &mut TestAppContext) {
    move_into_another_block(
        cx,
        BlockPosition { x: 480., y: 640. },
        Move::Drop { x: 0., y: -80. },
        BlockPosition { x: 480., y: 592. },
    )
    .await;
}

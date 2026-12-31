use std::{cell::RefCell, collections::BTreeMap};

use canaveral_sdk::types::Id;
use gpui_kit::{
    AppContext as _, TestAppContext, VisualTestContext, size, test::TestWindowExt as _,
};

use super::*;
use crate::{
    canvas::{BlockPosition, BlockState},
    project_canvas::{
        map::{Map as ProjectMap, Thing},
        provider::ProjectBlocks,
        text,
    },
};

thread_local! {
    static PAINT: RefCell<Option<Vec<Painted>>> = const { RefCell::new(None) };
}

pub(super) enum Painted {
    Card(Bounds<Pixels>, Bounds<Pixels>),
    Selection(Bounds<Pixels>, Pixels, Hsla),
    Text(String, Place, Hsla),
    Icon(&'static str, Place),
    Mark(Place, Tone),
}

#[gpui_kit::test]
async fn a_chosen_changed_block_has_an_ink_edge_and_can_show_keyboard_focus(
    cx: &mut TestAppContext,
) {
    let thing = Thing::Service(Id::from_u128(1));
    let mut block = BlockVisual {
        label: "web".into(),
        ..BlockVisual::default()
    };
    block.decorate().change = Some(crate::canvas::BlockChange {
        label: "2 changes".into(),
        icon: "icons/bolt.svg",
    });
    let mut map = ProjectMap::default();
    map.blocks.insert(thing, block);
    cx.update(kit::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut blocks, mut canvas) = ProjectBlocks::canvas();
    blocks.show(map, &BTreeMap::new(), &mut canvas).unwrap();
    let id = blocks.block(thing).unwrap();
    let window = cx.add_window(|window, cx| CanvasView::new(canvas, window, cx));
    let view = window.root(cx).unwrap();
    cx.update_window(window.into(), |_, window, cx| {
        window.render_frame(cx);
        view.update(cx, |view, cx| view.select(Some(id), cx));
        for focused in [false, true] {
            if focused {
                let focus = view.read(cx).focus.clone();
                window.focus(&focus, cx);
            }
            PAINT.with(|trace| *trace.borrow_mut() = Some(Vec::new()));
            window.render_frame(cx);
            let trace = PAINT.with(|trace| trace.borrow_mut().take().unwrap());
            let view = view.read(cx);
            let colors = Colors::new(view.appearance(cx), cx, 0.);
            let width = px(2. * view.camera.magnification());
            let color = if focused { colors.focus } else { colors.ink };
            let (ring, edge) = trace
                .iter()
                .find_map(|sample| match sample {
                    Painted::Selection(ring, painted, ink) if *ink == color => {
                        Some((ring, painted))
                    }
                    _ => None,
                })
                .expect("the changed block shows the selection outside the dashes");
            let card = trace
                .iter()
                .find_map(|sample| match sample {
                    Painted::Card(card, _) => Some(card),
                    _ => None,
                })
                .unwrap();
            assert_eq!(*edge, width);
            assert_eq!(ring.left() + width, card.left());
            assert_eq!(ring.right() - width, card.right());
            assert_eq!(ring.top() + width, card.top());
            assert_eq!(ring.bottom() - width, card.bottom());
        }
    })
    .unwrap();
}

pub(super) fn record(sample: Painted) {
    PAINT.with(|trace| {
        if let Some(trace) = trace.borrow_mut().as_mut() {
            trace.push(sample);
        }
    });
}

#[gpui_kit::test]
async fn the_second_line_of_a_long_block_state_ends_inside_the_card(cx: &mut TestAppContext) {
    let thing = Thing::Service(Id::from_u128(1));
    let mut block = BlockVisual {
        label: "web".into(),
        state: Some(BlockState {
            text: "Port metrics unavailable".into(),
            tone: Tone::Danger,
        }),
        ..BlockVisual::default()
    };
    block.decorate().part_state = Some((
        "Checkout".into(),
        "a-long-service-name-for-checkout has no port metrics on the expected port".into(),
    ));
    let mut map = ProjectMap::default();
    map.blocks.insert(thing, block);
    cx.update(kit::init);
    let (mut blocks, mut canvas) = ProjectBlocks::canvas();
    blocks.show(map, &BTreeMap::new(), &mut canvas).unwrap();
    let id = blocks.block(thing).unwrap();
    let window = cx.add_window(|window, cx| CanvasView::new(canvas, window, cx));
    let view = window.root(cx).unwrap();
    cx.update_window(window.into(), |_, window, cx| {
        PAINT.with(|trace| *trace.borrow_mut() = Some(Vec::new()));
        window.render_frame(cx);
        let trace = PAINT.with(|trace| trace.borrow_mut().take().unwrap());
        let node = view.read(cx).scene.node_for(id).unwrap();
        let text = node.texts.get().unwrap().state.as_ref().unwrap();
        let rest = text.rest.as_ref().unwrap();
        let room = px(WIDTH - BESIDE_ICON - MARGIN);
        assert!(text.line.width() <= room && rest.width() <= room);
        assert!(rest.text.ends_with('…'), "{}", rest.text);
        assert!(trace.iter().any(|sample| {
            matches!(sample, Painted::Text(text, _, _) if text == rest.text.as_ref())
        }));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn project_blocks_paint_text_and_marks_on_the_same_grid(cx: &mut TestAppContext) {
    let id = |number| {
        format!("00000000-0000-4000-8000-{number:012}")
            .parse::<Id>()
            .unwrap()
    };
    let service = Thing::Service(id(1));
    let resources = [
        (service, "website", "icons/box.svg"),
        (Thing::Database(id(2)), "orders", "icons/database.svg"),
        (Thing::Volume(id(3)), "files", "icons/hard-drive.svg"),
        (Thing::Secret(id(4)), "mail-key", "icons/key-round.svg"),
        (Thing::Route(id(5)), "address", "icons/globe.svg"),
        (Thing::Vm(id(6)), "machine", "icons/monitor.svg"),
    ];
    let mut map = ProjectMap::default();
    let places: BTreeMap<_, _> = resources
        .iter()
        .enumerate()
        .map(|(index, &(thing, label, _))| {
            let state = BlockState {
                text: "Healthy".into(),
                tone: Tone::Active,
            };
            let block = BlockVisual {
                label: label.into(),
                detail: Some(format!("About {label}")),
                state: Some(state),
                ..BlockVisual::default()
            };
            map.blocks.insert(thing, block);
            let at = BlockPosition {
                x: 64. + 240. * (index % 3) as f32,
                y: 64. + 208. * (index / 3) as f32,
            };
            (thing, at)
        })
        .collect();
    let attached = Thing::Volume(id(7));
    let volume = BlockVisual {
        label: "uploads".into(),
        ..BlockVisual::default()
    };
    map.blocks.insert(attached, volume);
    map.lines.insert(crate::project_canvas::map::Line {
        from: service,
        to: attached,
    });
    map.report(id(1));

    cx.update(kit::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut blocks, mut canvas) = ProjectBlocks::canvas();
    blocks.show(map, &places, &mut canvas).unwrap();
    let window = cx.add_window(|window, cx| CanvasView::new(canvas, window, cx));
    let view = window.root(cx).unwrap();
    cx.update_window(window.into(), |_, window, cx| {
        PAINT.with(|trace| *trace.borrow_mut() = Some(Vec::new()));
        window.render_frame(cx);
        let trace = PAINT.with(|trace| trace.borrow_mut().take().unwrap());
        let view = view.read(cx);
        let scale = view.camera.magnification();
        let close = |a: Place, b: Place| (a.x - b.x).abs() <= 0.6 && (a.y - b.y).abs() <= 0.6;
        let warning = Colors::new(view.appearance(cx), cx, 0.).warning;
        for (thing, label, icon) in resources {
            let area = view.block_bounds(blocks.block(thing).unwrap()).unwrap();
            let local = area.origin;
            let at = |x, y| {
                point(
                    f32::from(local.x) + x * scale,
                    f32::from(local.y) + y * scale,
                )
            };
            assert!(
                trace
                    .iter()
                    .any(|sample| matches!(sample, Painted::Card(bounds, _)
                    if close(point(bounds.origin.x.into(), bounds.origin.y.into()), at(0., 0.)))),
                "{label} card"
            );
            assert!(
                trace
                    .iter()
                    .any(|sample| matches!(sample, Painted::Icon(path, place)
                if *path == icon && close(*place, at(26., 26.)))),
                "{label} icon"
            );
            assert!(
                trace
                    .iter()
                    .any(|sample| matches!(sample, Painted::Text(text, place, _)
                if text == label && close(*place, at(48., 26.)))),
                "{label} name"
            );
            assert!(
                trace
                    .iter()
                    .any(|sample| matches!(sample, Painted::Text(text, place, _)
                if text == &format!("About {label}") && close(*place, at(48., 43.7)))),
                "{label} detail"
            );
            let tone = if thing == service {
                Tone::Warning
            } else {
                Tone::Active
            };
            let state = if thing == service {
                text::NOT_WORKING
            } else {
                "Healthy"
            };
            assert!(
                trace
                    .iter()
                    .any(|sample| matches!(sample, Painted::Mark(place, actual)
                if *actual == tone && close(*place, at(26., 88.)))),
                "{label} mark"
            );
            assert!(
                trace
                    .iter()
                    .any(|sample| matches!(sample, Painted::Text(text, place, color)
                if text == state && close(*place, at(48., 88.))
                    && (tone != Tone::Warning || *color == warning))),
                "{label} state"
            );
            if thing == service {
                assert!(trace.iter().any(
                    |sample| matches!(sample, Painted::Icon("icons/hard-drive.svg", place)
                    if close(*place, at(26., 128.)))
                ));
                assert!(
                    trace
                        .iter()
                        .any(|sample| matches!(sample, Painted::Text(text, place, _)
                    if text == "uploads" && close(*place, at(48., 128.))))
                );
            }
        }
    })
    .unwrap();
}

#[gpui_kit::test]
async fn a_block_crossing_the_free_area_edge_is_painted_whole(cx: &mut TestAppContext) {
    let mut map = ProjectMap::default();
    let places: BTreeMap<_, _> = (0..7)
        .map(|index| {
            let thing = Thing::Service(Id::from_u128(index + 1));
            let block = BlockVisual {
                label: format!("Block {index}"),
                ..BlockVisual::default()
            };
            map.blocks.insert(thing, block);
            (
                thing,
                BlockPosition {
                    x: 64.,
                    y: 64. + 128. * index as f32,
                },
            )
        })
        .collect();
    cx.update(kit::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut blocks, mut canvas) = ProjectBlocks::canvas();
    blocks.show(map, &places, &mut canvas).unwrap();
    let window = cx.add_window(|window, cx| {
        let mut view = CanvasView::new(canvas, window, cx);
        view.start_inset(64., 64.);
        view
    });
    let size_of_window = size(px(820.), px(480.));
    VisualTestContext::from_window(window.into(), cx).simulate_resize(size_of_window);
    let view = window.root(cx).unwrap();
    cx.update_window(window.into(), |_, window, cx| {
        window.render_frame(cx);
        let header = Bounds::new(point(px(0.), px(16.)), size(px(820.), px(40.)));
        let tools = Bounds::new(point(px(16.), px(368.)), size(px(32.), px(96.)));
        view.update(cx, |view, cx| view.set_controls(header, tools, cx));
        window.render_frame(cx);
        PAINT.with(|trace| *trace.borrow_mut() = Some(Vec::new()));
        window.render_frame(cx);
        let trace = PAINT.with(|trace| trace.borrow_mut().take().unwrap());
        let view = view.read(cx);
        let block = blocks.block(Thing::Service(Id::from_u128(5))).unwrap();
        let expected = view.block_bounds(block).unwrap();
        let map_top = window.find("overview").bounds().top();
        assert!(expected.top() < map_top && expected.bottom() > map_top);
        let (card, mask) = trace
            .iter()
            .find_map(|sample| match sample {
                Painted::Card(card, mask) if (card.top() - expected.top()).abs() <= px(0.6) => {
                    Some((card, mask))
                }
                _ => None,
            })
            .expect("the card is painted where the camera placed it");
        assert_eq!(card.size, expected.size);
        assert!(mask.contains(&card.origin) && mask.contains(&card.bottom_right()));
    })
    .unwrap();
}

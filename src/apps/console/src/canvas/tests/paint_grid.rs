use std::{cell::RefCell, collections::BTreeMap};

use canaveral_sdk::types::Id;
use gpui_kit::{test::TestWindowExt as _, AppContext as _, TestAppContext};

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
    Card(Place),
    Text(String, Place, Hsla),
    Icon(&'static str, Place),
    Mark(Place, Tone),
}

pub(super) fn record(sample: Painted) {
    PAINT.with(|trace| {
        if let Some(trace) = trace.borrow_mut().as_mut() {
            trace.push(sample);
        }
    });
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
                    .any(|sample| matches!(sample, Painted::Card(place)
                if close(*place, at(0., 0.)))),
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
                assert!(trace
                    .iter()
                    .any(|sample| matches!(sample, Painted::Text(text, place, _)
                    if text == "uploads" && close(*place, at(48., 128.)))));
            }
        }
    })
    .unwrap();
}

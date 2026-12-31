//! Giving every block a new place at once.

use gpui_kit::{TestAppContext, point, test::TestWindowExt as _};

use super::{
    super::{
        arrange::arrange,
        geometry::{GRID, Place, Rect},
        view::CanvasEvent,
    },
    view::{keys, stage},
    *,
};

/// Blocks of different heights, all over the canvas and over each other.
fn scattered(blocks: usize) -> Vec<Rect> {
    (0..blocks)
        .map(|index| Rect {
            x: (index * 137 % 900) as f32,
            y: (index * 211 % 700) as f32,
            width: 240.,
            height: 56. + (index % 4) as f32 * 30.,
        })
        .collect()
}

/// The areas after arranging them, which is checked to cover no block, to be
/// on the grid, and to change nothing when it is done again.
fn arranged(areas: &[Rect], joins: &[(usize, usize)], groups: &[&[usize]]) -> Vec<Rect> {
    let put = |areas: &[Rect]| -> Vec<Rect> {
        let places = arrange(areas, &vec![false; areas.len()], joins, groups);
        let moved = areas.iter().zip(places);
        moved
            .map(|(area, Place { x, y })| Rect { x, y, ..*area })
            .collect()
    };
    let after = put(areas);
    assert_eq!(after.len(), areas.len());
    for (index, area) in after.iter().enumerate() {
        assert_eq!((area.x % GRID, area.y % GRID), (0., 0.), "{area:?}");
        let covered = after[index + 1..].iter().find(|other| area.meets(other));
        assert_eq!(covered, None, "it covers {area:?}");
    }
    assert_eq!(put(&after), after, "it moves again");
    after
}

#[test]
fn what_lines_join_stands_from_left_to_right() {
    // Two lead to one, which leads to two; and a pair, and one alone.
    let joins = [(4, 2), (0, 2), (2, 1), (2, 3), (6, 5)];
    let after = arranged(&scattered(8), &joins, &[]);
    for (from, to) in joins {
        assert_eq!(after[to].x - after[from].x, 352., "from {from} to {to}");
    }
    // The first line of a block is straight.
    assert_eq!(after[5].y, after[6].y);
    let lowest = after[..7].iter().map(Rect::bottom).fold(0., f32::max);
    assert!(after[7].y > lowest, "what has no line is below");
}

#[test]
fn lines_do_not_cross_when_another_order_prevents_it() {
    let at = |x, y| Rect {
        x,
        y,
        width: 240.,
        height: 100.,
    };
    // Each leads to the one that is not beside it.
    let areas = [at(0., 0.), at(0., 200.), at(400., 0.), at(400., 200.)];
    let after = arranged(&areas, &[(0, 3), (1, 2), (0, 2), (1, 3)], &[]);
    assert_eq!(after[0].y, 0., "an order that is no worse stays");
    // A line that joins both pairs, so that they are one part.
    let after = arranged(&areas, &[(0, 3), (1, 2), (2, 3)], &[]);
    assert!(after[0].x < after[3].x && after[1].x < after[2].x);
}

#[test]
fn circles_doubled_lines_and_lines_to_itself_are_arranged() {
    let joins = [(0, 1), (1, 2), (2, 0), (0, 1), (3, 3), (4, 5), (5, 4)];
    let after = arranged(&scattered(6), &joins, &[]);
    let columns: std::collections::BTreeSet<_> =
        after[..3].iter().map(|area| area.x as i32).collect();
    assert_eq!(columns.len(), 3);
    assert_eq!(arranged(&[], &[], &[]), []);
}

#[test]
fn many_blocks_fit_the_shape_of_a_window() {
    // A long chain, which must not fill the stack either.
    let chain: Vec<_> = (1..5000).map(|to| (to - 1, to)).collect();
    let mut areas = scattered(5000);
    let after = arrange(&areas, &vec![false; areas.len()], &chain, &[]);
    assert_eq!(after[4999].x - after[0].x, 352. * 4999.);

    areas.truncate(500);
    let shape = |joins: &[(usize, usize)]| {
        let after = arranged(&areas, joins, &[]);
        let all = after.into_iter().reduce(|all, area| all.joined(&area));
        all.map(|all| all.width / all.height).unwrap()
    };
    let alone = shape(&[]);
    assert!((1. ..2.2).contains(&alone), "{alone}");
    let pairs: Vec<_> = (0..250).map(|index| (index, index + 250)).collect();
    let pairs = shape(&pairs);
    assert!((1. ..2.2).contains(&pairs), "{pairs}");
    // Everything joined in many ways still covers nothing.
    let tangled: Vec<_> = (0..1000)
        .map(|index| (index * 7 % 500, index * 31 % 499))
        .collect();
    shape(&tangled);
}

#[test]
fn a_group_stays_together_with_nothing_else_in_it() {
    let joins = [(0, 1), (1, 2), (3, 4), (0, 5)];
    let groups: [&[usize]; 2] = [&[1, 3, 6], &[2, 5]];
    let after = arranged(&scattered(9), &joins, &groups);
    for group in groups {
        let own = group.iter().map(|&index| after[index]);
        let frame = own.reduce(|all, area| all.joined(&area)).unwrap();
        let frame = frame.grown(16.);
        for (index, area) in after.iter().enumerate() {
            let within = group.contains(&index);
            assert_eq!(area.meets(&frame), within, "{index} at {area:?}");
        }
    }
}

#[test]
fn what_is_fixed_stays_and_is_not_covered() {
    let areas = scattered(12);
    let joins = [(0, 1), (1, 2), (3, 4)];
    let fixed: Vec<_> = (0..12).map(|index| index % 5 == 1).collect();
    let put = |areas: &[Rect]| -> Vec<Rect> {
        let places = arrange(areas, &fixed, &joins, &[&[7, 8]]);
        let moved = areas.iter().zip(places);
        moved
            .map(|(area, Place { x, y })| Rect { x, y, ..*area })
            .collect()
    };
    let after = put(&areas);
    for (index, area) in after.iter().enumerate() {
        if fixed[index] {
            assert_eq!(*area, areas[index]);
            continue;
        }
        let mut others = after
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != index);
        assert!(!others.any(|(_, other)| area.meets(other)), "{area:?}");
    }
    assert_eq!(put(&after), after);
}

/// Canvases that nobody would make by hand: circles, doubled lines, groups,
/// blocks that stay, and places off the grid.
#[test]
fn any_canvas_is_arranged_once_and_covers_nothing() {
    for seed in 0..400_u32 {
        let mut state = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
        let mut next = |below: usize| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as usize % below
        };
        let count = 2 + next(38);
        let areas: Vec<_> = (0..count)
            .map(|_| Rect {
                x: next(2000) as f32 - 1000.5,
                y: next(1500) as f32 - 700.25,
                width: 240.,
                height: 56. + next(20) as f32 * 10.,
            })
            .collect();
        let joins: Vec<_> = (0..next(count * 2))
            .map(|_| (next(count), next(count)))
            .collect();
        // One group for every fourth block, and most are in none.
        let mut groups = vec![Vec::new(); count / 4];
        for block in 0..count {
            if let Some(group) = groups.get_mut(next(count)) {
                group.push(block);
            }
        }
        groups.retain(|group| !group.is_empty());
        let mut fixed: Vec<_> = (0..count).map(|_| next(9) == 0).collect();
        for group in &groups {
            let stays = group.iter().any(|&block| fixed[block]);
            for &block in group {
                fixed[block] = stays;
            }
        }
        let groups: Vec<_> = groups.iter().map(|group| &**group).collect();
        let put = |areas: &[Rect]| -> Vec<Rect> {
            let places = arrange(areas, &fixed, &joins, &groups);
            let moved = areas.iter().zip(places);
            moved
                .map(|(area, Place { x, y })| Rect { x, y, ..*area })
                .collect()
        };
        let after = put(&areas);
        assert_eq!(put(&after), after, "it moves again, seed {seed}");
        for index in 0..count {
            if fixed[index] {
                assert_eq!(after[index], areas[index], "seed {seed}");
            }
            for other in index + 1..count {
                // What stays may have been over each other before.
                let covers = after[index].meets(&after[other]);
                let stay = fixed[index] && fixed[other];
                assert!(stay || !covers, "{index} and {other}, seed {seed}");
            }
        }
        for group in &groups {
            let own = group.iter().map(|&block| after[block]);
            let area = own
                .reduce(|all, area| all.joined(&area))
                .unwrap()
                .grown(16.);
            let frame = Rect {
                y: area.y - 20.,
                height: area.height + 20.,
                ..area
            };
            for block in (0..count).filter(|block| !group.contains(block)) {
                let stay = fixed[block] && fixed[group[0]];
                let within = after[block].meets(&frame);
                assert!(stay || !within, "{block} in {group:?}, seed {seed}");
            }
        }
    }
}

#[gpui_kit::test]
fn all_blocks_are_arranged_from_the_menu_and_come_back_in_one_step(cx: &mut TestAppContext) {
    let events = stage(cx, |stage, window, cx| {
        let blocks = [COUNTER, READOUT, OTHER_COUNTER];
        stage.view.update(cx, |view, cx| {
            view.update(cx, |canvas| {
                let start = endpoint(OTHER_COUNTER, counter::OUTPUT);
                canvas
                    .observe_connection(start, endpoint(READOUT, readout::INPUT))
                    .unwrap();
            });
        });
        window.render_frame(cx);
        let before = blocks.map(|id| stage.position(id, cx));
        keys(&["escape", "m", "up", "enter"], window, cx);
        assert_eq!(stage.view.read(cx).spoken.as_ref(), "3 blocks moved.");
        let after = blocks.map(|id| stage.position(id, cx));
        let [counter, readout, other] = after;
        assert_eq!(readout, (other.0 + 320., other.1), "a line joins them");
        assert!(counter.1 > readout.1);
        let view = stage.view.read(cx);
        let shown = view.camera.shown(view.viewport());
        let all = view.scene.area().unwrap();
        assert!(shown.contains(point(all.x, all.y)));
        assert!(shown.contains(point(all.right(), all.bottom())));

        // There is nothing left to do, and nothing to undo from that.
        stage.view.update(cx, |view, cx| view.arrange(cx));
        let words = "The blocks are arranged already.";
        assert_eq!(stage.view.read(cx).spoken.as_ref(), words);
        keys(&["secondary-z"], window, cx);
        assert_eq!(blocks.map(|id| stage.position(id, cx)), before);
    });
    let moved = events.iter().filter_map(|event| match event {
        CanvasEvent::Moved(blocks) => Some(blocks.len()),
        _ => None,
    });
    assert_eq!(moved.collect::<Vec<_>>(), [3, 3]);
}

#[gpui_kit::test]
fn a_block_that_may_not_move_stays_while_the_others_are_arranged(cx: &mut TestAppContext) {
    let events = stage(cx, |stage, window, cx| {
        let group = |group: Option<GroupId>, cx: &mut gpui_kit::App| {
            stage.view.update(cx, |view, cx| {
                view.update(cx, |canvas| {
                    if group.is_some() {
                        canvas.create_group(GroupId(1), "Shelf").unwrap();
                    }
                    for block in [READOUT, OTHER_COUNTER] {
                        canvas.set_block_group(block, group).unwrap();
                    }
                });
            });
        };
        let may = |answer: Option<Result<(), Refusal>>, cx: &mut gpui_kit::App| {
            let over = Some((Action::Move, answer));
            stage.readout.action_override.replace(over);
            stage.refresh(cx);
            stage.view.read(cx).may_arrange()
        };
        let refusal = Refusal::new("It is fixed here.");
        assert_eq!(may(Some(Ok(())), cx), Some(Ok(())));
        assert_eq!(may(Some(Err(refusal.clone())), cx), Some(Ok(())));
        // Its whole group stays with it, as when it is dragged, and the block
        // that was in the frame of that group goes below it.
        group(Some(GroupId(1)), cx);
        stage.view.update(cx, |view, cx| view.arrange(cx));
        let words = "1 block moved. 2 blocks cannot move.";
        assert_eq!(stage.view.read(cx).spoken.as_ref(), words);
        assert_eq!(stage.position(OTHER_COUNTER, cx), (0., 200.));
        let view = stage.view.read(cx);
        let frame = view
            .scene
            .frame_area(&view.scene.frames[0], |_| Place::default());
        assert!(stage.position(COUNTER, cx).1 > frame.bottom());
        keys(&["secondary-z"], window, cx);
        assert_eq!(stage.position(COUNTER, cx), (0., 0.));
        group(None, cx);
        stage.view.update(cx, |view, cx| {
            let away = BlockPosition { x: 500., y: 300. };
            view.update(cx, |canvas| canvas.place_block(OTHER_COUNTER, away))
                .unwrap();
            view.arrange(cx);
        });
        let (x, y) = stage.position(OTHER_COUNTER, cx);
        assert_eq!((x % GRID, y % GRID), (0., 0.));
        let view = stage.view.read(cx);
        let moved = view.scene.node_for(OTHER_COUNTER).unwrap().area;
        let fixed = view.scene.node_for(READOUT).unwrap().area;
        assert!(!moved.meets(&fixed));
        let words = "2 blocks moved. 1 block cannot move.";
        assert_eq!(stage.view.read(cx).spoken.as_ref(), words);
        assert_eq!(stage.notice(cx), None);
        assert_eq!(stage.position(READOUT, cx), (400., 0.));
        keys(&["secondary-z"], window, cx);

        // When none may move, the entry says why.
        let over = Some((Action::Move, Some(Err(refusal.clone()))));
        stage.counter.action_override.replace(over);
        let answer = may(Some(Err(refusal.clone())), cx);
        assert_eq!(answer, Some(Err(refusal)));
        stage.view.update(cx, |view, cx| view.arrange(cx));
        assert_eq!(stage.notice(cx).as_deref(), Some("It is fixed here."));

        // It is not there when no block can ever move.
        let over = Some((Action::Move, None));
        stage.counter.action_override.replace(over);
        assert_eq!(may(None, cx), Some(Err(Refusal::new("Not known yet."))));
        stage.counter.unsupported.set(Some(Action::Move));
        stage.readout.unsupported.set(Some(Action::Move));
        assert_eq!(may(None, cx), None);
        stage.view.update(cx, |view, cx| view.arrange(cx));
        assert_eq!(stage.position(OTHER_COUNTER, cx), (500., 300.));
    });
    let moved = events.iter().filter_map(|event| match event {
        CanvasEvent::Moved(blocks) => Some(blocks.clone()),
        _ => None,
    });
    let moved: Vec<_> = moved.flatten().collect();
    let there_and_back = [
        COUNTER,
        COUNTER,
        COUNTER,
        OTHER_COUNTER,
        OTHER_COUNTER,
        COUNTER,
    ];
    assert_eq!(moved, there_and_back);
}

#[gpui_kit::test]
fn a_collapsed_group_is_arranged_as_one_block(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let group = GroupId(1);
        stage.view.update(cx, |view, cx| {
            view.update(cx, |canvas| {
                canvas.create_group(group, "Shelf").unwrap();
                for block in [COUNTER, OTHER_COUNTER] {
                    canvas.set_block_group(block, Some(group)).unwrap();
                }
                let start = endpoint(COUNTER, counter::OUTPUT);
                canvas
                    .observe_connection(start, endpoint(READOUT, readout::INPUT))
                    .unwrap();
                let far = BlockPosition { x: -300., y: 500. };
                canvas.move_block(READOUT, far).unwrap();
            });
            view.fold(group, true, cx);
            view.arrange(cx);
        });
        window.render_frame(cx);
        let (x, y) = stage.position(COUNTER, cx);
        assert!(stage.position(READOUT, cx).0 > x);
        assert_eq!(stage.position(OTHER_COUNTER, cx), (x, y + 200.));
    });
}

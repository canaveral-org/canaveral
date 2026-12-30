//! Groups in the view: collapsed they are one thing that stands for their
//! blocks, and otherwise they are a frame around them.

use gpui_kit::{point, px, test::TestWindowExt as _, App, Modifiers, TestAppContext, Window};

use super::{
    super::{
        scene::{Item, Node},
        view::{CanvasEvent, Gesture},
    },
    view::{click, double_click, drag, keys, right_click, stage, Stage},
    *,
};

const SHELF: GroupId = GroupId(1);

impl Stage {
    /// Puts both counters in a group, with a line from each to the readout
    /// and one that stays within the group.
    fn shelf(&self, window: &mut Window, cx: &mut App) {
        self.view.update(cx, |view, cx| {
            view.update(cx, |canvas| {
                canvas.create_group(SHELF, "Shelf").unwrap();
                for block in [COUNTER, OTHER_COUNTER] {
                    canvas.set_block_group(block, Some(SHELF)).unwrap();
                }
                for (block, port) in [
                    (COUNTER, readout::INPUT),
                    (OTHER_COUNTER, readout::MULTIPLE_INPUT),
                ] {
                    let start = endpoint(block, counter::OUTPUT);
                    canvas
                        .observe_connection(start, endpoint(READOUT, port))
                        .unwrap();
                }
            });
        });
        window.render_frame(cx);
    }

    /// A collapsed group with a counter and the readout. Each has a line to a
    /// block outside it, and that of the readout ends at this port.
    fn mixed_shelf(&self, port: &str, window: &mut Window, cx: &mut App) {
        let other = BlockId(8);
        self.view.update(cx, |view, cx| {
            view.update(cx, |canvas| {
                let place = BlockPosition { x: 400., y: 300. };
                canvas
                    .observe_block_at(other, readout::KIND, place)
                    .unwrap();
                canvas.create_group(SHELF, "Shelf").unwrap();
                for block in [COUNTER, READOUT] {
                    canvas.set_block_group(block, Some(SHELF)).unwrap();
                }
                for (from, end) in [
                    (COUNTER, endpoint(other, readout::INPUT)),
                    (OTHER_COUNTER, endpoint(READOUT, port)),
                ] {
                    let start = endpoint(from, counter::OUTPUT);
                    canvas.observe_connection(start, end).unwrap();
                }
            });
            view.fold(SHELF, true, cx);
        });
        window.render_frame(cx);
    }

    /// The block that the line being drawn starts at.
    fn starts_from(&self, cx: &App) -> Option<BlockId> {
        let view = self.view.read(cx);
        match &view.gesture {
            Gesture::Connect(connect) => Some(view.scene.dot(connect.from).block),
            _ => None,
        }
    }

    fn collapse(&self, window: &mut Window, cx: &mut App) {
        self.view.update(cx, |view, cx| view.fold(SHELF, true, cx));
        window.render_frame(cx);
    }

    fn shown<R>(&self, cx: &App, read: impl FnOnce(&Node) -> R) -> Option<R> {
        let view = self.view.read(cx);
        view.scene.node(Item::Group(SHELF)).map(read)
    }

    fn spoken(&self, cx: &App) -> String {
        self.view.read(cx).spoken.to_string()
    }
}

#[gpui_kit::test]
fn a_collapsed_group_stands_for_its_blocks(cx: &mut TestAppContext) {
    let events = stage(cx, |stage, window, cx| {
        stage.shelf(window, cx);
        assert_eq!(stage.view.read(cx).scene.frames.len(), 1);
        keys(&["escape"], window, cx);
        stage
            .view
            .update(cx, |view, cx| view.select(Some(OTHER_COUNTER), cx));
        keys(&["g"], window, cx);
        assert_eq!(stage.spoken(cx), "Shelf collapsed, 2 blocks.");
        assert!(stage.selection(cx).is_empty());
        let view = stage.view.read(cx);
        assert!(view.scene.frames.is_empty());
        assert_eq!(view.scene.nodes.len(), 2);
        assert_eq!(view.scene.lines.len(), 2);
        assert!(view.scene.node(COUNTER).is_none());
        // It is where the first of its blocks was, and has only the ports
        // that a line leaves from.
        let ports = stage.shown(cx, |node| {
            assert_eq!((node.area.x, node.area.y), (0., 0.));
            assert_eq!(node.visual.detail.as_deref(), Some("2 blocks"));
            let ports = node.dots.iter().map(|dot| (dot.block, dot.port.name));
            ports.collect::<Vec<_>>()
        });
        let port = |block| (block, counter::OUTPUT);
        assert_eq!(ports.unwrap(), [port(COUNTER), port(OTHER_COUNTER)]);
        // What the application puts beside a block goes beside the group.
        assert_eq!(view.block_bounds(COUNTER), view.block_bounds(OTHER_COUNTER));

        // The keys reach it like a block.
        keys(&["right", "left"], window, cx);
        let words = "Shelf, 2 blocks. Connected to Readout, Readout";
        assert_eq!(stage.view.read(cx).read_out(), words);
        keys(&["enter"], window, cx);
        assert_eq!(stage.selection(cx), [COUNTER, OTHER_COUNTER]);
        assert_eq!(stage.spoken(cx), "Shelf expanded, 2 blocks.");
        assert_eq!(stage.view.read(cx).scene.nodes.len(), 3);

        stage
            .view
            .update(cx, |view, cx| view.select(Some(READOUT), cx));
        keys(&["g"], window, cx);
        let refusal = "This block is not in a group.";
        assert_eq!(stage.notice(cx).as_deref(), Some(refusal));
    });
    let folded: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            CanvasEvent::Folded { group, collapsed } => Some((*group, *collapsed)),
            CanvasEvent::Open(_) => panic!("a group is not opened as a block"),
            _ => None,
        })
        .collect();
    assert_eq!(folded, [(SHELF, true), (SHELF, false)]);
}

#[gpui_kit::test]
fn a_line_starts_at_the_block_of_a_group_that_allows_it(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        stage.mixed_shelf(readout::MULTIPLE_INPUT, window, cx);
        let start = |pressed: &[&str], window: &mut Window, cx: &mut App| {
            keys(pressed, window, cx);
            stage.starts_from(cx)
        };
        // The readout is on the left, so it comes first.
        assert_eq!(start(&["c"], window, cx), Some(READOUT));
        assert_eq!(start(&["c"], window, cx), Some(COUNTER));
        assert_eq!(start(&["escape"], window, cx), None);

        let refusal = Err(Refusal::new("Not now."));
        let not_now = Some((Action::ConnectFrom, Some(refusal)));
        stage.readout.action_override.replace(not_now.clone());
        stage.refresh(cx);
        assert_eq!(start(&["c"], window, cx), Some(COUNTER));
        assert_eq!(start(&["c"], window, cx), Some(COUNTER));
        assert_eq!(start(&["escape"], window, cx), None);

        // When all of them refuse, it says why.
        stage.counter.action_override.replace(not_now);
        stage.refresh(cx);
        assert_eq!(start(&["c"], window, cx), None);
        assert_eq!(stage.notice(cx).as_deref(), Some("Not now."));
    });
}

#[gpui_kit::test]
fn a_line_from_a_group_passes_a_full_port_and_names_its_block(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        stage.mixed_shelf(readout::INPUT, window, cx);
        for _ in 0..2 {
            keys(&["c"], window, cx);
            assert_eq!(stage.starts_from(cx), Some(COUNTER));
            let words = format!("Drawing a line from Counter 1, {}. ", counter::OUTPUT);
            let spoken = stage.spoken(cx);
            assert!(spoken.starts_with(&words), "{spoken}");
        }
        keys(&["escape"], window, cx);

        // When nothing else is free, it says that the port is full.
        let full = "This port has reached its connection limit.";
        let refusal = Err(Refusal::new("Not now."));
        let not_now = Some((Action::ConnectFrom, Some(refusal)));
        stage.counter.action_override.replace(not_now);
        stage.refresh(cx);
        keys(&["c"], window, cx);
        assert_eq!(stage.starts_from(cx), None);
        assert_eq!(stage.notice(cx).as_deref(), Some(full));

        // The end of a line has the name of the block as well.
        stage.counter.action_override.take();
        stage.refresh(cx);
        stage
            .view
            .update(cx, |view, cx| view.select(Some(OTHER_COUNTER), cx));
        keys(&["c"], window, cx);
        assert_eq!(stage.starts_from(cx), Some(OTHER_COUNTER));
        let mut ends = Vec::new();
        for _ in 0..8 {
            keys(&["shift-down"], window, cx);
            ends.push(stage.spoken(cx));
        }
        let end = format!("Shelf, Readout, {}. {full}", readout::INPUT);
        assert!(ends.contains(&end), "{ends:?}");
    });
}

#[gpui_kit::test]
fn the_pointer_moves_expands_and_connects_a_group(cx: &mut TestAppContext) {
    let events = stage(cx, |stage, window, cx| {
        stage.shelf(window, cx);
        right_click(stage.on(COUNTER, 60., 30., cx), window, cx);
        keys(&["down", "down", "down", "down", "enter"], window, cx);
        assert!(stage.shown(cx, |_| ()).is_some());

        // All its blocks move along, as one step.
        let from = stage.on(COUNTER, 120., 20., cx);
        drag(from, from + point(px(-40.), px(20.)), window, cx);
        let (x, y) = stage.position(COUNTER, cx);
        assert_ne!((x, y), (0., 0.));
        assert_eq!(stage.position(OTHER_COUNTER, cx), (x, y + 200.));
        keys(&["secondary-z"], window, cx);
        assert_eq!(stage.position(COUNTER, cx), (0., 0.));
        assert_eq!(stage.position(OTHER_COUNTER, cx), (0., 200.));

        // One block that may not move keeps the group in its place.
        let refusal = Refusal::new("Ask an admin.");
        let answer = Some((Action::Move, Some(Err(refusal))));
        stage.counter.action_override.replace(answer);
        drag(from, from + point(px(-40.), px(20.)), window, cx);
        assert_eq!(stage.position(COUNTER, cx), (0., 0.));
        stage.counter.action_override.replace(None);

        // A line from its port is a line from the block that has the port.
        stage.view.update(cx, |view, cx| {
            view.update(cx, |canvas| {
                let line = canvas.visible_connections().next().unwrap().0;
                canvas.forget_connection(line).unwrap();
            });
        });
        window.render_frame(cx);
        let from = stage.port(OTHER_COUNTER, counter::OUTPUT, cx);
        let to = stage.port(READOUT, readout::INPUT, cx);
        drag(from, to, window, cx);
        assert_eq!(stage.drafts(cx).len(), 1);
        let canvas = stage.view.read(cx).canvas();
        let drawn = canvas
            .visible_connections()
            .find(|(_, line)| line.state == ConnectionState::Draft)
            .unwrap();
        assert_eq!(drawn.1.start, endpoint(OTHER_COUNTER, counter::OUTPUT));

        right_click(stage.on(COUNTER, 60., 30., cx), window, cx);
        click(
            stage.on(COUNTER, 80., 48., cx),
            Modifiers::none(),
            window,
            cx,
        );
        assert_eq!(stage.selection(cx), [COUNTER, OTHER_COUNTER]);
        stage.collapse(window, cx);
        double_click(stage.on(COUNTER, 60., 30., cx), window, cx);
        assert_eq!(stage.selection(cx), [COUNTER, OTHER_COUNTER]);
    });
    let moved = events.iter().find_map(|event| match event {
        CanvasEvent::Moved(blocks) => Some(blocks.clone()),
        _ => None,
    });
    assert_eq!(moved, Some(vec![COUNTER, OTHER_COUNTER]));
}

#[gpui_kit::test]
fn a_collapsed_group_shows_trouble_but_nothing_that_is_hidden(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        stage.shelf(window, cx);
        stage.view.update(cx, |view, cx| {
            view.update(cx, |canvas| {
                canvas.set_block_group(READOUT, Some(SHELF)).unwrap();
            });
        });
        stage.collapse(window, cx);
        // All is well, so there is nothing to say about it.
        let state = |stage: &Stage, cx: &App| {
            stage
                .shown(cx, |node| node.visual.state.clone())
                .flatten()
                .map(|state| (state.tone, state.text))
        };
        assert_eq!(state(stage, cx), None);
        assert!(stage.view.read(cx).scene.lines.is_empty());

        stage.readout.warning.set(true);
        stage.refresh(cx);
        let words = "Readout: Almost full".to_string();
        assert_eq!(state(stage, cx), Some((Tone::Warning, words)));
        keys(&["secondary-a"], window, cx);
        assert_eq!(stage.spoken(cx), "3 blocks selected.");
        stage
            .view
            .update(cx, |view, cx| view.select(Some(READOUT), cx));
        let words = stage.view.read(cx).read_out();
        assert!(words.contains("Readout: Almost full"), "{words}");

        let refusal = Refusal::new("Hidden.");
        let hidden = Some((Action::Look, Some(Err(refusal))));
        stage.readout.action_override.replace(hidden.clone());
        stage.refresh(cx);
        assert_eq!(state(stage, cx), None);
        assert_eq!(stage.spoken(cx), "", "it named the hidden block");
        let words = stage.view.read(cx).read_out();
        assert!(!words.contains("Readout"), "{words}");
        let detail = stage.shown(cx, |node| node.visual.detail.clone());
        assert_eq!(detail.flatten().as_deref(), Some("2 blocks"));

        // With all its blocks hidden the group is too.
        stage.counter.action_override.replace(hidden);
        stage.refresh(cx);
        window.render_frame(cx);
        assert!(stage.view.read(cx).scene.nodes.is_empty());
        assert!(stage.view.read(cx).selection.is_empty());
        keys(&["right", "g"], window, cx);
        let nothing = "Select a block of a group first.";
        assert_eq!(stage.notice(cx).as_deref(), Some(nothing));
    });
}

/// Collapses a group with `block` in it, which is in this state for good:
/// first alone and then with others. The state is what the group then shows,
/// and the refusal is why the block does not move.
fn stays_in_its_group(
    cx: &mut TestAppContext,
    block: BlockId,
    prepare: impl FnOnce(&Stage, &mut App),
    state: Option<(Tone, &str)>,
    refusal: Option<&str>,
) {
    stage(cx, |stage, window, cx| {
        let change = |change: &dyn Fn(&mut Canvas), cx: &mut App| {
            stage
                .view
                .update(cx, |view, cx| view.update(cx, |canvas| change(canvas)));
        };
        prepare(stage, cx);
        change(
            &|canvas| {
                canvas.create_group(SHELF, "Shelf").unwrap();
                canvas.set_block_group(block, Some(SHELF)).unwrap();
            },
            cx,
        );
        let seen = |count: &str, cx: &App| {
            let visual = stage.shown(cx, |node| node.visual.clone());
            let visual = visual.expect("the group is still there");
            assert_eq!(visual.detail.as_deref(), Some(count));
            let shown = visual.state.as_ref();
            let shown = shown.map(|state| (state.tone, state.text.as_str()));
            assert_eq!(shown, state);
        };

        // Alone, it can be collapsed and comes back.
        stage
            .view
            .update(cx, |view, cx| view.select(Some(block), cx));
        keys(&["g"], window, cx);
        assert_eq!(stage.spoken(cx), "Shelf collapsed, 1 block.");
        // The state is there to stay, and not only right after it changed.
        for _ in 0..3 {
            seen("1 block", cx);
            stage.refresh(cx);
        }
        keys(&["g"], window, cx);
        assert_eq!(stage.selection(cx), [block]);

        // With others it counts as one of them.
        change(
            &|canvas| {
                for other in [COUNTER, OTHER_COUNTER] {
                    canvas.set_block_group(other, Some(SHELF)).unwrap();
                }
            },
            cx,
        );
        stage.collapse(window, cx);
        for _ in 0..3 {
            seen("3 blocks", cx);
            stage.refresh(cx);
        }

        // They all move, or none of them does.
        let before = [block, COUNTER, OTHER_COUNTER].map(|id| stage.position(id, cx));
        let start = stage.on(COUNTER, 120., 20., cx);
        drag(start, start + point(px(-40.), px(20.)), window, cx);
        let after = [block, COUNTER, OTHER_COUNTER].map(|id| stage.position(id, cx));
        match refusal {
            Some(refusal) => {
                assert_eq!(after, before);
                assert_eq!(stage.spoken(cx), refusal);
            }
            None => {
                let by = |index: usize| {
                    let (from, to) = (before[index], after[index]);
                    (to.0 - from.0, to.1 - from.1)
                };
                assert_ne!(by(0), (0., 0.));
                assert_eq!([by(1), by(2)], [by(0); 2]);
            }
        }
        keys(&["g"], window, cx);
        let mut all = [block, COUNTER, OTHER_COUNTER];
        all.sort();
        assert_eq!(stage.selection(cx), all);
    });
}

fn set_state(stage: &Stage, tone: Tone, text: &str) {
    let text = text.into();
    stage.readout.state.replace(Some(BlockState { tone, text }));
}

#[gpui_kit::test]
fn a_failed_block_stays_in_its_collapsed_group(cx: &mut TestAppContext) {
    let fail = |stage: &Stage, cx: &mut App| {
        stage.readout.panic_in_overview.set(true);
        stage.refresh(cx);
    };
    let reason = "This block's provider failed.";
    let words = format!("readout: {reason}");
    let state = Some((Tone::Danger, words.as_str()));
    stays_in_its_group(cx, READOUT, fail, state, Some(reason));
}

#[gpui_kit::test]
fn an_unknown_block_stays_in_its_collapsed_group(cx: &mut TestAppContext) {
    const UNKNOWN: BlockId = BlockId(7);
    let add = |stage: &Stage, cx: &mut App| {
        stage.view.update(cx, |view, cx| {
            let position = BlockPosition { x: 400., y: 300. };
            view.update(cx, |canvas| {
                canvas.observe_block_at(UNKNOWN, "stopwatch", position)
            })
            .unwrap();
        });
    };
    let reason = "This block kind is unavailable.";
    stays_in_its_group(cx, UNKNOWN, add, None, Some(reason));
}

#[gpui_kit::test]
fn a_starting_block_stays_in_its_collapsed_group(cx: &mut TestAppContext) {
    let start = |stage: &Stage, _: &mut App| set_state(stage, Tone::Busy, "Starting");
    let state = Some((Tone::Busy, "Readout: Starting"));
    stays_in_its_group(cx, READOUT, start, state, None);
}

#[gpui_kit::test]
fn a_stopped_block_stays_in_its_collapsed_group(cx: &mut TestAppContext) {
    // Someone stopped it, so that is not trouble to show for the group.
    let stop = |stage: &Stage, _: &mut App| set_state(stage, Tone::Idle, "Stopped");
    stays_in_its_group(cx, READOUT, stop, None, None);
}

#[gpui_kit::test]
fn a_line_that_fails_within_a_collapsed_group_says_why(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        stage.view.update(cx, |view, cx| {
            view.update(cx, |canvas| {
                canvas.create_group(SHELF, "Shelf").unwrap();
                for block in [COUNTER, READOUT] {
                    canvas.set_block_group(block, Some(SHELF)).unwrap();
                }
                let start = endpoint(COUNTER, counter::OUTPUT);
                let end = endpoint(READOUT, readout::INPUT);
                let line = canvas.draft_connection(start, end).unwrap();
                canvas.submit_connection(line).unwrap();
            });
        });
        stage.collapse(window, cx);
        assert!(stage.view.read(cx).scene.lines.is_empty());
        let submission = stage.counter.submissions.borrow()[0].0;
        let refusal = Refusal::new("There is no room.");
        stage.view.update(cx, |view, cx| {
            view.update(cx, |canvas| {
                canvas.finish_connection(submission, Err(refusal)).unwrap();
            });
        });
        assert_eq!(stage.notice(cx).as_deref(), Some("There is no room."));
    });
}

#[test]
fn a_group_that_is_gone_leaves_its_blocks() {
    let (mut canvas, _, _) = fixture();
    canvas.create_group(SHELF, "Shelf").unwrap();
    canvas.set_block_group(COUNTER, Some(SHELF)).unwrap();
    canvas.set_group_collapsed(SHELF, true).unwrap();
    let groups: Vec<_> = canvas.groups().collect();
    assert_eq!(groups, [(SHELF, "Shelf", true)]);
    assert_eq!(canvas.group_members(SHELF).collect::<Vec<_>>(), [COUNTER]);
    canvas.forget_group(SHELF).unwrap();
    assert!(canvas.forget_group(SHELF).is_err());
    assert_eq!(canvas.group_of(COUNTER), None);
    assert_eq!(canvas.groups().count(), 0);
    let blocks = canvas.display_nodes(Zoom::Normal);
    assert_eq!(blocks.count(), 3);
}

//! Groups in the view: collapsed they are one thing that stands for their
//! blocks, and otherwise they are a frame around them.

use gpui_kit::{point, px, test::TestWindowExt as _, App, Modifiers, TestAppContext, Window};

use super::{
    super::{
        scene::{Item, Node},
        view::CanvasEvent,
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
        let words = "Shelf, 2 blocks, connected to Readout, Readout";
        assert_eq!(stage.spoken(cx), words);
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
        let from = stage.on(COUNTER, 240., 28., cx);
        let to = stage.on(READOUT, 0., 28., cx);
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

        let refusal = Refusal::new("Hidden.");
        let hidden = Some((Action::Look, Some(Err(refusal))));
        stage.readout.action_override.replace(hidden.clone());
        stage.refresh(cx);
        assert_eq!(state(stage, cx), None);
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

//! The canvas on GPUI's headless test platform, used the way a person does.

use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    App, AppContext as _, Entity, Focusable as _, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels, PlatformInput, Point, ScrollDelta,
    ScrollEvent, TestAppContext, Window, point, px, size, test::TestWindowExt as _,
};

use super::{
    super::{geometry::Camera, view::Gesture},
    *,
};
use crate::kit;

const FAR: BlockId = BlockId(9);

pub(super) struct Stage {
    pub(super) view: Entity<CanvasView>,
    pub(super) counter: Rc<counter::CounterState>,
    pub(super) readout: Rc<readout::ReadoutState>,
}

/// A counter left of a readout, and another counter below it. Returns what
/// the view told its host, which GPUI delivers after the test is done.
pub(super) fn stage(
    cx: &mut TestAppContext,
    test: impl FnOnce(&Stage, &mut Window, &mut App),
) -> Vec<CanvasEvent> {
    stage_twice(cx, test, |_, _, _| {})
}

/// The second part starts once GPUI has delivered the events of the first.
pub(super) fn stage_twice(
    cx: &mut TestAppContext,
    first: impl FnOnce(&Stage, &mut Window, &mut App),
    second: impl FnOnce(&Stage, &mut Window, &mut App),
) -> Vec<CanvasEvent> {
    let mut registry = Registry::default();
    let counter = counter::register(&mut registry);
    let readout = readout::register(&mut registry);
    let mut canvas = Canvas::new(registry);
    for (id, kind, x, y) in [
        (COUNTER, counter::KIND, 0., 0.),
        (READOUT, readout::KIND, 400., 0.),
        (OTHER_COUNTER, counter::KIND, 0., 200.),
    ] {
        canvas
            .observe_block_at(id, kind, BlockPosition { x, y })
            .unwrap();
    }
    cx.update(kit::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let events = Rc::new(RefCell::new(Vec::new()));
    let window = cx.add_window(|window, cx| CanvasView::new(canvas, window, cx));
    let view = window.root(cx).unwrap();
    let stage = Stage {
        view: view.clone(),
        counter,
        readout,
    };
    cx.update_window(window.into(), |_, window, cx| {
        let seen = events.clone();
        cx.subscribe(&view, move |_, event: &CanvasEvent, _| {
            seen.borrow_mut().push(event.clone());
        })
        .detach();
        window.focus(&view.focus_handle(cx), cx);
        window.render_frame(cx);
        first(&stage, window, cx);
    })
    .unwrap();
    cx.update_window(window.into(), |_, window, cx| second(&stage, window, cx))
        .unwrap();
    events.take()
}

impl Stage {
    /// A place on a block, from its top left corner.
    pub(super) fn on(&self, id: BlockId, x: f32, y: f32, cx: &App) -> Point<Pixels> {
        let bounds = self.view.read(cx).block_bounds(id).unwrap();
        bounds.origin + point(px(x), px(y))
    }

    pub(super) fn port(&self, id: BlockId, name: &str, cx: &App) -> Point<Pixels> {
        let view = self.view.read(cx);
        let tip = view.scene.tip(&endpoint(id, name)).unwrap();
        let at = view.camera.to_view(view.scene.dot(tip).at);
        view.bounds.origin + point(px(at.x), px(at.y))
    }

    pub(super) fn refresh(&self, cx: &mut App) {
        self.view.update(cx, |view, cx| view.refresh(cx));
    }

    pub(super) fn selection(&self, cx: &App) -> Vec<BlockId> {
        self.view.read(cx).selection().collect()
    }

    pub(super) fn position(&self, id: BlockId, cx: &App) -> (f32, f32) {
        let position = self.view.read(cx).canvas().block_position(id).unwrap();
        (position.x, position.y)
    }

    fn hint(&self, cx: &App) -> Option<String> {
        self.view
            .read(cx)
            .hint()
            .map(|(refusal, _)| refusal.reason.clone())
    }

    pub(super) fn notice(&self, cx: &App) -> Option<String> {
        let notice = &self.view.read(cx).notice;
        notice.as_ref().map(|refusal| refusal.reason.clone())
    }

    /// Whether the ports of the readout fit the line that is being drawn.
    pub(super) fn fits(&self, cx: &App) -> Vec<bool> {
        let view = self.view.read(cx);
        let Gesture::Connect(connect) = &view.gesture else {
            return Vec::new();
        };
        [readout::INPUT, readout::MULTIPLE_INPUT]
            .map(|port| connect.fits(view.scene.tip(&endpoint(READOUT, port)).unwrap()))
            .into()
    }

    pub(super) fn drafts(&self, cx: &App) -> Vec<ConnectionId> {
        let lines = &self.view.read(cx).scene.lines;
        let drafts = lines
            .iter()
            .filter(|line| line.removal.is_none() && line.drawn == ConnectionState::Draft);
        drafts.map(|line| line.id).collect()
    }
}

#[gpui_kit::test]
fn closing_controls_after_revealing_a_block_keeps_the_view(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let header = gpui_kit::Bounds::new(point(px(0.), px(16.)), size(px(400.), px(40.)));
        let wider = gpui_kit::Bounds::new(point(px(0.), px(16.)), size(px(600.), px(40.)));
        stage.view.update(cx, |view, cx| {
            view.start_inset(64., 64.);
            view.set_controls(header, Default::default(), cx);
            let before = Camera {
                origin: point(600., 300.),
                zoom: 1.4,
                ..Camera::default()
            };
            view.look(before, cx);
            view.select(Some(COUNTER), cx);
            let revealed = view.camera;
            assert_ne!(revealed.origin, before.origin);
            assert_eq!(revealed.zoom, before.zoom);
            view.select(None, cx);
            view.set_controls(wider, Default::default(), cx);
            assert_eq!(view.camera, revealed);
        });
        window.render_frame(cx);
    });
}

#[gpui_kit::test]
fn changing_controls_keeps_an_out_of_sight_choice_offscreen(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let header = gpui_kit::Bounds::new(point(px(0.), px(16.)), size(px(400.), px(40.)));
        let narrower = gpui_kit::Bounds::new(point(px(0.), px(16.)), size(px(340.), px(40.)));
        stage.view.update(cx, |view, cx| {
            view.start_inset(64., 64.);
            view.set_controls(header, Default::default(), cx);
            view.select(Some(COUNTER), cx);
            let elsewhere = Camera {
                origin: point(600., 300.),
                zoom: 1.4,
                ..Camera::default()
            };
            view.look(elsewhere, cx);
            view.set_controls(narrower, Default::default(), cx);
            assert_eq!(view.camera, elsewhere);
            assert_eq!(view.selection().collect::<Vec<_>>(), [COUNTER]);
        });
        window.render_frame(cx);
    });
}

fn press(at: Point<Pixels>, modifiers: Modifiers, window: &mut Window, cx: &mut App) {
    let event = MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        modifiers,
        click_count: 1,
        first_mouse: false,
    };
    window.dispatch_event(PlatformInput::MouseDown(event), cx);
    window.render_frame(cx);
}

fn glide(from: Point<Pixels>, to: Point<Pixels>, window: &mut Window, cx: &mut App) {
    for step in 1..=3 {
        let event = MouseMoveEvent {
            position: from + (to - from) * (step as f32 / 3.),
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::none(),
        };
        window.dispatch_event(PlatformInput::MouseMove(event), cx);
        window.render_frame(cx);
    }
}

fn release(at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let event = MouseUpEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 1,
    };
    window.dispatch_event(PlatformInput::MouseUp(event), cx);
    window.render_frame(cx);
}

pub(super) fn click(at: Point<Pixels>, modifiers: Modifiers, window: &mut Window, cx: &mut App) {
    press(at, modifiers, window, cx);
    release(at, window, cx);
}

/// Presses here, moves there and lets go.
pub(super) fn drag(from: Point<Pixels>, to: Point<Pixels>, window: &mut Window, cx: &mut App) {
    press(from, Modifiers::none(), window, cx);
    glide(from, to, window, cx);
    release(to, window, cx);
}

pub(super) fn double_click(at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    click(at, Modifiers::none(), window, cx);
    let event = MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    };
    window.dispatch_event(PlatformInput::MouseDown(event), cx);
    release(at, window, cx);
}

pub(super) fn right_click(at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let event = MouseDownEvent {
        button: MouseButton::Right,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    };
    window.dispatch_event(PlatformInput::MouseDown(event), cx);
    window.render_frame(cx);
    let event = MouseUpEvent {
        button: MouseButton::Right,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 1,
    };
    window.dispatch_event(PlatformInput::MouseUp(event), cx);
    window.render_frame(cx);
}

pub(super) fn keys(keys: &[&str], window: &mut Window, cx: &mut App) {
    for key in keys {
        window.press(key, cx);
        window.render_frame(cx);
    }
}

#[gpui_kit::test]
fn scrolling_moves_around_and_pinching_zooms_around_the_pointer(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let before = stage.on(COUNTER, 0., 0., cx);
        let at = stage.on(COUNTER, 60., 30., cx);
        let by = point(px(-30.), px(12.));
        let scroll = ScrollEvent {
            position: at,
            delta: ScrollDelta::Pixels(by),
            ..Default::default()
        };
        window.dispatch_event(PlatformInput::Scroll(scroll), cx);
        window.render_frame(cx);
        assert_eq!(stage.on(COUNTER, 0., 0., cx), before + by);

        let pinch = PinchEvent {
            position: before + by,
            delta: 0.5,
            ..Default::default()
        };
        window.dispatch_event(PlatformInput::Pinch(pinch), cx);
        window.render_frame(cx);
        let bounds = stage.view.read(cx).block_bounds(COUNTER).unwrap();
        assert!((bounds.origin - (before + by)).magnitude() < 0.1);
        assert_eq!(
            bounds.size.width,
            px(crate::kit::measure::CANVAS_BLOCK * 1.5)
        );
    });
}

#[gpui_kit::test]
fn clicks_select_blocks_and_an_empty_spot_selects_none(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        click(
            stage.on(COUNTER, 60., 30., cx),
            Modifiers::none(),
            window,
            cx,
        );
        assert_eq!(stage.selection(cx), [COUNTER]);
        click(
            stage.on(READOUT, 60., 30., cx),
            Modifiers::shift(),
            window,
            cx,
        );
        assert_eq!(stage.selection(cx), [COUNTER, READOUT]);
        click(
            stage.on(READOUT, 60., 30., cx),
            Modifiers::shift(),
            window,
            cx,
        );
        assert_eq!(stage.selection(cx), [COUNTER]);
        click(
            stage.on(COUNTER, 300., 150., cx),
            Modifiers::none(),
            window,
            cx,
        );
        assert!(stage.selection(cx).is_empty());

        // An area selects every block it touches.
        let from = stage.on(COUNTER, 300., -20., cx);
        let to = stage.on(OTHER_COUNTER, 200., 20., cx);
        press(from, Modifiers::shift(), window, cx);
        glide(from, to, window, cx);
        release(to, window, cx);
        assert_eq!(stage.selection(cx), [COUNTER, OTHER_COUNTER]);
    });
}

#[gpui_kit::test]
fn blocks_dragged_together_settle_and_come_back_in_one_step(cx: &mut TestAppContext) {
    let events = stage(cx, |stage, window, cx| {
        keys(&["secondary-a"], window, cx);
        let from = stage.on(READOUT, 60., 30., cx);
        let to = from + point(px(43.), px(28.));
        press(from, Modifiers::none(), window, cx);
        glide(from, to, window, cx);
        assert_eq!(
            stage.position(READOUT, cx),
            (400., 0.),
            "not before the drop"
        );
        release(to, window, cx);
        assert_eq!(stage.position(READOUT, cx), (448., 32.));
        assert_eq!(stage.position(COUNTER, cx), (48., 32.));

        keys(&["secondary-z"], window, cx);
        assert_eq!(stage.position(READOUT, cx), (400., 0.));
        assert_eq!(stage.position(COUNTER, cx), (0., 0.));
    });
    let there = vec![COUNTER, READOUT, OTHER_COUNTER];
    let back = there.iter().rev().copied().collect();
    assert_eq!(
        events,
        [
            CanvasEvent::Selected,
            CanvasEvent::Moved(there),
            CanvasEvent::Moved(back)
        ]
    );
}

#[gpui_kit::test]
fn a_reason_grows_with_the_text_and_stays_on_the_canvas(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let refusal = Refusal::new("This place is fixed by the person who made it.");
        let answer = Some((Action::Move, Some(Err(refusal))));
        stage.counter.action_override.replace(answer);
        let from = stage.on(COUNTER, 60., 30., cx);
        let to = from + point(px(100.), px(60.));
        press(from, Modifiers::none(), window, cx);
        glide(from, to, window, cx);
        window.render_frame(cx);
        let usual = window.find("reason").bounds();
        kit::text_size::set(200, cx);
        // What the root of the application's window does.
        window.set_rem_size(px(32.));
        window.render_frame(cx);
        let large = window.find("reason").bounds();
        assert!(large.size.height > usual.size.height * 1.5, "{large:?}");
        assert!(large.right() <= window.viewport_size().width, "{large:?}");
    });
}

#[gpui_kit::test]
fn a_block_that_may_not_move_stays_and_says_why(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let refusal = Refusal::new("This place is fixed.");
        let answer = Some((Action::Move, Some(Err(refusal))));
        stage.counter.action_override.replace(answer);
        let from = stage.on(COUNTER, 60., 30., cx);
        let to = from + point(px(100.), px(60.));
        press(from, Modifiers::none(), window, cx);
        glide(from, to, window, cx);
        assert_eq!(stage.hint(cx).as_deref(), Some("This place is fixed."));
        release(to, window, cx);
        assert_eq!(stage.position(COUNTER, cx), (0., 0.));
        assert_eq!(stage.hint(cx), None);

        // One of the blocks that move together is enough to stop them all.
        keys(&["secondary-a", "alt-right"], window, cx);
        assert_eq!(stage.position(READOUT, cx), (400., 0.));
        assert_eq!(stage.notice(cx).as_deref(), Some("This place is fixed."));

        // The answer changes halfway a drag.
        stage.counter.action_override.replace(None);
        press(from, Modifiers::none(), window, cx);
        glide(from, to, window, cx);
        stage
            .counter
            .action_override
            .replace(Some((Action::Move, None)));
        stage.refresh(cx);
        assert!(stage.notice(cx).is_some());
        release(to, window, cx);
        assert_eq!(stage.position(COUNTER, cx), (0., 0.));
    });
}

#[gpui_kit::test]
fn a_drawn_line_lights_what_fits_and_becomes_a_draft_on_the_drop(cx: &mut TestAppContext) {
    let events = stage(cx, |stage, window, cx| {
        let from = stage.port(COUNTER, counter::OUTPUT, cx);
        let to = stage.port(READOUT, readout::INPUT, cx);
        press(from, Modifiers::none(), window, cx);
        assert_eq!(stage.fits(cx), [true, true]);
        glide(from, to, window, cx);
        assert_eq!(stage.hint(cx), None);
        release(to, window, cx);
        let [draft] = stage.drafts(cx)[..] else {
            panic!("one line was drawn");
        };
        let state = |cx: &App| {
            let canvas = stage.view.read(cx).canvas();
            canvas.connection_state(draft).cloned()
        };
        assert_eq!(state(cx), Some(ConnectionState::Draft));

        // That input takes one line only. The other one still fits.
        let from = stage.port(OTHER_COUNTER, counter::OUTPUT, cx);
        press(from, Modifiers::none(), window, cx);
        assert_eq!(stage.fits(cx), [false, true]);
        glide(from, to, window, cx);
        assert_eq!(
            stage.hint(cx).as_deref(),
            Some("This port has reached its connection limit.")
        );
        release(to, window, cx);
        assert_eq!(stage.drafts(cx).len(), 1);

        // Anywhere on a block means the port of it that fits.
        let to = stage.on(READOUT, 120., 60., cx);
        press(from, Modifiers::none(), window, cx);
        glide(from, to, window, cx);
        release(to, window, cx);
        assert_eq!(stage.drafts(cx).len(), 2);

        // The provider refuses the first line after it was submitted.
        let submission = stage.view.update(cx, |view, cx| {
            view.update(cx, |canvas| canvas.submit_connection(draft))
                .unwrap();
            stage.counter.submissions.borrow()[0].0
        });
        assert_eq!(state(cx), Some(ConnectionState::Busy));
        stage.view.update(cx, |view, cx| {
            let answer = Err(Refusal::new("The change was refused."));
            view.update(cx, |canvas| canvas.finish_connection(submission, answer))
                .unwrap();
        });
        assert_eq!(stage.view.read(cx).scene.lines.len(), 1);
        assert_eq!(stage.notice(cx).as_deref(), Some("The change was refused."));
    });
    let drafted = |event: &&CanvasEvent| matches!(event, CanvasEvent::Drafted(_));
    assert_eq!(events.iter().filter(drafted).count(), 2);
}

#[gpui_kit::test]
fn a_refused_line_shows_what_is_needed_and_reads_it_out(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let refusal = Refusal {
            reason: "Input is locked.".into(),
            requirement: Some("Unlock the input first.".into()),
        };
        stage
            .readout
            .rule_override
            .replace(Some(Some(Err(refusal))));
        let from = stage.port(COUNTER, counter::OUTPUT, cx);
        let to = stage.port(READOUT, readout::INPUT, cx);
        press(from, Modifiers::none(), window, cx);
        glide(from, to, window, cx);

        let hint = window.find("reason");
        let text = window.find("requirement");
        assert!(hint.visible() && text.visible());
        assert!(hint.bounds().top() >= to.y + px(14.));
        assert!(text.bounds().size.height > px(0.));
        assert_eq!(
            hint.description(),
            Some("Input is locked. Unlock the input first.")
        );

        release(to, window, cx);
        stage
            .view
            .update(cx, |view, cx| view.select(Some(COUNTER), cx));
        keys(&["c"], window, cx);
        for _ in 0..5 {
            keys(&["shift-right"], window, cx);
            if stage.hint(cx).as_deref() == Some("Input is locked.") {
                break;
            }
        }
        let spoken = &stage.view.read(cx).spoken;
        assert!(
            spoken.ends_with("Input is locked. Unlock the input first."),
            "{spoken}"
        );
        assert!(stage.drafts(cx).is_empty());
    });
}

#[gpui_kit::test]
fn answers_that_change_while_drawing_take_effect_at_once(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let from = stage.port(COUNTER, counter::OUTPUT, cx);
        let to = stage.port(READOUT, readout::INPUT, cx);
        press(from, Modifiers::none(), window, cx);
        glide(from, to, window, cx);
        assert_eq!(stage.fits(cx), [true, true]);

        // The other end refuses, or no longer answers.
        let refusal = Refusal::new("Input is locked.");
        for (answer, reason) in [
            (Some(Err(refusal)), "Input is locked."),
            (None, "These two cannot be connected."),
        ] {
            stage.readout.rule_override.replace(Some(answer));
            stage.refresh(cx);
            assert_eq!(stage.fits(cx), [false, false]);
            assert_eq!(stage.hint(cx).as_deref(), Some(reason));
        }
        stage.readout.rule_override.replace(None);
        stage.refresh(cx);
        assert_eq!(stage.fits(cx), [true, true]);

        // The start may no longer connect, so the line stops.
        stage
            .counter
            .action_override
            .replace(Some((Action::ConnectFrom, None)));
        stage.refresh(cx);
        assert!(stage.fits(cx).is_empty());
        assert!(stage.notice(cx).is_some());
        release(to, window, cx);
        assert!(stage.drafts(cx).is_empty());

        // Nor does a new one start. The reason shows at the pointer.
        let refusal = Some(Err(Refusal::new("Output is locked.")));
        let answer = Some((Action::ConnectFrom, refusal));
        stage.counter.action_override.replace(answer);
        stage.refresh(cx);
        press(from, Modifiers::none(), window, cx);
        assert!(stage.fits(cx).is_empty());
        assert_eq!(stage.hint(cx).as_deref(), Some("Output is locked."));
        release(from, window, cx);
    });
}

#[gpui_kit::test]
fn everything_works_with_only_the_keyboard(cx: &mut TestAppContext) {
    let events = stage(cx, |stage, window, cx| {
        stage
            .view
            .update(cx, |view, cx| view.select(Some(COUNTER), cx));
        keys(&["right"], window, cx);
        assert_eq!(stage.selection(cx), [READOUT]);
        let view = stage.view.read(cx);
        let words = "Readout. Highest: 1,204. Full: 72%. Not connected";
        assert_eq!(view.read_out(), words);
        assert_eq!(view.spoken.as_ref(), "", "the item says it");
        keys(&["left", "down"], window, cx);
        assert_eq!(stage.selection(cx), [OTHER_COUNTER]);

        keys(&["alt-down", "alt-shift-right"], window, cx);
        assert_eq!(stage.position(OTHER_COUNTER, cx), (80., 216.));
        keys(&["secondary-z", "secondary-z"], window, cx);
        assert_eq!(stage.position(OTHER_COUNTER, cx), (0., 200.));

        // Without a target there is nothing to connect.
        keys(&["c", "enter"], window, cx);
        assert!(stage.drafts(cx).is_empty());
        keys(&["c", "down", "down", "enter"], window, cx);
        assert_eq!(stage.drafts(cx).len(), 1);
        // Shift also passes the ports that do not fit, and says why not.
        keys(&["c", "shift-up"], window, cx);
        let mut reasons = Vec::new();
        for _ in 0..5 {
            reasons.extend(stage.hint(cx));
            keys(&["shift-up"], window, cx);
        }
        assert!(reasons.contains(&"This port has reached its connection limit.".into()));
        keys(&["escape"], window, cx);
        assert!(stage.fits(cx).is_empty());
        assert_eq!(stage.selection(cx), [OTHER_COUNTER]);

        keys(&["l", "backspace"], window, cx);
        assert_eq!(stage.view.read(cx).scene.lines.len(), 0);

        keys(&["enter"], window, cx);
        let refusal = Refusal::new("Ask an admin.");
        let answer = Some((Action::Open, Some(Err(refusal))));
        stage.counter.action_override.replace(answer);
        keys(&["enter"], window, cx);
        assert_eq!(stage.notice(cx).as_deref(), Some("Ask an admin."));
        keys(&["escape", "escape"], window, cx);
        assert_eq!(stage.notice(cx), None);
        assert!(stage.selection(cx).is_empty());
    });
    let opened = |event: &&CanvasEvent| matches!(event, CanvasEvent::Open(_));
    let opened: Vec<_> = events.iter().filter(opened).collect();
    assert_eq!(opened, [&CanvasEvent::Open(OTHER_COUNTER)]);
}

#[gpui_kit::test]
fn from_far_away_a_press_beside_a_port_is_for_the_block(cx: &mut TestAppContext) {
    let events = stage(cx, |stage, window, cx| {
        for zoom in [0.1, 0.22, 0.4] {
            stage.view.update(cx, |view, cx| {
                view.select(None, cx);
                view.zoom_to(zoom, cx);
            });
            window.render_frame(cx);
            let from = stage.port(COUNTER, counter::OUTPUT, cx) - point(px(15. * zoom), px(0.));
            let to = stage.on(READOUT, 60. * zoom, 32. * zoom, cx);
            click(from, Modifiers::none(), window, cx);
            assert_eq!(stage.selection(cx), [COUNTER]);
            click(to, Modifiers::none(), window, cx);
            assert_eq!(stage.selection(cx), [READOUT]);

            press(from, Modifiers::none(), window, cx);
            glide(from, to, window, cx);
            release(to, window, cx);
            assert!(stage.position(COUNTER, cx).0 > 100.);
            keys(&["secondary-z"], window, cx);
            assert_eq!(stage.position(COUNTER, cx), (0., 0.));
        }
    });
    let drafted = |event: &CanvasEvent| matches!(event, CanvasEvent::Drafted(_));
    assert!(!events.iter().any(drafted));
}

#[gpui_kit::test]
fn a_block_that_is_hidden_while_selecting_stays_out_of_it(cx: &mut TestAppContext) {
    let events = stage(cx, |stage, window, cx| {
        let hide = |answer: Option<(Action, Option<Result<(), Refusal>>)>, cx: &mut App| {
            stage.readout.action_override.replace(answer);
            stage.refresh(cx);
        };
        let look = Some((Action::Look, Some(Err(Refusal::new("Not for you.")))));
        stage
            .view
            .update(cx, |view, cx| view.select(Some(READOUT), cx));
        assert!(stage.view.read(cx).read_out().contains("Readout"));
        let from = stage.on(COUNTER, 300., 150., cx);
        let to = from + point(px(20.), px(10.));
        press(from, Modifiers::shift(), window, cx);
        hide(look.clone(), cx);
        assert_eq!(stage.view.read(cx).read_out(), "");
        glide(from, to, window, cx);
        release(to, window, cx);
        assert!(stage.selection(cx).is_empty());
        keys(&["enter"], window, cx);

        // The same for a press on one of several.
        hide(None, cx);
        keys(&["secondary-a"], window, cx);
        let at = stage.on(READOUT, 60., 30., cx);
        press(at, Modifiers::none(), window, cx);
        hide(look.clone(), cx);
        release(at, window, cx);
        assert_eq!(stage.selection(cx), [COUNTER, OTHER_COUNTER]);

        // The host has not refreshed yet.
        hide(None, cx);
        stage
            .view
            .update(cx, |view, cx| view.select(Some(READOUT), cx));
        stage.readout.action_override.replace(look);
        keys(&["enter"], window, cx);
        assert_eq!(stage.notice(cx).as_deref(), Some("Not for you."));
    });
    let opened = |event: &CanvasEvent| matches!(event, CanvasEvent::Open(_));
    assert!(!events.iter().any(opened));
}

#[gpui_kit::test]
fn keys_select_any_of_the_blocks_and_move_them_together(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        stage.view.update(cx, |view, cx| {
            let place = BlockPosition { x: 800., y: 0. };
            view.update(cx, |canvas| {
                canvas.observe_block_at(FAR, counter::KIND, place)
            })
            .unwrap();
            view.select(Some(COUNTER), cx);
        });
        window.render_frame(cx);
        keys(&["shift-right"], window, cx);
        assert_eq!(stage.selection(cx), [COUNTER, READOUT]);
        let spoken = stage.view.read(cx).spoken.clone();
        assert_eq!(spoken.as_ref(), "2 blocks selected.");
        // The keys go on from the one that was taken out.
        keys(&["space"], window, cx);
        assert_eq!(stage.selection(cx), [COUNTER]);
        keys(&["shift-right"], window, cx);
        assert_eq!(stage.selection(cx), [COUNTER, FAR]);

        keys(&["alt-down"], window, cx);
        assert_eq!(stage.position(COUNTER, cx), (0., 16.));
        assert_eq!(stage.position(READOUT, cx), (400., 0.));
        assert_eq!(stage.position(FAR, cx), (800., 16.));

        keys(&["left"], window, cx);
        assert_eq!(stage.selection(cx), [READOUT]);
    });
}

#[gpui_kit::test]
fn only_a_block_that_moved_is_said_to_have_moved(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let spoken = |cx: &App| stage.view.read(cx).spoken.to_string();
        stage
            .view
            .update(cx, |view, cx| view.select(Some(COUNTER), cx));
        keys(&["alt-down"], window, cx);
        assert_eq!(spoken(cx), "Moved to 0 across, 16 down.");
        keys(&["alt-up"], window, cx);

        // The keys are at the readout, which is not selected any more.
        keys(&["shift-right", "space", "alt-down"], window, cx);
        assert_eq!(stage.selection(cx), [COUNTER]);
        assert_eq!(stage.position(COUNTER, cx), (0., 16.));
        assert_eq!(spoken(cx), "Moved to 0 across, 16 down.");

        // Nothing is selected, so nothing moves.
        stage
            .view
            .update(cx, |view, cx| view.select(Some(COUNTER), cx));
        keys(&["space", "alt-right"], window, cx);
        assert_eq!(stage.position(COUNTER, cx), (0., 16.));
        assert_eq!(spoken(cx), "0 blocks selected.");
    });
}

#[gpui_kit::test]
fn keys_reach_ports_out_of_view_and_a_nudge_keeps_the_choice(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        stage.view.update(cx, |view, cx| {
            let place = BlockPosition { x: 90_000., y: 0. };
            view.update(cx, |canvas| {
                canvas.observe_block_at(FAR, readout::KIND, place)
            })
            .unwrap();
            view.select(Some(COUNTER), cx);
        });
        window.render_frame(cx);
        let target = |cx: &App| {
            let view = stage.view.read(cx);
            let Gesture::Connect(connect) = &view.gesture else {
                return None;
            };
            connect.target.map(|tip| view.scene.endpoint(tip).block)
        };
        // The readout beside it has two ports that fit, and comes first.
        keys(&["c", "right", "right"], window, cx);
        assert_eq!(target(cx), Some(READOUT));
        keys(&["right"], window, cx);
        assert_eq!(target(cx), Some(FAR));
        let shown = stage.view.read(cx).block_bounds(FAR).unwrap();
        assert!(stage.view.read(cx).bounds.intersects(&shown));

        let nudge = |by: f32, window: &mut Window, cx: &mut App| {
            let event = MouseMoveEvent {
                position: point(px(20. + by), px(20.)),
                pressed_button: None,
                modifiers: Modifiers::none(),
            };
            window.dispatch_event(PlatformInput::MouseMove(event), cx);
            window.render_frame(cx);
        };
        nudge(0., window, cx);
        nudge(2., window, cx);
        assert_eq!(target(cx), Some(FAR));
        nudge(9., window, cx);
        assert_eq!(target(cx), None);
        keys(&["right", "enter"], window, cx);
        assert_eq!(stage.drafts(cx).len(), 1);
    });
}

#[gpui_kit::test]
fn a_block_that_breaks_or_is_unknown_leaves_the_rest_working(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        stage.readout.panic_in_overview.set(true);
        stage.view.update(cx, |view, cx| {
            let place = BlockPosition { x: 400., y: 300. };
            view.update(cx, |canvas| {
                canvas.observe_block_at(FAR, "stopwatch", place)
            })
            .unwrap();
        });
        window.render_frame(cx);
        let view = stage.view.read(cx);
        for (id, label, tone) in [
            (READOUT, readout::KIND, Tone::Danger),
            (FAR, "stopwatch", Tone::Idle),
        ] {
            let node = view.scene.node(id).unwrap();
            assert_eq!(node.visual.label, label);
            assert_eq!(node.visual.state.as_ref().unwrap().tone, tone);
            assert!(node.dots.is_empty());
        }
        assert_eq!(view.scene.node(COUNTER).unwrap().dots.len(), 2);

        click(stage.on(FAR, 60., 30., cx), Modifiers::none(), window, cx);
        keys(&["alt-right"], window, cx);
        assert_eq!(stage.position(FAR, cx), (400., 300.));
        assert!(stage.notice(cx).is_some());
        keys(&["left"], window, cx);
        assert_eq!(stage.selection(cx), [OTHER_COUNTER]);
    });
}

#[gpui_kit::test]
fn a_drag_goes_on_from_a_new_place_and_stops_when_its_block_is_gone(cx: &mut TestAppContext) {
    let events = stage(cx, |stage, window, cx| {
        let change = |cx: &mut App, change: &dyn Fn(&mut Canvas) -> Result<(), Refusal>| {
            stage
                .view
                .update(cx, |view, cx| view.update(cx, change).unwrap());
        };
        let from = stage.on(READOUT, 60., 30., cx);
        let to = from + point(px(43.), px(28.));
        press(from, Modifiers::none(), window, cx);
        glide(from, to, window, cx);
        let place = BlockPosition { x: 500., y: 150. };
        change(cx, &|canvas| canvas.place_block(READOUT, place));
        glide(from, to, window, cx);
        release(to, window, cx);
        assert_eq!(stage.position(READOUT, cx), (544., 176.));

        let from = stage.on(READOUT, 60., 30., cx);
        let to = from + point(px(43.), px(28.));
        press(from, Modifiers::none(), window, cx);
        glide(from, to, window, cx);
        change(cx, &|canvas| canvas.forget_block(READOUT));
        assert!(stage.selection(cx).is_empty());
        assert_eq!(
            stage.notice(cx).as_deref(),
            Some("This block is no longer shown.")
        );
        release(to, window, cx);
        assert!(stage.view.read(cx).block_bounds(READOUT).is_none());
    });
    let moved = |event: &&CanvasEvent| matches!(event, CanvasEvent::Moved(_));
    assert_eq!(events.iter().filter(moved).count(), 1);
}

#[gpui_kit::test]
fn only_what_shows_is_drawn(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let drawn = |window: &mut Window, cx: &mut App| {
            window.render_frame(cx);
            window.painted_quads().len()
        };
        let shown = |cx: &App| {
            let view = stage.view.read(cx);
            let area = view.camera.shown(view.viewport());
            view.scene
                .nodes
                .iter()
                .filter(|node| node.area.meets(&area))
                .count()
        };
        let before = shown(cx);
        let add = |ids: std::ops::Range<u64>, cx: &mut App| {
            stage.view.update(cx, |view, cx| {
                view.update(cx, |canvas| {
                    for id in ids {
                        let x = 5_000. + (id * 300) as f32;
                        canvas
                            .observe_block_at(
                                BlockId(id),
                                counter::KIND,
                                BlockPosition { x, y: 0. },
                            )
                            .unwrap();
                    }
                });
            });
        };
        // The first one that is out of sight brings the map, and each of the
        // others is no more than a mark on it.
        add(100..101, cx);
        let with_map = drawn(window, cx);
        add(101..400, cx);
        let marks = drawn(window, cx).saturating_sub(with_map);
        assert!(marks <= 299, "{marks} pieces for 299 blocks out of sight");
        keys(&["f"], window, cx);
        assert!(shown(cx) > before);
    });
}

#[gpui_kit::test]
fn the_selected_block_stays_in_sight_when_the_view_gets_smaller(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let whole = window.viewport_size();
        let resize = |width: Pixels, window: &mut Window, cx: &mut App| {
            window.resize(size(width, whole.height));
            window.bounds_changed(cx);
            window.render_frame(cx);
        };
        let readout = |cx: &App| stage.view.read(cx).block_bounds(READOUT).unwrap();
        let first = readout(cx);
        let narrow = first.right() - px(100.);

        // Nothing is selected, so nothing moves.
        resize(narrow, window, cx);
        assert_eq!(readout(cx), first);
        resize(whole.width, window, cx);

        let select = |cx: &mut App| {
            stage
                .view
                .update(cx, |view, cx| view.select(Some(READOUT), cx));
        };
        select(cx);
        resize(narrow, window, cx);
        assert!(readout(cx).right() <= narrow);
        assert_eq!(readout(cx).size, first.size);
        let moved = readout(cx);
        resize(narrow - px(1.), window, cx);
        resize(whole.width, window, cx);
        assert!((readout(cx).left() - moved.left()).abs() <= px(1.));

        // A drag has the block in hand, and one that was out of sight stays.
        let from = stage.on(READOUT, 60., 30., cx);
        press(from, Modifiers::none(), window, cx);
        glide(from, from + point(px(40.), px(0.)), window, cx);
        let held = readout(cx);
        resize(held.right() - px(100.), window, cx);
        assert_eq!(readout(cx), held);
        keys(&["escape"], window, cx);
        resize(whole.width, window, cx);
        select(cx);
        let away = ScrollEvent {
            position: from,
            delta: ScrollDelta::Pixels(point(whole.width * 2., px(0.))),
            ..Default::default()
        };
        window.dispatch_event(PlatformInput::Scroll(away), cx);
        window.render_frame(cx);
        let away = readout(cx);
        resize(narrow, window, cx);
        assert_eq!(readout(cx), away);
    });
}

#[gpui_kit::test]
fn a_block_is_brought_into_sight_for_the_application(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let whole = window.viewport_size();
        let reveal = |cx: &mut App| {
            stage.view.update(cx, |view, cx| view.reveal(READOUT, cx));
        };
        let readout = |cx: &App| stage.view.read(cx).block_bounds(READOUT).unwrap();
        let first = readout(cx);

        // In sight already, so nothing moves.
        reveal(cx);
        window.render_frame(cx);
        assert_eq!(readout(cx), first);

        // In the same update as what takes the room, and without selecting it.
        let narrow = first.right() - px(100.);
        reveal(cx);
        window.resize(size(narrow, whole.height));
        window.bounds_changed(cx);
        window.render_frame(cx);
        assert!(readout(cx).right() < narrow);
        assert_eq!(readout(cx).size, first.size);
        assert!(stage.selection(cx).is_empty());

        // Once is once: afterwards the canvas can be moved away from it.
        let away = ScrollEvent {
            position: readout(cx).center(),
            delta: ScrollDelta::Pixels(point(whole.width * 2., px(0.))),
            ..Default::default()
        };
        window.dispatch_event(PlatformInput::Scroll(away), cx);
        window.render_frame(cx);
        let away = readout(cx);
        assert!(away.left() > narrow);
        window.render_frame(cx);
        assert_eq!(readout(cx), away);
        reveal(cx);
        window.render_frame(cx);
        assert!(readout(cx).right() < narrow);
    });
}

#[gpui_kit::test]
fn a_port_without_a_line_shows_when_its_block_is_in_use(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let drawn = |window: &mut Window, cx: &mut App| {
            window.render_frame(cx);
            window.painted_quads().len()
        };
        let rest = drawn(window, cx);
        window.simulate_mouse_move(stage.on(COUNTER, 60., 30., cx), cx);
        let both = drawn(window, cx) - rest;
        assert!(both > 0);
        stage.refresh(cx);
        assert_eq!(drawn(window, cx), rest + both, "new data hides nothing");
        window.simulate_mouse_move(stage.port(COUNTER, counter::OUTPUT, cx), cx);
        stage.refresh(cx);
        assert!(stage.view.read(cx).hovered_port.is_some());
        window.simulate_mouse_move(stage.on(COUNTER, 300., 150., cx), cx);
        assert_eq!(drawn(window, cx), rest);

        stage.view.update(cx, |view, cx| {
            let (start, end) = points();
            view.update(cx, |canvas| canvas.observe_connection(start, end))
                .unwrap();
        });
        assert!(drawn(window, cx) > rest, "the line is visible");
        let connected = drawn(window, cx);
        window.simulate_mouse_move(stage.on(COUNTER, 60., 30., cx), cx);
        assert_eq!(
            drawn(window, cx) - connected,
            both,
            "both ports appear on hover"
        );
    });
}

#[gpui_kit::test]
fn an_unanswered_start_shows_a_disabled_port_with_a_reason(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        window.render_frame(cx);
        let at_rest = window.painted_quads().len();
        stage
            .counter
            .action_override
            .replace(Some((Action::ConnectFrom, None)));
        stage.refresh(cx);
        window.simulate_mouse_move(stage.on(COUNTER, 60., 30., cx), cx);
        window.render_frame(cx);
        assert!(window.painted_quads().len() > at_rest);

        let from = stage.port(COUNTER, counter::OUTPUT, cx);
        press(from, Modifiers::none(), window, cx);
        assert!(stage.fits(cx).is_empty());
        assert_eq!(stage.hint(cx).as_deref(), Some("Not known yet."));
        release(from, window, cx);
        assert!(stage.drafts(cx).is_empty());
    });
}

#[gpui_kit::test]
fn no_line_starts_at_a_block_that_does_not_offer_it(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let drawn = |window: &mut Window, cx: &mut App| {
            window.render_frame(cx);
            window.painted_quads().len()
        };
        let rest = drawn(window, cx);
        stage.counter.unsupported.set(Some(Action::ConnectFrom));
        stage.refresh(cx);
        // There is no point to draw from, and what is there is the block.
        let port = stage.port(COUNTER, counter::OUTPUT, cx);
        window.simulate_mouse_move(stage.on(COUNTER, 60., 30., cx), cx);
        assert_eq!(drawn(window, cx), rest);
        window.simulate_mouse_move(port, cx);
        assert_eq!(drawn(window, cx), rest);
        assert_eq!(stage.hint(cx), None);
        let near = port - point(px(4.), px(0.));
        click(near, Modifiers::none(), window, cx);
        assert_eq!(stage.selection(cx), [COUNTER]);
        keys(&["c"], window, cx);
        let words = Some("No line can start at this block.");
        assert_eq!(stage.notice(cx).as_deref(), words);

        // The end of a line stays, with its name and without a refusal.
        stage.view.update(cx, |view, cx| {
            let (start, end) = points();
            view.update(cx, |canvas| canvas.observe_connection(start, end))
                .unwrap();
            view.select(None, cx);
        });
        assert!(drawn(window, cx) > rest, "the line and both its ports");
        window.simulate_mouse_move(port + point(px(2.), px(0.)), cx);
        assert!(stage.view.read(cx).named_port().is_some());
        assert_eq!(stage.hint(cx), None);
        press(port, Modifiers::none(), window, cx);
        assert!(stage.fits(cx).is_empty());
        release(port, window, cx);

        // Another block can still draw a line to it.
        stage
            .view
            .update(cx, |view, cx| view.select(Some(READOUT), cx));
        keys(&["c", "shift-right"], window, cx);
        let view = stage.view.read(cx);
        assert!(matches!(view.gesture, Gesture::Connect(_)));
        assert!(view.named_port().is_some());
    });
}

#[gpui_kit::test]
fn a_line_starts_only_at_a_port_that_its_provider_accepts(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let start = |window: &mut Window, cx: &mut App| {
            keys(&["escape"], window, cx);
            stage
                .view
                .update(cx, |view, cx| view.select(Some(COUNTER), cx));
            keys(&["c"], window, cx);
            let view = stage.view.read(cx);
            match &view.gesture {
                Gesture::Connect(connect) => Ok(view.scene.endpoint(connect.from).port),
                _ => Err(stage.notice(cx).expect("it says why")),
            }
        };
        assert_eq!(start(window, cx).as_deref(), Ok(counter::OUTPUT));

        // The first port only has lines that are made elsewhere.
        let elsewhere = Some(Err(Refusal::new("Made elsewhere.")));
        let first = Some((counter::OUTPUT, elsewhere.clone()));
        stage.counter.port_override.replace(first);
        stage.refresh(cx);
        assert_eq!(start(window, cx).as_deref(), Ok(counter::OTHER_OUTPUT));
        // Another C finds no other port, and stays there.
        keys(&["c"], window, cx);
        let view = stage.view.read(cx);
        let Gesture::Connect(connect) = &view.gesture else {
            panic!("the line is still drawn");
        };
        let from = view.scene.endpoint(connect.from);
        assert_eq!(from.port, counter::OTHER_OUTPUT);
        keys(&["escape", "escape"], window, cx);
        let port = stage.port(COUNTER, counter::OUTPUT, cx);
        press(port - point(px(4.), px(0.)), Modifiers::none(), window, cx);
        assert!(matches!(stage.view.read(cx).gesture, Gesture::Press { .. }));
        release(port, window, cx);

        // Without any port the reason is there, or else it says so itself.
        stage.counter.port_override.take();
        stage.counter.rule_override.replace(Some(elsewhere));
        stage.refresh(cx);
        assert_eq!(start(window, cx).as_deref(), Err(&"Made elsewhere.".into()));
        stage.counter.rule_override.replace(Some(None));
        stage.refresh(cx);
        let words = "No line can start at this block.";
        assert_eq!(start(window, cx).as_deref(), Err(&words.into()));
    });
}

#[gpui_kit::test]
fn no_line_starts_at_a_full_port(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let full = "This port has reached its connection limit.";
        let from = |cx: &App| {
            let view = stage.view.read(cx);
            match &view.gesture {
                Gesture::Connect(connect) => Some(view.scene.endpoint(connect.from).port),
                _ => None,
            }
        };
        stage
            .view
            .update(cx, |view, cx| view.select(Some(READOUT), cx));
        keys(&["c"], window, cx);
        assert_eq!(from(cx).as_deref(), Some(readout::INPUT));

        // The port gets its only line while another one is drawn from it.
        stage.view.update(cx, |view, cx| {
            view.update(cx, |canvas| {
                let start = endpoint(COUNTER, counter::OUTPUT);
                let end = endpoint(READOUT, readout::INPUT);
                canvas.observe_connection(start, end).unwrap();
            });
        });
        assert_eq!(from(cx), None);
        assert_eq!(stage.notice(cx).as_deref(), Some(full));

        for _ in 0..2 {
            keys(&["c"], window, cx);
            assert_eq!(from(cx).as_deref(), Some(readout::MULTIPLE_INPUT));
        }
        keys(&["escape"], window, cx);

        // The pointer says why at once.
        let at = stage.port(READOUT, readout::INPUT, cx);
        glide(at - point(px(60.), px(0.)), at, window, cx);
        assert_eq!(stage.hint(cx).as_deref(), Some(full));
        press(at, Modifiers::none(), window, cx);
        assert_eq!(from(cx), None);
        assert_eq!(stage.hint(cx).as_deref(), Some(full));
        release(at, window, cx);

        // The menu has it for as long as one port is free.
        let line = |cx: &App| {
            let mut entries = stage.menu(cx).into_iter();
            entries.find(|entry| entry.starts_with("Draw a line"))
        };
        keys(&["m"], window, cx);
        assert_eq!(line(cx).as_deref(), Some("Draw a line"));
        let elsewhere = Some(Err(Refusal::new("Made elsewhere.")));
        let other = Some((readout::MULTIPLE_INPUT, elsewhere));
        stage.readout.port_override.replace(other);
        stage.refresh(cx);
        assert_eq!(line(cx), Some(format!("Draw a line: {full}")));
    });
}

#[gpui_kit::test]
fn indicators_are_drawn_one_by_one_until_there_are_too_many(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        stage.readout.warning.set(true);
        let mut drawn = |indicators| {
            stage.readout.indicators.set(indicators);
            stage.refresh(cx);
            window.render_frame(cx);
            window.painted_quads().len()
        };
        let none = drawn(0);
        let one = drawn(1) - none;
        assert!(one > 0);
        assert_eq!(drawn(3), none + 3 * one);
        assert_eq!(drawn(8), none + 8 * one);
        assert_eq!(drawn(9), none);
    });
}

#[gpui_kit::test]
fn the_view_glides_unless_less_motion_is_wanted(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let zoom = |cx: &App| stage.view.read(cx).camera.zoom;
        let before = zoom(cx);
        keys(&["secondary-="], window, cx);
        assert_eq!(zoom(cx), before * 1.25);
        cx.set_reduce_motion(false);
        keys(&["secondary--"], window, cx);
        assert!(zoom(cx) > before, "still on its way");
    });
}

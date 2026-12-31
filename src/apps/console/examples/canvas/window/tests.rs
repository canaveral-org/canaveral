use canaveral_console::canvas::Zoom;
use gpui_kit::{KeyDownEvent, Keystroke, TestAppContext, test::TestWindowExt as _};

use super::*;

#[test]
fn frame_summary_reports_median_and_nearest_ranks() {
    let mut samples = (1..=100)
        .rev()
        .map(Duration::from_millis)
        .collect::<Vec<_>>();
    assert_eq!(
        summary(&mut samples, Some(Duration::from_millis(60))),
        "19.8 frames per second, 100 frames, median 50.50 ms, p95 95.00 ms, p99 99.00 ms, worst 100.00 ms, over 1.5 intervals at maximum refresh 10.0% (10/100), over 25 ms 75.0% (75/100)"
    );
    assert!(summary(&mut samples, None).contains("maximum refresh n/a"));
    assert_eq!(summary(&mut [], None), "No frame intervals");
}

#[test]
fn refresh_jitter_and_variable_rate_have_separate_deadlines() {
    let mut jitter = [16_600, 16_900, 17_200, 25_000, 25_020, 33_367].map(Duration::from_micros);
    let at_5994 = summary(&mut jitter, Some(Duration::from_secs_f64(1. / 59.94)));
    assert!(at_5994.contains("maximum refresh 16.7% (1/6)"));
    assert!(at_5994.ends_with("over 25 ms 33.3% (2/6)"));

    let mut variable = [8_300, 8_500, 16_700, 17_200].map(Duration::from_micros);
    let at_120 = summary(&mut variable, Some(Duration::from_secs_f64(1. / 120.)));
    assert!(at_120.contains("maximum refresh 50.0% (2/4)"));
    assert!(at_120.ends_with("over 25 ms 0.0% (0/4)"));
}

#[test]
fn exit_status_reports_errors_before_shutdown() {
    let mut stderr = Vec::new();
    assert_eq!(exit_status(Ok(()), &mut stderr), 0);
    assert!(stderr.is_empty());
    assert_eq!(
        exit_status(Err(io::Error::other("window closed").into()), &mut stderr),
        1
    );
    assert_eq!(stderr, b"Canvas measurement failed: window closed\n");
}

#[test]
fn sixty_frames_per_second_needs_the_average_and_the_deadline() {
    let every = |micros: u64, frames: usize| vec![Duration::from_micros(micros); frames];
    assert!(holds_60(&every(16_683, 150)));
    assert!(holds_60(&every(8_333, 300)));
    // No frame of these is after more than 25 ms.
    assert!(!holds_60(&every(20_000, 125)));
    assert!(!holds_60(&every(25_000, 100)));
    // The average hides a stall, so a few late frames are enough to fail.
    let stalled = [every(8_333, 290), every(40_000, 10)].concat();
    assert!(rate(&stalled) >= 59.);
    assert!(!holds_60(&stalled));
    // One late frame in a hundred may be, but not a stop of a second.
    let once = |micros| [every(8_333, 180), every(micros, 1)].concat();
    assert!(holds_60(&once(30_000)));
    assert!(rate(&once(1_000_000)) >= 59.);
    assert!(!holds_60(&once(1_000_000)));
    assert!(!holds_60(&[]));
}

fn nudge() -> PlatformInput {
    PlatformInput::MouseMove(MouseMoveEvent {
        position: point(px(20.), px(20.)),
        pressed_button: None,
        modifiers: Modifiers::none(),
    })
}

/// Plays the script, and calls `between` after each frame. Returns the phases
/// that it finished.
fn play(
    cx: &mut TestAppContext,
    mut between: impl FnMut(&Script, &CanvasView, &mut Vec<PlatformInput>),
) -> Result<Script> {
    cx.update(kit::init);
    let window = cx.add_window(|window, cx| Stage::new(window, cx));
    cx.simulate_window_resize(window.into(), size(px(WIDTH), px(HEIGHT)));
    // What a person does before the warm-up counts, except where the pointer is.
    let stage = window.root(cx).unwrap();
    cx.update_window(window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.dispatch_event(nudge(), cx);
        stage.read(cx).input.check().unwrap();
        stage.read(cx).input.running.set(true);
    })
    .unwrap();
    cx.update_window(window.into(), |_, window, cx| {
        let started = Instant::now();
        let (view, input) = {
            let stage = stage.read(cx);
            (stage.view.clone(), stage.input.clone())
        };
        let mut script = Script::new(&view, input, started, window, cx);
        for step in 1.. {
            let now = started + Duration::from_millis(step * 100);
            if !script.tick(&view, now, window, cx)? {
                break;
            }
            window.render_frame(cx);
            let mut events = Vec::new();
            between(&script, view.read(cx), &mut events);
            for event in events {
                window.dispatch_event(event, cx);
            }
        }
        Ok(script)
    })
    .unwrap()
}

#[gpui_kit::test]
fn the_window_script_drives_all_four_phases_through_gpui_input(cx: &mut TestAppContext) {
    let sample = crate::samples::many(BLOCKS, LINES).canvas;
    assert_eq!(
        sample.display_nodes(Zoom::Overview).count(),
        BLOCKS as usize
    );
    assert_eq!(sample.visible_connections().count(), LINES as usize);
    let mut origin = None;
    let (mut panned, mut zoomed_in, mut zoomed_out) = (false, false, false);
    let script = play(cx, |script, view, _| {
        let block = block(view, COUNTER);
        if script.phase == 0 {
            panned |= *origin.get_or_insert(block.origin) != block.origin;
        } else if script.phase == 1 {
            zoomed_in |= block.size.width > px(BLOCK_WIDTH);
            zoomed_out |= zoomed_in && block.size.width < px(BLOCK_WIDTH);
        }
    })
    .unwrap();
    assert_eq!(script.phase, PHASES.len());
    assert!(panned && zoomed_in && zoomed_out);
    assert!(script.times.iter().all(|times| !times.is_empty()));
    script.report().unwrap();
}

/// A nudge of the real mouse has no button, so the canvas lets the block go.
#[gpui_kit::test]
fn a_person_who_uses_the_window_stops_the_measurement(cx: &mut TestAppContext) {
    let position = point(px(20.), px(20.));
    let pinch = PlatformInput::Pinch(PinchEvent {
        position,
        delta: 0.01,
        modifiers: Modifiers::none(),
        phase: TouchPhase::Moved,
    });
    let scroll = PlatformInput::Scroll(ScrollEvent {
        position,
        delta: ScrollDelta::Pixels(point(px(0.), px(1.))),
        ..Default::default()
    });
    let press = PlatformInput::MouseDown(MouseDownEvent {
        position,
        button: MouseButton::Right,
        modifiers: Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    });
    let select_all = PlatformInput::KeyDown(KeyDownEvent {
        keystroke: Keystroke::parse("cmd-a").unwrap(),
        is_held: false,
        prefer_character_input: false,
    });
    for (phase, event) in [
        (2, nudge()),
        (0, pinch),
        (1, scroll),
        (3, press),
        (3, select_all),
    ] {
        let error = play(cx, |script, _, events| {
            if script.phase == phase && script.progress > 0.5 {
                events.push(event.clone());
            }
        })
        .err()
        .unwrap();
        assert!(
            error.to_string().ends_with("and run this again."),
            "{event:?}: {error}"
        );
    }
}

#[gpui_kit::test]
fn a_script_that_ends_elsewhere_prints_no_numbers(cx: &mut TestAppContext) {
    for phase in 0..PHASES.len() {
        let error = play(cx, |script, _, events| {
            // Marked as the script's own, so only the end can tell.
            script.input.scripted.set(script.phase == phase);
            if script.phase == phase && script.progress > 0.4 && script.progress < 0.6 {
                events.push(match script.motion {
                    Motion::Drag { from, .. } | Motion::Line { from, .. } => {
                        PlatformInput::MouseMove(MouseMoveEvent {
                            position: from,
                            pressed_button: None,
                            modifiers: Modifiers::none(),
                        })
                    }
                    Motion::Pan { at, .. } | Motion::Zoom { anchor: at, .. } => {
                        PlatformInput::Pinch(PinchEvent {
                            position: at,
                            delta: 0.2,
                            modifiers: Modifiers::none(),
                            phase: TouchPhase::Moved,
                        })
                    }
                });
            }
        })
        .err()
        .unwrap();
        assert_eq!(
            error.to_string(),
            format!(
                "The script did not end where it should: {}.",
                PHASES[phase].0
            )
        );
    }
}

//! How long the frames of a large canvas take, without a window. Run it in
//! release mode: a frame has 16.7 ms at 60 frames per second.

use std::time::{Duration, Instant};

use canaveral_console::{canvas::BlockId, model::palette::Appearance};
use gpui_kit::{
    App, Focusable as _, Modifiers, PinchEvent, PlatformInput, Result, ScrollDelta, ScrollEvent,
    TouchPhase, Window, point, px, test::TestWindowExt as _,
};

use crate::{render, samples};

const BLOCKS: u64 = 500;
const LINES: u64 = 1_000;
const FRAMES: usize = 240;
const SIZE: (u16, u16) = (1728, 1080);

pub(crate) fn run() -> Result<()> {
    if cfg!(debug_assertions) {
        println!("This is not a release build, so the times say little.");
    }
    println!(
        "{BLOCKS} blocks, {LINES} lines, {}x{} points at 2 pixels each",
        SIZE.0, SIZE.1
    );
    let middle = point(px(f32::from(SIZE.0) / 2.), px(f32::from(SIZE.1) / 2.));
    let pinch = move |delta: f32| {
        PlatformInput::Pinch(PinchEvent {
            position: middle,
            delta,
            modifiers: Modifiers::none(),
            phase: TouchPhase::Moved,
        })
    };
    let pan = move |step: usize| {
        let by = if step % 80 < 40 { 9. } else { -9. };
        PlatformInput::Scroll(ScrollEvent {
            position: middle,
            delta: ScrollDelta::Pixels(point(px(by), px(by * 0.6))),
            ..Default::default()
        })
    };
    // In and out over the whole range.
    let zoom = move |step: usize| pinch(if step % 160 < 80 { 0.035 } else { -0.0338 });

    measure("Nothing on the canvas", 0, 1., pan)?;
    measure("Pan, everything in view", BLOCKS, 1., pan)?;
    measure("Pan at 60%", BLOCKS, 0.6, pan)?;
    measure("Pan at 100%", BLOCKS, 1.0001, pan)?;
    measure("Zoom from all to close", BLOCKS, 1., zoom)?;
    changes()
}

/// `closer` is the zoom to start at, or 1 to start with everything in view.
fn measure(
    name: &str,
    blocks: u64,
    closer: f32,
    input: impl Fn(usize) -> PlatformInput,
) -> Result<()> {
    let sample = samples::many(blocks, blocks * LINES / BLOCKS);
    let (mut cx, window, view) = render::open(sample, Appearance::Light, SIZE)?;
    cx.simulate_window_scale_factor_change(window, 2.);
    cx.update_window(window, |_, _, cx| {
        if closer != 1. {
            view.update(cx, |view, cx| view.zoom_to(closer, cx));
        }
    })?;
    let mut work = Vec::with_capacity(FRAMES);
    let mut whole = Vec::with_capacity(FRAMES / 8);
    for step in 0..FRAMES {
        let start = Instant::now();
        cx.update_window(window, |_, window, cx| frame(input(step), window, cx))?;
        // The first frames shape the text and make the glyphs.
        if step >= 8 {
            work.push(start.elapsed());
        }
        // Reading the picture back is not part of a real frame, so this is
        // more than the graphics take.
        if step % 8 == 0 {
            let start = Instant::now();
            cx.capture_screenshot(window)?;
            whole.push(start.elapsed());
        }
    }
    println!(
        "{name:<26} input to scene: {}   drawn and read back: {}",
        spread(&mut work),
        spread(&mut whole)
    );
    Ok(())
}

/// What costs more than a frame of moving around: a new scene, and asking
/// every port in view whether a line may end there.
fn changes() -> Result<()> {
    let sample = samples::many(BLOCKS, LINES);
    let (mut cx, window, view) = render::open(sample, Appearance::Light, SIZE)?;
    let (mut refreshed, mut asked) = (Vec::new(), Vec::new());
    for _ in 0..40 {
        let start = Instant::now();
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| view.refresh(cx));
            window.render_frame(cx);
        })?;
        refreshed.push(start.elapsed());
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| view.select(Some(BlockId(0)), cx));
            window.focus(&view.focus_handle(cx), cx);
            window.render_frame(cx);
            let start = Instant::now();
            window.press("c", cx);
            window.render_frame(cx);
            asked.push(start.elapsed());
            window.press("escape", cx);
        })?;
    }
    println!("{:<26} {}", "Every answer changes", spread(&mut refreshed));
    println!("{:<26} {}", "Start a line, all in view", spread(&mut asked));
    Ok(())
}

fn frame(event: PlatformInput, window: &mut Window, cx: &mut App) {
    window.dispatch_event(event, cx);
    window.render_frame(cx);
}

fn spread(times: &mut [Duration]) -> String {
    times.sort();
    let at = |share: f64| times[((times.len() - 1) as f64 * share) as usize].as_secs_f64() * 1e3;
    format!(
        "median {:.1} ms, 95% {:.1} ms, worst {:.1} ms",
        at(0.5),
        at(0.95),
        at(1.)
    )
}

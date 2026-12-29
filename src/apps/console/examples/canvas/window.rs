//! Times a fixed interaction script in a native window using GPUI's frame clock.

use std::{
    cell::Cell,
    io::{self, Write as _},
    process,
    rc::Rc,
    time::{Duration, Instant},
};

use canaveral_console::{
    canvas::{BlockId, BlockPosition, CanvasView, ConnectionState},
    kit,
};
use gpui_kit::{
    point, px, size, App, AppContext as _, Bounds, Entity, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels, PlatformInput, Point, Result, ScrollDelta,
    ScrollEvent, TitlebarOptions, TouchPhase, Window, WindowBounds, WindowOptions,
};

const BLOCKS: u64 = 500;
const LINES: u64 = 1_000;
// An adjacent pair near the middle of the sample grid.
const COUNTER: BlockId = BlockId(120);
const READOUT: BlockId = BlockId(COUNTER.0 + BLOCKS / 2);
const BLOCK_WIDTH: f32 = 240.;
const FIRST_PORT_Y: f32 = 28.;
const WIDTH: f32 = 1280.;
const HEIGHT: f32 = 800.;
const PHASES: [(&str, f32); 4] = [
    ("Pan", 3.),
    ("Zoom in and out", 4.),
    ("Drag a block", 2.5),
    ("Draw a line", 2.5),
];

type PointInWindow = Point<Pixels>;
const WARM_UP: Duration = Duration::from_millis(750);
const TARGET_DEADLINE: Duration = Duration::from_millis(25);

fn exit_status(result: Result<()>, stderr: &mut impl io::Write) -> i32 {
    match result {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(stderr, "Canvas measurement failed: {error:#}");
            1
        }
    }
}

fn finish(result: Result<()>) -> ! {
    let result = result.and_then(|()| Ok(io::stdout().flush()?));
    process::exit(exit_status(result, &mut io::stderr().lock()));
}

fn failed(message: &str) -> ! {
    finish(Err(io::Error::other(message).into()));
}

pub fn run() -> ! {
    if cfg!(debug_assertions) {
        eprintln!("Debug build. Run with --release to measure performance.");
    }
    gpui_kit::application().with_assets(kit::Assets).run(|cx| {
        kit::init(cx);
        cx.on_window_closed(|_, _| {
            failed("The canvas window closed before the measurement finished.");
        })
        .detach();
        cx.on_app_quit(|_| -> std::future::Ready<()> {
            failed("The application quit before the measurement finished.");
        })
        .detach();
        let wanted = size(px(WIDTH), px(HEIGHT));
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, wanted, cx)),
            titlebar: Some(TitlebarOptions {
                title: Some("Canvas measurement".into()),
                ..Default::default()
            }),
            inactive_frame_interval: None,
            low_power_frame_interval: None,
            thermal_frame_interval: None,
            is_resizable: false,
            ..Default::default()
        };
        let open = gpui_kit::open_window(options, cx, |window, cx| {
            let sample = crate::samples::many(BLOCKS, LINES);
            cx.new(|cx| CanvasView::new(sample.canvas, window, cx))
        });
        let started = Rc::new(Cell::new(false));
        let watchdog_started = started.clone();
        cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_secs(5)).await;
            if !watchdog_started.get() {
                failed("The canvas window did not become visible and draw a frame.");
            }
            cx.background_executor()
                .timer(Duration::from_secs(15))
                .await;
            failed("The canvas window stopped delivering frame callbacks.");
        })
        .detach();
        cx.spawn(async move |cx| {
            let opened = match open.await {
                Ok((window, view)) => window.update(cx, |_, window, _| {
                    wait_until_drawn(view, window, started);
                }),
                Err(error) => Err(error),
            };
            if let Err(error) = opened {
                finish(Err(error));
            }
        })
        .detach();
        cx.activate(true);
    });
    failed("The application quit before the measurement finished.");
}

fn wait_until_drawn(view: Entity<CanvasView>, window: &Window, started: Rc<Cell<bool>>) {
    window.on_next_frame(move |window, cx| {
        // The first paint fits the scene. The starting camera is at 100%.
        if !window.is_visible() || block(view.read(cx), COUNTER).size.width >= px(BLOCK_WIDTH) {
            wait_until_drawn(view, window, started);
            return;
        }
        let viewport = window.viewport_size();
        if viewport != size(px(WIDTH), px(HEIGHT)) {
            failed(&format!(
                "The canvas viewport is {viewport:?}. The measurement needs 1280×800 points."
            ));
        }
        started.set(true);
        window
            .observe_window_visibility(|visibility, _, _| {
                if !visibility.is_visible() {
                    failed("The canvas window became hidden during the measurement.");
                }
            })
            .detach();
        let motion = Motion::for_phase(0, view.read(cx), window);
        warm_up(view, window, Instant::now(), motion, 0.);
    });
}

fn warm_up(
    view: Entity<CanvasView>,
    window: &Window,
    began: Instant,
    motion: Motion,
    progress: f32,
) {
    window.on_next_frame(move |window, cx| {
        let now = Instant::now();
        if progress == 1. {
            let script = Script::new(&view, now, window, cx);
            next_frame(view, window, script);
        } else {
            let next = ((now - began).as_secs_f32() / WARM_UP.as_secs_f32()).min(1.);
            motion.advance(progress, next, window, cx);
            warm_up(view, window, began, motion, next);
        }
    });
}

fn next_frame(view: Entity<CanvasView>, window: &Window, mut script: Script) {
    window.on_next_frame(move |window, cx| {
        if !window.is_visible() {
            failed("The canvas window became hidden during the measurement.");
        }
        if script.tick(&view, Instant::now(), window, cx) {
            next_frame(view, window, script);
        } else {
            finish(script.report(view.read(cx)));
        }
    });
}

struct Script {
    phase: usize,
    motion: Motion,
    began: Instant,
    last: Instant,
    progress: f32,
    times: [Vec<Duration>; PHASES.len()],
    refresh: Option<Duration>,
    original_position: Option<BlockPosition>,
}

impl Script {
    fn new(view: &Entity<CanvasView>, now: Instant, window: &mut Window, cx: &mut App) -> Self {
        let motion = Motion::for_phase(0, view.read(cx), window);
        motion.begin(window, cx);
        Self {
            phase: 0,
            motion,
            began: now,
            last: now,
            progress: 0.,
            times: std::array::from_fn(|_| Vec::new()),
            refresh: window.refresh_interval(cx),
            original_position: view.read(cx).canvas().block_position(COUNTER),
        }
    }

    /// The timestamp belongs to the callback after the preceding input.
    fn tick(
        &mut self,
        view: &Entity<CanvasView>,
        now: Instant,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if self.refresh != window.refresh_interval(cx) {
            self.refresh = None;
        }
        if now > self.last {
            self.times[self.phase].push(now - self.last);
        }
        self.last = now;
        if self.progress == 1. {
            self.phase += 1;
            if self.phase == PHASES.len() {
                return false;
            }
            self.motion = Motion::for_phase(self.phase, view.read(cx), window);
            self.motion.begin(window, cx);
            self.began = now;
            self.progress = 0.;
        } else {
            let progress = ((now - self.began).as_secs_f32() / PHASES[self.phase].1).min(1.);
            self.motion.advance(self.progress, progress, window, cx);
            self.progress = progress;
        }
        true
    }

    fn verify(&self, view: &CanvasView) -> Result<()> {
        let canvas = view.canvas();
        let moved = canvas.block_position(COUNTER) != self.original_position;
        let draft = canvas.visible_connections().any(|(_, line)| {
            line.state == ConnectionState::Draft
                && line.start.block == COUNTER
                && line.end.block == READOUT
        });
        if !moved || !draft {
            return Err(std::io::Error::other(
                "The scripted block drag or line draw did not complete.",
            )
            .into());
        }
        Ok(())
    }

    fn report(mut self, view: &CanvasView) -> Result<()> {
        self.verify(view)?;
        if self.times.iter().any(Vec::is_empty) {
            return Err(std::io::Error::other(
                "The canvas window did not deliver frame intervals for every phase.",
            )
            .into());
        }
        println!("{BLOCKS} blocks, {LINES} lines, 1280×800 points.");
        println!("Timing uses GPUI callbacks before drawing and cannot detect a frame drawn without being shown.");
        match self.refresh {
            Some(refresh) => println!(
                "Maximum display refresh: {:.2} Hz",
                1. / refresh.as_secs_f64()
            ),
            None => println!("Maximum display refresh unavailable or changed during the run."),
        }
        for ((phase, _), times) in PHASES.iter().zip(&mut self.times) {
            println!("{phase}: {}", summary(times, self.refresh));
        }
        Ok(())
    }
}

enum Motion {
    Pan(PointInWindow),
    Zoom {
        anchor: PointInWindow,
        initial: f32,
    },
    Pointer {
        from: PointInWindow,
        to: PointInWindow,
    },
}

impl Motion {
    fn for_phase(phase: usize, view: &CanvasView, window: &Window) -> Self {
        let counter = block(view, COUNTER);
        let readout = block(view, READOUT);
        let zoom = counter.size.width.as_f32() / BLOCK_WIDTH;
        match phase {
            0 => {
                let viewport = window.viewport_size();
                Self::Pan(point(viewport.width / 2., viewport.height / 2.))
            }
            1 => Self::Zoom {
                anchor: (counter.center() + readout.center()) / 2.,
                initial: zoom,
            },
            2 => Self::Pointer {
                from: counter.center(),
                to: counter.center() + point(px(-30.), px(62.)),
            },
            3 => {
                let y = px(FIRST_PORT_Y * zoom);
                Self::Pointer {
                    from: point(counter.right(), counter.top() + y),
                    to: point(readout.left(), readout.top() + y),
                }
            }
            _ => unreachable!("a script phase"),
        }
    }

    fn begin(&self, window: &mut Window, cx: &mut App) {
        if let Self::Pointer { from, .. } = *self {
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: from,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
        } else {
            self.advance(0., 0., window, cx);
        }
    }

    fn advance(&self, previous: f32, step: f32, window: &mut Window, cx: &mut App) {
        let event = match *self {
            Self::Pan(position) => {
                let travel = |step: f32| (step * std::f32::consts::TAU).sin();
                let by = travel(step) - travel(previous);
                PlatformInput::Scroll(ScrollEvent {
                    position,
                    delta: ScrollDelta::Pixels(point(px(130. * by), px(70. * by))),
                    ..Default::default()
                })
            }
            Self::Zoom { anchor, initial } => {
                let zoom = |step: f32| {
                    if step <= 0.6 {
                        initial * (1.2 / initial).powf(step / 0.6)
                    } else {
                        1.2 * (0.7_f32 / 1.2).powf((step - 0.6) / 0.4)
                    }
                };
                PlatformInput::Pinch(PinchEvent {
                    position: anchor,
                    delta: zoom(step) / zoom(previous) - 1.,
                    modifiers: Modifiers::none(),
                    phase: TouchPhase::Moved,
                })
            }
            Self::Pointer { from, to } => PlatformInput::MouseMove(MouseMoveEvent {
                position: from + (to - from) * step,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::none(),
            }),
        };
        window.dispatch_event(event, cx);
        if let (Self::Pointer { to, .. }, true) = (self, step == 1.) {
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position: *to,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                }),
                cx,
            );
        }
    }
}

fn block(view: &CanvasView, id: BlockId) -> Bounds<Pixels> {
    view.block_bounds(id)
        .expect("a block in the measurement sample")
}

fn summary(times: &mut [Duration], refresh: Option<Duration>) -> String {
    if times.is_empty() {
        return "No frame intervals".into();
    }
    times.sort_unstable();
    let frames = times.len();
    let ms = |index: usize| times[index].as_secs_f64() * 1_000.;
    let median = (ms((frames - 1) / 2) + ms(frames / 2)) / 2.;
    let at = |percent: usize| ms((frames * percent).div_ceil(100) - 1);
    let late = |interval: Duration| {
        let count = times.iter().filter(|&&time| time > interval).count();
        format!(
            "{:.1}% ({count}/{frames})",
            count as f64 * 100. / frames as f64
        )
    };
    let missed_refresh =
        refresh.map_or_else(|| "n/a".into(), |interval| late(interval.mul_f64(1.5)));
    format!(
        "{frames} frames, median {median:.2} ms, p95 {:.2} ms, p99 {:.2} ms, worst {:.2} ms, over 1.5 intervals at maximum refresh {missed_refresh}, over 25 ms (60 fps) {}",
        at(95), at(99), at(100), late(TARGET_DEADLINE),
    )
}

#[cfg(test)]
mod tests;

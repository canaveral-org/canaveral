//! Times a fixed interaction script in a native window using GPUI's frame clock.

use std::{
    cell::Cell,
    io::{self, Write as _},
    process,
    rc::Rc,
    time::{Duration, Instant},
};

use canaveral_console::{
    canvas::{BlockId, CanvasView, ConnectionState},
    kit,
};
use gpui_kit::{
    App, AppContext as _, Bounds, Context, Entity, FileDropEvent, IntoElement, Modifiers,
    MouseButton, MouseDownEvent, MouseEvent, MouseExitEvent, MouseMoveEvent, MousePressureEvent,
    MouseUpEvent, ParentElement as _, PinchEvent, Pixels, PlatformInput, Point, Render, Result,
    ScrollDelta, ScrollEvent, Styled as _, TitlebarOptions, TouchPhase, Window, WindowBounds,
    WindowOptions, canvas, div, point, px, size,
};

const BLOCKS: u64 = 500;
const LINES: u64 = 1_000;
// An adjacent pair near the middle of the sample grid.
const COUNTER: BlockId = BlockId(120);
const READOUT: BlockId = BlockId(COUNTER.0 + BLOCKS / 2);
const BLOCK_WIDTH: f32 = kit::measure::CANVAS_BLOCK;
const FIRST_PORT_Y: f32 = kit::measure::CANVAS_GRID * 2.;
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
/// A person sees one frame that takes longer than this as a stop.
const STALL: Duration = Duration::from_millis(100);
/// The zoom that the script ends at.
const LAST_ZOOM: f32 = 0.7;

/// Tells the events of the script from those of a person. One of those can end
/// the drag halfway, select every block or look at another part, and then the
/// numbers are about something else.
#[derive(Default)]
struct Input {
    scripted: Cell<bool>,
    disturbed: Cell<bool>,
    /// Since the warm-up began. A pointer that comes to rest before it changes
    /// nothing on the canvas.
    running: Cell<bool>,
}

impl Input {
    fn send(&self, event: PlatformInput, window: &mut Window, cx: &mut App) {
        self.scripted.set(true);
        window.dispatch_event(event, cx);
        self.scripted.set(false);
    }

    fn watch<E: MouseEvent>(self: &Rc<Self>, only_running: bool, window: &mut Window) {
        let input = self.clone();
        window.on_mouse_event(move |_: &E, _, _, _| {
            if !input.scripted.get() && (input.running.get() || !only_running) {
                input.disturbed.set(true);
            }
        });
    }

    fn check(&self) -> Result<()> {
        if self.disturbed.get() {
            return Err(io::Error::other(
                "The mouse, trackpad or keyboard was used. Leave them alone for 15 seconds and run this again.",
            )
            .into());
        }
        Ok(())
    }
}

/// The canvas, and what listens for events before it does.
struct Stage {
    view: Entity<CanvasView>,
    input: Rc<Input>,
}

impl Stage {
    fn new(window: &mut Window, cx: &mut App) -> Self {
        let sample = crate::samples::many(BLOCKS, LINES);
        let input = Rc::<Input>::default();
        let pressed = input.clone();
        cx.intercept_keystrokes(move |_, _, _| pressed.disturbed.set(true))
            .detach();
        Self {
            view: cx.new(|cx| CanvasView::new(sample.canvas, window, cx)),
            input,
        }
    }
}

impl Render for Stage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let input = self.input.clone();
        let listen = move |_, (), window: &mut Window, _: &mut App| {
            input.watch::<MouseMoveEvent>(true, window);
            input.watch::<MouseExitEvent>(true, window);
            input.watch::<MouseDownEvent>(false, window);
            input.watch::<MouseUpEvent>(false, window);
            input.watch::<MousePressureEvent>(false, window);
            input.watch::<ScrollEvent>(false, window);
            input.watch::<PinchEvent>(false, window);
            input.watch::<FileDropEvent>(false, window);
        };
        div()
            .size_full()
            .child(canvas(|_, _, _| (), listen).absolute())
            .child(self.view.clone())
    }
}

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

pub(crate) fn run() -> ! {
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
            let stage = Stage::new(window, cx);
            cx.new(|_| stage)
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
                Ok((window, stage)) => window.update(cx, |_, window, cx| {
                    let stage = stage.read(cx);
                    wait_until_drawn(stage.view.clone(), stage.input.clone(), window, started);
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

fn wait_until_drawn(
    view: Entity<CanvasView>,
    input: Rc<Input>,
    window: &Window,
    started: Rc<Cell<bool>>,
) {
    window.on_next_frame(move |window, cx| {
        // The first paint fits the scene. The starting camera is at 100%.
        if !window.is_visible() || block(view.read(cx), COUNTER).size.width >= px(BLOCK_WIDTH) {
            wait_until_drawn(view, input, window, started);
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
        input.running.set(true);
        let motion = Motion::for_phase(0, view.read(cx), window);
        warm_up(view, input, window, Instant::now(), motion, 0.);
    });
}

fn warm_up(
    view: Entity<CanvasView>,
    input: Rc<Input>,
    window: &Window,
    began: Instant,
    motion: Motion,
    progress: f32,
) {
    window.on_next_frame(move |window, cx| {
        let now = Instant::now();
        if progress == 1. {
            let script = Script::new(&view, input, now, window, cx);
            next_frame(view, window, script);
        } else {
            let next = ((now - began).as_secs_f32() / WARM_UP.as_secs_f32()).min(1.);
            motion.advance(progress, next, &input, window, cx);
            warm_up(view, input, window, began, motion, next);
        }
    });
}

fn next_frame(view: Entity<CanvasView>, window: &Window, mut script: Script) {
    window.on_next_frame(move |window, cx| {
        if !window.is_visible() {
            failed("The canvas window became hidden during the measurement.");
        }
        match script.tick(&view, Instant::now(), window, cx) {
            Ok(true) => next_frame(view, window, script),
            Ok(false) => finish(script.report()),
            Err(error) => finish(Err(error)),
        }
    });
}

struct Script {
    input: Rc<Input>,
    phase: usize,
    motion: Motion,
    began: Instant,
    last: Instant,
    progress: f32,
    times: [Vec<Duration>; PHASES.len()],
    refresh: Option<Duration>,
}

impl Script {
    fn new(
        view: &Entity<CanvasView>,
        input: Rc<Input>,
        now: Instant,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let motion = Motion::for_phase(0, view.read(cx), window);
        motion.begin(&input, window, cx);
        Self {
            input,
            phase: 0,
            motion,
            began: now,
            last: now,
            progress: 0.,
            times: std::array::from_fn(|_| Vec::new()),
            refresh: window.refresh_interval(cx),
        }
    }

    /// The timestamp belongs to the callback after the preceding input. Says
    /// whether the script goes on.
    fn tick(
        &mut self,
        view: &Entity<CanvasView>,
        now: Instant,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<bool> {
        self.input.check()?;
        if self.refresh != window.refresh_interval(cx) {
            self.refresh = None;
        }
        if now > self.last {
            self.times[self.phase].push(now - self.last);
        }
        self.last = now;
        if self.progress == 1. {
            if !self.motion.arrived(view.read(cx)) {
                let (phase, _) = PHASES[self.phase];
                return Err(io::Error::other(format!(
                    "The script did not end where it should: {phase}."
                ))
                .into());
            }
            self.phase += 1;
            if self.phase == PHASES.len() {
                return Ok(false);
            }
            self.motion = Motion::for_phase(self.phase, view.read(cx), window);
            self.motion.begin(&self.input, window, cx);
            self.began = now;
            self.progress = 0.;
        } else {
            let progress = ((now - self.began).as_secs_f32() / PHASES[self.phase].1).min(1.);
            self.motion
                .advance(self.progress, progress, &self.input, window, cx);
            self.progress = progress;
        }
        Ok(true)
    }

    fn report(mut self) -> Result<()> {
        if self.times.iter().any(Vec::is_empty) {
            return Err(std::io::Error::other(
                "The canvas window did not deliver frame intervals for every phase.",
            )
            .into());
        }
        println!("{BLOCKS} blocks, {LINES} lines, 1280×800 points.");
        println!(
            "Timing uses GPUI callbacks before drawing and cannot detect a frame drawn without being shown."
        );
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
        println!(
            "60 frames per second in every part: {}. That is an average of at least 59, at most 1% of the frames after more than 25 ms, and none after more than 100 ms.",
            if self.times.iter().all(|times| holds_60(times)) {
                "yes"
            } else {
                "no"
            }
        );
        Ok(())
    }
}

enum Motion {
    Pan {
        at: PointInWindow,
        /// Where a block is. The view goes around and comes back here.
        block: PointInWindow,
    },
    Zoom {
        anchor: PointInWindow,
        initial: f32,
    },
    Drag {
        from: PointInWindow,
        to: PointInWindow,
    },
    Line {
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
                Self::Pan {
                    at: point(viewport.width / 2., viewport.height / 2.),
                    block: counter.origin,
                }
            }
            1 => Self::Zoom {
                anchor: (counter.center() + readout.center()) / 2.,
                initial: zoom,
            },
            2 => Self::Drag {
                from: counter.center(),
                to: counter.center() + point(px(-30.), px(62.)),
            },
            3 => {
                let y = px(FIRST_PORT_Y * zoom);
                Self::Line {
                    from: point(counter.right(), counter.top() + y),
                    to: point(readout.left(), readout.top() + y),
                }
            }
            _ => unreachable!("a script phase"),
        }
    }

    /// Whether the canvas shows the end of this motion. A block snaps to the
    /// grid, so it can be a few points away from the pointer.
    fn arrived(&self, view: &CanvasView) -> bool {
        let near = |a: PointInWindow, b: PointInWindow, most: f32| {
            (a.x - b.x).as_f32().hypot((a.y - b.y).as_f32()) <= most
        };
        let counter = block(view, COUNTER);
        match *self {
            Self::Pan { block, .. } => near(counter.origin, block, 1.),
            Self::Zoom { .. } => {
                (counter.size.width.as_f32() - BLOCK_WIDTH * LAST_ZOOM).abs() <= 1.
            }
            Self::Drag { to, .. } => near(counter.center(), to, 10.),
            Self::Line { .. } => view.canvas().visible_connections().any(|(_, line)| {
                line.state == ConnectionState::Draft
                    && line.start.block == COUNTER
                    && line.end.block == READOUT
            }),
        }
    }

    fn begin(&self, input: &Input, window: &mut Window, cx: &mut App) {
        if let Self::Drag { from, .. } | Self::Line { from, .. } = *self {
            input.send(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: from,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                }),
                window,
                cx,
            );
        } else {
            self.advance(0., 0., input, window, cx);
        }
    }

    fn advance(&self, previous: f32, step: f32, input: &Input, window: &mut Window, cx: &mut App) {
        let event = match *self {
            Self::Pan { at, .. } => {
                let travel = |step: f32| (step * std::f32::consts::TAU).sin();
                let by = travel(step) - travel(previous);
                PlatformInput::Scroll(ScrollEvent {
                    position: at,
                    delta: ScrollDelta::Pixels(point(px(130. * by), px(70. * by))),
                    ..Default::default()
                })
            }
            Self::Zoom { anchor, initial } => {
                let zoom = |step: f32| {
                    if step <= 0.6 {
                        initial * (1.2 / initial).powf(step / 0.6)
                    } else {
                        1.2 * (LAST_ZOOM / 1.2).powf((step - 0.6) / 0.4)
                    }
                };
                PlatformInput::Pinch(PinchEvent {
                    position: anchor,
                    delta: zoom(step) / zoom(previous) - 1.,
                    modifiers: Modifiers::none(),
                    phase: TouchPhase::Moved,
                })
            }
            Self::Drag { from, to } | Self::Line { from, to } => {
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: from + (to - from) * step,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::none(),
                })
            }
        };
        input.send(event, window, cx);
        if let (Self::Drag { to, .. } | Self::Line { to, .. }, true) = (self, step == 1.) {
            input.send(
                PlatformInput::MouseUp(MouseUpEvent {
                    position: *to,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                }),
                window,
                cx,
            );
        }
    }
}

fn block(view: &CanvasView, id: BlockId) -> Bounds<Pixels> {
    view.block_bounds(id)
        .expect("a block in the measurement sample")
}

/// Frames per second on average.
fn rate(times: &[Duration]) -> f64 {
    times.len() as f64 / times.iter().sum::<Duration>().as_secs_f64()
}

/// The deadline alone is not enough: at a steady 50 frames per second no frame
/// is late. The average and the share hide one long stop on a fast display. A
/// display of 59.94 Hz counts as 60.
fn holds_60(times: &[Duration]) -> bool {
    let late = times.iter().filter(|&&time| time > TARGET_DEADLINE).count();
    !times.is_empty()
        && rate(times) >= 59.
        && late * 100 <= times.len()
        && times.iter().all(|&time| time <= STALL)
}

fn summary(times: &mut [Duration], refresh: Option<Duration>) -> String {
    if times.is_empty() {
        return "No frame intervals".into();
    }
    times.sort_unstable();
    let frames = times.len();
    let ms = |index: usize| times[index].as_secs_f64() * 1_000.;
    let median = f64::midpoint(ms((frames - 1) / 2), ms(frames / 2));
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
        "{:.1} frames per second, {frames} frames, median {median:.2} ms, p95 {:.2} ms, p99 {:.2} ms, worst {:.2} ms, over 1.5 intervals at maximum refresh {missed_refresh}, over 25 ms {}",
        rate(times),
        at(95),
        at(99),
        at(100),
        late(TARGET_DEADLINE),
    )
}

#[cfg(test)]
mod tests;

//! Times a fixed interaction script in a native window using GPUI's frame clock.

use std::{
    cell::{Cell, RefCell},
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
type Outcome = Rc<RefCell<Option<Result<()>>>>;

pub fn run() -> Result<()> {
    let outcome: Outcome = Rc::default();
    let result = outcome.clone();
    gpui_kit::application()
        .with_assets(kit::Assets)
        .run(move |cx| {
            kit::init(cx);
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            let wanted = size(px(WIDTH), px(HEIGHT));
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, wanted, cx)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Canvas measurement".into()),
                    ..Default::default()
                }),
                is_resizable: false,
                ..Default::default()
            };
            let open = gpui_kit::open_window(options, cx, |window, cx| {
                let sample = crate::samples::many(BLOCKS, LINES);
                cx.new(|cx| CanvasView::new(sample.canvas, window, cx))
            });
            let started = Rc::new(Cell::new(false));
            let watchdog_result = result.clone();
            let watchdog_started = started.clone();
            cx.spawn(async move |cx| {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                if !watchdog_started.get() {
                    cx.update(|cx| {
                        *watchdog_result.borrow_mut() = Some(Err(std::io::Error::other(
                            "The canvas window did not become visible and draw a frame.",
                        )
                        .into()));
                        cx.quit();
                    });
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_secs(15))
                    .await;
                cx.update(|cx| {
                    *watchdog_result.borrow_mut() = Some(Err(std::io::Error::other(
                        "The canvas window stopped delivering frame callbacks.",
                    )
                    .into()));
                    cx.quit();
                });
            })
            .detach();
            cx.spawn(async move |cx| {
                let opened = match open.await {
                    Ok((window, view)) => window.update(cx, |_, window, _| {
                        wait_until_drawn(view, window, result.clone(), started);
                    }),
                    Err(error) => Err(error),
                };
                if let Err(error) = opened {
                    *result.borrow_mut() = Some(Err(error));
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
            cx.activate(true);
        });
    let outcome = outcome.borrow_mut().take();
    outcome.unwrap_or_else(|| {
        Err(
            std::io::Error::other("The canvas window closed before the measurement finished.")
                .into(),
        )
    })
}

fn wait_until_drawn(
    view: Entity<CanvasView>,
    window: &Window,
    outcome: Outcome,
    started: Rc<Cell<bool>>,
) {
    window.on_next_frame(move |window, cx| {
        // The first paint fits the scene. The starting camera is at 100%.
        if !window.is_visible() || block(view.read(cx), COUNTER).size.width >= px(BLOCK_WIDTH) {
            wait_until_drawn(view, window, outcome, started);
            return;
        }
        let viewport = window.viewport_size();
        if viewport != size(px(WIDTH), px(HEIGHT)) {
            *outcome.borrow_mut() = Some(Err(std::io::Error::other(format!(
                "The canvas viewport is {viewport:?}. The measurement needs 1280×800 points."
            ))
            .into()));
            window.remove_window();
            return;
        }
        started.set(true);
        let hidden = outcome.clone();
        window
            .observe_window_visibility(move |visibility, window, _| {
                if !visibility.is_visible() && hidden.borrow().is_none() {
                    *hidden.borrow_mut() = Some(Err(std::io::Error::other(
                        "The canvas window became hidden during the measurement.",
                    )
                    .into()));
                    window.remove_window();
                }
            })
            .detach();
        let run = Script::new(&view, Instant::now(), window, cx);
        next_frame(view, window, outcome, run);
    });
}

fn next_frame(view: Entity<CanvasView>, window: &Window, outcome: Outcome, mut script: Script) {
    window.on_next_frame(move |window, cx| {
        if outcome.borrow().is_some() {
            return;
        }
        if !window.is_visible() {
            *outcome.borrow_mut() = Some(Err(std::io::Error::other(
                "The canvas window became hidden during the measurement.",
            )
            .into()));
            window.remove_window();
        } else if script.tick(&view, Instant::now(), window, cx) {
            next_frame(view, window, outcome, script);
        } else {
            *outcome.borrow_mut() = Some(script.report(view.read(cx)));
            window.remove_window();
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
        println!("Timing samples are intervals between GPUI window frame callbacks.");
        match self.refresh {
            Some(refresh) => println!("Display refresh: {:.2} Hz", 1. / refresh.as_secs_f64()),
            None => println!("Display refresh unavailable or changed during the run."),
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
    let late = refresh.map_or_else(
        || "n/a".into(),
        |interval| {
            let count = times.iter().filter(|&&time| time > interval).count();
            format!(
                "{:.1}% ({count}/{frames})",
                count as f64 * 100. / frames as f64
            )
        },
    );
    format!(
        "{frames} frames, median {median:.2} ms, p95 {:.2} ms, p99 {:.2} ms, worst {:.2} ms, later than one refresh {late}",
        at(95), at(99), at(100),
    )
}

#[cfg(test)]
mod tests;

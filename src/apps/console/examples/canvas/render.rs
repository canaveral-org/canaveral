//! Draws the canvas into an image, without a display.

use std::sync::Arc;

use canaveral_console::{
    canvas::{BlockId, CanvasView, GroupId},
    kit,
    model::palette::Appearance,
};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, HeadlessAppContext, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, PlatformInput, Point, Result, Window, platform, point,
    px, size, test::TestWindowExt as _,
};
use image::RgbaImage;

use crate::samples::Sample;

/// What the person is doing in the picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Moment {
    Rest,
    /// One block is selected.
    Selected,
    /// A block is dragged in line with another one.
    Drag,
    /// A line is drawn to a port that fits.
    Fits,
    /// A line is drawn to a port that refuses.
    Refused,
    /// The menu of a block is open, and a line is about to be removed.
    Menu,
    /// One group is collapsed and another is not.
    Groups,
    /// Part of the canvas shows, and the map has the rest.
    Map,
    /// The person looks for a block.
    Find,
    /// All blocks were given a new place.
    Arranged,
}

impl Moment {
    #[allow(dead_code, reason = "each test program and example uses a part of it")]
    pub(crate) fn named(name: &str) -> Option<Self> {
        Some(match name {
            "rest" => Self::Rest,
            "selected" => Self::Selected,
            "drag" => Self::Drag,
            "fits" => Self::Fits,
            "refused" => Self::Refused,
            "menu" => Self::Menu,
            "groups" => Self::Groups,
            "map" => Self::Map,
            "find" => Self::Find,
            "arranged" => Self::Arranged,
            _ => return None,
        })
    }
}

/// A window without a display that shows only this canvas.
pub(crate) fn open(
    sample: Sample,
    appearance: Appearance,
    (width, height): (u16, u16),
) -> Result<(HeadlessAppContext, AnyWindowHandle, Entity<CanvasView>)> {
    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(kit::Assets),
        platform::current_headless_renderer,
    );
    cx.update(|cx| {
        kit::init(cx);
        kit::theme::apply(appearance, cx);
        // Pictures show where things end up, not how they get there.
        cx.set_reduce_motion(true);
    });
    let mut view = None;
    let window = cx.open_window(size(px(width.into()), px(height.into())), |window, cx| {
        let entity = cx.new(|cx| CanvasView::new(sample.canvas, window, cx));
        entity.update(cx, |view, cx| view.set_appearance(appearance, cx));
        view = Some(entity.clone());
        entity
    })?;
    let view = view.expect("the window has built its view");
    let window: AnyWindowHandle = window.into();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
    Ok((cx, window, view))
}

/// Call this on the main thread, where GPUI expects the code for macOS to run.
pub(crate) fn render(
    sample: Sample,
    moment: Moment,
    appearance: Appearance,
    size: (u16, u16),
    scale: f32,
) -> Result<RgbaImage> {
    let (mut cx, window, view) = open(sample, appearance, size)?;
    cx.simulate_window_scale_factor_change(window, scale);
    cx.update_window(window, |_, window, cx| {
        // A place on a block, from its top left corner.
        let on = |id, x: f32, y: f32, cx: &App| {
            let bounds = view.read(cx).block_bounds(BlockId(id)).unwrap();
            bounds.origin + point(px(x), px(y))
        };
        match moment {
            Moment::Rest => {}
            Moment::Selected => view.update(cx, |view, cx| view.select(Some(BlockId(2)), cx)),
            Moment::Drag => {
                let from = on(5, 120., 20., cx);
                drag(from, from + point(px(43.), px(-7.)), window, cx);
            }
            Moment::Fits => drag(
                on(
                    3,
                    kit::measure::CANVAS_BLOCK,
                    2. * kit::measure::CANVAS_GRID,
                    cx,
                ),
                on(4, -16., 60., cx),
                window,
                cx,
            ),
            Moment::Refused => drag(
                on(
                    3,
                    kit::measure::CANVAS_BLOCK,
                    2. * kit::measure::CANVAS_GRID,
                    cx,
                ),
                on(4, 3., 25., cx),
                window,
                cx,
            ),
            Moment::Groups => view.update(cx, |view, cx| {
                view.update(cx, |canvas| {
                    for (group, label, blocks) in [(1, "Meters", [1, 2]), (2, "Dials", [4, 5])] {
                        canvas.create_group(GroupId(group), label).unwrap();
                        for block in blocks {
                            canvas
                                .set_block_group(BlockId(block), Some(GroupId(group)))
                                .unwrap();
                        }
                    }
                    canvas.set_group_collapsed(GroupId(2), true).unwrap();
                });
                view.fit(cx);
            }),
            Moment::Map => view.update(cx, |view, cx| {
                view.zoom_to(1.4, cx);
                view.select(Some(BlockId(2)), cx);
            }),
            Moment::Arranged => view.update(cx, |view, cx| view.arrange(cx)),
            Moment::Find => {
                view.update(cx, |view, cx| view.find(window, cx));
                window.render_frame(cx);
                window.input("count", cx);
            }
            Moment::Menu => {
                view.update(cx, |view, cx| {
                    view.update(cx, |canvas| {
                        let line = canvas.visible_connections().next().unwrap().0;
                        canvas.draft_removal(line).unwrap();
                    });
                });
                let down = MouseDownEvent {
                    button: MouseButton::Right,
                    position: on(2, 130., 40., cx),
                    modifiers: Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                };
                window.dispatch_event(PlatformInput::MouseDown(down), cx);
            }
        }
        window.render_frame(cx);
    })?;
    cx.capture_screenshot(window)
}

/// Presses, moves and does not let go.
fn drag(from: Point<Pixels>, to: Point<Pixels>, window: &mut Window, cx: &mut App) {
    window.simulate_mouse_move(from, cx);
    let down = MouseDownEvent {
        button: MouseButton::Left,
        position: from,
        modifiers: Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    };
    window.dispatch_event(PlatformInput::MouseDown(down), cx);
    for step in 1..=4 {
        let share = step as f32 / 4.;
        let position = from + (to - from) * share;
        let moved = MouseMoveEvent {
            position,
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::none(),
        };
        window.render_frame(cx);
        window.dispatch_event(PlatformInput::MouseMove(moved), cx);
    }
}

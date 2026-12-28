//! The screen of another machine: its picture, and what a person types and
//! points at while the screen has the focus.

use std::sync::Arc;

use gpui_kit::{
    canvas, component::ActiveTheme as _, div, px, App, AppContext as _, Bounds, Context, Corners,
    Entity, FocusHandle, Focusable, InteractiveElement as _, IntoElement, KeyUpEvent,
    KeystrokeEvent, ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement as _, Pixels, Point, Render, RenderImage, Role, ScrollDelta,
    ScrollEvent, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    TestSupportExt as _, Window,
};
use image::{Frame, RgbaImage};

use crate::model::screen_keys::{Keys, Modifiers, Press, Stroke};

/// The key that leaves the screen, with Control and Alt, as in other viewers.
const LEAVE: &str = "g";
/// How far a wheel that measures in pixels turns for one step.
const STEP: f32 = 40.;

/// What a person does at the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    Keys(Vec<Press>),
    /// Where on the picture, and the buttons held, as the screen's protocol
    /// counts them.
    Pointer {
        at: (u16, u16),
        buttons: u8,
    },
}

type OnInput = Box<dyn Fn(Input, &mut App)>;

pub struct Screen {
    name: SharedString,
    picture: Option<Arc<RenderImage>>,
    size: (u16, u16),
    bounds: Bounds<Pixels>,
    focus: FocusHandle,
    keys: Keys,
    buttons: u8,
    turned: f32,
    has_wheel: bool,
    on_input: OnInput,
    _watching: [Subscription; 4],
}

impl Screen {
    /// `name` is what a screen reader reads for it.
    pub fn build(
        name: impl Into<SharedString>,
        on_input: impl Fn(Input, &mut App) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let name = name.into();
        cx.new(|cx| {
            let focus = cx.focus_handle();
            let this = cx.weak_entity();
            Self {
                name,
                picture: None,
                size: (0, 0),
                bounds: Bounds::default(),
                keys: Keys::default(),
                buttons: 0,
                turned: 0.,
                has_wheel: true,
                on_input: Box::new(on_input),
                _watching: [
                    // Before the Console's own keys, such as Tab.
                    cx.intercept_keystrokes(move |event, window, cx: &mut App| {
                        let taken =
                            this.update(cx, |this: &mut Self, cx| this.key_down(event, window, cx));
                        if taken.unwrap_or_default() {
                            cx.stop_propagation();
                        }
                    }),
                    cx.on_blur(&focus, window, |this, _, cx| this.release(cx)),
                    cx.observe_window_activation(window, |this, window, cx| {
                        if !window.is_window_active() {
                            this.release(cx);
                        }
                    }),
                    cx.on_release(|this, cx| {
                        if let Some(picture) = this.picture.take() {
                            cx.drop_image(picture, None);
                        }
                    }),
                ],
                focus,
            }
        })
    }

    /// Leaves the wheel to the page, for a machine that has none.
    pub fn leave_wheel(&mut self) {
        self.has_wheel = false;
    }

    /// Shows a picture: rows from the top, each pixel as blue, green, red and
    /// opacity.
    pub fn show(&mut self, width: u16, height: u16, pixels: Vec<u8>, cx: &mut Context<Self>) {
        // GPUI takes the bytes in this order, whatever the type is called.
        let Some(image) = RgbaImage::from_raw(width.into(), height.into(), pixels) else {
            return;
        };
        let picture = Arc::new(RenderImage::new(vec![Frame::new(image)]));
        // The graphics card keeps a picture until it is told.
        if let Some(old) = self.picture.replace(picture) {
            cx.drop_image(old, None);
        }
        self.size = (width, height);
        cx.notify();
    }

    fn input(&self, input: Input, cx: &mut App) {
        if self.picture.is_some() && input != Input::Keys(Vec::new()) {
            (self.on_input)(input, cx);
        }
    }

    /// Whether the key goes to the screen, and not to the Console.
    fn key_down(
        &mut self,
        event: &KeystrokeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = &event.keystroke;
        // Command, or the key with the Windows logo, stays with the Console.
        if !self.focus.is_focused(window) || key.modifiers.platform {
            return false;
        }
        if key.modifiers.control && key.modifiers.alt && key.key == LEAVE {
            self.release(cx);
            window.focus_next(cx);
            return true;
        }
        let presses = self.keys.down(Stroke {
            modifiers: modifiers(key.modifiers),
            key: &key.key,
            writes: key.key_char.as_deref(),
            alt_writes: cfg!(target_os = "macos"),
        });
        self.input(Input::Keys(presses), cx);
        true
    }

    fn key_up(&mut self, event: &KeyUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let presses = self.keys.up(&event.keystroke.key);
        self.input(Input::Keys(presses), cx);
    }

    fn modifiers(&mut self, event: &ModifiersChangedEvent, _: &mut Window, cx: &mut Context<Self>) {
        let presses = self.keys.modifiers(modifiers(event.modifiers));
        self.input(Input::Keys(presses), cx);
    }

    fn release(&mut self, cx: &mut Context<Self>) {
        let presses = self.keys.release();
        self.input(Input::Keys(presses), cx);
    }

    /// The place on the picture, or the nearest one.
    fn place(&self, at: Point<Pixels>) -> (u16, u16) {
        let along = |at: Pixels, start: Pixels, length: Pixels, count: u16| {
            let share = (at - start) / length.max(px(1.));
            let last = count.saturating_sub(1);
            ((share * f32::from(count)).max(0.) as u16).min(last)
        };
        let Bounds { origin, size } = self.bounds;
        (
            along(at.x, origin.x, size.width, self.size.0),
            along(at.y, origin.y, size.height, self.size.1),
        )
    }

    fn point(&self, at: Point<Pixels>, buttons: u8, cx: &mut App) {
        let at = self.place(at);
        self.input(Input::Pointer { at, buttons }, cx);
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.buttons |= button(event.button);
        self.point(event.position, self.buttons, cx);
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        // One that went down elsewhere is none of the machine's business.
        if self.buttons & button(event.button) != 0 {
            self.buttons &= !button(event.button);
            self.point(event.position, self.buttons, cx);
        }
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.point(event.position, self.buttons, cx);
    }

    /// Turns the machine's wheel while the screen has the focus. Otherwise the
    /// page scrolls, so a person can get past the screen.
    fn wheel(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_wheel || !self.focus.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        self.turned += match event.delta {
            ScrollDelta::Lines(lines) => lines.y,
            ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / STEP,
        };
        let steps = self.turned.trunc();
        self.turned -= steps;
        let wheel = if steps > 0. { 8 } else { 16 };
        for _ in 0..steps.abs() as u32 {
            self.point(event.position, self.buttons | wheel, cx);
            self.point(event.position, self.buttons, cx);
        }
    }
}

fn modifiers(modifiers: gpui_kit::Modifiers) -> Modifiers {
    Modifiers {
        shift: modifiers.shift,
        control: modifiers.control,
        alt: modifiers.alt,
    }
}

fn button(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Middle => 2,
        MouseButton::Right => 4,
        MouseButton::Navigate(_) => 0,
    }
}

impl Focusable for Screen {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Screen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (width, height) = match self.size {
            (0, _) | (_, 0) => (1024, 768),
            size => size,
        };
        let ring = cx.theme().ring;
        let this = cx.entity();
        let picture = self.picture.clone();
        // A border around the picture, not over it.
        div()
            .id("screen")
            .test_support()
            .role(Role::Application)
            .aria_label(self.name.clone())
            .track_focus(&self.focus.clone().tab_index(0).tab_stop(true))
            .border_2()
            .border_color(cx.theme().border)
            .focus(move |style| style.border_color(ring))
            .w_full()
            // Never larger than it is, which would only blur it.
            .max_w(px(f32::from(width) + 4.))
            .on_key_up(cx.listener(Self::key_up))
            .on_modifiers_changed(cx.listener(Self::modifiers))
            .on_any_mouse_down(cx.listener(Self::mouse_down))
            .capture_any_mouse_up(cx.listener(Self::mouse_up))
            // A drag may end beside the screen.
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Right, cx.listener(Self::mouse_up))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_scroll(cx.listener(Self::wheel))
            .child(
                div()
                    .w_full()
                    .aspect_ratio(f32::from(width) / f32::from(height))
                    .bg(gpui_kit::black())
                    .child(
                        canvas(
                            move |bounds, _, cx| this.update(cx, |this, _| this.bounds = bounds),
                            move |bounds, (), window, _| {
                                if let Some(picture) = picture {
                                    let corners = Corners::default();
                                    let _ = window
                                        .paint_image(bounds, bounds, corners, picture, 0, false);
                                }
                            },
                        )
                        .size_full(),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{point, size};

    use super::*;

    #[gpui_kit::test]
    fn a_place_on_the_page_is_a_place_on_the_picture(cx: &mut gpui_kit::TestAppContext) {
        cx.update(crate::kit::init);
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            let screen = Screen::build("Screen", |_, _| (), window, cx);
            screen.update(cx, |screen, cx| {
                screen.show(800, 600, vec![0; 800 * 600 * 4], cx);
                screen.bounds = Bounds {
                    origin: point(px(100.), px(50.)),
                    size: size(px(400.), px(300.)),
                };
                assert_eq!(screen.place(point(px(100.), px(50.))), (0, 0));
                assert_eq!(screen.place(point(px(300.), px(200.))), (400, 300));
                // A drag may go past the edges.
                assert_eq!(screen.place(point(px(0.), px(900.))), (0, 599));
                assert_eq!(screen.place(point(px(500.), px(350.))), (799, 599));
            });
        });
    }
}

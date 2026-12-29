//! The bar of places at the left, and the bar above a screen: where you are,
//! what else is there and the one main action.

use gpui_kit::{
    anchored,
    base::{A11yDisabledExt as _, ObservedElement},
    component::{
        button::{Button, ButtonVariants as _},
        ActiveTheme as _, Disableable as _, StyledExt as _,
    },
    deferred, div, point,
    prelude::FluentBuilder as _,
    px, AnyElement, App, AppContext as _, ClickEvent, Div, FocusHandle, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, Orientation, ParentElement as _, Role,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    Window,
};

use super::{
    arrows,
    look::{hsla, palette, Symbol},
    points,
    system::is_lined,
    OnSelect,
};

/// The line around a place. What is chosen has one when its tone alone would
/// be too faint.
fn edge(chosen: bool, cx: &App) -> Hsla {
    if chosen && is_lined(cx) {
        hsla(palette(cx).edge)
    } else {
        gpui_kit::transparent_black()
    }
}

/// One place to go to in a bar.
pub struct Place {
    pub title: &'static str,
    /// The side bar draws it. The bar above a screen has only words.
    pub symbol: Option<Symbol>,
    pub current: bool,
    pub focus: FocusHandle,
    pub on_select: OnSelect,
}

/// Which of `count` places a key moves to from the one at `at`.
fn step(key: &str, at: usize, count: usize, orientation: Orientation) -> Option<usize> {
    let (back, on) = match orientation {
        Orientation::Vertical => ("up", "down"),
        Orientation::Horizontal => ("left", "right"),
    };
    match key {
        "home" => Some(0),
        "end" => count.checked_sub(1),
        key if key == back => Some(at.saturating_sub(1)),
        key if key == on => Some((at + 1).min(count.saturating_sub(1))),
        _ => None,
    }
}

/// Moves the focus between the places. A bar is one stop for Tab: its arrow
/// keys, Home and End go from one place to the next.
fn walk(
    places: &[Place],
    orientation: Orientation,
) -> impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static {
    let handles: Vec<_> = places.iter().map(|place| place.focus.clone()).collect();
    let count = handles.len();
    arrows::walk(handles, move |key, at| step(key, at, count, orientation))
}

/// The place that Tab stops at: the one with the focus, or else the current.
fn stop(places: &[Place], window: &Window) -> usize {
    let focused = places
        .iter()
        .position(|place| place.focus.is_focused(window));
    focused
        .or_else(|| places.iter().position(|place| place.current))
        .unwrap_or(0)
}

pub const BAR: f32 = 48.;
pub const WIDE_BAR: f32 = 208.;
const CONTROL: f32 = 32.;
const ICON: f32 = 16.;
type FrameControl = ObservedElement<Stateful<Div>>;
pub const INSET: f32 = 8.;

pub fn narrow_bar(window: &Window, cx: &App) -> bool {
    super::text_size::in_points(window.viewport_size().width, cx) < super::ROOM_FOR_WORDS
}

pub fn chrome(cx: &App) -> Hsla {
    hsla(palette(cx).chrome)
}

fn control(
    id: &'static str,
    name: SharedString,
    role: Role,
    focus: &FocusHandle,
    cx: &App,
) -> FrameControl {
    let ring = cx.theme().ring;
    div()
        .id(id)
        .test_support()
        .role(role)
        .aria_label(name)
        .track_focus(focus)
        .flex()
        .items_center()
        .flex_none()
        .h(points(CONTROL))
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .rounded(px(7.))
        .cursor_pointer()
        .hover(|style| {
            style
                .bg(hsla(palette(cx).hover))
                .text_color(cx.theme().foreground)
        })
        .focus_visible(|style| style.border_color(ring))
}

fn tip(button: FrameControl, name: SharedString, focused: bool, cx: &App) -> FrameControl {
    let scale = super::text_size::scale(cx);
    let ink = cx.theme().foreground;
    let surround = chrome(cx);
    let show = move |name| {
        div()
            .rounded(px(6.))
            .bg(ink)
            .text_color(surround)
            .text_size(points(12.))
            .px_2()
            .py_1()
            .whitespace_nowrap()
            .child(name)
    };
    if focused {
        button.child(
            deferred(
                anchored()
                    .offset(point(px(36. * scale), px(4. * scale)))
                    .snap_to_window_with_margin(px(8.))
                    .child(show(name)),
            )
            .with_priority(2),
        )
    } else {
        button.tooltip(move |_, cx| {
            let name = name.clone();
            cx.new(|_| RailTip { name, show }).into()
        })
    }
}

struct RailTip<F> {
    name: SharedString,
    show: F,
}

impl<F: Fn(SharedString) -> Div + 'static> gpui_kit::Render for RailTip<F> {
    fn render(&mut self, _: &mut Window, _: &mut gpui_kit::Context<Self>) -> impl IntoElement {
        (self.show)(self.name.clone())
    }
}

/// A menu or action in the frame, with its icon on the same line as the rail.
pub fn frame_button(
    id: &'static str,
    name: SharedString,
    focus: &FocusHandle,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> FrameControl {
    control(id, name, Role::Button, &focus.clone().tab_stop(true), cx).on_click(on_click)
}

pub fn reveal_control(button: FrameControl) -> impl IntoElement {
    button.a11y_disabled(false)
}

pub fn rail_tip(
    button: FrameControl,
    name: SharedString,
    focus: &FocusHandle,
    window: &Window,
    cx: &App,
) -> FrameControl {
    tip(
        button,
        name,
        focus.is_focused(window) && window.last_input_was_keyboard(),
        cx,
    )
}

pub fn frame_icon(icon: super::Icon, size: f32, cx: &App) -> impl IntoElement {
    gpui_kit::component::Icon::new(icon)
        .size(points(size))
        .flex_none()
        .text_color(cx.theme().muted_foreground)
}

pub fn rail_icon(id: &'static str, symbol: Symbol, cx: &App) -> impl IntoElement {
    let size = points(if symbol == Symbol::Rocket { 20. } else { ICON });
    div()
        .id(id)
        .test_support()
        .flex_none()
        .size(size)
        .child(symbol.icon().size(size).text_color(cx.theme().foreground))
}

pub fn initials(initials: String, cx: &App) -> impl IntoElement {
    div()
        .id("initials")
        .test_support()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(points(24.))
        .rounded_full()
        .border_1()
        .border_color(hsla(palette(cx).control_edge))
        .text_size(points(10.))
        .font_semibold()
        .child(initials)
}

pub fn side_bar(
    name: &'static str,
    places: Vec<Place>,
    cluster: Option<AnyElement>,
    account: AnyElement,
    narrow: bool,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let stop = stop(&places, window);
    let walk = walk(&places, Orientation::Vertical);
    let chosen = hsla(palette(cx).selected);
    let places = places.into_iter().enumerate().map(|(index, place)| {
        let on_select = place.on_select;
        let size = points(if narrow {
            CONTROL
        } else {
            WIDE_BAR - 2. * INSET
        });
        let name = SharedString::from(place.title);
        let button = control(
            place.title,
            name.clone(),
            Role::Tab,
            &place
                .focus
                .clone()
                .tab_index(0)
                .tab_stop(narrow || index == stop),
            cx,
        )
        .aria_selected(place.current)
        .w(size)
        .text_color(if place.current {
            cx.theme().foreground
        } else {
            cx.theme().muted_foreground
        })
        .when(place.current, |button| {
            button.bg(chosen).border_color(edge(true, cx))
        })
        .map(|button| {
            if narrow {
                tip(
                    button.justify_center(),
                    name,
                    place.focus.is_focused(window) && window.last_input_was_keyboard(),
                    cx,
                )
            } else {
                button
                    .pl(px(8. * super::text_size::scale(cx) - 1.))
                    .gap(points(16.))
            }
        })
        .on_click(move |_: &ClickEvent, window, cx| on_select(window, cx))
        .children(place.symbol.map(|symbol| {
            div()
                .id("navigation-icon")
                .test_support()
                .size(points(ICON))
                .flex_none()
                .child(symbol.icon().size(points(ICON)))
        }))
        .when(!narrow, |button| {
            button.child(
                div()
                    .id("navigation-label")
                    .test_support()
                    .truncate()
                    .text_size(points(14.))
                    .child(place.title),
            )
        });
        button.a11y_disabled(false)
    });
    let width = points(if narrow { BAR } else { WIDE_BAR });
    div()
        .id("navigation")
        .test_support()
        .role(Role::Navigation)
        .aria_label(name)
        .flex()
        .flex_none()
        .flex_col()
        .w(width)
        .min_h_0()
        .children(cluster)
        .child(super::scrolling(
            "places-area",
            div().flex().flex_col().items_center().child(
                div()
                    .id("places")
                    .role(Role::TabList)
                    .aria_label(name)
                    .aria_orientation(Orientation::Vertical)
                    .on_key_down(walk)
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(points(INSET))
                    .pt(points(if narrow { 16. } else { 8. }))
                    .pb(points(INSET))
                    .children(places),
            ),
        ))
        .child(
            div()
                .relative()
                .flex_none()
                .pb(points(INSET))
                .pl(points(INSET))
                .when(!narrow, |footer| {
                    footer.pt(points(INSET)).child(bar_edge(cx).top_0())
                })
                .child(account),
        )
}

pub fn bar_edge(cx: &App) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .h(px(1.))
        .bg(hsla(palette(cx).edge))
}

/// The surround and the inset work surface use neighbouring palette levels.
pub fn frame(content: AnyElement, inset_below: bool, cx: &App) -> impl IntoElement {
    let palette = palette(cx);
    div()
        .id("work-frame")
        .test_support()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .rounded(px(11.))
        .overflow_hidden()
        .bg(hsla(palette.canvas))
        .when(inset_below, |frame| frame.mb(points(INSET)))
        .child(content)
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(11.))
                .border_1()
                .border_color(hsla(palette.edge)),
        )
}

/// The bar over both the navigation and the work.
pub fn top_bar(
    rocket: AnyElement,
    project: Option<AnyElement>,
    tools: Vec<AnyElement>,
    find: AnyElement,
    cx: &App,
) -> impl IntoElement {
    let has_project = project.is_some();
    div()
        .id("top-bar")
        .test_support()
        .flex()
        .flex_none()
        .items_center()
        .h(points(BAR))
        .pr(points(INSET))
        .child(
            div()
                .flex()
                .flex_none()
                .w(points(BAR))
                .justify_center()
                .child(rocket),
        )
        .children(project.map(|project| {
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .child(
                    div()
                        .id("project-divider")
                        .test_support()
                        .flex_none()
                        .w(px(1.))
                        .h(points(18.))
                        .bg(hsla(palette(cx).edge)),
                )
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .pl(points(16.))
                        .ml(px(-1.))
                        .child(project),
                )
        }))
        .when(!has_project, |bar| bar.child(div().flex_1().min_w_0()))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(points(INSET))
                .children(tools),
        )
        .child(find)
}

/// The screens inside one place, as words. The current one has a surface.
pub fn tabs(name: &'static str, places: Vec<Place>, window: &Window, cx: &App) -> impl IntoElement {
    let (ink, quiet) = (cx.theme().foreground, cx.theme().muted_foreground);
    let (chosen, hover) = (hsla(palette(cx).selected), hsla(palette(cx).hover));
    let ring = cx.theme().ring;
    let stop = stop(&places, window);
    let walk = walk(&places, Orientation::Horizontal);
    let places = places.into_iter().enumerate().map(move |(index, place)| {
        let on_select = place.on_select;
        div()
            .id(place.title)
            .test_support()
            .role(Role::Tab)
            .aria_label(place.title)
            .aria_selected(place.current)
            .track_focus(&place.focus.tab_index(0).tab_stop(index == stop))
            .flex()
            .items_center()
            .h_7()
            .px(super::points(10.))
            .border_2()
            .border_color(edge(place.current, cx))
            .rounded(px(8.))
            .cursor_pointer()
            .text_sm()
            .map(|this| {
                if place.current {
                    this.bg(chosen).text_color(ink).font_medium()
                } else {
                    this.text_color(quiet).hover(|style| style.bg(hover))
                }
            })
            .focus_visible(|style| style.border_color(ring))
            .on_click(move |_, window, cx| on_select(window, cx))
            .child(place.title)
            .a11y_disabled(false)
    });
    div()
        .id("tabs")
        .role(Role::TabList)
        .aria_label(name)
        .aria_orientation(Orientation::Horizontal)
        .on_key_down(walk)
        .flex()
        .flex_wrap()
        .gap_1()
        .children(places)
}

/// The one thing that a screen is most often opened to do.
pub struct MainAction {
    pub id: &'static str,
    pub label: &'static str,
    pub enabled: bool,
    pub on_click: OnSelect,
}

impl MainAction {
    fn render(self) -> impl IntoElement {
        let on_click = self.on_click;
        Button::new(self.id)
            .primary()
            .label(self.label)
            .disabled(!self.enabled)
            .on_click(move |_, window, cx| on_click(window, cx))
    }
}

/// A screen's heading, filters and main action, inside the work surface.
pub fn heading(
    title: impl Into<SharedString>,
    place: Vec<AnyElement>,
    (tools, action): (Option<AnyElement>, Option<MainAction>),
) -> impl IntoElement {
    div()
        .flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .gap_2()
        .min_h(points(CONTROL))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(super::title(title)),
        )
        .children(place)
        .children(tools)
        .children(action.map(MainAction::render))
}

pub fn find_button(
    compact: bool,
    focus: &FocusHandle,
    window: &Window,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> FrameControl {
    use crate::model::text::frame;
    let name = SharedString::from(frame::FIND);
    let button = frame_button("find-or-do", name.clone(), focus, on_click, cx)
        .border_color(hsla(palette(cx).edge))
        .text_color(cx.theme().muted_foreground);
    if compact {
        rail_tip(
            button.w(points(CONTROL)).justify_center().child(frame_icon(
                super::Icon::Search,
                ICON,
                cx,
            )),
            name,
            focus,
            window,
            cx,
        )
    } else {
        let hint = if cfg!(target_os = "macos") {
            frame::FIND_MAC
        } else {
            frame::FIND_OTHER
        };
        button
            .w(points(208.))
            .justify_between()
            .pl(points(11.))
            .pr(points(7.))
            .text_size(points(12.5))
            .child(frame::FIND)
            .child(
                div()
                    .text_size(points(11.))
                    .px_1()
                    .border_1()
                    .border_color(hsla(palette(cx).edge))
                    .rounded(px(4.))
                    .child(hint),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keys_walk_along_a_bar_and_stop_at_its_ends() {
        use Orientation::{Horizontal, Vertical};
        for (key, at, orientation, expected) in [
            ("down", 0, Vertical, Some(1)),
            ("down", 4, Vertical, Some(4)),
            ("up", 0, Vertical, Some(0)),
            ("end", 1, Vertical, Some(4)),
            ("home", 3, Horizontal, Some(0)),
            ("right", 1, Horizontal, Some(2)),
            // The other direction is for what is around the bar.
            ("right", 1, Vertical, None),
            ("down", 1, Horizontal, None),
        ] {
            assert_eq!(step(key, at, 5, orientation), expected, "{key} from {at}");
        }
    }
}

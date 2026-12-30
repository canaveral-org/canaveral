//! The bar of places at the left, and the bar above a screen: where you are,
//! what else is there and the one main action.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    anchored,
    base::{A11yDisabledExt as _, ObservedElement},
    component::{
        button::{Button, ButtonVariants as _},
        ActiveTheme as _, Disableable as _, StyledExt as _,
    },
    deferred, div, point,
    prelude::FluentBuilder as _,
    px, AnyElement, App, AppContext as _, Bounds, ClickEvent, Div, FocusHandle, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, Orientation, ParentElement as _, Pixels,
    Role, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};

use crate::model::{look::Tone, text::frame};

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

fn quiet(cx: &App) -> Hsla {
    hsla(palette(cx).quiet)
}

fn control(
    id: &'static str,
    name: SharedString,
    role: Role,
    focus: Option<&FocusHandle>,
    cx: &App,
) -> FrameControl {
    div()
        .id(id)
        .test_support()
        .role(role)
        .aria_label(name)
        .when_some(focus, |button, focus| button.track_focus(focus))
        .relative()
        .flex()
        .items_center()
        .flex_none()
        .h(points(CONTROL))
        .rounded(px(7.))
        .cursor_pointer()
        .hover(|style| {
            style
                .bg(hsla(palette(cx).hover))
                .text_color(cx.theme().foreground)
        })
}

/// Draw the outline over the control so pixel rounding cannot move its contents.
fn frame_outline(
    button: FrameControl,
    color: Hsla,
    focus: &FocusHandle,
    window: &Window,
    cx: &App,
) -> FrameControl {
    let edge = if focus.is_focused(window) && window.last_input_was_keyboard() {
        cx.theme().ring
    } else {
        color
    };
    button.child(
        div()
            .absolute()
            .inset_0()
            .rounded(px(7.))
            .border_1()
            .border_color(edge),
    )
}

fn tip(button: FrameControl, name: SharedString, focused: bool, cx: &App) -> FrameControl {
    let ink = cx.theme().foreground;
    let surround = chrome(cx);
    let show = move |name| {
        div()
            .id("rail-tip")
            .test_support()
            .rounded(px(6.))
            .bg(ink)
            .text_color(surround)
            .text_size(points(12.))
            .px_2()
            .py_1()
            .max_w(points(320.))
            .truncate()
            .child(name)
            .into_any_element()
    };
    if focused {
        button.child(
            div()
                .absolute()
                .left(points(36.))
                .top(points(4.))
                .child(deferred(anchored().child(show(name))).with_priority(2)),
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

impl<F: Fn(SharedString) -> AnyElement + 'static> gpui_kit::Render for RailTip<F> {
    fn render(&mut self, window: &mut Window, _: &mut gpui_kit::Context<Self>) -> impl IntoElement {
        let y = window.mouse_position().y;
        anchored()
            .position(point(points(44.).to_pixels(window.rem_size()), y))
            .snap_to_window_with_margin(px(8.))
            .child((self.show)(self.name.clone()))
    }
}

/// A menu or action in the frame, with its icon on the same line as the rail.
fn frame_button(
    id: &'static str,
    name: SharedString,
    focus: &FocusHandle,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> FrameControl {
    control(
        id,
        name,
        Role::Button,
        Some(&focus.clone().tab_stop(true)),
        cx,
    )
    .on_click(on_click)
}

pub fn reveal_control(button: FrameControl) -> impl IntoElement {
    button.a11y_disabled(false)
}

/// Passes the rendered button's bounds to its menu, including on a key press.
fn anchored_menu_button(
    id: &'static str,
    name: SharedString,
    focus: &FocusHandle,
    expanded: bool,
    on_click: impl Fn(&Bounds<Pixels>, &mut Window, &mut App) + 'static,
    cx: &App,
) -> (FrameControl, impl FnOnce(FrameControl) -> Div) {
    let bounds = Rc::new(Cell::new(None));
    let on_click = {
        let bounds = bounds.clone();
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            if let Some(bounds) = bounds.get() {
                on_click(&bounds, window, cx);
            }
        }
    };
    let wrap = move |button: FrameControl| {
        div()
            .flex()
            .min_w_0()
            .on_children_prepainted(move |children, _, _| bounds.set(children.first().copied()))
            .child(reveal_control(button))
    };
    let button = frame_button(id, name, focus, on_click, cx).when(expanded, |button| {
        button.capture_any_mouse_down(|_, window, _| window.prevent_default())
    });
    (button, wrap)
}

pub struct ClusterControl<'a> {
    pub title: &'a str,
    pub full: &'a str,
    pub tone: Tone,
    pub state: &'static str,
    pub notice: Option<String>,
    pub narrow: bool,
    pub expanded: bool,
}

pub fn cluster_button(
    ClusterControl {
        title,
        full,
        tone,
        state,
        notice,
        narrow,
        expanded,
    }: ClusterControl<'_>,
    focus: &FocusHandle,
    window: &Window,
    on_click: impl Fn(&Bounds<Pixels>, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let name = SharedString::from(frame::cluster(
        if full.is_empty() { title } else { full },
        state,
    ));
    let mark = div()
        .id("cluster-mark")
        .test_support()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(points(16.))
        .child(super::mark::mark(tone, 10.));
    let (button, wrap) =
        anchored_menu_button("cluster-menu", name.clone(), focus, expanded, on_click, cx);
    let button = frame_outline(button, edge(false, cx), focus, window, cx).aria_expanded(expanded);
    let button = if narrow {
        button
            .size(points(32.))
            .child(rail_center(mark, 16.))
            .when(!expanded, |button| {
                rail_tip(button, name.clone(), focus, window, cx)
            })
    } else {
        button
            .w(points(192.))
            .h(points(BAR - INSET))
            .pl(points(8.))
            .pr(points(8.))
            .gap(points(16.))
            .child(mark)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(points(13.))
                    .child(
                        div()
                            .truncate()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(title.to_owned()),
                    )
                    .child(
                        div()
                            .id(if notice.is_some() {
                                "session"
                            } else {
                                "cluster-state"
                            })
                            .test_support()
                            .role(Role::Label)
                            .aria_label(notice.unwrap_or_else(|| state.into()))
                            .truncate()
                            .text_size(points(11.))
                            .text_color(quiet(cx))
                            .child(state),
                    ),
            )
            .child(frame_icon(super::Icon::ChevronDown, 14., cx))
            .when(!expanded, |button| {
                button.tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(name.clone()).build(window, cx)
                })
            })
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(points(48.))
        .relative()
        .children((!narrow).then(|| bar_edge(cx).bottom_0()))
        .pt(points(if narrow { 16. } else { 0. }))
        .pl(points(8.))
        .child(wrap(button))
}

pub struct AccountControl<'a> {
    pub me: Option<(&'a str, String)>,
    pub narrow: bool,
    pub expanded: bool,
    pub selected: bool,
    pub notice: String,
}

pub fn account_button(
    AccountControl {
        me,
        narrow,
        expanded,
        selected,
        notice,
    }: AccountControl<'_>,
    focus: &FocusHandle,
    window: &Window,
    on_click: impl Fn(&Bounds<Pixels>, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let signed_in = me.is_some();
    let (name, mark) = match me {
        Some((name, initials_text)) => (name, initials(initials_text, cx).into_any_element()),
        None => (
            frame::ACCOUNT,
            rail_icon("initials", Symbol::Account, cx).into_any_element(),
        ),
    };
    let label = SharedString::from(if signed_in {
        frame::account(name)
    } else {
        name.into()
    });
    let (button, wrap) =
        anchored_menu_button("person-menu", label.clone(), focus, expanded, on_click, cx);
    let button = frame_outline(button, edge(selected, cx), focus, window, cx)
        .aria_selected(selected)
        .aria_expanded(expanded)
        .aria_description(notice)
        .when(selected, |button| button.bg(hsla(palette(cx).selected)));
    let button = if narrow {
        button
            .size(points(32.))
            .child(rail_center(mark, if signed_in { 24. } else { 16. }))
            .when(!expanded, |button| {
                rail_tip(button, label.clone(), focus, window, cx)
            })
    } else {
        let leading = if signed_in { 4. } else { 8. };
        let gap = if signed_in { 12. } else { 16. };
        button
            .w(points(192.))
            .pl(points(leading))
            .pr(points(8.))
            .gap(points(gap))
            .child(mark)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(points(13.))
                    .child(name.to_owned()),
            )
            .child(frame_icon(super::Icon::Ellipsis, 16., cx))
            .when(!expanded, |button| {
                button.tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(label.clone()).build(window, cx)
                })
            })
    };
    wrap(button)
}

pub fn project_button(
    name: String,
    is_canvas: bool,
    expanded: bool,
    focus: &FocusHandle,
    window: &Window,
    on_click: impl Fn(&Bounds<Pixels>, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let (button, wrap) = anchored_menu_button(
        "project-menu",
        frame::project(&name).into(),
        focus,
        expanded,
        on_click,
        cx,
    );
    let button = frame_outline(button, edge(false, cx), focus, window, cx)
        .aria_expanded(expanded)
        .flex_shrink(1.)
        .min_w_0()
        .px(points(INSET))
        .gap_2()
        .text_size(points(14.))
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .child(
            div()
                .id("project-name")
                .test_support()
                .truncate()
                .child(if is_canvas {
                    div()
                        .id("screen-title")
                        .test_support()
                        .role(Role::Heading)
                        .aria_level(1)
                        .aria_label(name.clone())
                        .truncate()
                        .child(name)
                        .into_any_element()
                } else {
                    div().child(name).into_any_element()
                }),
        )
        .child(frame_icon(super::Icon::ChevronDown, 14., cx));
    wrap(button)
}

pub fn rocket_button(
    name: &'static str,
    status: Option<(Tone, &'static str)>,
    focus: &FocusHandle,
    window: &Window,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let label = if let Some((_, status)) = status {
        format!("{name}, {status}")
    } else {
        name.into()
    };
    // A glyph with an odd number of device pixels cannot sit across an
    // integer centre line without moving half a pixel to one side.
    let scale = window.scale_factor();
    let size = points(20.).to_pixels(window.rem_size());
    let width = px((f32::from(size) * scale / 2.).round() * 2. / scale);
    let inset = (points(CONTROL).to_pixels(window.rem_size()) - width) / 2.;
    let rocket = frame_button("rocket", name.into(), focus, on_click, cx)
        .w(points(CONTROL))
        .child(
            div()
                .absolute()
                .left(inset)
                .top(inset)
                .size(width)
                .child(frame_glyph("rocket-icon", Symbol::Rocket, width, cx)),
        )
        .children(status.map(|(tone, status)| {
            div()
                .id("rocket-status")
                .test_support()
                .role(Role::Label)
                .aria_label(status)
                .absolute()
                .right(points(1.))
                .bottom(points(1.))
                .child(super::mark::mark(tone, 8.))
        }));
    let rocket = frame_outline(rocket, edge(false, cx), focus, window, cx);
    reveal_control(rail_tip(rocket, label.into(), focus, window, cx))
}

fn screen_gutter(in_project: bool) -> f32 {
    if in_project {
        16.
    } else {
        24.
    }
}

pub fn screen_inset(content: impl IntoElement, in_project: bool) -> Div {
    div()
        .px(points(screen_gutter(in_project)))
        .py(points(24.))
        .child(content)
}

pub fn chart_inset(content: impl IntoElement) -> Div {
    screen_inset(content, true).pt(points(8.))
}

pub fn log_inset(content: impl IntoElement) -> Div {
    screen_inset(content, true)
        .pt(points(8.))
        .pb(points(8.))
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
}

pub fn screen_heading(
    name: String,
    place: Vec<AnyElement>,
    actions: (Option<AnyElement>, Option<MainAction>),
    tabs: Option<AnyElement>,
    in_project: bool,
    compact: bool,
) -> impl IntoElement {
    let title = if compact {
        div()
            .id("screen-title")
            .test_support()
            .role(Role::Heading)
            .aria_level(1)
            .aria_label(name.clone())
            .truncate()
            .text_size(points(14.))
            .font_semibold()
            .child(name)
            .into_any_element()
    } else {
        heading(name, place, actions).into_any_element()
    };
    div()
        .flex()
        .flex_none()
        .flex_col()
        .gap_2()
        .px(points(screen_gutter(in_project)))
        .pt(points(if compact { 4. } else { 16. }))
        .child(title)
        .children(tabs)
}

/// Places the visual inside a square control on the same grid at every scale.
fn rail_center(content: impl IntoElement, size: f32) -> Div {
    let inset = points((CONTROL - size) / 2.);
    div()
        .absolute()
        .left(inset)
        .top(inset)
        .size(points(size))
        .child(content)
}

pub fn history_button(
    id: &'static str,
    (icon, label): (super::Icon, &'static str),
    enabled: bool,
    focus: &FocusHandle,
    window: &Window,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let focus = focus.clone().tab_stop(true);
    let button = control(
        id,
        label.into(),
        Role::Button,
        enabled.then_some(&focus),
        cx,
    )
    .size(points(CONTROL))
    .child(rail_center(
        div()
            .id("history-icon")
            .test_support()
            .size(points(ICON))
            .child(frame_icon(icon, ICON, cx)),
        ICON,
    ));
    if enabled {
        frame_outline(button, edge(false, cx), &focus, window, cx)
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(label).build(window, cx)
            })
            .on_click(on_click)
            .a11y_disabled(false)
    } else {
        button.opacity(0.5).cursor_default().a11y_disabled(true)
    }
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
    div()
        .id("frame-icon")
        .test_support()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(points(16.))
        .child(
            gpui_kit::component::Icon::new(icon)
                .size(points(size))
                .text_color(cx.theme().muted_foreground),
        )
}

pub fn rail_icon(id: &'static str, symbol: Symbol, cx: &App) -> impl IntoElement {
    frame_glyph(id, symbol, points(ICON), cx)
}

fn frame_glyph(
    id: &'static str,
    symbol: Symbol,
    size: impl Into<gpui_kit::Length> + Copy,
    cx: &App,
) -> impl IntoElement {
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
        .relative()
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded_full()
                .border_1()
                .border_color(hsla(palette(cx).control_edge)),
        )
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
    let split = (!narrow && cluster.is_some()).then(|| {
        places
            .iter()
            .take_while(|place| matches!(place.symbol, Some(Symbol::Projects | Symbol::Apps)))
            .count()
    });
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
            Some(
                &place
                    .focus
                    .clone()
                    .tab_index(0)
                    .tab_stop(narrow || index == stop),
            ),
            cx,
        )
        .aria_selected(place.current)
        .w(size)
        .text_color(if place.current {
            cx.theme().foreground
        } else {
            cx.theme().muted_foreground
        })
        .when(place.current, |button| button.bg(chosen))
        .map(|button| frame_outline(button, edge(place.current, cx), &place.focus, window, cx))
        .map(|button| {
            if narrow {
                tip(
                    button.justify_center(),
                    name,
                    place.focus.is_focused(window) && window.last_input_was_keyboard(),
                    cx,
                )
            } else {
                button.pl(points(8.)).gap(points(16.))
            }
        })
        .on_click(move |_: &ClickEvent, window, cx| on_select(window, cx))
        .children(place.symbol.map(|symbol| {
            let icon = div()
                .id("navigation-icon")
                .test_support()
                .size(points(ICON))
                .flex_none()
                .child(symbol.icon().size(points(ICON)));
            if narrow {
                rail_center(icon, ICON).into_any_element()
            } else {
                icon.into_any_element()
            }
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
        div()
            .flex()
            .flex_col()
            .items_center()
            .when(split == Some(index) && index != 0, |row| {
                row.gap(points(INSET)).child(
                    div()
                        .w(points(WIDE_BAR))
                        .h(px(1.))
                        .bg(hsla(palette(cx).edge)),
                )
            })
            .child(button.a11y_disabled(false))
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
                .h_full()
                .relative()
                .items_center()
                .child(
                    div()
                        .id("project-divider")
                        .test_support()
                        .absolute()
                        .left_0()
                        .top(points((BAR - 18.) / 2.))
                        .w(px(1.))
                        .h(points(18.))
                        .bg(hsla(palette(cx).edge)),
                )
                .child(div().flex().min_w_0().pl(points(INSET)).child(project))
        }))
        .when(!has_project, |bar| bar.child(div().flex_1().min_w_0()))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(points(INSET))
                .mr(points(INSET))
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
                .flex_auto()
                .flex_shrink(0.)
                .max_w_full()
                .truncate()
                .child(super::title(title)),
        )
        .children(place)
        .children(tools)
        .children(action.map(|action| div().ml_auto().flex_none().child(action.render())))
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
        .text_color(cx.theme().muted_foreground);
    let button = frame_outline(button, hsla(palette(cx).edge), focus, window, cx);
    if compact {
        button
            .w(points(CONTROL))
            .child(rail_center(frame_icon(super::Icon::Search, ICON, cx), ICON))
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(name.clone()).build(window, cx)
            })
    } else {
        let hint = if cfg!(target_os = "macos") {
            frame::FIND_MAC
        } else {
            frame::FIND_OTHER
        };
        button
            .w(points(208.))
            .justify_between()
            .pl(points(12.))
            .pr(points(8.))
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

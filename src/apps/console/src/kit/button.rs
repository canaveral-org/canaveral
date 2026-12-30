//! Actions and the controls that invoke them.

use std::{rc::Rc, sync::Arc};

use super::{in_points, look, measure, palette, quiet, Icon, OnSelect, Symbol};
use gpui_kit::{
    base::A11yDisabledExt as _,
    component::{
        button::{Button, ButtonVariants as _},
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    },
    div,
    prelude::FluentBuilder as _,
    App, ClickEvent, Div, ElementId, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, RenderOnce, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Toggled, Window,
};

#[derive(Clone, Copy)]
pub enum ButtonKind {
    Main,
    Usual,
    Quiet,
    Danger,
}

#[derive(Clone, Copy)]
pub enum ButtonState<'a> {
    Ready,
    Chosen,
    Off(&'a str),
    Busy,
}

pub(super) fn button_kind(id: impl Into<ElementId>, kind: ButtonKind) -> Button {
    let button = Button::new(id);
    match kind {
        ButtonKind::Main => button.primary(),
        ButtonKind::Usual => button.outline(),
        ButtonKind::Quiet => button.ghost(),
        ButtonKind::Danger => button.danger(),
    }
}

pub fn button_of(
    id: impl Into<ElementId>,
    label: &'static str,
    kind: ButtonKind,
    state: ButtonState<'_>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let button = button_kind(id, kind).label(label).on_click(on_click);
    let (button, reason) = match state {
        ButtonState::Ready => (button, None),
        ButtonState::Chosen => (button.selected(true), None),
        ButtonState::Off(reason) => (
            button
                .disabled(true)
                .accessibility_label(format!("{label}. {reason}")),
            Some(reason.to_owned()),
        ),
        ButtonState::Busy => (button.loading(true), None),
    };
    super::column("button-and-reason", super::Gap::Small)
        .items_start()
        .child(button)
        .children(reason.map(|reason| quiet(reason, cx)))
}

/// A button that shows only an icon. Its name is shown on hover, and the
/// library also reads a tooltip out as the name of a button without a label.
pub fn icon_button(
    id: &'static str,
    icon: Icon,
    name: &'static str,
    enabled: bool,
    focus: &FocusHandle,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    icon_button_sized(id, icon, name, enabled, focus, false, on_click)
}

pub fn icon_button_sized(
    id: &'static str,
    icon: Icon,
    name: &'static str,
    enabled: bool,
    focus: &FocusHandle,
    compact: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    button_kind(id, ButtonKind::Quiet)
        .when(compact, |button| button.xsmall())
        .icon(icon)
        .tooltip(name)
        .disabled(!enabled)
        .track_focus(focus)
        .on_click(on_click)
}

/// A button for the bar above a screen, beside the main one. In a small window
/// it shows only its icon, and its words on hover, so that the names of the
/// organisation and the project keep their room.
#[derive(IntoElement)]
pub struct Tool {
    pub id: &'static str,
    pub symbol: Symbol,
    pub label: &'static str,
    pub on_press: OnSelect,
}

impl RenderOnce for Tool {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let on_press = self.on_press;
        let button = button_kind(self.id, ButtonKind::Usual)
            .on_click(move |_, window, cx| on_press(window, cx));
        let button = if in_points(window.viewport_size().width, cx) < measure::WIDE_WINDOW {
            button.icon(self.symbol.icon()).tooltip(self.label)
        } else {
            button.label(self.label)
        };
        div().flex().flex_none().child(button)
    }
}

/// A button with words on it.
pub fn button(
    id: &'static str,
    label: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    // As wide as its words, not as the column it is in.
    div().flex().child(
        button_kind(id, ButtonKind::Usual)
            .label(label)
            .on_click(on_click),
    )
}

/// A button with words on it, and a name of its own for a screen reader when
/// the words alone are not enough, such as "Remove" in a list. A disabled
/// button cannot be chosen and is not a Tab stop.
pub fn action(
    id: impl Into<ElementId>,
    label: &'static str,
    name: Option<String>,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    action_sized(id, label, name, enabled, false, on_click)
}

pub fn action_sized(
    id: impl Into<ElementId>,
    label: &'static str,
    name: Option<String>,
    enabled: bool,
    compact: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div().flex().child(
        button_kind(id, ButtonKind::Usual)
            .label(label)
            .when(compact, |button| button.small())
            .when_some(name, |button, name| button.accessibility_label(name))
            .disabled(!enabled)
            .on_click(on_click),
    )
}

/// The same without a name of its own, for a button that code gives the focus
/// through `focus`.
pub fn focus_action(
    id: impl Into<ElementId>,
    label: &'static str,
    enabled: bool,
    focus: &FocusHandle,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div().flex().child(
        button_kind(id, ButtonKind::Usual)
            .label(label)
            .track_focus(focus)
            .disabled(!enabled)
            .on_click(on_click),
    )
}

/// A button that is only words until someone points at it, for what is seldom
/// done and should not be done by mistake.
pub fn quiet_action(
    id: impl Into<ElementId>,
    label: &'static str,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    // The words, not the edge of the button, line up with the rest.
    div().flex().ml(-measure::SM).child(
        button_kind(id, ButtonKind::Quiet)
            .small()
            .label(label)
            .disabled(!enabled)
            .on_click(on_click),
    )
}

/// The button for what a form is for. A form has one, and its other buttons are
/// an [`action`].
pub fn main_action(
    id: impl Into<ElementId>,
    label: &'static str,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div().flex().child(
        button_kind(id, ButtonKind::Main)
            .label(label)
            .disabled(!enabled)
            .on_click(on_click),
    )
}

/// The same with a name of its own for a screen reader, such as on one card of
/// several.
pub fn named_main_action(
    id: impl Into<ElementId>,
    label: &'static str,
    name: String,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div().flex().child(
        button_kind(id, ButtonKind::Main)
            .label(label)
            .accessibility_label(name)
            .disabled(!enabled)
            .on_click(on_click),
    )
}

/// The [`main_action`] of a form that takes something away for good.
pub fn danger_action(
    id: impl Into<ElementId>,
    label: &'static str,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div().flex().child(
        button_kind(id, ButtonKind::Danger)
            .label(label)
            .disabled(!enabled)
            .on_click(on_click),
    )
}

/// Makes `surface` one large button with this name, such as a card. It needs
/// an edge, which shows the focus.
pub fn pressable(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    surface: Div,
    on_press: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Pressable {
    Pressable {
        id: id.into(),
        name: name.into(),
        surface,
        expanded: None,
        disabled: false,
        focus: None,
        on_point: None,
        chosen: None,
        on_press: Box::new(on_press),
    }
}

type OnPress = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

#[derive(IntoElement)]
pub struct Pressable {
    id: ElementId,
    name: SharedString,
    surface: Div,
    expanded: Option<bool>,
    disabled: bool,
    focus: Option<FocusHandle>,
    on_point: Option<OnPoint>,
    chosen: Option<bool>,
    on_press: OnPress,
}

/// Hears whether the pointer or the keyboard is on something.
type OnPoint = Rc<dyn Fn(bool, &mut Window, &mut App)>;

impl Pressable {
    /// Keeps the button visible while it cannot be pressed.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Hears when the pointer or the keyboard comes to the button or leaves it.
    pub fn on_point(mut self, on_point: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_point = Some(Rc::new(on_point));
        self
    }

    /// Says whether what the button shows and hides is there now.
    pub fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = Some(expanded);
        self
    }

    /// Takes the focus with `handle`, for a screen that leads back to it.
    pub fn focus(mut self, handle: FocusHandle) -> Self {
        self.focus = Some(handle);
        self
    }

    /// Makes it one of a few to choose from, and says whether it is the one.
    pub fn chosen(mut self, chosen: bool) -> Self {
        self.chosen = Some(chosen);
        self
    }
}

impl RenderOnce for Pressable {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let own = window.use_keyed_state(self.id.clone(), cx, |_, cx| cx.focus_handle());
        let focus = self.focus.unwrap_or_else(|| own.read(cx).clone());
        let focus = focus.tab_index(0).tab_stop(!self.disabled);
        let ring = cx.theme().ring;
        if let Some(on_point) = self.on_point.clone() {
            // The window draws again whenever the focus moves.
            let id = ElementId::NamedChild(Arc::new(self.id.clone()), "pointed".into());
            let was = window.use_keyed_state(id, cx, |_, _| false);
            let is = focus.is_focused(window);
            if *was.read(cx) != is {
                was.update(cx, |was, _| *was = is);
                window.defer(cx, move |window, cx| on_point(is, window, cx));
            }
        }
        self.surface
            .id(self.id)
            .test_support()
            .when_some(self.on_point, |this, on_point| {
                this.on_hover(move |over, window, cx| on_point(*over, window, cx))
            })
            .role(match self.chosen {
                Some(_) => Role::RadioButton,
                None => Role::Button,
            })
            .aria_label(self.name)
            .when_some(self.expanded, |this, open| this.aria_expanded(open))
            .when_some(self.chosen, |this, chosen| {
                this.aria_toggled(match chosen {
                    true => Toggled::True,
                    false => Toggled::False,
                })
            })
            .track_focus(&focus)
            // It keeps the focus when it is switched off in the meantime.
            .focus_visible(move |style| style.border_color(ring))
            .when(!self.disabled, |this| {
                this.cursor_pointer().on_click(self.on_press)
            })
            // A click on what is off leaves the focus where it was.
            .when(self.disabled, |this| {
                this.on_any_mouse_down(|_, window, _| window.prevent_default())
            })
            // A screen scrolls only to the controls that are wrapped in this.
            .a11y_disabled(self.disabled)
    }
}

/// A button that is in use, with the surface that a tab in use has.
#[derive(IntoElement)]
struct Chosen(Button);

impl RenderOnce for Chosen {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        self.0.bg(look::hsla(palette(cx).tile))
    }
}

/// Ways to look at the same thing, side by side, of which one is in use.
pub fn views<const N: usize>(
    id: &'static str,
    name: &'static str,
    labels: [&'static str; N],
    chosen: usize,
    on_change: impl Fn(&usize, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    views_sized(id, name, labels, chosen, false, on_change)
}

pub fn views_sized<const N: usize>(
    id: &'static str,
    name: &'static str,
    labels: [&'static str; N],
    chosen: usize,
    compact: bool,
    on_change: impl Fn(&usize, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let on_change = Rc::new(on_change);
    let buttons = labels.into_iter().enumerate().map(|(index, label)| {
        let on_change = on_change.clone();
        let button = button_kind(label, ButtonKind::Quiet)
            .label(label)
            .when(compact, |button| button.xsmall())
            .on_click(move |_, window, cx| on_change(&index, window, cx));
        if index == chosen {
            let name = format!("{label}, shown now");
            Chosen(button.accessibility_label(name)).into_any_element()
        } else {
            button.into_any_element()
        }
    });
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(name)
        .flex()
        .gap(measure::XS)
        .children(buttons)
}

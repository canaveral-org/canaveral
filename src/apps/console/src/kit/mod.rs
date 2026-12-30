//! The controls the Console uses, in its own terms. This module is the only
//! one that names GPUI Kit's component library, so the library can be changed
//! here. Everything else uses GPUI, which the Kit re-exports, and this module.

pub mod app_menu;
mod app_tile;
mod arrows;
pub(crate) mod bars;
pub mod card;
mod cards;
mod charts;
mod colors;
pub(crate) mod find;
pub mod gauge;
pub mod hue;
mod list_row;
pub mod log_view;
mod look;
pub mod machine;
pub mod mark;
pub mod menu;
pub mod meter;
mod miniature;
mod paint;
pub mod panel_navigation;
pub mod ring;
mod said;
pub mod screen;
pub mod search;
pub mod system;
pub mod text_size;
pub mod theme;
mod theme_store;
pub mod tile;
pub mod timeline;

use std::{cell::RefCell, rc::Rc, sync::Arc};

use gpui_kit::{
    base::{actions::Cancel, A11yDisabledExt as _, InteractiveElementExt as _, ScrollBounce},
    component::{
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        clipboard::Clipboard,
        input::{
            IndentInline, Input, InputEvent, InputState, OutdentInline, Textarea, TextareaState,
        },
        label::Label,
        radio::{Radio, RadioGroup},
        scroll::{ScrollableElement, Scrollbar, ScrollbarHandle, ScrollbarMode},
        ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, WindowExt as _,
    },
    div,
    prelude::FluentBuilder as _,
    px, AnyElement, App, AppContext as _, Bounds, ClickEvent, Context, Div, ElementId, Entity,
    FocusHandle, Focusable as _, InteractiveElement as _, IntoElement, KeyBinding,
    ParentElement as _, Pixels, RenderOnce, Role, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Toggled,
    Window,
};

use canaveral_sdk::Secret;

use crate::model::{
    live::LiveState,
    text::{pasted, PASTE_LOST, TRY_AGAIN},
};

pub use app_tile::{open_button, star, AppTile};
pub use arrows::between_cards;
pub use bars::{tabs, MainAction, Place};
pub use cards::{
    card, card_head, card_text, card_title, cards, chart_head, columns, details, disclosure, empty,
    facts, large_cards, most_beside, named_technical, overview, person, person_head,
    project_picture, quiet, quiet_line, quiet_name, side_panel, side_panel_of, small_cards, spoken,
    technical, technical_in, ticks, uneven_cards,
};
pub use charts::{copies, count, counted, joined, meter, ring, sparkline};
pub use gpui_kit::component::IconName as Icon;
pub use list_row::{items, leading_items, Item};
pub use look::{kind_color, palette, status, symbol_tile, Assets, Symbol};
pub use menu::RowAction;
pub use menu::{more, pick, pick_compact, pick_field, Pick};
pub use miniature::{miniature, Picture};
pub use said::{announce, announced, announcement, problem, Announced};
pub use text_size::{in_points, points};

pub use colors::colors;

/// Prepares the component library and its theme.
pub fn init(cx: &mut App) {
    gpui_kit::init(cx);
    menu::init(cx);
    // Tab would leave a menu open behind it, where Escape no longer closes it.
    cx.bind_keys(["tab", "shift-tab"].map(|key| KeyBinding::new(key, Cancel, Some("PopupMenu"))));
    theme::init(cx);
}

pub type OnSelect = Rc<dyn Fn(&mut Window, &mut App)>;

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
    Button::new(id)
        .ghost()
        .when(compact, |button| button.xsmall())
        .icon(icon)
        .tooltip(name)
        .disabled(!enabled)
        .track_focus(focus)
        .on_click(on_click)
}

/// The narrowest window, in points of the usual text, where the bar above a
/// screen has room for the words of a second button.
const ROOM_FOR_WORDS: f32 = 900.;

/// The lowest window, in points of the usual text, where the bars above a
/// screen leave enough room for the screen itself. Only larger text gets there.
const ROOM_FOR_BARS: f32 = 400.;

/// The same for its width, and for a panel beside the work.
const ROOM_FOR_PANEL: f32 = 640.;

/// Whether a panel takes the place of the work and does not stand beside it.
pub fn is_narrow(window: &Window, cx: &App) -> bool {
    in_points(window.viewport_size().width, cx) < ROOM_FOR_PANEL
}

/// Whether what is around a screen has to scroll with it.
pub fn is_low(window: &Window, cx: &App) -> bool {
    in_points(height(window, cx), cx) < ROOM_FOR_BARS
}

/// The height of the window below the menus, which are in it on Linux.
pub fn height(window: &Window, cx: &App) -> Pixels {
    window.viewport_size().height - app_menu::AppMenus::height(window, cx)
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
        let button = Button::new(self.id)
            .outline()
            .on_click(move |_, window, cx| on_press(window, cx));
        let button = if in_points(window.viewport_size().width, cx) < ROOM_FOR_WORDS {
            button.icon(self.symbol.icon()).tooltip(self.label)
        } else {
            button.label(self.label)
        };
        div().flex().flex_none().child(button)
    }
}

/// Makes `area` scroll when there is no room for all of it, and brings the
/// control that the keyboard moves to into view. `id` keeps the place in one
/// screen apart from the place in another.
pub fn scrolling(id: impl Into<ElementId>, area: Div) -> impl IntoElement {
    Scrolling {
        id: id.into(),
        children: vec![area.flex_none().min_h_full().into_any_element()],
        header: None,
    }
}

/// A bar that scrolls away to make room for a full page.
pub fn scrolling_page(
    id: impl Into<ElementId>,
    bar: Option<AnyElement>,
    page: impl IntoElement,
    page_has_focus: bool,
) -> impl IntoElement {
    let header = PageHeader {
        present: bar.is_some(),
        page_has_focus,
    };
    Scrolling {
        id: id.into(),
        children: vec![
            div().flex_none().children(bar).into_any_element(),
            div().flex_none().h_full().child(page).into_any_element(),
        ],
        header: Some(header),
    }
}

#[derive(Clone, Debug, PartialEq, gpui_kit::Action)]
#[action(namespace = console, no_json)]
pub(crate) struct RevealBounds(pub(crate) Bounds<Pixels>);

#[derive(IntoElement)]
struct Scrolling {
    id: ElementId,
    children: Vec<AnyElement>,
    header: Option<PageHeader>,
}

struct PageHeader {
    present: bool,
    page_has_focus: bool,
}

impl RenderOnce for Scrolling {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let handle = window
            .use_keyed_state(self.id.clone(), cx, |_, _| ScrollHandle::new())
            .read(cx)
            .clone();
        let scroll = handle.clone();
        if let Some(header) = self.header {
            let previous = window.use_keyed_state("page-has-header", cx, |_, _| header.present);
            if *previous.read(cx) != header.present {
                previous.update(cx, |present, _| *present = header.present);
                if header.present && header.page_has_focus {
                    // A new bar leaves room for the control the keyboard is on.
                    handle.scroll_to_top_of_item(1);
                }
            }
        }
        let area = div()
            .id(self.id.clone())
            .flex()
            .flex_col()
            .size_full()
            .overflow_y_scroll()
            .lock_scroll_axis()
            .track_scroll(&handle)
            .children(self.children);
        div()
            .id("scroll-area")
            // The tests compare the place of the focus with this.
            .test_support()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .on_action(move |reveal: &RevealBounds, window, cx| {
                let viewport = scroll.bounds();
                let mut offset = scroll.offset();
                let shift = if reveal.0.top() < viewport.top() {
                    viewport.top() - reveal.0.top()
                } else {
                    (viewport.bottom() - reveal.0.bottom()).min(px(0.))
                };
                offset.y = (offset.y + shift).clamp(-scroll.max_offset().y, px(0.));
                scroll.set_offset(offset);
                window.refresh();
                cx.stop_propagation();
            })
            .child(gpui_kit::base::ScrollBounce::new(
                (self.id, "bounce"),
                &handle,
                area,
            ))
            .vertical_scrollbar(&handle)
    }
}

/// An index beside a scrollable settings page. In a narrow window the same
/// controls wrap above the sections, in the same keyboard order.
pub fn indexed_sections(
    name: &'static str,
    sections: Vec<(&'static str, AnyElement)>,
    scroll: &ScrollHandle,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let narrow = in_points(window.viewport_size().width, cx) < 720.;
    let buttons = sections
        .iter()
        .enumerate()
        .map(|(index, (label, _))| {
            let scroll = scroll.clone();
            let id = ElementId::Name(format!("settings-section-{index}").into());
            let scroll_index = index + usize::from(narrow);
            Button::new(id)
                .ghost()
                .label(*label)
                .on_click(move |_, window, _| {
                    scroll.scroll_to_top_of_item(scroll_index);
                    window.refresh();
                })
        })
        .collect::<Vec<_>>();
    let index = div()
        .id("settings-index")
        .role(Role::Navigation)
        .aria_label(name)
        .flex()
        .flex_none()
        .items_start()
        .gap_1()
        .when(narrow, |index| index.flex_wrap())
        .when(!narrow, |index| index.flex_col().w(points(120.)))
        .children(buttons);
    let (above, beside) = if narrow {
        (Some(index), None)
    } else {
        (None, Some(index))
    };
    div()
        .flex()
        .min_h_0()
        .flex_1()
        .gap_4()
        .pt_4()
        .px_4()
        .children(beside)
        .child(
            div()
                .id("scroll-area")
                .test_support()
                .track_scroll(scroll)
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .gap_6()
                .pr_4()
                .pb_4()
                .overflow_y_scroll()
                .children(above)
                .children(sections.into_iter().map(|(_, section)| section))
                .vertical_scrollbar(scroll),
        )
}

/// Gives a scrollable surface with its own offset a visible vertical thumb.
pub fn scrollbar(id: &'static str, handle: &(impl ScrollbarHandle + Clone)) -> impl IntoElement {
    Scrollbar::vertical(handle)
        .id(id)
        .mode(ScrollbarMode::Always)
        // It lies on surfaces of more than one color.
        .styles(|styles| styles.track(|track| track.bg(gpui_kit::transparent_black())))
}

/// Shows around `view` that the keyboard works in it. This is for one that
/// draws what is in it by itself, where nothing may be selected yet.
pub fn focus_frame(
    view: impl IntoElement,
    focus: &FocusHandle,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let shown = focus.is_focused(window) && window.last_input_was_keyboard();
    let edge = if shown {
        cx.theme().ring
    } else {
        gpui_kit::transparent_black()
    };
    div()
        .relative()
        .size_full()
        .child(view)
        .child(div().absolute().inset_0().border_1().border_color(edge))
}

/// The title of a screen.
pub fn title(text: impl Into<SharedString>) -> impl IntoElement {
    let text = text.into();
    div()
        .id("screen-title")
        .test_support()
        .role(Role::Heading)
        .aria_level(1)
        .aria_label(text.clone())
        .text_xl()
        .font_semibold()
        .child(text)
}

/// Paragraphs of text. The first one leads and the rest support it.
pub fn paragraphs(id: &'static str, texts: Vec<String>, cx: &App) -> impl IntoElement {
    let texts = texts.into_iter().enumerate().map(|(index, text)| {
        // Without its own id a label is dropped from what is read out.
        let label = Label::new(text).id(index);
        if index == 0 {
            label
        } else {
            label.text_color(cx.theme().muted_foreground)
        }
    });
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap_1()
        .max_w_128()
        .children(texts)
}

/// A button with words on it.
pub fn button(
    id: &'static str,
    label: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    // As wide as its words, not as the column it is in.
    div()
        .flex()
        .child(Button::new(id).outline().label(label).on_click(on_click))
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
        Button::new(id)
            .outline()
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
        Button::new(id)
            .outline()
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
    div().flex().ml(px(-8.)).child(
        Button::new(id)
            .ghost()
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
        Button::new(id)
            .primary()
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
        Button::new(id)
            .primary()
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
        Button::new(id)
            .danger()
            .label(label)
            .disabled(!enabled)
            .on_click(on_click),
    )
}

/// A text field with a visible label, which is also its name for a
/// screen reader. A secret field hides what is typed and does not expose it.
/// A clone is the same field.
#[derive(Clone)]
pub struct Field {
    id: &'static str,
    label: &'static str,
    state: FieldState,
    /// The area to scroll the field into view in, the next time it is drawn.
    reveal: Rc<RefCell<Option<ScrollHandle>>>,
}

#[derive(Clone)]
enum FieldState {
    Line {
        input: Entity<InputState>,
        secret: bool,
        pasted: Entity<Option<Pasted>>,
    },
    Multiline(Entity<TextareaState>),
}

/// A text with line breaks or tabs for a field of one line. The field leaves
/// them out, which breaks a private key or a settings file without a word.
struct Pasted {
    whole: Secret,
    /// What the field holds for it.
    line: Secret,
}

/// Whether `now` still is `before` for the most part, and not another text that
/// took its place. An edit leaves what is in front of it and behind it.
fn is_edited(before: &str, now: &str) -> bool {
    let front = before.bytes().zip(now.bytes());
    let front = front.take_while(|(one, other)| one == other).count();
    let behind = before.bytes().rev().zip(now.bytes().rev());
    let behind = behind.take_while(|(one, other)| one == other).count();
    front + behind > before.len() / 2
}

impl Field {
    pub fn new(
        id: &'static str,
        label: &'static str,
        secret: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let state = cx.new(|cx| InputState::new(window, cx).masked(secret));
        Self {
            id,
            label,
            state: FieldState::Line {
                input: state,
                secret,
                pasted: cx.new(|_| None),
            },
            reveal: Rc::default(),
        }
    }

    pub fn multiline(
        id: &'static str,
        label: &'static str,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let rows = |window: &Window, cx: &App| {
            ((in_points(window.viewport_size().height, cx) / 80.).floor() as usize).clamp(3, 16)
        };
        let state = cx.new(|cx| {
            cx.observe_window_bounds(window, move |state: &mut TextareaState, window, cx| {
                state.set_rows(rows(window, cx), cx);
            })
            .detach();
            cx.observe_global_in::<text_size::TextSize>(window, move |state, window, cx| {
                state.set_rows(rows(window, cx), cx);
            })
            .detach();
            TextareaState::new(window, cx).rows(rows(window, cx))
        });
        Self {
            id,
            label,
            state: FieldState::Multiline(state),
            reveal: Rc::default(),
        }
    }

    pub fn value(&self, cx: &App) -> String {
        match &self.state {
            FieldState::Line { input, pasted, .. } => Self::whole(input, pasted, cx).map_or_else(
                || input.read(cx).value().to_string(),
                |whole| whole.expose().to_owned(),
            ),
            FieldState::Multiline(input) => input.read(cx).value().to_string(),
        }
    }

    /// The pasted text as it was, while the field holds nothing else.
    fn whole<'a>(
        input: &Entity<InputState>,
        pasted: &Entity<Option<Pasted>>,
        cx: &'a App,
    ) -> Option<&'a Secret> {
        let pasted = pasted.read(cx).as_ref()?;
        let same = input.read(cx).value() == pasted.line.expose();
        same.then_some(&pasted.whole)
    }

    /// What is said of a pasted text: that it is kept as it was, or that an edit
    /// in the field took its line breaks or tabs away.
    fn note(&self, cx: &App) -> Option<String> {
        let FieldState::Line {
            input,
            pasted: saved,
            ..
        } = &self.state
        else {
            return None;
        };
        if let Some(whole) = Self::whole(input, saved, cx) {
            return Some(pasted(whole.expose()));
        }
        let pasted = saved.read(cx).as_ref()?;
        let state = input.read(cx);
        is_edited(pasted.line.expose(), &state.value()).then(|| PASTE_LOST.into())
    }

    /// Pastes into a secret field. A line break at the end of a password was
    /// only copied with it. A text with other line breaks or with tabs takes the
    /// place of what the field holds, and is kept as it is.
    fn paste(&self, text: &str, window: &mut Window, cx: &mut App) -> bool {
        let FieldState::Line {
            input,
            pasted: saved,
            ..
        } = &self.state
        else {
            return false;
        };
        let line = text.trim_end_matches(['\r', '\n']);
        if line.contains(['\r', '\n', '\t']) {
            let several = line.contains(['\r', '\n']);
            let whole = if several { text } else { line };
            // Words on two lines stay two words for who edits them here.
            let shown = whole.replace("\r\n", " ").replace(['\r', '\n'], " ");
            self.set(&shown, window, cx);
            // What the field made of it, which is not always what it was given.
            let held = input.read(cx).value().to_string();
            let pasted = Pasted {
                whole: Secret::new(whole.to_owned()),
                line: Secret::new(held),
            };
            saved.update(cx, |held, cx| {
                *held = Some(pasted);
                cx.notify();
            });
            return true;
        }
        if line.len() == text.len() {
            return false;
        }
        let line = line.to_owned();
        input.update(cx, |state, cx| state.replace(line, window, cx));
        true
    }

    /// Replaces what the field holds, such as a name to edit.
    pub fn set(&self, text: &str, window: &mut Window, cx: &mut App) {
        let text = text.to_owned();
        match &self.state {
            FieldState::Line { input, pasted, .. } => {
                pasted.update(cx, |pasted, _| *pasted = None);
                input.update(cx, |state, cx| state.set_value(text, window, cx));
            }
            FieldState::Multiline(input) => {
                input.update(cx, |state, cx| state.set_value(text, window, cx))
            }
        }
    }

    /// Empties the field, with its undo history.
    pub fn clear(&self, window: &mut Window, cx: &mut App) {
        self.set("", window, cx);
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match &self.state {
            FieldState::Line { input, .. } => input.update(cx, |state, cx| state.focus(window, cx)),
            FieldState::Multiline(input) => input.update(cx, |state, cx| state.focus(window, cx)),
        }
    }

    fn handle(&self, cx: &App) -> FocusHandle {
        match &self.state {
            FieldState::Line { input, .. } => input.focus_handle(cx),
            FieldState::Multiline(input) => input.focus_handle(cx),
        }
    }

    pub fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.handle(cx).is_focused(window)
    }

    /// Whether the window shows the field now, in view or not.
    pub fn is_drawn(&self, window: &Window, cx: &App) -> bool {
        self.handle(cx).is_rendered(window)
    }

    /// Scrolls `area` to the field when it is drawn again.
    pub fn reveal_in(&self, area: &ScrollHandle) {
        *self.reveal.borrow_mut() = Some(area.clone());
    }

    /// Calls `submit` on Enter, or on Command/Ctrl+Enter in a multiline field.
    pub fn on_submit<V: 'static>(
        &self,
        window: &mut Window,
        cx: &mut Context<V>,
        submit: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    ) -> Subscription {
        match &self.state {
            FieldState::Line { input, .. } => {
                cx.subscribe_in(input, window, move |view, _, event, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        submit(view, window, cx);
                    }
                })
            }
            FieldState::Multiline(input) => {
                cx.subscribe_in(input, window, move |view, _, event, window, cx| {
                    if matches!(
                        event,
                        InputEvent::PressEnter {
                            secondary: true,
                            ..
                        }
                    ) {
                        submit(view, window, cx);
                    }
                })
            }
        }
    }

    /// Calls `changed` whenever what the field holds changes.
    pub fn on_change<V: 'static>(
        &self,
        cx: &mut Context<V>,
        changed: impl Fn(&mut V, &mut Context<V>) + 'static,
    ) -> Subscription {
        let on_change = move |view: &mut V, event: &InputEvent, cx: &mut Context<V>| {
            if matches!(event, InputEvent::Change) {
                changed(view, cx);
            }
        };
        match &self.state {
            FieldState::Line { input, .. } => {
                cx.subscribe(input, move |view, _, event, cx| on_change(view, event, cx))
            }
            FieldState::Multiline(input) => {
                cx.subscribe(input, move |view, _, event, cx| on_change(view, event, cx))
            }
        }
    }

    pub fn render(&self, cx: &App) -> impl IntoElement {
        self.render_in(false, cx)
    }

    pub fn id(&self) -> &'static str {
        self.id
    }

    pub fn render_in(&self, full: bool, cx: &App) -> impl IntoElement {
        self.render_with_error(full, None, cx)
    }

    pub fn render_with_error(
        &self,
        full: bool,
        error: Option<&'static str>,
        cx: &App,
    ) -> impl IntoElement {
        let note = self.note(cx);
        let input = match &self.state {
            FieldState::Line { input, secret, .. } => Input::new(input)
                .id("input")
                .aria_label(self.label)
                .when(*secret, |input| {
                    let field = self.clone();
                    input.on_paste(move |pasted, window, cx| {
                        pasted
                            .text()
                            .is_some_and(|text| field.paste(&text, window, cx))
                    })
                })
                .into_any_element(),
            FieldState::Multiline(input) => Textarea::new(input)
                .font_family(theme::mono(cx))
                .aria_label(self.label)
                .into_any_element(),
        };
        let reveal = self.reveal.clone();
        div()
            .on_children_prepainted(move |children, window, cx| {
                if let Some(area) = reveal.take() {
                    scroll_to(&area, children, false, window, cx);
                }
            })
            .id(self.id)
            .flex()
            .flex_col()
            .gap_1()
            .min_w_0()
            .when(!full, |field| field.max_w_96())
            .when(matches!(self.state, FieldState::Multiline(_)), |field| {
                field
                    .capture_action(|_: &IndentInline, window, cx| {
                        window.focus_next(cx);
                        cx.stop_propagation();
                    })
                    .capture_action(|_: &OutdentInline, window, cx| {
                        window.focus_prev(cx);
                        cx.stop_propagation();
                    })
            })
            .child(
                Label::new(self.label)
                    .id("label")
                    .text_sm()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(input)
            .children(error.map(|error| {
                div()
                    .id("field-error")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(error)
                    .text_sm()
                    .text_color(cx.theme().foreground)
                    .child(error)
            }))
            .children(note.map(|note| {
                Label::new(note)
                    .id("lines")
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
            }))
    }
}

/// Scrolls `area` after this frame so that what was drawn at `parts` is in view,
/// or at the top of it with `first`.
pub fn scroll_to(
    area: &ScrollHandle,
    parts: Vec<Bounds<Pixels>>,
    first: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(bounds) = parts.into_iter().reduce(|a, b| a.union(&b)) else {
        return;
    };
    let top = bounds.top() - area.offset().y;
    let bottom = bounds.bottom() - area.offset().y;
    let area = area.clone();
    window.defer(cx, move |window, _| {
        let seen = area.bounds();
        let mut offset = area.offset();
        let y = if first || top + offset.y < seen.top() {
            seen.top() - top
        } else {
            offset.y
        };
        // The end counts most where not all of it fits: a field is below its
        // name and what is wrong with it.
        let y = y.min(seen.bottom() - bottom);
        let y = y.clamp(-area.max_offset().y, px(0.));
        if offset.y != y {
            offset.y = y;
            area.set_offset(offset);
            window.refresh();
        }
    });
}

/// More options than this stand side by side.
const MANY_OPTIONS: usize = 8;

/// One of a few choices, such as a role, with a visible name that is also
/// its name for a screen reader. Each option is an id and its words. The
/// choices are one Tab stop: the arrow keys move between them and choose,
/// and Space chooses the one with the focus. Many short ones stand side by
/// side, so that they do not push the rest of a form away.
pub fn choice(
    id: impl Into<ElementId>,
    name: &'static str,
    options: Vec<(String, String)>,
    selected: Option<usize>,
    on_change: impl Fn(usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let group = if options.len() > MANY_OPTIONS {
        RadioGroup::horizontal("options")
    } else {
        RadioGroup::vertical("options")
    };
    let group = group
        .selected_index(selected)
        .on_click(move |index, window, cx| on_change(*index, window, cx))
        .children(
            options
                .into_iter()
                .map(|(id, label)| Radio::new(SharedString::from(id)).label(label)),
        );
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(name)
        .flex()
        .flex_col()
        .gap_1()
        .max_w_96()
        .child(
            Label::new(name)
                .id("label")
                .text_sm()
                .text_color(cx.theme().muted_foreground),
        )
        .child(group)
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
        let button = Button::new(label).label(label);
        let button = button
            .ghost()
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
        .gap_1()
        .children(buttons)
}

/// A box to tick, with its words as its name.
pub fn check(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
    on_change: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div().flex().child(
        Checkbox::new(id)
            .label(label.into())
            // Its words wrap where they do not fit on one line.
            .min_w_0()
            .checked(checked)
            .on_click(move |checked, window, cx| on_change(*checked, window, cx)),
    )
}

pub fn choice_check(
    id: impl Into<ElementId>,
    label: String,
    checked: bool,
    unavailable: Option<&'static str>,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let name = unavailable.map_or_else(|| label.clone(), |reason| format!("{label}. {reason}"));
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            Checkbox::new(id)
                .label(label)
                .accessibility_label(name)
                .min_w_0()
                .checked(checked)
                .disabled(unavailable.is_some())
                .on_click(on_change),
        )
        .children(unavailable.map(|reason| quiet(reason, cx)))
}
/// Controls side by side, such as the buttons of a form.
pub fn row(id: impl Into<ElementId>, children: Vec<gpui_kit::AnyElement>) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .children(children)
}

/// A titled part of a screen.
pub fn section(
    id: &'static str,
    title: &'static str,
    content: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    wide_section(id, title, content, cx).max_w_128()
}

/// A titled part of a screen or a card that uses its whole width.
pub fn wide_section(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    content: impl IntoElement,
    cx: &App,
) -> Stateful<Div> {
    let title = title.into();
    part(id, title.clone())
        .child(heading(title, cx))
        .child(content)
}

/// The same with what can be done to it, such as adding one more, in the line
/// of its title. It goes on below the title where there is no room.
pub fn section_with(
    id: &'static str,
    title: &'static str,
    action: impl IntoElement,
    content: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    let head = div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x_4()
        .gap_y_2()
        .child(heading(title, cx))
        .child(action);
    part(id, title.into()).child(head).child(content)
}

fn part(id: impl Into<ElementId>, title: SharedString) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(title)
        .flex()
        .flex_col()
        .gap_3()
}

fn heading(title: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    Label::new(title)
        .id("title")
        .text_sm()
        .font_semibold()
        .text_color(cx.theme().muted_foreground)
}

/// The work, with its details at the right of it when there are any.
pub fn beside(work: impl IntoElement, details: Option<AnyElement>, _: &App) -> impl IntoElement {
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .child(div().flex_1().min_w_0().h_full().child(work))
        .children(details)
}

/// Names and their values, one pair to a row.
pub fn fields(id: &'static str, pairs: Vec<(&'static str, String)>, cx: &App) -> impl IntoElement {
    let quiet = cx.theme().muted_foreground;
    let rows = pairs
        .into_iter()
        .enumerate()
        .map(move |(index, (name, value))| {
            div()
                .id(index)
                .flex()
                .gap_4()
                .child(
                    Label::new(name)
                        .id("name")
                        .w_32()
                        .flex_none()
                        .text_color(quiet),
                )
                .child(Label::new(value).id("value").min_w_0())
        });
    div().id(id).flex().flex_col().gap_2().children(rows)
}

/// A list of rows, each with a main text and a quieter one beside it.
pub fn list(
    id: &'static str,
    name: &'static str,
    rows: Vec<(String, &'static str)>,
    cx: &App,
) -> impl IntoElement {
    let quiet = cx.theme().muted_foreground;
    let rows = rows
        .into_iter()
        .enumerate()
        .map(move |(index, (main, beside))| {
            div()
                .id(index)
                .role(Role::ListItem)
                .aria_label(SharedString::from(format!("{main}, {beside}")))
                .flex()
                .justify_between()
                .gap_4()
                .py_2()
                .child(Label::new(main).id("main").min_w_0())
                .child(
                    Label::new(beside)
                        .id("beside")
                        .flex_none()
                        .text_color(quiet),
                )
        });
    div()
        .id(id)
        .role(Role::List)
        .aria_label(name)
        .flex()
        .flex_col()
        .children(rows)
}

/// A row of [`rows`].
pub struct ListRow {
    pub main: String,
    pub beside: String,
    /// What a screen reader reads for the row.
    pub name: String,
    /// The row in use has a tone and a dot, as in the navigation.
    pub current: bool,
    /// Buttons at the end of the row.
    pub actions: Vec<gpui_kit::AnyElement>,
}

/// A list of rows, each with a main text, a quieter one below it and buttons.
pub fn rows(
    id: &'static str,
    name: &'static str,
    rows: Vec<ListRow>,
    cx: &App,
) -> impl IntoElement {
    let quiet = cx.theme().muted_foreground;
    let tone = cx.theme().sidebar_accent;
    let dot = cx.theme().sidebar_accent_foreground;
    let large = text_size::percent(cx) > 100;
    let rows = rows.into_iter().enumerate().map(move |(index, row)| {
        div()
            .id(index)
            .role(Role::ListItem)
            .aria_label(SharedString::from(row.name))
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .px_2()
            .py_2()
            .rounded_md()
            .when(row.current, |this| this.bg(tone))
            // Larger text puts the buttons below what they are for.
            .when(large, |this| this.flex_wrap())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .when(row.current, |this| {
                        this.child(div().flex_none().size_1p5().rounded_full().bg(dot))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(Label::new(row.main).id("main"))
                            .child(
                                Label::new(row.beside)
                                    .id("beside")
                                    .text_sm()
                                    .text_color(quiet),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .max_w_full()
                    .when(large, |this| this.flex_wrap())
                    .gap_2()
                    .children(row.actions),
            )
    });
    div()
        .id(id)
        .role(Role::List)
        .aria_label(name)
        .flex()
        .flex_col()
        .gap_1()
        .children(rows)
}

/// What a screen shows for data it reads, in every state but
/// [`LiveState::Loaded`], which `loaded` draws. A screen shows its own
/// signed-out form, with [`signed_out`], before it gets here.
pub struct LiveText {
    /// Said while the read is on its way, such as "Loading organisations…".
    pub loading: &'static str,
    /// Said when the API answered with nothing to show.
    pub empty: Vec<String>,
}

/// The states of data that a screen reads. `id` names this part of the
/// screen, so two of them can sit on one screen. A failed read offers Try
/// again, which calls `reload`.
pub fn live<T>(
    id: &'static str,
    state: &LiveState<T>,
    text: LiveText,
    reload: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    loaded: impl FnOnce(&T) -> gpui_kit::AnyElement,
    cx: &App,
) -> impl IntoElement {
    let content = match state {
        // Signed out only until the read starts: the screen says the rest.
        LiveState::SignedOut | LiveState::Loading => {
            paragraphs("loading", vec![text.loading.into()], cx).into_any_element()
        }
        LiveState::Empty => paragraphs("empty", text.empty, cx).into_any_element(),
        LiveState::Failed(wording) => div()
            .flex()
            .flex_col()
            .gap_3()
            .child(problem("failed", wording, cx))
            .child(button("reload", TRY_AGAIN, reload))
            .into_any_element(),
        LiveState::Loaded(value) => loaded(value),
    };
    div().id(id).test_support().child(content)
}

/// What a screen that reads from the API shows while nobody is signed in:
/// why, and Try again when connecting again could help.
pub fn signed_out(
    texts: Vec<String>,
    action: Option<&'static str>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(paragraphs("unavailable", texts, cx))
        .when_some(action, move |this, label| {
            this.child(button("try-again", label, on_click))
        })
}

/// How wide a dialog is, in points of the usual text.
const DIALOG: f32 = 448.;

/// Opens a dialog over the window, named by `title`, with `content` inside.
/// Focus stays inside it, and returns to where it was when the dialog closes.
/// A `dismissable` dialog also closes with Escape, its close button or a
/// click beside it; otherwise only `content` can close it, with
/// [`close_dialog`].
pub fn open_dialog(
    title: &'static str,
    content: gpui_kit::AnyView,
    dismissable: bool,
    window: &mut Window,
    cx: &mut App,
) {
    open_dialog_while(title, content, move |_| dismissable, window, cx);
}

/// Opens a dialog as [`open_dialog`] does, which is dismissable only while
/// `dismissable` says so, such as not while a change that it shows the
/// outcome of is on its way. It is asked each time the dialog is drawn.
pub fn open_dialog_while(
    title: &'static str,
    content: gpui_kit::AnyView,
    dismissable: impl Fn(&App) -> bool + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    open_dialog_with_footer(title, content, dismissable, |_| None, None, window, cx);
}

pub fn open_dialog_with_footer(
    title: &'static str,
    content: gpui_kit::AnyView,
    dismissable: impl Fn(&App) -> bool + 'static,
    footer: impl Fn(&App) -> Option<AnyElement> + 'static,
    scroll: Option<ScrollHandle>,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let dismissable = dismissable(cx);
        dialog
            // It is never wider than the window.
            .w(px(DIALOG * text_size::scale(cx)))
            .title(title)
            .close_button(dismissable)
            .keyboard(dismissable)
            .overlay_closable(dismissable)
            // Enter is for what has the focus, so it goes on to a button.
            // From a choice, which does nothing with it, it would close the
            // dialog without an answer.
            .on_ok(|_, _, cx| {
                cx.propagate();
                false
            })
            .map(|dialog| match &scroll {
                Some(scroll) => {
                    let scroll = scroll.clone();
                    let view = content.clone();
                    dialog.content(move |body, _, _| {
                        body.min_h_0().child(indexed_scroll(
                            div()
                                .id("scroll-area")
                                .test_support()
                                .flex()
                                .flex_col()
                                .min_h_0()
                                .overflow_y_scroll()
                                // The scrollbar overlays the body. Put its track in the
                                // dialog padding so the form keeps its usual right edge.
                                .mr(-px(12.))
                                .track_scroll(&scroll)
                                .child(div().pr(px(12.)).child(view.clone())),
                            &scroll,
                        ))
                    })
                }
                None => dialog.child(content.clone()),
            })
            .when_some(footer(cx), |dialog, footer| dialog.footer(footer))
    });
}

/// Closes the dialog on top, and gives the focus back.
pub fn close_dialog(window: &mut Window, cx: &mut App) {
    window.close_dialog(cx);
}

/// Whether a dialog is open.
pub fn has_dialog(window: &mut Window, cx: &mut App) -> bool {
    window.has_active_dialog(cx)
}

/// Puts text on the system clipboard.
pub fn copy(text: &str, cx: &mut App) {
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.to_owned()));
}

/// A small button that copies `value`, and shows for a moment that it did.
pub fn copy_button(
    id: impl Into<ElementId>,
    value: impl Into<SharedString>,
    name: impl Into<SharedString>,
) -> impl IntoElement {
    Clipboard::new(id).value(value).accessibility_label(name)
}

/// A short piece of program output that can be selected with the mouse
/// or keyboard, with the original line breaks.
#[derive(IntoElement)]
pub struct SelectableCode {
    pub id: &'static str,
    pub name: &'static str,
    pub text: String,
}

impl RenderOnce for SelectableCode {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id, cx, |window, cx| {
            TextareaState::new(window, cx)
                .rows(self.text.lines().count().clamp(1, 6))
                .default_value(self.text.clone())
        });
        if state.read(cx).value().as_ref() != self.text {
            state.update(cx, |state, cx| {
                state.set_rows(self.text.lines().count().clamp(1, 6), cx);
                state.set_value(self.text, window, cx);
            });
        }
        div()
            .id(self.id)
            .capture_action(|_: &IndentInline, window, cx| {
                window.focus_next(cx);
                cx.stop_propagation();
            })
            .capture_action(|_: &OutdentInline, window, cx| {
                window.focus_prev(cx);
                cx.stop_propagation();
            })
            .child(
                Textarea::new(&state)
                    .readonly(true)
                    .appearance(false)
                    .bordered(false)
                    .font_family(theme::mono(cx))
                    .aria_label(self.name),
            )
    }
}

/// Routes an entire trackpad gesture to the indexed viewport where it starts.
pub fn indexed_scroll(area: impl ScrollableElement, handle: &ScrollHandle) -> ScrollBounce {
    scrolling_gestures(
        "indexed-scroll-gestures",
        handle,
        area.vertical_scrollbar(handle),
    )
}

pub(crate) fn scrolling_gestures(
    id: impl Into<ElementId>,
    handle: &(impl ScrollbarHandle + Clone),
    area: impl IntoElement,
) -> ScrollBounce {
    ScrollBounce::new(id, handle, area)
}

/// Paragraphs of text set apart, such as a warning in a dialog.
pub fn note(id: &'static str, texts: Vec<String>, cx: &App) -> impl IntoElement {
    div()
        .id(id)
        .p_3()
        .rounded_md()
        .bg(cx.theme().muted)
        .child(paragraphs("text", texts, cx))
}

/// Controls that belong together, such as boxes to tick, under a visible
/// name that is also their name for a screen reader.
pub fn group(
    id: &'static str,
    name: &'static str,
    children: Vec<gpui_kit::AnyElement>,
    cx: &App,
) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(name)
        .flex()
        .flex_col()
        .gap_2()
        .child(heading(name, cx))
        .children(children)
}

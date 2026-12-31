//! Menus: one at a place of its own, such as beside the pointer, and one that
//! shows what is chosen in a bar.

use super::measure;
use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    Anchor, App, AppContext as _, Context, DismissEvent, ElementId, Entity, FocusHandle,
    Focusable as _, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Point, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _,
    Window, anchored,
    base::{ElementExt as _, FocusTrapElement as _, PopoverState, Popup, Selectable as _},
    component::{
        ActiveTheme as _, Disableable as _, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        label::Label,
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    },
    deferred, div,
};

use super::OnSelect;

gpui_kit::actions!(frame_menu, [Next, Previous]);

pub(super) fn init(cx: &mut App) {
    cx.bind_keys([
        gpui_kit::KeyBinding::new("tab", Next, Some("FrameMenu")),
        gpui_kit::KeyBinding::new("shift-tab", Previous, Some("FrameMenu")),
    ]);
}

/// An entry of a [`Menu`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MenuEntry {
    pub label: String,
    /// Why it cannot be chosen, which is shown below its label.
    pub unavailable: Option<String>,
    /// It takes something away.
    pub danger: bool,
}

/// An open menu. The view that opened it draws it with [`Self::render`] and
/// drops it to close it.
pub struct Menu {
    menu: Entity<PopupMenu>,
    /// Kept here, as the menu cannot be read while one of its entries acts.
    focus: FocusHandle,
    at: Point<Pixels>,
    _closed: Subscription,
}

impl Menu {
    /// Opens a menu with its top left corner here in the window, or where it
    /// fits. A line divides the sections. It takes the focus, so `on_choose`,
    /// which gets the index of the entry counted over all sections, and
    /// `on_close` give it back.
    pub fn open<V: 'static>(
        name: impl Into<SharedString>,
        sections: Vec<Vec<MenuEntry>>,
        at: Point<Pixels>,
        on_choose: impl Fn(&mut V, usize, &mut Window, &mut Context<V>) + 'static,
        on_close: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Self {
        let on_choose = Rc::new(on_choose);
        let view = cx.weak_entity();
        let menu = PopupMenu::build(window, cx, |menu, window, _| {
            let mut menu = menu
                .accessibility_label(name)
                .min_w(measure::MENU_MIN.to_pixels(window.rem_size()))
                .max_w(measure::MENU.to_pixels(window.rem_size()));
            let mut index = 0;
            for section in sections {
                if index > 0 && !section.is_empty() {
                    menu = menu.separator();
                }
                for entry in section {
                    let (view, on_choose, chosen) = (view.clone(), on_choose.clone(), index);
                    index += 1;
                    menu = menu.item(item(entry).on_click(move |_, window, cx| {
                        let _ = view.update(cx, |view, cx| on_choose(view, chosen, window, cx));
                    }));
                }
            }
            menu
        });
        let focus = menu.focus_handle(cx);
        window.focus(&focus, cx);
        let closed = cx.subscribe_in(
            &menu,
            window,
            move |view, _, _: &DismissEvent, window, cx| {
                on_close(view, window, cx);
            },
        );
        Self {
            menu,
            focus,
            at,
            _closed: closed,
        }
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    pub(crate) fn render(&self) -> impl IntoElement {
        let menu = anchored()
            .position(self.at)
            .snap_to_window_with_margin(measure::WINDOW_MARGIN)
            .child(self.menu.clone());
        deferred(menu).with_priority(1)
    }
}

fn item(entry: MenuEntry) -> PopupMenuItem {
    let Some(reason) = entry.unavailable else {
        let item = PopupMenuItem::new(entry.label);
        return if entry.danger { item.danger() } else { item };
    };
    let name = format!("{}. {reason}", entry.label);
    let (label, reason) = (SharedString::from(entry.label), SharedString::from(reason));
    PopupMenuItem::element(move |_, _| {
        div()
            .flex()
            .flex_col()
            .py(measure::XS)
            .child(label.clone())
            .child(
                div()
                    .text_size(measure::DETAIL)
                    .whitespace_normal()
                    .child(reason.clone()),
            )
    })
    .accessibility_label(name)
    .disabled(true)
}

/// A row in the frame menus. A connection has a title and an independent
/// status, so neither the menu nor assistive technology repeats the state.
pub struct FrameEntry {
    pub profile: Option<String>,
    pub title: String,
    pub status: Option<&'static str>,
    pub detail: Option<String>,
    pub unavailable: bool,
}

impl FrameEntry {
    fn same_entry(&self, other: &Self) -> bool {
        match (&self.profile, &other.profile) {
            (Some(one), Some(other)) => one == other,
            (None, None) => self.title == other.title,
            _ => false,
        }
    }

    fn label(&self) -> String {
        let mut label = self.title.clone();
        if let Some(status) = self.status {
            label.push_str(", ");
            label.push_str(status);
        }
        if let Some(detail) = &self.detail {
            label.push_str(", ");
            label.push_str(detail);
        }
        label
    }
}

type MenuAction = Rc<dyn Fn(&mut Window, &mut App)>;
type ChooseRow = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// A menu fixed to the control that opened it. The project list can move
/// independently of its footer.
pub struct FrameMenu {
    name: &'static str,
    rows: Vec<FrameEntry>,
    breaks: Vec<usize>,
    pinned: Option<usize>,
    button: gpui_kit::Bounds<Pixels>,
    above: bool,
    focus: FocusHandle,
    scroll: gpui_kit::ScrollHandle,
    selected: Option<usize>,
    choose: ChooseRow,
    close: MenuAction,
    _resize: Subscription,
}

impl FrameMenu {
    #[allow(
        clippy::too_many_arguments,
        reason = "every argument is a separate fact"
    )]
    pub fn open(
        name: &'static str,
        sections: Vec<Vec<FrameEntry>>,
        pinned: bool,
        button: gpui_kit::Bounds<Pixels>,
        above: bool,
        choose: ChooseRow,
        close: MenuAction,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let (rows, breaks) = Self::entries(sections);
        let viewport = window.viewport_size();
        let menu = cx.new(|cx: &mut Context<Self>| Self {
            _resize: cx.observe_window_bounds(window, move |menu, window, cx| {
                if window.viewport_size() != viewport {
                    (menu.close)(window, cx);
                }
            }),
            name,
            pinned: pinned.then(|| rows.len().saturating_sub(1)),
            rows,
            breaks,
            button,
            above,
            focus: cx.focus_handle(),
            scroll: gpui_kit::ScrollHandle::new(),
            selected: None,
            choose,
            close,
        });
        let focus = menu.read(cx).focus.clone();
        window.focus(&focus, cx);
        menu
    }

    fn entries(sections: Vec<Vec<FrameEntry>>) -> (Vec<FrameEntry>, Vec<usize>) {
        let mut rows = Vec::new();
        let mut breaks = Vec::new();
        for section in sections.into_iter().filter(|section| !section.is_empty()) {
            if !rows.is_empty() {
                breaks.push(rows.len());
            }
            rows.extend(section);
        }
        (rows, breaks)
    }

    pub fn replace_entries(
        &mut self,
        name: &'static str,
        sections: Vec<Vec<FrameEntry>>,
        pinned: bool,
        choose: ChooseRow,
        cx: &mut Context<Self>,
    ) {
        let (rows, breaks) = Self::entries(sections);
        self.selected = self.selected.and_then(|index| {
            let previous = &self.rows[index];
            rows.iter()
                .position(|row| !row.unavailable && row.same_entry(previous))
        });
        self.pinned = pinned.then(|| rows.len().saturating_sub(1));
        self.name = name;
        self.rows = rows;
        self.breaks = breaks;
        self.choose = choose;
        if let Some(selected) = self.selected.filter(|index| Some(*index) != self.pinned) {
            self.scroll.scroll_to_item(selected);
        }
        cx.notify();
    }

    fn key(&mut self, event: &gpui_kit::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mut choices = (0..self.rows.len()).filter(|&i| !self.rows[i].unavailable);
        let selected = match key {
            "up" => choices.rfind(|&i| self.selected.is_none_or(|selected| i < selected)),
            "down" => choices.find(|&i| self.selected.is_none_or(|selected| i > selected)),
            "home" => choices.next(),
            "end" => choices.next_back(),
            "enter" | "space" => {
                if let Some(selected) = self.selected {
                    (self.choose)(selected, window, cx);
                }
                None
            }
            "escape" => {
                (self.close)(window, cx);
                None
            }
            _ => return,
        };
        cx.stop_propagation();
        if let Some(selected) = selected {
            self.selected = Some(selected);
            if Some(selected) != self.pinned {
                self.scroll.scroll_to_item(selected);
            }
            cx.notify();
        }
    }

    fn row(&self, index: usize, cx: &App) -> impl IntoElement {
        use gpui_kit::{base::A11yDisabledExt as _, prelude::FluentBuilder as _};
        let row = &self.rows[index];
        let name = row.label();
        let choose = self.choose.clone();
        let selected = self.selected == Some(index);
        let (ink, quiet) = (cx.theme().popover_foreground, cx.theme().muted_foreground);
        let palette = super::palette(cx);
        let item = div()
            .id(("frame-menu-item", index))
            .test_support()
            .role(Role::MenuItem)
            .aria_label(name.clone())
            .aria_selected(selected)
            .when(selected, |row| {
                row.aria_active_descendant()
                    .bg(super::look::hsla(palette.selected))
            })
            .flex()
            .flex_none()
            .flex_col()
            .justify_center()
            .min_h(measure::BAR_BUTTON)
            .pl(measure::SM)
            .pr(measure::ROW_SCROLLBAR_WIDTH)
            .py(measure::XS)
            .rounded(measure::CONTROL_CORNER)
            .text_size(measure::DETAIL)
            .text_color(if row.status.is_some() || !row.unavailable {
                ink
            } else {
                quiet
            })
            .child(
                div()
                    .id(("frame-menu-row-text", index))
                    .test_support()
                    .mr(measure::SM)
                    .child(div().truncate().child(row.title.clone()))
                    .children(row.status.map(|state| {
                        div()
                            .id("profile-state")
                            .test_support()
                            .truncate()
                            .text_size(measure::HINT)
                            .text_color(quiet)
                            .child(state)
                    })),
            )
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(name.clone()).build(window, cx)
            })
            .when(!row.unavailable, |row| {
                row.cursor_pointer()
                    .hover(|style| style.bg(super::look::hsla(palette.hover)))
                    .on_click(move |_, window, cx| choose(index, window, cx))
            })
            .a11y_disabled(row.unavailable);
        div()
            .flex()
            .flex_col()
            .flex_none()
            .children(self.breaks.contains(&index).then(|| {
                div()
                    .id(("frame-menu-divider", index))
                    .test_support()
                    .h(measure::EDGE)
                    .my(measure::XS)
                    .bg(super::look::hsla(palette.edge))
            }))
            .child(item)
    }
}

/// A short list whose caller can reveal a particular row using its scroll handle.
pub(super) fn scroll_rows(
    list: gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>>,
    height: Pixels,
    scroll: &gpui_kit::ScrollHandle,
) -> impl IntoElement {
    div()
        .relative()
        .flex()
        .flex_col()
        .min_h_0()
        .max_h(height)
        .child(
            list.flex()
                .flex_col()
                .min_h_0()
                .max_h(height)
                .track_scroll(scroll)
                .overflow_y_scroll(),
        )
        .child(super::scrollbar("row-scrollbar", scroll))
}

impl gpui_kit::Render for FrameMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::prelude::FluentBuilder as _;
        let viewport = window.viewport_size();
        let gap = measure::XS.to_pixels(window.rem_size());
        let y = if self.above {
            self.button.top() - gap
        } else {
            self.button.bottom() + gap
        };
        let available = if self.above { y } else { viewport.height - y };
        let list_end = self.pinned.unwrap_or(self.rows.len());
        let footer = if let Some(index) = self.pinned {
            let divider = if self.breaks.contains(&index) {
                2. * gap + measure::EDGE
            } else {
                measure::ORIGIN
            };
            measure::BAR_BUTTON.to_pixels(window.rem_size()) + divider
        } else {
            measure::ORIGIN
        };
        let list_height =
            (available - footer - 2. * gap - measure::DOUBLE_EDGE).max(measure::ORIGIN);
        let surface = div()
            .id("popup-menu")
            .test_support()
            .role(Role::Menu)
            .aria_label(self.name)
            .track_focus(&self.focus)
            .key_context("FrameMenu")
            .on_action(cx.listener(|menu, _: &Next, window, cx| {
                (menu.close)(window, cx);
                window.focus_next(cx);
            }))
            .on_action(cx.listener(|menu, _: &Previous, window, cx| {
                (menu.close)(window, cx);
                window.focus_prev(cx);
            }))
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down_out({
                let (close, button) = (self.close.clone(), self.button);
                move |event, window, cx| {
                    if !button.contains(&event.position) {
                        close(window, cx);
                    }
                }
            })
            .occlude()
            .flex()
            .flex_col()
            .min_h_0()
            .w(measure::SHORT_MENU
                .to_pixels(window.rem_size())
                .min(viewport.width - self.button.left() - gap))
            .max_h(available)
            .p(gap)
            .rounded(measure::CARD_CORNER)
            .shadow_md()
            .border_1()
            .border_color(super::look::hsla(super::palette(cx).edge))
            .bg(cx.theme().popover)
            .when(list_end != 0, |menu| {
                menu.child(scroll_rows(
                    div()
                        .id("frame-menu-list")
                        .test_support()
                        .children((0..list_end).map(|index| self.row(index, cx))),
                    list_height,
                    &self.scroll,
                ))
            })
            .children(self.pinned.map(|index| self.row(index, cx)));
        deferred(
            anchored()
                .anchor(if self.above {
                    Anchor::BottomLeft
                } else {
                    Anchor::TopLeft
                })
                .position(gpui_kit::point(self.button.left(), y))
                .child(surface),
        )
        .with_priority(1)
    }
}

/// Three dots that open a menu of what is seldom done, such as removing.
/// `name` says what the menu is about.
pub fn more(
    id: impl Into<ElementId>,
    name: String,
    enabled: bool,
    entries: Vec<(String, OnSelect)>,
) -> impl IntoElement {
    more_entries(
        id,
        name,
        enabled,
        entries
            .into_iter()
            .map(|(label, action)| {
                (
                    MenuEntry {
                        label,
                        unavailable: None,
                        danger: false,
                    },
                    action,
                )
            })
            .collect(),
    )
}

pub(crate) fn more_entries(
    id: impl Into<ElementId>,
    name: String,
    enabled: bool,
    entries: Vec<(MenuEntry, OnSelect)>,
) -> impl IntoElement {
    action_entries(
        Button::new(id).ghost().icon(IconName::Ellipsis),
        name,
        enabled,
        entries,
    )
}

pub(crate) fn labelled_menu(
    id: impl Into<ElementId>,
    label: &'static str,
    name: String,
    enabled: bool,
    entries: Vec<(MenuEntry, OnSelect)>,
) -> impl IntoElement {
    action_entries(Button::new(id).label(label), name, enabled, entries)
}

fn action_entries(
    trigger: Button,
    name: String,
    enabled: bool,
    entries: Vec<(MenuEntry, OnSelect)>,
) -> impl IntoElement {
    let title = name.clone();
    trigger
        .accessibility_label(name)
        .disabled(!enabled)
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            entries.iter().fold(
                menu.accessibility_label(title.clone()),
                |menu, (entry, on_select)| {
                    let on_select = on_select.clone();
                    menu.item(
                        item(entry.clone()).on_click(move |_, window, cx| on_select(window, cx)),
                    )
                },
            )
        })
}

#[derive(Clone)]
pub struct RowAction {
    pub id: ElementId,
    pub label: &'static str,
    pub name: String,
    pub unavailable: Option<&'static str>,
    pub invoke: OnSelect,
}

pub(super) fn row_actions(
    id: ElementId,
    title: String,
    entries: Vec<RowAction>,
) -> impl IntoElement {
    Button::new(id)
        .ghost()
        .icon(IconName::Ellipsis)
        .accessibility_label(title.clone())
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
            entries.iter().cloned().fold(
                menu.accessibility_label(title.clone())
                    .max_w(
                        measure::MENU_MAX_PIXELS
                            .min(window.viewport_size().width - measure::OUTER_INSET),
                    )
                    .scrollable(true),
                |menu, entry| {
                    let name = entry.unavailable.map_or(entry.name.clone(), |reason| {
                        format!("{}. {reason}", entry.name)
                    });
                    let invoke = entry.invoke;
                    menu.item(
                        PopupMenuItem::element(move |_, _| {
                            div()
                                .id(entry.id.clone())
                                .test_support()
                                .flex()
                                .flex_col()
                                .child(entry.label)
                                .children(entry.unavailable.map(|reason| {
                                    div()
                                        .text_size(measure::DETAIL)
                                        .whitespace_normal()
                                        .child(reason)
                                }))
                        })
                        .accessibility_label(name)
                        .disabled(entry.unavailable.is_some())
                        .on_click(move |_, window, cx| invoke(window, cx)),
                    )
                },
            )
        })
}

/// One thing to choose in a [`pick`].
pub struct Pick {
    pub label: String,
    /// Why it cannot be chosen, if it cannot.
    pub refused: Option<&'static str>,
}

/// A small menu that shows what is chosen, such as "Example Lab", and lists the
/// others when it opens. What cannot be chosen comes last and says why.
pub fn pick(
    id: &'static str,
    name: &'static str,
    options: Vec<Pick>,
    selected: Option<usize>,
    on_change: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    pick_with(
        Button::new(id).ghost(),
        id,
        name,
        options,
        selected,
        on_change,
    )
}

/// A [`pick`] on a line of its own, with its words on the left edge of the page.
pub(super) fn pick_on_edge(
    id: &'static str,
    name: &'static str,
    options: Vec<Pick>,
    selected: Option<usize>,
    on_change: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .ml(-measure::PICK_INSET)
        .child(pick(id, name, options, selected, on_change))
}

pub(crate) fn pick_compact(
    id: &'static str,
    name: &'static str,
    options: Vec<Pick>,
    selected: Option<usize>,
    on_change: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    pick_with(
        Button::new(id).ghost().xsmall(),
        id,
        name,
        options,
        selected,
        on_change,
    )
}

/// A [`pick`] of a form, with its name above it like a [`super::Field`].
pub(crate) fn pick_field(
    id: &'static str,
    name: &'static str,
    options: Vec<Pick>,
    selected: Option<usize>,
    on_change: impl Fn(usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let button = Button::new(id).outline();
    div()
        .id(SharedString::from(format!("{id}-field")))
        .flex()
        .flex_col()
        .gap(measure::XS)
        .child(
            Label::new(name)
                .id("label")
                .text_size(measure::BODY)
                .text_color(cx.theme().muted_foreground),
        )
        .child(pick_with(button, id, name, options, selected, on_change))
}

fn pick_with(
    button: Button,
    id: &'static str,
    name: &'static str,
    options: Vec<Pick>,
    selected: Option<usize>,
    on_change: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let shown = selected
        .and_then(|selected| options.get(selected))
        .map_or(name.into(), |option| {
            SharedString::from(option.label.clone())
        });
    let options: Rc<Vec<_>> = Rc::new(options);
    let on_change = Rc::new(on_change);
    let menu = button
        .min_w_0()
        .accessibility_label(format!("{name}, {shown}"))
        // Not `label`, which does not cut off a name that has no room.
        .child(div().min_w_0().truncate().child(shown))
        .dropdown_caret(true)
        .dropdown_menu(move |menu, _, _| {
            let (open, refused): (Vec<_>, Vec<_>) = options
                .iter()
                .enumerate()
                .partition(|(_, option)| option.refused.is_none());
            let mut menu = menu.accessibility_label(name).scrollable(true);
            for (index, option) in open {
                let on_change = on_change.clone();
                menu = menu.item(
                    PopupMenuItem::new(option.label.clone())
                        .checked(selected == Some(index))
                        .on_click(move |_, window, cx| on_change(index, window, cx)),
                );
            }
            if !refused.is_empty() {
                menu = menu.separator();
            }
            for (_, option) in refused {
                let why = option.refused.unwrap_or_default();
                let label = SharedString::from(option.label.clone());
                menu = menu.item(
                    PopupMenuItem::element({
                        let label = label.clone();
                        move |_, _| {
                            div()
                                .flex()
                                .flex_col()
                                .py(measure::XS)
                                .child(label.clone())
                                .child(div().text_size(measure::DETAIL).child(why))
                        }
                    })
                    .accessibility_label(format!("{label}. {why}"))
                    .disabled(true),
                );
            }
            menu
        });
    div()
        .id(SharedString::from(format!("{id}-group")))
        .role(Role::Group)
        .test_support()
        .aria_label(name)
        // Not a flex box: the library puts a box around the button that would
        // stay as wide as the whole name in one.
        .min_w_0()
        .max_w(measure::NARROW_CONTENT)
        .child(menu)
}

/// A scrollable menu of checkboxes. Toggling a choice keeps the menu open.
pub fn checklist(
    title: String,
    name: String,
    heading: &'static str,
    search: Option<gpui_kit::AnyElement>,
    choices: Vec<gpui_kit::AnyElement>,
    compact: bool,
) -> impl IntoElement {
    Checklist {
        title,
        name,
        heading,
        search,
        choices,
        compact,
    }
}

#[derive(gpui_kit::IntoElement)]
struct Checklist {
    title: String,
    name: String,
    heading: &'static str,
    search: Option<gpui_kit::AnyElement>,
    choices: Vec<gpui_kit::AnyElement>,
    compact: bool,
}

impl gpui_kit::RenderOnce for Checklist {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state =
            window.use_keyed_state("checklist-popup", cx, |_, cx| PopoverState::new(false, cx));
        let open = state.read(cx).is_open();
        let toggle = state.clone();
        let trigger = Button::new("log-service-choices")
            .label(self.title)
            .accessibility_label(self.name)
            .outline()
            .open(open)
            .on_click(move |_, window, cx| {
                toggle.update(cx, |state, cx| state.toggle_open(window, cx));
                window.refresh();
            });
        let trigger = if self.compact {
            trigger.small()
        } else {
            trigger
        };
        let trigger_bounds = Rc::new(Cell::new(gpui_kit::Bounds::default()));
        let anchor = trigger_bounds.clone();
        let popup = Popup::new("checklist", trigger)
            .offset(measure::DASH_SPACE)
            .on_position(move |_, bounds| anchor.set(bounds));
        if !open {
            return popup;
        }
        let focus = state.read(cx).focus_handle(cx);
        let cancel = state.clone();
        let maximum = super::height(window, cx) * measure::CHECKLIST_HEIGHT_SHARE;
        let width = measure::CHECKLIST_WIDTH
            .to_pixels(window.rem_size())
            .min(window.viewport_size().width - measure::OUTER_INSET);
        let scroll = window
            .use_keyed_state("checklist-scroll", cx, |_, _| gpui_kit::ScrollHandle::new())
            .read(cx)
            .clone();
        let rows = self.choices.into_iter().enumerate().map(|(index, choice)| {
            let focus = window
                .use_keyed_state(("checklist-row", index), cx, |_, cx| {
                    cx.focus_handle().tab_stop(false)
                })
                .read(cx)
                .clone();
            let scroll = scroll.clone();
            div()
                .id(("checklist-row", index))
                .relative()
                .flex_none()
                .track_focus(&focus)
                .child(choice)
                .on_prepaint(move |bounds, window, cx| {
                    let viewport = scroll.bounds();
                    if focus.contains_focused(window, cx)
                        && window.last_input_was_keyboard()
                        && (bounds.top() < viewport.top() || bounds.bottom() > viewport.bottom())
                    {
                        window.defer(cx, move |window, _| {
                            scroll.scroll_to_item(index);
                            window.refresh();
                        });
                    }
                })
        });
        let list = div()
            .id("checklist-options")
            .test_support()
            .role(Role::List)
            .gap(measure::XS)
            .children(rows);
        popup.content(
            div()
                .id("checklist-contents")
                .test_support()
                .role(Role::Dialog)
                .aria_label(self.heading)
                .occlude()
                .tab_group()
                .track_focus(&focus)
                .on_key_down(move |event, window, cx| {
                    if event.keystroke.key == "escape" {
                        cancel.update(cx, |state, cx| state.dismiss(window, cx));
                        cx.stop_propagation();
                        window.refresh();
                    }
                })
                .on_mouse_down_out(move |event, window, cx| {
                    // The button handles its own click. Closing on its mouse-down
                    // would leave its mouse-up to open the chooser again.
                    if !trigger_bounds.get().contains(&event.position) {
                        state.update(cx, |state, cx| state.dismiss(window, cx));
                        window.refresh();
                    }
                })
                .w(width)
                .flex()
                .flex_col()
                .gap(measure::SM)
                .p(measure::SM)
                .rounded(measure::CONTROL_CORNER)
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().popover)
                .children(self.search)
                .child(scroll_rows(list, maximum, &scroll))
                .focus_trap("checklist-contents", &focus),
        )
    }
}

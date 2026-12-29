//! Menus: one at a place of its own, such as beside the pointer, and one that
//! shows what is chosen in a bar.

use std::rc::Rc;

use gpui_kit::{
    anchored,
    component::{
        button::{Button, ButtonVariants as _},
        label::Label,
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
        ActiveTheme as _, Disableable as _, IconName, Sizable as _,
    },
    deferred, div, px, Anchor, App, Context, DismissEvent, ElementId, Entity, FocusHandle,
    Focusable as _, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Point, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _,
    Window,
};

use super::OnSelect;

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
        let scale = super::text_size::scale(cx);
        let view = cx.weak_entity();
        let menu = PopupMenu::build(window, cx, |menu, _, _| {
            let mut menu = menu
                .accessibility_label(name)
                .min_w(px(180. * scale))
                .max_w(px(320. * scale));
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

    pub fn render(&self) -> impl IntoElement {
        let menu = anchored()
            .position(self.at)
            .snap_to_window_with_margin(px(8.))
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
            .py_1()
            .child(label.clone())
            .child(div().text_xs().whitespace_normal().child(reason.clone()))
    })
    .accessibility_label(name)
    .disabled(true)
}

/// Three dots that open a menu of what is seldom done, such as removing.
/// `name` says what the menu is about.
pub fn more(
    id: impl Into<ElementId>,
    name: String,
    enabled: bool,
    entries: Vec<(String, OnSelect)>,
) -> impl IntoElement {
    let title = name.clone();
    Button::new(id)
        .ghost()
        .icon(IconName::Ellipsis)
        .accessibility_label(name)
        .disabled(!enabled)
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            entries.iter().fold(
                menu.accessibility_label(title.clone()),
                |menu, (label, on_select)| {
                    let on_select = on_select.clone();
                    menu.item(
                        PopupMenuItem::new(label.clone())
                            .on_click(move |_, window, cx| on_select(window, cx)),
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

pub fn pick_compact(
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
pub fn pick_field(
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
        .gap_1()
        .child(
            Label::new(name)
                .id("label")
                .text_sm()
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
                                .py_1()
                                .child(label.clone())
                                .child(div().text_xs().child(why))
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
        .max_w_64()
        .child(menu)
}

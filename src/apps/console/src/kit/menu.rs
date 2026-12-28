//! A menu at a place of its own, such as beside the pointer.

use std::rc::Rc;

use gpui_kit::{
    anchored,
    component::menu::{PopupMenu, PopupMenuItem},
    deferred, div, px, App, Context, DismissEvent, Entity, FocusHandle, Focusable as _,
    IntoElement, ParentElement as _, Pixels, Point, SharedString, Styled as _, Subscription,
    Window,
};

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

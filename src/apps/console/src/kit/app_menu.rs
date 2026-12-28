//! The application's menus in its window, where the desktop has no place for
//! them: everywhere but on macOS.

use gpui_kit::{
    component::{menu::AppMenuBar, ActiveTheme as _, GlobalState, TitleBar},
    div, App, Context, Decorations, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    Menu, ParentElement as _, Render, Styled as _, Window,
};

/// The bar with the menus. Without decorations by the desktop, as in GNOME on
/// Wayland, it is also the top of the window: it has the window's buttons and
/// moves the window.
pub struct AppMenus {
    menus: Entity<AppMenuBar>,
    focus: FocusHandle,
}

impl AppMenus {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            menus: AppMenuBar::new(cx),
            focus: cx.focus_handle(),
        }
    }

    /// Shows these menus from now on. An open one closes.
    pub fn show(&self, menus: Vec<Menu>, cx: &mut App) {
        let menus = menus.into_iter().map(Menu::owned).collect();
        GlobalState::global_mut(cx).set_app_menus(menus);
        self.menus.update(cx, AppMenuBar::reload);
    }

    /// Whether the window has the bar.
    pub fn is_shown(window: &Window) -> bool {
        cfg!(target_os = "linux") || is_undecorated(window)
    }

    /// Moves the focus to the first menu.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus, cx);
        window.focus_next(cx);
    }
}

fn is_undecorated(window: &Window) -> bool {
    matches!(window.window_decorations(), Decorations::Client { .. })
}

impl Render for AppMenus {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let menus = div()
            .id("menus")
            .track_focus(&self.focus)
            .h_full()
            .child(self.menus.clone());
        if is_undecorated(window) {
            return TitleBar::new().child(menus).into_any_element();
        }
        div()
            .flex_none()
            .h(super::points(34.))
            .px_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(menus)
            .into_any_element()
    }
}

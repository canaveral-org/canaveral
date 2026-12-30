//! One dialog over the window.

use super::{indexed_scroll, measure};
use gpui_kit::{
    component::WindowExt as _, div, prelude::FluentBuilder as _, AnyElement, App, Div,
    InteractiveElement as _, ParentElement as _, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};

/// The change buttons and any error about the form as a whole.
pub(crate) fn change_footer() -> Div {
    div().flex().flex_col().gap(measure::SM)
}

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
fn open_dialog_while(
    title: &'static str,
    content: gpui_kit::AnyView,
    dismissable: impl Fn(&App) -> bool + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    open_dialog_with_footer(title, content, dismissable, |_| None, None, window, cx);
}

pub(crate) fn open_dialog_with_footer(
    title: impl Into<SharedString>,
    content: gpui_kit::AnyView,
    dismissable: impl Fn(&App) -> bool + 'static,
    footer: impl Fn(&App) -> Option<AnyElement> + 'static,
    scroll: Option<ScrollHandle>,
    window: &mut Window,
    cx: &mut App,
) {
    open_positioned_dialog(
        title,
        content,
        move |cx| (dismissable(cx), false),
        footer,
        scroll,
        window,
        cx,
    );
}

pub fn open_centered_dialog(
    title: &'static str,
    content: gpui_kit::AnyView,
    footer: impl Fn(&App) -> Option<AnyElement> + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    open_positioned_dialog(
        title,
        content,
        |_| (true, true),
        footer,
        Some(ScrollHandle::new()),
        window,
        cx,
    );
}

fn open_positioned_dialog(
    title: impl Into<SharedString>,
    content: gpui_kit::AnyView,
    placement: impl Fn(&App) -> (bool, bool) + 'static,
    footer: impl Fn(&App) -> Option<AnyElement> + 'static,
    scroll: Option<ScrollHandle>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = title.into();
    window.open_dialog(cx, move |dialog, window, cx| {
        let (dismissable, centered) = placement(cx);
        dialog
            .when(centered, |dialog| dialog.centered())
            // It is never wider than the window.
            .w(measure::DIALOG_WIDTH.to_pixels(window.rem_size()))
            .title(title.clone())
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
                    dialog.content(move |body, window, _| {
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
                                .mr(-measure::MD.to_pixels(window.rem_size()))
                                .track_scroll(&scroll)
                                .child(div().pr(measure::MD).child(view.clone())),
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

//! The result list shown under the search field.

use super::measure;
use gpui_kit::{
    component::{ActiveTheme as _, StyledExt as _},
    div, AnyElement, App, ClickEvent, InteractiveElement as _, IntoElement, ParentElement as _,
    Role, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};

use super::{look::hsla, palette};

pub(crate) fn group(title: &'static str) -> impl IntoElement {
    div()
        .mx(measure::SM)
        .py(measure::XS)
        .text_size(measure::DETAIL)
        .font_semibold()
        .child(title)
}

pub(crate) fn result(
    index: usize,
    name: String,
    ((kind, symbol), detail): ((&'static str, super::Symbol), String),
    chosen: bool,
    on_click: impl Fn(&ClickEvent, &mut gpui_kit::Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    use gpui_kit::prelude::FluentBuilder as _;
    let label = crate::model::text::frame::result(&name, kind, &detail);
    let detail = if detail.is_empty() {
        kind.to_owned()
    } else {
        format!("{kind} · {detail}")
    };
    div()
        .id(("find-result", index))
        .test_support()
        .role(Role::ListBoxOption)
        .aria_label(SharedString::from(label))
        .aria_selected(chosen)
        .when(chosen, |row| row.aria_active_descendant())
        .flex()
        .items_center()
        .justify_between()
        .gap(measure::SM)
        .min_h(measure::BAR_BUTTON)
        .pl(measure::SM)
        .pr(measure::ROW_SCROLLBAR_WIDTH)
        .rounded(measure::CONTROL_CORNER)
        .cursor_pointer()
        .bg(if chosen {
            hsla(palette(cx).selected)
        } else {
            gpui_kit::transparent_black()
        })
        .hover(|style| style.bg(hsla(palette(cx).hover)))
        .text_size(measure::BODY)
        .on_click(on_click)
        .child(super::bars::rail_icon("find-icon", symbol, cx))
        .child(div().flex_1().min_w_0().truncate().child(name))
        .child(
            div()
                .id(("find-kind", index))
                .test_support()
                .mr(measure::SM)
                .min_w_0()
                .truncate()
                .text_size(measure::DETAIL)
                .text_color(cx.theme().muted_foreground)
                .child(detail),
        )
}

/// The search field, its current status and the list below it.
pub(crate) fn panel(
    field: impl IntoElement,
    notices: impl IntoIterator<Item = (&'static str, &'static str)>,
    (name, rows, scroll): (&'static str, Vec<AnyElement>, &ScrollHandle),
    announcements: impl IntoIterator<Item = (&'static str, String)>,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let height = (window.viewport_size().height * 0.48)
        .min(measure::FIND_HEIGHT.to_pixels(window.rem_size()));
    div()
        .flex()
        .flex_col()
        .gap(measure::SM)
        .child(field)
        .children(
            notices
                .into_iter()
                .map(|(id, text)| super::note(id, vec![text.into()], cx)),
        )
        .child(results(name, rows, scroll, height))
        .children(
            announcements
                .into_iter()
                .map(|(id, text)| super::announcement(id, text)),
        )
}

fn results(
    name: &'static str,
    rows: Vec<AnyElement>,
    scroll: &ScrollHandle,
    height: gpui_kit::Pixels,
) -> impl IntoElement {
    super::menu::scroll_rows(
        div()
            .id("find-results")
            .test_support()
            .role(Role::ListBox)
            .aria_label(name)
            .children(rows),
        height,
        scroll,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{
        test::TestWindowExt as _, AppContext as _, Context, FocusHandle, Render, TestAppContext,
        VisualTestContext,
    };

    struct Results(FocusHandle);

    impl Render for Results {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("test-results")
                .role(Role::ListBox)
                .track_focus(&self.0)
                .child(result(
                    0,
                    "Example".into(),
                    (("Project", super::super::Symbol::Projects), String::new()),
                    true,
                    |_, _, _| {},
                    cx,
                ))
        }
    }

    #[gpui_kit::test]
    async fn a_chosen_find_row_reports_an_active_descendant(cx: &mut TestAppContext) {
        let (window, results) = cx
            .update(|cx| {
                crate::kit::init(cx);
                gpui_kit::open_window(crate::window_options(), cx, |_, cx| {
                    cx.new(|cx| Results(cx.focus_handle()))
                })
            })
            .await
            .unwrap();
        VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
        cx.update_window(window, |_, window, cx| {
            let focus = results.read(cx).0.clone();
            window.focus(&focus, cx);
            window.render_frame(cx);
            let tree: serde_json::Value =
                serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
            let marked = tree["active_descendant_focus"]
                .as_str()
                .expect("the chosen row is marked");
            assert_eq!(tree["nodes"][marked]["aria"]["label"], "Example, Project");
        })
        .unwrap();
    }
}
